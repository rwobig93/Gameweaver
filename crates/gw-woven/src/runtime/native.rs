//! [`NativeRuntime`]: the [`Runtime`] Woven runs. It plans each launch from the stored
//! definition, starts the shim through a [`ServerHost`] (the isolation launcher on a real
//! host), talks to the shim over the runtime endpoint ([`ShimLink`]), tracks readiness and
//! health, and stops servers gracefully before killing them.
//!
//! A server whose definition has several launch steps for this OS runs one shim per step.
//! They start in start order, each after the one before it attached and a short gap; they stop
//! in reverse order. The primary step is observed under the server id and decides the
//! server's state; the others are observed under their channel id
//! ([`gw_protocol::launch::step_channel`]) and only mark the server degraded when they are
//! down. When the primary exits on its own, the other steps are stopped.
//!
//! Crash counting, restart back-off and state reports belong to the reconciler; this module
//! only says what each server is doing.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures_util::future::{BoxFuture, join_all};
use gw_common::fs_meta::FileOwner;
use gw_gamedef::{Definition, FirstStart, LaunchStep, Os};
use gw_protocol::event::ConsoleLine;
use gw_shim::protocol::{StopMode, generate_secret};
use gw_shim::spec::{LaunchSpec, LogLimits, SPEC_VERSION, SpecStep};
use tokio::sync::watch;
use tokio::task::AbortHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::attach::{self, ATTACH_WAIT, Identity};
use super::first_start::CreatedFile;
use super::ipc_server::IpcHandle;
use super::isolation::{
    GameOwnerHandBack, Instance, LINUX_STEAM_ROOT, ResourceLimits, STOP_MARGIN_SECS, ServerLaunch,
};
use super::launch::{
    self, Interpreters, LaunchPlan, LaunchSet, LaunchValueSource, RecordValues, StepProcess,
    build_plan, build_set,
};
use super::port_check;
use super::probe::QueryProbe;
use super::readiness::{PortProbe, ReadinessWatch, SocketTable};
use super::state::{Observed, Phase, StepSlot};
use super::{ActualState, AttachOutcome, Condition, Orphan, Runtime, RuntimeError};
use crate::state::{RuntimeRecord, RuntimeRepo, ServerRecord, StateStore};
use crate::steamcmd::{SteamLayout, client};

/// How long the exit report of an ended step may take to arrive.
const EXIT_REPORT_WAIT: Duration = Duration::from_secs(2);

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
    /// Gives folders Woven creates for a game to the account the game runs as.
    pub hand_back: GameOwnerHandBack,
    /// Where the Steam client libraries of the host are.
    pub steam_client: PathBuf,
    /// Pause after a launch step attached before the next step of a server starts.
    pub step_start_gap: Duration,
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
            hand_back: GameOwnerHandBack::detect(),
            steam_client: Path::new(LINUX_STEAM_ROOT).join(SteamLayout::CLIENT),
            bind_check: true,
            step_start_gap: Duration::from_secs(2),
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
    rcon_stop: Option<launch::RconCommands>,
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

    fn stop_monitor(&self, server_id: Uuid) -> Option<launch::RconCommands> {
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
        if !self.parts.observed.steps(server_id).is_empty() {
            self.parts.observed.set_steps(server_id, Vec::new());
        }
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
            let outcome = QueryProbe::new(&spec, port).run().await;
            observed.set_players(server_id, launch_id, outcome.player_counts());
            if outcome.is_ready() {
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

    /// Re-attaches a launch step other than the primary after a Woven restart. It joins its
    /// server's launch set when the primary runs; without a running primary it is stopped,
    /// but only when its process provably is the recorded one.
    async fn attach_step(&self, record: RuntimeRecord) {
        let state = &self.parts.state;
        let (Some(instance), Ok(channel)) = (
            Instance::of_record(&record),
            Uuid::parse_str(record.channel()),
        ) else {
            tracing::warn!(server = %record.server_id, "clearing a launch step record with a malformed id");
            let _ = state.runtime.remove_channel(record.channel()).await;
            return;
        };
        let server_id = instance.server_id;
        let key = step_key(&record).to_owned();
        let launch_id = Uuid::parse_str(&record.launch_id).unwrap_or_default();
        let server = state.servers.get(&record.server_id).await.ok().flatten();
        let primary = self
            .parts
            .observed
            .get(server_id)
            .filter(|(_, phase)| phase.is_alive());
        match self.parts.host.identity(&record).await {
            Identity::Gone => {
                let owner = self.parts.host.shim_owner();
                let report = server.as_ref().and_then(|s| {
                    attach::read_step_exit(
                        s.install_dir.as_ref(),
                        instance.step,
                        owner.as_ref(),
                        channel,
                        launch_id,
                    )
                });
                tracing::info!(server = %server_id, step = %key, code = ?report.as_ref().and_then(|r| r.code), reason = ?report.as_ref().map(|r| r.reason.as_str()), "a launch step ended while Woven was down");
                let _ = state.runtime.remove_channel(record.channel()).await;
            }
            Identity::Different(detail) => {
                tracing::warn!(server = %server_id, step = %key, %detail, "a launch step's process is no longer the recorded one; leaving it alone");
                let _ = state.runtime.remove_channel(record.channel()).await;
            }
            Identity::Unknown(detail) if primary.is_none() => {
                tracing::warn!(server = %server_id, step = %key, %detail, "cannot check a launch step left without its primary; leaving it alone");
            }
            Identity::Alive | Identity::Unknown(_) => {
                if primary.is_some() {
                    self.parts
                        .observed
                        .begin(channel, launch_id, Phase::Ready, Vec::new());
                    self.parts.observed.add_step(
                        server_id,
                        StepSlot {
                            key: key.clone(),
                            channel,
                        },
                    );
                    if !self
                        .parts
                        .link
                        .wait_attached(channel, self.parts.config.attach_wait)
                        .await
                    {
                        tracing::warn!(server = %server_id, step = %key, "the shim of a running launch step did not dial back");
                    }
                    tracing::info!(server = %server_id, step = %key, "re-attached to a running launch step");
                    return;
                }
                tracing::warn!(server = %server_id, step = %key, "a launch step runs without its primary; stopping it");
                let graceful = server
                    .as_ref()
                    .map_or(Duration::from_secs(10), launch::graceful_timeout);
                self.begin_step_stop(channel, &record);
                if self.stop_one(channel, &record, graceful, None).await {
                    self.finish_one(channel, &record).await;
                } else {
                    tracing::warn!(server = %server_id, step = %key, "a launch step left without its primary still runs after a kill");
                }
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
        if let Some(server) = server
            && let Some((keys, primary)) = step_layout(server, self.parts.config.os)
            && keys.len() > 1
        {
            let slots = keys
                .iter()
                .enumerate()
                .filter(|(position, _)| *position != primary)
                .map(|(_, key)| StepSlot {
                    key: key.clone(),
                    channel: gw_protocol::launch::step_channel(server_id, key),
                })
                .collect();
            observed.set_steps(server_id, slots);
            self.spawn_step_guard(server_id, launch_id, launch::graceful_timeout(server));
        }
        tracing::info!(server = %server_id, unit = ?record.unit_name, job = ?record.job_name, "re-attached to a running server");
    }

    /// Makes the folders and files outside its own that the game finds as its user.
    async fn prepare_home(
        &self,
        server_id: Uuid,
        definition: &Definition,
        set: &LaunchSet,
    ) -> Result<(), RuntimeError> {
        let config = &self.parts.config;
        set.create_profile(&config.hand_back).map_err(failed)?;
        if definition.steam_client && config.os == Os::Linux {
            self.place_steam_client(server_id, definition, &set.plan.install_dir)
                .await?;
        }
        Ok(())
    }

    /// Whether the file of a step before the first start of `definition` is missing, and any that
    /// does instead of it, with the reason.
    fn first_file_missing(
        &self,
        server: &ServerRecord,
        definition: &Definition,
    ) -> Result<Option<String>, RuntimeError> {
        let Some((_, first)) = first_start_of(definition, self.parts.config.os) else {
            return Ok(None);
        };
        created_file(server, first)?
            .missing()
            .map_err(RuntimeError::Failed)
    }

    /// Runs the step that makes a file the game needs, when the file is missing, and waits until
    /// it ends. A kill of the server ends it too, and so does `cancel`.
    async fn first_start(
        &self,
        server: &ServerRecord,
        cancel: &CancellationToken,
    ) -> Result<(), RuntimeError> {
        let server_id = server_id(server)?;
        let config = &self.parts.config;
        let definition = launch::definition(server).map_err(failed)?;
        let Some((step, first)) = first_start_of(&definition, config.os) else {
            return Ok(());
        };
        // A server that runs, or may run, is for the start to judge.
        let observed = &self.parts.observed;
        let launched = observed.get(server_id).is_some_and(|(_, p)| p.is_alive());
        if launched || self.record(server_id).await?.is_some() {
            return Ok(());
        }
        let file = created_file(server, first)?;
        if file.missing().map_err(RuntimeError::Failed)?.is_none() {
            return Ok(());
        }
        self.stop_leftover_steps(server_id, Some(launch::graceful_timeout(server)))
            .await?;
        let values = self
            .parts
            .values
            .values(server, &definition)
            .await
            .map_err(|e| failed(launch::LaunchPlanError::Values(e)))?;
        let hint = |error| failed(unpushed_hint(error, values.pushed));
        let (interpreters, os) = (&config.interpreters, config.os);
        let set = build_set(server, &definition, &values, interpreters, os).map_err(hint)?;
        let process = launch::build_first_start(server, &definition, &values, interpreters, os)
            .map_err(hint)?
            .ok_or_else(|| RuntimeError::Failed("the first step is gone".to_owned()))?;
        self.prepare_home(server_id, &definition, &set).await?;
        if cancel.is_cancelled() {
            return Err(RuntimeError::Canceled);
        }
        file.begin(&config.hand_back)
            .map_err(RuntimeError::Failed)?;

        let launch_id = Uuid::new_v4();
        tracing::info!(server = %server_id, step = %step.key, creates = %first.creates, "running the step before the first start");
        let limit = Duration::from_secs(u64::from(first.timeout_secs));
        let ran = match self.launch_step(&set, &process, server_id, launch_id).await {
            Ok((channel, record)) => {
                let ended = self.first_start_ended(channel, &record, limit);
                let ran = tokio::select! {
                    ran = ended => ran,
                    () = cancel.cancelled() => {
                        self.begin_step_stop(channel, &record);
                        if !self.kill_now(channel, &record).await {
                            tracing::warn!(server = %server_id, step = %step.key, "a canceled first step runs on after a kill");
                        }
                        Err("it was canceled".to_owned())
                    }
                };
                self.finish_one(channel, &record).await;
                observed.forget(channel, launch_id);
                ran
            }
            Err(error) => Err(error.to_string()),
        };
        observed.set_steps(server_id, Vec::new());
        let Err(reason) = ran.and_then(|()| file.finish()) else {
            return Ok(());
        };
        if let Err(error) = file.set_aside() {
            tracing::warn!(%error, server = %server_id, "cannot set the file of a failed first step aside");
        }
        if cancel.is_cancelled() {
            return Err(RuntimeError::Canceled);
        }
        Err(RuntimeError::Failed(format!(
            "first_start_failed: launch step `{}`: {reason}",
            step.key
        )))
    }

    /// Waits at most `limit` for the step observed under `channel` to end well.
    async fn first_start_ended(
        &self,
        channel: Uuid,
        record: &RuntimeRecord,
        limit: Duration,
    ) -> Result<(), String> {
        if !self.wait_ended(channel, record, limit).await {
            self.begin_step_stop(channel, record);
            let ended = self.kill_now(channel, record).await;
            let left = if ended {
                ""
            } else {
                " and runs on after a kill"
            };
            return Err(format!("it did not end within {} s{left}", limit.as_secs()));
        }
        // The process can be gone before its shim's report is here.
        let until = Instant::now() + EXIT_REPORT_WAIT;
        while self.step_alive(channel) && Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        match self.parts.observed.get(channel) {
            Some((
                _,
                Phase::Ended {
                    exit_code: Some(0),
                    crashed: true,
                },
            )) => Ok(()),
            Some((_, Phase::Ended { crashed: false, .. })) => Err("it was stopped".to_owned()),
            Some((
                _,
                Phase::Ended {
                    exit_code: Some(code),
                    ..
                },
            )) => Err(format!("it ended with exit code {code}")),
            _ => Err("it ended without an exit code".to_owned()),
        }
    }

    /// Brings the Steam client library in the home folder of the game up to date.
    async fn place_steam_client(
        &self,
        server_id: Uuid,
        definition: &Definition,
        install_dir: &Path,
    ) -> Result<(), RuntimeError> {
        let config = &self.parts.config;
        let folder = definition.profile_folder.as_ref();
        let home = folder.and_then(|f| f.for_os(Os::Linux)).unwrap_or_default();
        let (home, dir) = (home.to_owned(), install_dir.to_path_buf());
        let (published, owner) = (config.steam_client.clone(), config.hand_back.clone());
        let placed = tokio::task::spawn_blocking(move || {
            client::place(&published, &dir, &home, &owner)
        })
        .await
        .map_err(|_| RuntimeError::Failed("the copy did not finish".to_owned()))?
        .map_err(|e| {
            RuntimeError::Failed(format!(
                "the Steam client library cannot be placed in the home folder of the game: {e}"
            ))
        })?;
        if placed.missing > 0 {
            tracing::warn!(server = %server_id, "the host has no Steam client library yet; it comes with the next install or update of a Steam game");
        }
        Ok(())
    }

    async fn start(self: &Arc<Self>, server: &ServerRecord) -> Result<(), RuntimeError> {
        let server_id = server_id(server)?;
        if let Some((launch_id, phase)) = self.parts.observed.get(server_id)
            && phase.is_alive()
        {
            if matches!(phase, Phase::Starting | Phase::Ready) {
                return self.start_missing_steps(server, server_id, launch_id).await;
            }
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
        self.stop_leftover_steps(server_id, Some(launch::graceful_timeout(server)))
            .await?;
        let config = &self.parts.config;
        let definition = launch::definition(server).map_err(failed)?;
        if let Some(why) = self.first_file_missing(server, &definition)? {
            return Err(RuntimeError::FirstStartNeeded(why));
        }
        if let Some((_, first)) = first_start_of(&definition, config.os) {
            // With the save of a user next to it, the game could still load the half one.
            let file = created_file(server, first)?;
            file.set_aside().map_err(RuntimeError::Failed)?;
        }
        let values = self
            .parts
            .values
            .values(server, &definition)
            .await
            .map_err(|e| failed(launch::LaunchPlanError::Values(e)))?;
        let set = build_set(
            server,
            &definition,
            &values,
            &config.interpreters,
            config.os,
        )
        .map_err(|error| failed(unpushed_hint(error, values.pushed)))?;
        let plan = &set.plan;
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
        self.prepare_home(server_id, &definition, &set).await?;
        let launch_id = Uuid::new_v4();
        let observed = &self.parts.observed;
        observed.set_steps(server_id, Vec::new());
        let signal = observed.begin(
            server_id,
            launch_id,
            Phase::Starting,
            plan.readiness.log_patterns(),
        );
        let mut started: Vec<(Uuid, RuntimeRecord)> = Vec::with_capacity(set.steps.len());
        for (position, step) in set.steps.iter().enumerate() {
            let launched = self.launch_step(&set, step, server_id, launch_id).await;
            let channel = match launched {
                Ok((channel, record)) => {
                    started.push((channel, record));
                    channel
                }
                Err(error) => {
                    self.abandon_start(server_id, launch_id, started, server)
                        .await;
                    return Err(error);
                }
            };
            if position + 1 < set.steps.len() && !self.settle_step(channel, &started).await {
                tracing::warn!(server = %server_id, step = %step.key, "a launch step ended while the server started");
                self.abandon_start(server_id, launch_id, started, server)
                    .await;
                return Err(RuntimeError::Failed(format!(
                    "step_failed: launch step {} ended during the start",
                    step.key
                )));
            }
        }
        let watch = ReadinessWatch::new(
            plan.readiness.clone(),
            signal,
            Arc::clone(&self.parts.ports),
        );
        let monitor = self.spawn_monitor(server_id, launch_id, plan, watch);
        self.track(
            server_id,
            Launch {
                id: launch_id,
                since: Instant::now(),
                rcon_stop: plan.rcon_stop.clone(),
                monitor: Some(monitor),
            },
        );
        if set.steps.len() > 1 {
            self.spawn_step_guard(server_id, launch_id, launch::graceful_timeout(server));
        }
        tracing::info!(server = %server_id, launch = %launch_id, steps = set.steps.len(), "game server launched");
        Ok(())
    }

    /// Launches one step of `set` as part of launch `launch_id` and starts observing it.
    /// Returns the id it is observed under and its record.
    async fn launch_step(
        &self,
        set: &LaunchSet,
        step: &StepProcess,
        server_id: Uuid,
        launch_id: Uuid,
    ) -> Result<(Uuid, RuntimeRecord), RuntimeError> {
        let config = &self.parts.config;
        let channel = step.index.map_or(server_id, |_| {
            gw_protocol::launch::step_channel(server_id, &step.key)
        });
        let cwd = step
            .working_dir(&set.plan.install_dir)
            .map_err(|e| RuntimeError::Failed(e.to_string()))?;
        let secret = generate_secret()
            .map_err(|_| RuntimeError::Failed("cannot generate the launch secret".to_owned()))?;
        let spec = LaunchSpec {
            version: SPEC_VERSION,
            server_id,
            launch_id,
            program: step.program.clone(),
            args: step.args.clone(),
            cwd,
            server_dir: set.plan.install_dir.clone(),
            env: step.env.clone(),
            inherit_env: step.inherit_env.clone(),
            stop: step.stop.clone(),
            log: config.log,
            ipc_endpoint: config.ipc_endpoint.clone(),
            step: step.index.map(|index| SpecStep {
                index,
                key: step.key.clone(),
                channel_id: channel,
            }),
        };
        let observed = &self.parts.observed;
        if step.index.is_some() {
            observed.begin(channel, launch_id, Phase::Starting, Vec::new());
            observed.add_step(
                server_id,
                StepSlot {
                    key: step.key.clone(),
                    channel,
                },
            );
        }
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
        match launched {
            Ok(record) => {
                if step.index.is_some() {
                    tracing::info!(server = %server_id, step = %step.key, launch = %launch_id, "launch step started");
                }
                Ok((channel, record))
            }
            Err(error) => {
                if step.index.is_some() {
                    observed.forget(channel, launch_id);
                }
                Err(error)
            }
        }
    }

    /// Lets a step that is not the last one settle before the next starts: waits for its shim
    /// to dial, then the configured gap. Returns whether it still runs.
    async fn settle_step(&self, channel: Uuid, started: &[(Uuid, RuntimeRecord)]) -> bool {
        let config = &self.parts.config;
        let Some((_, record)) = started.iter().find(|(c, _)| *c == channel) else {
            return false;
        };
        self.parts
            .link
            .wait_attached(channel, config.attach_wait)
            .await;
        if !config.step_start_gap.is_zero() {
            let mut changes = self.parts.observed.subscribe();
            let until = Instant::now() + config.step_start_gap;
            // An exit during the gap ends it early.
            while Instant::now() < until && self.step_alive(channel) {
                tokio::select! {
                    _ = changes.changed() => {}
                    () = tokio::time::sleep_until(until) => {}
                }
            }
        }
        self.step_alive(channel)
            && !matches!(
                self.parts.host.identity(record).await,
                Identity::Gone | Identity::Different(_)
            )
    }

    fn step_alive(&self, channel: Uuid) -> bool {
        self.parts
            .observed
            .get(channel)
            .is_some_and(|(_, phase)| phase.is_alive())
    }

    /// Undoes a start that failed part way: stops the steps it started in reverse order and
    /// forgets the launch.
    async fn abandon_start(
        &self,
        server_id: Uuid,
        launch_id: Uuid,
        started: Vec<(Uuid, RuntimeRecord)>,
        server: &ServerRecord,
    ) {
        let graceful = launch::graceful_timeout(server);
        for (channel, record) in started.into_iter().rev() {
            self.begin_step_stop(channel, &record);
            if !self.stop_one(channel, &record, graceful, None).await {
                tracing::warn!(server = %server_id, channel = %channel, "a launch step of a failed start is still running after a kill");
                continue;
            }
            self.finish_one(channel, &record).await;
        }
        let observed = &self.parts.observed;
        for step in observed.steps(server_id) {
            observed.forget(step.channel, launch_id);
        }
        observed.set_steps(server_id, Vec::new());
        observed.forget(server_id, launch_id);
    }

    /// Starts the launch steps of the running server `server_id` that are not running (a
    /// user's start of a degraded server). Values come from the same source as a full start;
    /// the port check is left to the primary's start.
    async fn start_missing_steps(
        &self,
        server: &ServerRecord,
        server_id: Uuid,
        launch_id: Uuid,
    ) -> Result<(), RuntimeError> {
        let config = &self.parts.config;
        let Some((keys, primary)) = step_layout(server, config.os) else {
            return Ok(());
        };
        if keys.len() < 2 {
            return Ok(());
        }
        let missing: Vec<&String> = keys
            .iter()
            .enumerate()
            .filter(|(position, key)| {
                *position != primary
                    && !self.step_alive(gw_protocol::launch::step_channel(server_id, key))
            })
            .map(|(_, key)| key)
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        let definition = launch::definition(server).map_err(failed)?;
        let values = self
            .parts
            .values
            .values(server, &definition)
            .await
            .map_err(|e| failed(launch::LaunchPlanError::Values(e)))?;
        let set = build_set(
            server,
            &definition,
            &values,
            &config.interpreters,
            config.os,
        )
        .map_err(|error| failed(unpushed_hint(error, values.pushed)))?;
        for step in set.others().filter(|s| missing.contains(&&s.key)) {
            let channel = gw_protocol::launch::step_channel(server_id, &step.key);
            let repo = &self.parts.state.runtime;
            if let Some(record) = repo.get_channel(&channel.to_string()).await? {
                match self.parts.host.identity(&record).await {
                    Identity::Gone | Identity::Different(_) => {
                        repo.remove_channel(record.channel()).await?;
                    }
                    Identity::Alive | Identity::Unknown(_) => {
                        return Err(RuntimeError::Failed(format!(
                            "an earlier launch of step {} still runs",
                            step.key
                        )));
                    }
                }
            }
            self.launch_step(&set, step, server_id, launch_id).await?;
        }
        Ok(())
    }

    /// Stops launch steps of `server_id` still recorded while its primary step is not
    /// running, so a new start begins from nothing: gracefully within `graceful`, or killed
    /// at once with `None`. A step whose process changed identity is never signaled; its
    /// record is dropped.
    async fn stop_leftover_steps(
        &self,
        server_id: Uuid,
        graceful: Option<Duration>,
    ) -> Result<(), RuntimeError> {
        let records = self
            .parts
            .state
            .runtime
            .steps_of(&server_id.to_string())
            .await?;
        for record in records.into_iter().rev() {
            let Ok(channel) = Uuid::parse_str(record.channel()) else {
                continue;
            };
            match self.parts.host.identity(&record).await {
                Identity::Gone | Identity::Different(_) => {}
                Identity::Alive | Identity::Unknown(_) => {
                    self.begin_step_stop(channel, &record);
                    let ended = match graceful {
                        Some(graceful) => self.stop_one(channel, &record, graceful, None).await,
                        None => self.kill_now(channel, &record).await,
                    };
                    if !ended {
                        return Err(RuntimeError::Failed(format!(
                            "launch step {} of an earlier launch still runs after a kill",
                            step_key(&record)
                        )));
                    }
                }
            }
            self.finish_one(channel, &record).await;
        }
        self.parts.observed.set_steps(server_id, Vec::new());
        Ok(())
    }

    /// Watches launch `launch_id` of `server_id`: when its primary step ends on its own, the
    /// other steps are stopped. Ends with the launch.
    fn spawn_step_guard(self: &Arc<Self>, server_id: Uuid, launch_id: Uuid, graceful: Duration) {
        let inner = Arc::clone(self);
        tokio::spawn(async move {
            let mut changes = inner.parts.observed.subscribe();
            loop {
                match inner.parts.observed.get(server_id) {
                    Some((launch, phase)) if launch == launch_id && phase.is_alive() => {}
                    Some((launch, Phase::Ended { crashed: true, .. })) if launch == launch_id => {
                        tracing::warn!(server = %server_id, "the primary launch step ended; stopping the other steps");
                        if let Err(error) =
                            inner.stop_leftover_steps(server_id, Some(graceful)).await
                        {
                            tracing::warn!(%error, server = %server_id, "cannot stop the other launch steps");
                        }
                        return;
                    }
                    _ => return,
                }
                if changes.changed().await.is_err() {
                    return;
                }
            }
        });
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

    /// Moves a launch step's observed launch to stopping.
    fn begin_step_stop(&self, channel: Uuid, record: &RuntimeRecord) {
        let launch_id = Uuid::parse_str(&record.launch_id).unwrap_or_default();
        let observed = &self.parts.observed;
        match observed.get(channel) {
            Some((launch, _)) if launch == launch_id => {}
            _ => {
                observed.begin(channel, launch_id, Phase::Stopping, Vec::new());
            }
        }
        observed.set_phase(channel, launch_id, Phase::Stopping);
    }

    /// After a launch step other than the primary stopped: clear what is left.
    async fn finish_one(&self, channel: Uuid, record: &RuntimeRecord) {
        self.parts.observed.end(channel, None, false);
        if let Err(error) = self
            .parts
            .state
            .runtime
            .remove_channel(record.channel())
            .await
        {
            tracing::warn!(%error, channel = %channel, "cannot clear a runtime record");
        }
    }

    /// Stops the process observed under `id` (the server id for the primary step, a channel
    /// for the others): the RCON commands when given, the shim's graceful stop or the
    /// service manager's, then a kill. Returns whether it ended.
    async fn stop_one(
        &self,
        id: Uuid,
        record: &RuntimeRecord,
        graceful: Duration,
        rcon_stop: Option<launch::RconCommands>,
    ) -> bool {
        let config = &self.parts.config;
        let limit = graceful + config.stop_margin;
        let mut ended = false;
        if let (Some(stop), Some(rcon)) = (rcon_stop, self.parts.rcon.as_ref()) {
            let started = Instant::now();
            for command in &stop.before {
                if let Err(error) = rcon.send(id, command).await {
                    tracing::warn!(%error, server = %id, "an RCON command before the stop command failed");
                }
            }
            if !stop.before.is_empty() {
                tokio::time::sleep(stop.wait.min(graceful)).await;
            }
            match rcon.send(id, &stop.command).await {
                Ok(()) => {
                    let left = graceful.saturating_sub(started.elapsed());
                    ended = self.wait_ended(id, record, left).await;
                }
                Err(error) => {
                    tracing::warn!(%error, server = %id, "the RCON stop command failed; using the shim's stop");
                }
            }
        }
        if !ended {
            let requested = if self.parts.link.is_attached(id) {
                match self.parts.link.request_stop(id, StopMode::Graceful).await {
                    Ok(()) => true,
                    Err(error) => {
                        tracing::warn!(%error, server = %id, "the shim did not take the stop request");
                        false
                    }
                }
            } else {
                false
            };
            let requested = requested
                || match self.parts.host.stop(record).await {
                    Ok(stopped) => stopped,
                    Err(error) => {
                        tracing::warn!(%error, server = %id, "the service manager could not stop the server");
                        false
                    }
                };
            if requested {
                ended = self.wait_ended(id, record, limit).await;
            }
        }
        if !ended {
            tracing::warn!(server = %id, "server did not stop in time; killing it");
            ended = self.kill_now(id, record).await;
        }
        ended
    }

    /// The other launch steps of `server_id` that are recorded, with the id each is
    /// observed under and its position in start order, the primary at `primary`.
    async fn step_records(
        &self,
        server_id: Uuid,
        primary: usize,
    ) -> Result<Vec<(usize, Uuid, RuntimeRecord)>, RuntimeError> {
        let records = self
            .parts
            .state
            .runtime
            .steps_of(&server_id.to_string())
            .await?;
        Ok(records
            .into_iter()
            .filter_map(|record| {
                let channel = Uuid::parse_str(record.channel()).ok()?;
                let index = usize::from(record.step.as_ref()?.index);
                let position = if index <= primary { index - 1 } else { index };
                Some((position, channel, record))
            })
            .collect())
    }

    async fn stop(&self, server: &ServerRecord, graceful: Duration) -> Result<(), RuntimeError> {
        let server_id = server_id(server)?;
        let primary = step_layout(server, self.parts.config.os).map_or(usize::MAX, |(_, p)| p);
        let mut steps = self.step_records(server_id, primary).await?;
        let Some(record) = self.begin_stop(server_id).await? else {
            if !steps.is_empty() {
                self.stop_leftover_steps(server_id, Some(graceful)).await?;
            }
            return Ok(());
        };
        let rcon_stop = self.stop_monitor(server_id);
        steps.sort_by_key(|(position, _, _)| std::cmp::Reverse(*position));
        let mut still_running = Vec::new();
        let mut primary_ended = false;
        let mut primary_done = false;
        for (position, channel, step) in &steps {
            if !primary_done && *position < primary {
                primary_ended = self
                    .stop_one(server_id, &record, graceful, rcon_stop.clone())
                    .await;
                primary_done = true;
            }
            self.begin_step_stop(*channel, step);
            if self.stop_one(*channel, step, graceful, None).await {
                self.finish_one(*channel, step).await;
            } else {
                still_running.push(step_key(step).to_owned());
            }
        }
        if !primary_done {
            primary_ended = self.stop_one(server_id, &record, graceful, rcon_stop).await;
        }
        if !primary_ended {
            return Err(RuntimeError::Failed(
                "the server is still running after a kill".to_owned(),
            ));
        }
        self.finish_stop(server_id, &record).await;
        if !still_running.is_empty() {
            return Err(RuntimeError::Failed(format!(
                "launch steps still running after a kill: {}",
                still_running.join(", ")
            )));
        }
        Ok(())
    }

    async fn kill(&self, server: &ServerRecord) -> Result<(), RuntimeError> {
        let server_id = server_id(server)?;
        let steps = self.step_records(server_id, usize::MAX).await?;
        let Some(record) = self.begin_stop(server_id).await? else {
            if !steps.is_empty() {
                self.stop_leftover_steps(server_id, None).await?;
            }
            return Ok(());
        };
        self.stop_monitor(server_id);
        for (_, channel, step) in &steps {
            self.begin_step_stop(*channel, step);
        }
        let (primary_ended, steps_ended) = tokio::join!(
            self.kill_now(server_id, &record),
            join_all(
                steps
                    .iter()
                    .map(|(_, channel, step)| self.kill_now(*channel, step))
            )
        );
        let mut still_running = Vec::new();
        for ((_, channel, step), ended) in steps.iter().zip(steps_ended) {
            if ended {
                self.finish_one(*channel, step).await;
            } else {
                still_running.push(step_key(step).to_owned());
            }
        }
        if !primary_ended {
            return Err(RuntimeError::Failed(
                "the server is still running after a kill".to_owned(),
            ));
        }
        self.finish_stop(server_id, &record).await;
        if !still_running.is_empty() {
            return Err(RuntimeError::Failed(format!(
                "launch steps still running after a kill: {}",
                still_running.join(", ")
            )));
        }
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
        let mut records = state.runtime.list().await?;
        records.extend(state.runtime.list_steps().await?);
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
    fn first_start<'a>(
        &'a self,
        server: &'a ServerRecord,
        cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<(), RuntimeError>> {
        Box::pin(self.inner.first_start(server, cancel))
    }

    fn check_first_start(
        &self,
        server: &ServerRecord,
        definition: Option<&Definition>,
    ) -> Result<(), RuntimeError> {
        // One that cannot be read names no file; a start reports it.
        let held = launch::definition(server).ok();
        let Some(definition) = definition.or(held.as_ref()) else {
            return Ok(());
        };
        self.inner
            .first_file_missing(server, definition)?
            .map_or(Ok(()), |why| Err(RuntimeError::FirstStartNeeded(why)))
    }

    fn attach_all(&self) -> BoxFuture<'_, Result<Vec<AttachOutcome>, RuntimeError>> {
        Box::pin(async move {
            let repo = &self.inner.parts.state.runtime;
            let records = repo.list().await?;
            let steps = repo.list_steps().await?;
            let attaching = records
                .into_iter()
                .map(|record| self.inner.attach_one(record));
            let outcomes: Vec<AttachOutcome> =
                join_all(attaching).await.into_iter().flatten().collect();
            // After the primaries, so a step joins the launch set its primary re-attached.
            join_all(
                steps
                    .into_iter()
                    .map(|record| self.inner.attach_step(record)),
            )
            .await;
            Ok(outcomes)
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
        let observed = &self.inner.parts.observed;
        observed.condition(server_id).or_else(|| {
            let live = observed
                .get(server_id)
                .is_some_and(|(_, phase)| matches!(phase, Phase::Starting | Phase::Ready));
            (live && !observed.degraded(server_id).is_empty()).then_some(Condition::Degraded)
        })
    }

    fn degraded_steps(&self, server_id: Uuid) -> Vec<String> {
        self.inner.parts.observed.degraded(server_id)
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

/// The step of `definition` that runs on `os` before the first start, and what it makes.
fn first_start_of(definition: &Definition, os: Os) -> Option<(&LaunchStep, &FirstStart)> {
    let step = gw_gamedef::first_start_step(definition, os)?;
    Some((step, step.first_start.as_ref()?))
}

fn created_file<'a>(
    server: &ServerRecord,
    first: &'a FirstStart,
) -> Result<CreatedFile<'a>, RuntimeError> {
    CreatedFile::open(server.install_dir.as_ref(), first).map_err(RuntimeError::Failed)
}

/// The keys of `server`'s launch steps for `os` in start order and the primary's position,
/// from the definition alone (no launch values needed). `None` when the definition does not
/// parse or has no step for `os`.
fn step_layout(server: &ServerRecord, os: Os) -> Option<(Vec<String>, usize)> {
    let definition = launch::definition(server).ok()?;
    let order = gw_gamedef::launch_order(&definition, os);
    let primary =
        gw_gamedef::launch::primary_position(order.iter().map(|s| s.primary == Some(true)))?;
    Some((order.iter().map(|s| s.key.clone()).collect(), primary))
}

/// The launch step key of a step record, for logs and errors.
fn step_key(record: &RuntimeRecord) -> &str {
    record.step.as_ref().map_or("primary", |s| s.key.as_str())
}

/// A missing value on a host the server never pushed values to: say where the value comes
/// from, since the fix is to wait for the server, not to edit the definition.
fn unpushed_hint(error: launch::LaunchPlanError, pushed: bool) -> launch::LaunchPlanError {
    let missing = matches!(
        &error,
        launch::LaunchPlanError::Launch(
            gw_gamedef::LaunchError::ValueRequired(_)
                | gw_gamedef::LaunchError::Render {
                    source: gw_gamedef::RenderError::MissingValue(_),
                    ..
                }
        )
    );
    if pushed || !missing {
        return error;
    }
    launch::LaunchPlanError::Values(format!(
        "{error}; the server has not pushed its launch values yet (push pending), start again once the server is connected"
    ))
}

#[allow(clippy::needless_pass_by_value)]
fn failed(error: launch::LaunchPlanError) -> RuntimeError {
    RuntimeError::Failed(error.to_string())
}

#[cfg(test)]
#[path = "native/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "native/step_tests.rs"]
mod step_tests;
