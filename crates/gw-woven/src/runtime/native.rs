//! [`NativeRuntime`]: the [`Runtime`] Woven runs. It plans each launch from the stored
//! definition, starts the shim through a [`ServerHost`] (the isolation launcher on a real
//! host), talks to the shim over the runtime endpoint ([`ShimLink`]), tracks readiness and
//! health, and stops servers gracefully before killing them.
//!
//! Crash counting, restart back-off and state reports belong to the reconciler; this module
//! only says what each server is doing.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures_util::future::{BoxFuture, join_all};
use gw_common::fs_meta::FileOwner;
use gw_gamedef::Os;
use gw_protocol::event::ConsoleLine;
use gw_shim::protocol::{StopMode, generate_secret};
use gw_shim::spec::{LaunchSpec, LogLimits, SPEC_VERSION};
use tokio::sync::watch;
use tokio::task::AbortHandle;
use tokio::time::Instant;
use uuid::Uuid;

use super::attach::{self, ATTACH_WAIT, Identity};
use super::ipc_server::IpcHandle;
use super::isolation::{ResourceLimits, STOP_MARGIN_SECS, ServerLaunch};
use super::launch::{self, Interpreters, LaunchPlan, LaunchValueSource, RecordValues, build_plan};
use super::port_check;
use super::probe::QueryProbe;
use super::readiness::{PortProbe, ReadinessWatch, SocketTable};
use super::state::{Observed, Phase};
use super::{ActualState, AttachOutcome, Condition, Orphan, Runtime, RuntimeError};
use crate::state::{RuntimeRecord, RuntimeRepo, ServerRecord, StateStore};

/// The OS side of running a server: launch, identity checks, stop and kill through the
/// service manager, and the orphan sweep.
pub trait ServerHost: fmt::Debug + Send + Sync + 'static {
    /// Launches the shim for `launch` and stores its record in `repo` before the shim can
    /// dial. On failure no record of this launch is left behind.
    fn launch<'a>(
        &'a self,
        launch: ServerLaunch,
        repo: &'a RuntimeRepo,
    ) -> BoxFuture<'a, Result<RuntimeRecord, RuntimeError>>;

    /// Whether the process or unit of `record` still runs as recorded.
    fn identity<'a>(&'a self, record: &'a RuntimeRecord) -> BoxFuture<'a, Identity>;

    /// Asks the service manager to stop the server gracefully and waits for it (Linux
    /// `systemctl stop`). `Ok(false)` when the platform has no such stop (Windows).
    fn stop<'a>(&'a self, record: &'a RuntimeRecord) -> BoxFuture<'a, Result<bool, RuntimeError>>;

    /// Kills every process of the server.
    fn kill<'a>(&'a self, record: &'a RuntimeRecord) -> BoxFuture<'a, Result<(), RuntimeError>>;

    /// Units or jobs of game servers without a record. `managed` are the servers this host
    /// manages. May end a provably inert leftover (a Windows shim that was never resumed);
    /// everything else is only reported.
    fn orphans<'a>(
        &'a self,
        records: &'a [RuntimeRecord],
        managed: &'a [Uuid],
    ) -> BoxFuture<'a, Result<Vec<Orphan>, RuntimeError>>;

    /// The account owning files the shim writes, or `None` when it runs as Woven.
    fn shim_owner(&self) -> Option<FileOwner>;
}

/// The control channel to running shims.
pub trait ShimLink: fmt::Debug + Send + Sync + 'static {
    /// Whether the shim of `server_id` is connected.
    fn is_attached(&self, server_id: Uuid) -> bool;

    /// Waits up to `limit` for the shim of `server_id` to connect.
    fn wait_attached(&self, server_id: Uuid, limit: Duration) -> BoxFuture<'_, bool>;

    /// Asks the shim of `server_id` to stop the game.
    fn request_stop(&self, server_id: Uuid, mode: StopMode) -> BoxFuture<'_, Result<(), String>>;
}

impl ShimLink for IpcHandle {
    fn is_attached(&self, server_id: Uuid) -> bool {
        Self::is_attached(self, server_id)
    }

    fn wait_attached(&self, server_id: Uuid, limit: Duration) -> BoxFuture<'_, bool> {
        Box::pin(Self::wait_attached(self, server_id, limit))
    }

    fn request_stop(&self, server_id: Uuid, mode: StopMode) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            Self::request_stop(self, server_id, mode)
                .await
                .map_err(|e| e.to_string())
        })
    }
}

/// Sends a game's RCON stop command. Supplied by the RCON client; without one, servers whose
/// definition stops over RCON get the shim's signal stop.
pub trait RconStop: fmt::Debug + Send + Sync + 'static {
    /// Sends `command` to `server_id` over RCON.
    fn send<'a>(&'a self, server_id: Uuid, command: &'a str) -> BoxFuture<'a, Result<(), String>>;
}

/// Timing and platform settings of the native runtime.
#[derive(Debug, Clone)]
pub struct NativeConfig {
    /// OS whose launch steps run.
    pub os: Os,
    /// Interpreter allowlist.
    pub interpreters: Interpreters,
    /// The runtime endpoint the shim dials.
    pub ipc_endpoint: String,
    /// Console log limits of the shim.
    pub log: LogLimits,
    /// How long a re-attached or new shim gets to dial before its process is checked.
    pub attach_wait: Duration,
    /// Extra time after the graceful timeout before a stop kills.
    pub stop_margin: Duration,
    /// How long a kill may take before the stop fails.
    pub kill_wait: Duration,
    /// How long a shim gets to kill its game before the service manager kills the server.
    pub shim_kill_wait: Duration,
    /// Interval of health checks while ready.
    pub health_interval: Duration,
    /// Failed health checks in a row before a ready server is reported unresponsive.
    pub unresponsive_after: u32,
    /// Also try to bind each port before a start, besides reading the socket tables.
    pub bind_check: bool,
}

impl NativeConfig {
    /// Defaults for this platform and `ipc_endpoint`.
    pub fn new(ipc_endpoint: impl Into<String>, interpreters: Interpreters) -> Self {
        Self {
            os: Os::current(),
            interpreters,
            ipc_endpoint: ipc_endpoint.into(),
            log: LogLimits::default(),
            attach_wait: ATTACH_WAIT,
            stop_margin: Duration::from_secs(STOP_MARGIN_SECS),
            kill_wait: Duration::from_secs(10),
            shim_kill_wait: Duration::from_secs(5),
            health_interval: Duration::from_secs(10),
            unresponsive_after: 3,
            bind_check: true,
        }
    }
}

/// The parts a [`NativeRuntime`] is built from.
#[derive(Debug)]
pub struct NativeParts {
    /// Woven's state.
    pub state: StateStore,
    /// OS operations.
    pub host: Arc<dyn ServerHost>,
    /// Shim control.
    pub link: Arc<dyn ShimLink>,
    /// Observed state shared with the shim event sink ([`super::supervisor::Supervisor`]).
    pub observed: Observed,
    /// Placeholder values and ports of each start.
    pub values: Arc<dyn LaunchValueSource>,
    /// Port readiness checks.
    pub ports: Arc<dyn PortProbe>,
    /// RCON stop commands, when an RCON client exists.
    pub rcon: Option<Arc<dyn RconStop>>,
    /// Settings.
    pub config: NativeConfig,
}

impl NativeParts {
    /// Parts with the default value source ([`RecordValues`]), the host socket table and no
    /// RCON client.
    pub fn new(
        state: StateStore,
        host: Arc<dyn ServerHost>,
        link: Arc<dyn ShimLink>,
        observed: Observed,
        config: NativeConfig,
    ) -> Self {
        Self {
            state,
            host,
            link,
            observed,
            values: Arc::new(RecordValues),
            ports: Arc::new(SocketTable),
            rcon: None,
            config,
        }
    }
}

/// What the runtime keeps about a server's current launch besides its observed phase.
#[derive(Debug)]
struct Launch {
    id: Uuid,
    since: Instant,
    rcon_stop: Option<String>,
    monitor: Option<AbortHandle>,
}

/// The runtime Woven runs; see the module docs.
#[derive(Debug, Clone)]
pub struct NativeRuntime {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    parts: NativeParts,
    launches: Mutex<HashMap<Uuid, Launch>>,
}

impl NativeRuntime {
    /// A runtime over `parts`.
    pub fn new(parts: NativeParts) -> Self {
        Self {
            inner: Arc::new(Inner {
                parts,
                launches: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// The observed state, shared with the shim event sink.
    pub fn observed(&self) -> &Observed {
        &self.inner.parts.observed
    }
}

impl Inner {
    fn launches(&self) -> MutexGuard<'_, HashMap<Uuid, Launch>> {
        self.launches.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn track(&self, server_id: Uuid, launch: Launch) {
        if let Some(old) = self.launches().insert(server_id, launch)
            && let Some(monitor) = old.monitor
        {
            monitor.abort();
        }
    }

    fn untrack(&self, server_id: Uuid) {
        if let Some(old) = self.launches().remove(&server_id)
            && let Some(monitor) = old.monitor
        {
            monitor.abort();
        }
    }

    fn stop_monitor(&self, server_id: Uuid) -> Option<String> {
        let mut launches = self.launches();
        let launch = launches.get_mut(&server_id)?;
        if let Some(monitor) = launch.monitor.take() {
            monitor.abort();
        }
        launch.rcon_stop.clone()
    }

    async fn record(&self, server_id: Uuid) -> Result<Option<RuntimeRecord>, RuntimeError> {
        Ok(self.parts.state.runtime.get(&server_id.to_string()).await?)
    }

    /// Settles a launch whose process is gone: reads its exit record, ends the observed
    /// launch and clears the runtime record.
    async fn settle_gone(&self, server_id: Uuid, record: &RuntimeRecord, install_dir: &str) {
        let launch = Uuid::parse_str(&record.launch_id).unwrap_or_default();
        let owner = self.parts.host.shim_owner();
        let report =
            attach::read_last_exit(install_dir.as_ref(), owner.as_ref(), server_id, launch);
        let crashed = !report.as_ref().is_some_and(|r| r.reason.requested());
        self.parts.observed.exited(
            server_id,
            launch,
            report.as_ref().and_then(|r| r.code),
            crashed,
        );
        if let Err(error) = self.parts.state.runtime.remove(&record.server_id).await {
            tracing::warn!(%error, server = %server_id, "cannot clear a runtime record");
        }
        self.untrack(server_id);
    }

    /// Waits until the launch of `record` ended, or `limit` passed. Returns whether it ended.
    async fn wait_ended(&self, server_id: Uuid, record: &RuntimeRecord, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        let mut changes = self.parts.observed.subscribe();
        loop {
            if self
                .parts
                .observed
                .get(server_id)
                .is_none_or(|(_, phase)| !phase.is_alive())
            {
                return true;
            }
            if self.parts.host.identity(record).await == Identity::Gone {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let tick = deadline.min(now + Duration::from_secs(1));
            tokio::select! {
                _ = changes.changed() => {}
                () = tokio::time::sleep_until(tick) => {}
            }
        }
    }

    /// Kills the server: the shim kills its game tree first, then the service manager ends
    /// whatever is left. Returns whether it ended.
    async fn kill_now(&self, server_id: Uuid, record: &RuntimeRecord) -> bool {
        let config = &self.parts.config;
        if self.parts.link.is_attached(server_id) {
            match self
                .parts
                .link
                .request_stop(server_id, StopMode::Kill)
                .await
            {
                Ok(()) => {
                    if self
                        .wait_ended(server_id, record, config.shim_kill_wait)
                        .await
                    {
                        return true;
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, server = %server_id, "the shim did not take the kill request");
                }
            }
        }
        if let Err(error) = self.parts.host.kill(record).await {
            tracing::warn!(%error, server = %server_id, "cannot kill the server through the service manager");
        }
        self.wait_ended(server_id, record, config.kill_wait).await
    }

    /// After a stop or kill: the launch is over; clear what is left.
    async fn finish_stop(&self, server_id: Uuid, record: &RuntimeRecord) {
        self.parts.observed.end(server_id, None, false);
        if let Err(error) = self.parts.state.runtime.remove(&record.server_id).await {
            tracing::warn!(%error, server = %server_id, "cannot clear a runtime record");
        }
        self.untrack(server_id);
    }

    fn spawn_monitor(
        self: &Arc<Self>,
        server_id: Uuid,
        launch_id: Uuid,
        plan: &LaunchPlan,
        watch: ReadinessWatch,
    ) -> AbortHandle {
        let inner = Arc::clone(self);
        let query = plan.query;
        tokio::spawn(async move {
            inner.monitor(server_id, launch_id, watch, query).await;
        })
        .abort_handle()
    }

    /// Readiness, then health checks while ready.
    async fn monitor(
        &self,
        server_id: Uuid,
        launch_id: Uuid,
        watch: ReadinessWatch,
        query: Option<(gw_gamedef::QuerySpec, u16)>,
    ) {
        let observed = &self.parts.observed;
        let stall_at = Instant::now() + watch.stall();
        if !watch.wait(Some(stall_at)).await {
            if observed.set_condition(server_id, launch_id, Some(Condition::Stalled)) {
                tracing::warn!(
                    server = %server_id,
                    stall_secs = watch.stall().as_secs(),
                    "server is not ready after its stall timeout; it keeps running"
                );
            }
            watch.wait(None).await;
        }
        observed.set_condition(server_id, launch_id, None);
        if !observed.set_phase(server_id, launch_id, Phase::Ready) {
            return;
        }
        let Some((spec, port)) = query else {
            return;
        };
        let config = &self.parts.config;
        let mut failures = 0_u32;
        loop {
            tokio::time::sleep(config.health_interval).await;
            if observed.get(server_id) != Some((launch_id, Phase::Ready)) {
                return;
            }
            if QueryProbe::new(&spec, port).run().await.is_ready() {
                failures = 0;
                observed.set_condition(server_id, launch_id, None);
            } else {
                failures = failures.saturating_add(1);
                if failures >= config.unresponsive_after
                    && observed.set_condition(server_id, launch_id, Some(Condition::Unresponsive))
                {
                    tracing::warn!(server = %server_id, "server stopped answering its query probe; it keeps running");
                }
            }
        }
    }

    async fn attach_one(self: &Arc<Self>, record: RuntimeRecord) -> Option<AttachOutcome> {
        let state = &self.parts.state;
        let Ok(server_id) = Uuid::parse_str(&record.server_id) else {
            tracing::warn!(server = %record.server_id, "clearing a runtime record with a malformed server id");
            let _ = state.runtime.remove(&record.server_id).await;
            return None;
        };
        let launch_id = Uuid::parse_str(&record.launch_id).unwrap_or_default();
        let server = state.servers.get(&record.server_id).await.ok().flatten();
        match self.parts.host.identity(&record).await {
            Identity::Gone => {
                let owner = self.parts.host.shim_owner();
                let report = server.as_ref().and_then(|s| {
                    attach::read_last_exit(
                        s.install_dir.as_ref(),
                        owner.as_ref(),
                        server_id,
                        launch_id,
                    )
                });
                if let Err(error) = state.runtime.remove(&record.server_id).await {
                    tracing::warn!(%error, server = %server_id, "cannot clear a runtime record");
                }
                Some(attach::exited(server_id, report.as_ref()))
            }
            Identity::Different(detail) => {
                if let Err(error) = state.runtime.remove(&record.server_id).await {
                    tracing::warn!(%error, server = %server_id, "cannot clear a runtime record");
                }
                Some(AttachOutcome::Mismatch { server_id, detail })
            }
            identity @ (Identity::Alive | Identity::Unknown(_)) => {
                if let Identity::Unknown(detail) = identity {
                    tracing::warn!(server = %server_id, %detail, "cannot check a running server; leaving it alone and treating it as running");
                }
                self.adopt(server_id, launch_id, &record, server.as_ref());
                if !self
                    .parts
                    .link
                    .wait_attached(server_id, self.parts.config.attach_wait)
                    .await
                {
                    tracing::warn!(server = %server_id, "the shim of a running server did not dial back; its process is checked on every pass");
                }
                Some(AttachOutcome::Attached { server_id })
            }
        }
    }

    /// Tracks a launch that kept running while Woven was down. A server last reported
    /// running is ready at once; one still starting watches readiness again.
    fn adopt(
        self: &Arc<Self>,
        server_id: Uuid,
        launch_id: Uuid,
        record: &RuntimeRecord,
        server: Option<&ServerRecord>,
    ) {
        let plan = server.and_then(|server| {
            let definition = launch::definition(server).ok()?;
            let values = launch::LaunchValues::for_install_dir(&server.install_dir);
            build_plan(
                server,
                &definition,
                &values,
                &self.parts.config.interpreters,
                self.parts.config.os,
            )
            .ok()
        });
        let was_ready = server.is_none_or(|s| s.actual_state == "running");
        let observed = &self.parts.observed;
        let (phase, patterns) = match &plan {
            Some(plan) if !was_ready => (Phase::Starting, plan.readiness.log_patterns()),
            _ => (Phase::Ready, Vec::new()),
        };
        let signal = observed.begin(server_id, launch_id, phase, patterns);
        let monitor = plan.as_ref().map(|plan| {
            let mut readiness = plan.readiness.clone();
            if was_ready {
                readiness.checks.clear();
            }
            let watch = ReadinessWatch::new(readiness, signal, Arc::clone(&self.parts.ports));
            self.spawn_monitor(server_id, launch_id, plan, watch)
        });
        self.track(
            server_id,
            Launch {
                id: launch_id,
                since: Instant::now(),
                rcon_stop: plan.and_then(|p| p.rcon_stop),
                monitor,
            },
        );
        tracing::info!(server = %server_id, unit = ?record.unit_name, job = ?record.job_name, "re-attached to a running server");
    }

    async fn start(self: &Arc<Self>, server: &ServerRecord) -> Result<(), RuntimeError> {
        let server_id = server_id(server)?;
        if self
            .parts
            .observed
            .get(server_id)
            .is_some_and(|(_, phase)| phase.is_alive())
        {
            return Ok(());
        }
        if let Some(record) = self.record(server_id).await? {
            match self.parts.host.identity(&record).await {
                Identity::Gone | Identity::Different(_) => {
                    self.parts.state.runtime.remove(&record.server_id).await?;
                }
                Identity::Alive | Identity::Unknown(_) => {
                    return Err(RuntimeError::Failed(
                        "an earlier launch of this server still runs".to_owned(),
                    ));
                }
            }
        }
        let config = &self.parts.config;
        let definition = launch::definition(server).map_err(failed)?;
        let values = self
            .parts
            .values
            .values(server, &definition)
            .await
            .map_err(|e| failed(launch::LaunchPlanError::Values(e)))?;
        let plan = build_plan(
            server,
            &definition,
            &values,
            &config.interpreters,
            config.os,
        )
        .map_err(failed)?;
        for note in &plan.readiness.unevaluable {
            tracing::warn!(server = %server_id, %note, "a readiness check cannot be evaluated");
        }
        let needed = port_check::needs(&definition, &values);
        let ports = Arc::clone(&self.parts.ports);
        let bind = config.bind_check;
        let conflict =
            tokio::task::spawn_blocking(move || port_check::check(&*ports, &needed, bind))
                .await
                .map_err(|_| RuntimeError::Failed("the port check did not finish".to_owned()))?;
        if let Err(conflict) = conflict {
            return Err(RuntimeError::Failed(conflict.to_string()));
        }
        let launch_id = Uuid::new_v4();
        let secret = generate_secret()
            .map_err(|_| RuntimeError::Failed("cannot generate the launch secret".to_owned()))?;
        let spec = LaunchSpec {
            version: SPEC_VERSION,
            server_id,
            launch_id,
            program: plan.program.clone(),
            args: plan.args.clone(),
            cwd: plan.install_dir.clone(),
            server_dir: plan.install_dir.clone(),
            env: plan.env.clone(),
            inherit_env: plan.inherit_env.clone(),
            stop: plan.stop.clone(),
            log: config.log,
            ipc_endpoint: config.ipc_endpoint.clone(),
        };
        let signal = self.parts.observed.begin(
            server_id,
            launch_id,
            Phase::Starting,
            plan.readiness.log_patterns(),
        );
        let launched = self
            .parts
            .host
            .launch(
                ServerLaunch {
                    spec,
                    secret,
                    limits: ResourceLimits::default(),
                },
                &self.parts.state.runtime,
            )
            .await;
        if let Err(error) = launched {
            self.parts.observed.forget(server_id, launch_id);
            return Err(error);
        }
        let watch = ReadinessWatch::new(
            plan.readiness.clone(),
            signal,
            Arc::clone(&self.parts.ports),
        );
        let monitor = self.spawn_monitor(server_id, launch_id, &plan, watch);
        self.track(
            server_id,
            Launch {
                id: launch_id,
                since: Instant::now(),
                rcon_stop: plan.rcon_stop,
                monitor: Some(monitor),
            },
        );
        tracing::info!(server = %server_id, launch = %launch_id, "game server launched");
        Ok(())
    }

    /// The record of a server about to be stopped, with its observed launch moved to
    /// stopping. `None` when nothing runs.
    async fn begin_stop(&self, server_id: Uuid) -> Result<Option<RuntimeRecord>, RuntimeError> {
        let Some(record) = self.record(server_id).await? else {
            self.parts.observed.settle(server_id);
            return Ok(None);
        };
        let launch_id = Uuid::parse_str(&record.launch_id).unwrap_or_default();
        let observed = &self.parts.observed;
        match observed.get(server_id) {
            Some((launch, _)) if launch == launch_id => {}
            _ => {
                observed.begin(server_id, launch_id, Phase::Stopping, Vec::new());
            }
        }
        observed.set_phase(server_id, launch_id, Phase::Stopping);
        Ok(Some(record))
    }

    async fn stop(&self, server: &ServerRecord, graceful: Duration) -> Result<(), RuntimeError> {
        let server_id = server_id(server)?;
        let Some(record) = self.begin_stop(server_id).await? else {
            return Ok(());
        };
        let config = &self.parts.config;
        let rcon_stop = self.stop_monitor(server_id);
        let limit = graceful + config.stop_margin;
        let mut ended = false;
        if let (Some(command), Some(rcon)) = (rcon_stop, self.parts.rcon.as_ref()) {
            match rcon.send(server_id, &command).await {
                Ok(()) => ended = self.wait_ended(server_id, &record, graceful).await,
                Err(error) => {
                    tracing::warn!(%error, server = %server_id, "the RCON stop command failed; using the shim's stop");
                }
            }
        }
        if !ended {
            let requested = if self.parts.link.is_attached(server_id) {
                match self
                    .parts
                    .link
                    .request_stop(server_id, StopMode::Graceful)
                    .await
                {
                    Ok(()) => true,
                    Err(error) => {
                        tracing::warn!(%error, server = %server_id, "the shim did not take the stop request");
                        false
                    }
                }
            } else {
                false
            };
            let requested = requested
                || match self.parts.host.stop(&record).await {
                    Ok(stopped) => stopped,
                    Err(error) => {
                        tracing::warn!(%error, server = %server_id, "the service manager could not stop the server");
                        false
                    }
                };
            if requested {
                ended = self.wait_ended(server_id, &record, limit).await;
            }
        }
        if !ended {
            tracing::warn!(server = %server_id, "server did not stop in time; killing it");
            ended = self.kill_now(server_id, &record).await;
        }
        if !ended {
            return Err(RuntimeError::Failed(
                "the server is still running after a kill".to_owned(),
            ));
        }
        self.finish_stop(server_id, &record).await;
        Ok(())
    }

    async fn kill(&self, server: &ServerRecord) -> Result<(), RuntimeError> {
        let server_id = server_id(server)?;
        let Some(record) = self.begin_stop(server_id).await? else {
            return Ok(());
        };
        self.stop_monitor(server_id);
        if !self.kill_now(server_id, &record).await {
            return Err(RuntimeError::Failed(
                "the server is still running after a kill".to_owned(),
            ));
        }
        self.finish_stop(server_id, &record).await;
        Ok(())
    }

    async fn status(&self, server: &ServerRecord) -> Result<ActualState, RuntimeError> {
        let server_id = server_id(server)?;
        let observed = &self.parts.observed;
        match observed.get(server_id) {
            Some((launch_id, phase)) if phase.is_alive() => {
                // A shim that is not connected may have died without reporting; check the
                // process once it had time to dial.
                let quiet = !self.parts.link.is_attached(server_id)
                    && self.launches().get(&server_id).is_some_and(|l| {
                        l.id == launch_id && l.since.elapsed() >= self.parts.config.attach_wait
                    });
                if quiet
                    && phase != Phase::Stopping
                    && let Some(record) = self.record(server_id).await?
                {
                    match self.parts.host.identity(&record).await {
                        Identity::Gone => {
                            self.settle_gone(server_id, &record, &server.install_dir)
                                .await;
                        }
                        Identity::Different(detail) => {
                            tracing::warn!(server = %server_id, %detail, "a running server's identity changed; leaving that process alone");
                            self.settle_gone(server_id, &record, &server.install_dir)
                                .await;
                        }
                        Identity::Alive | Identity::Unknown(_) => {}
                    }
                }
                Ok(observed
                    .get(server_id)
                    .map_or(ActualState::Stopped, |(_, phase)| phase.actual()))
            }
            Some((_, phase)) => Ok(phase.actual()),
            None => match self.record(server_id).await? {
                Some(record) => match self.parts.host.identity(&record).await {
                    Identity::Alive | Identity::Unknown(_) => Ok(ActualState::Running),
                    Identity::Gone | Identity::Different(_) => Ok(ActualState::Stopped),
                },
                None => Ok(ActualState::Stopped),
            },
        }
    }

    async fn orphans(&self) -> Result<Vec<Orphan>, RuntimeError> {
        let state = &self.parts.state;
        let records = state.runtime.list().await?;
        let managed: Vec<Uuid> = state
            .servers
            .list()
            .await?
            .iter()
            .filter_map(|s| Uuid::parse_str(&s.server_id).ok())
            .collect();
        self.parts.host.orphans(&records, &managed).await
    }
}

impl Runtime for NativeRuntime {
    fn attach_all(&self) -> BoxFuture<'_, Result<Vec<AttachOutcome>, RuntimeError>> {
        Box::pin(async move {
            let records = self.inner.parts.state.runtime.list().await?;
            let attaching = records
                .into_iter()
                .map(|record| self.inner.attach_one(record));
            Ok(join_all(attaching).await.into_iter().flatten().collect())
        })
    }

    fn start<'a>(&'a self, server: &'a ServerRecord) -> BoxFuture<'a, Result<(), RuntimeError>> {
        Box::pin(self.inner.start(server))
    }

    fn stop<'a>(
        &'a self,
        server: &'a ServerRecord,
        graceful_timeout: Duration,
    ) -> BoxFuture<'a, Result<(), RuntimeError>> {
        Box::pin(self.inner.stop(server, graceful_timeout))
    }

    fn kill<'a>(&'a self, server: &'a ServerRecord) -> BoxFuture<'a, Result<(), RuntimeError>> {
        Box::pin(self.inner.kill(server))
    }

    fn status<'a>(
        &'a self,
        server: &'a ServerRecord,
    ) -> BoxFuture<'a, Result<ActualState, RuntimeError>> {
        Box::pin(self.inner.status(server))
    }

    fn orphans(&self) -> BoxFuture<'_, Result<Vec<Orphan>, RuntimeError>> {
        Box::pin(self.inner.orphans())
    }

    fn condition(&self, server_id: Uuid) -> Option<Condition> {
        self.inner.parts.observed.condition(server_id)
    }

    fn last_lines(&self, server_id: Uuid) -> Vec<ConsoleLine> {
        self.inner.parts.observed.tail(server_id)
    }

    fn changes(&self) -> Option<watch::Receiver<u64>> {
        Some(self.inner.parts.observed.subscribe())
    }
}

fn server_id(server: &ServerRecord) -> Result<Uuid, RuntimeError> {
    Uuid::parse_str(&server.server_id)
        .map_err(|_| RuntimeError::Failed("malformed server id".to_owned()))
}

#[allow(clippy::needless_pass_by_value)]
fn failed(error: launch::LaunchPlanError) -> RuntimeError {
    RuntimeError::Failed(error.to_string())
}

#[cfg(test)]
#[path = "native/tests.rs"]
mod tests;
