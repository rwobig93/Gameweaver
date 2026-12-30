//! Service hosting: the start/stop life cycle shared by the Windows service, the systemd unit
//! and `--console` mode, and the Woven service itself.

#[cfg(unix)]
mod systemd;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
mod windows_ffi;

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use gw_protocol::envelope::capability;

use crate::cli::{RunArgs, ServiceAction};
use crate::config::{ConfigSource, WovenConfig};
use crate::conn::client::{self, ConnectionConfig, ConnectionEnd};
use crate::exec::{Exec, ExecConfig, HandlerRegistry};
use crate::inventory::InventoryCollector;
use crate::keystore::{Keystore, KeystoreStatus, Principal};
use crate::logging::{self, LogTarget};
use crate::paths::WovenPaths;
use crate::reconcile::{self, ReconcileConfig, Reconciler};
use crate::runtime::Runtime;
use crate::runtime::supervisor::Supervisor;
use crate::state::StateStore;

/// Windows service name; also the virtual account `NT SERVICE\GameweaverWoven`.
#[cfg(windows)]
pub const SERVICE_NAME: &str = "GameweaverWoven";
/// systemd unit name.
#[cfg_attr(not(unix), allow(dead_code))]
pub const SYSTEMD_UNIT: &str = "gameweaver-woven.service";

/// Wait hint reported while starting.
#[cfg(windows)]
pub const START_WAIT_HINT: Duration = Duration::from_secs(10);
/// Wait hint reported while stopping; the service manager's stop timeout must exceed it.
#[cfg(windows)]
pub const STOP_WAIT_HINT: Duration = Duration::from_secs(10);
/// How long a stop request may take before Woven gives up waiting for its tasks.
pub const STOP_DEADLINE: Duration = Duration::from_secs(8);
/// How long Woven may take to stop when the host shuts down: game servers are stopped
/// first. Below the Windows pre-shutdown timeout set at `service install`.
pub const HOST_SHUTDOWN_DEADLINE: Duration = Duration::from_secs(170);
/// How long game servers get to stop when the host shuts down.
const HOST_SHUTDOWN_STOP_LIMIT: Duration = Duration::from_secs(160);
/// How often a long stop repeats its pending status, so the service manager sees progress.
const PENDING_REPEAT: Duration = Duration::from_secs(5);
/// How long the runtime waits for blocking threads after the service stopped.
const RUNTIME_SHUTDOWN: Duration = Duration::from_secs(1);

/// Service life-cycle phase, as reported to the service manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Loading config and checking state.
    StartPending,
    /// Serving.
    Running,
    /// A stop was requested; tasks are winding down.
    StopPending,
    /// Stopped; `true` when the service failed, so the service manager's recovery applies.
    Stopped {
        /// The service ended with an error.
        failed: bool,
    },
}

/// Receives phase changes: the SCM, systemd or a log.
pub trait StatusSink: Sync {
    /// Report `phase`.
    fn report(&self, phase: Phase);
}

/// A service run by [`ServiceHost`].
pub trait HostedService {
    /// Prepare to serve; runs while [`Phase::StartPending`] is reported.
    fn start(&mut self) -> impl Future<Output = anyhow::Result<()>>;
    /// Serve until `stop` is canceled, then wind down.
    fn serve(&mut self, stop: CancellationToken) -> impl Future<Output = anyhow::Result<()>>;
}

/// Runs a [`HostedService`] on its own async runtime and reports each phase.
#[derive(Debug, Clone)]
pub struct ServiceHost {
    stop: CancellationToken,
    stop_deadline: Duration,
    watch_signals: bool,
    host_shutdown: Option<CancellationToken>,
}

impl ServiceHost {
    /// Host stopped by canceling `stop`; with `watch_signals`, Ctrl+C and SIGTERM cancel it
    /// too.
    pub fn new(stop: CancellationToken, watch_signals: bool) -> Self {
        Self {
            stop,
            stop_deadline: STOP_DEADLINE,
            watch_signals,
            host_shutdown: None,
        }
    }

    /// A stop that comes with `host_shutdown` canceled may take up to
    /// [`HOST_SHUTDOWN_DEADLINE`], with the pending status repeated meanwhile.
    #[must_use]
    pub fn with_host_shutdown(mut self, host_shutdown: CancellationToken) -> Self {
        self.host_shutdown = Some(host_shutdown);
        self
    }

    /// Run `service` to completion. Always reports [`Phase::Stopped`] last.
    pub fn run<S: HostedService>(
        &self,
        mut service: S,
        sink: &dyn StatusSink,
    ) -> anyhow::Result<()> {
        sink.report(Phase::StartPending);
        let runtime = match tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(error) => {
                sink.report(Phase::Stopped { failed: true });
                return Err(error).context("cannot start the async runtime");
            }
        };
        let result = runtime.block_on(self.drive(&mut service, sink));
        runtime.shutdown_timeout(RUNTIME_SHUTDOWN);
        sink.report(Phase::Stopped {
            failed: result.is_err(),
        });
        result
    }

    async fn drive<S: HostedService>(
        &self,
        service: &mut S,
        sink: &dyn StatusSink,
    ) -> anyhow::Result<()> {
        if self.watch_signals {
            tokio::spawn(cancel_on_signal(self.stop.clone()));
        }
        tokio::select! {
            result = service.start() => result?,
            () = self.stop.cancelled() => {
                sink.report(Phase::StopPending);
                return Ok(());
            }
        }
        sink.report(Phase::Running);
        let serve = service.serve(self.stop.clone());
        tokio::pin!(serve);
        // A service that ends because of the stop request is ready in the same poll as the
        // request; checking the request first keeps StopPending in the reported sequence.
        tokio::select! {
            biased;
            () = self.stop.cancelled() => {}
            result = &mut serve => return result,
        }
        sink.report(Phase::StopPending);
        let shutting_down = self
            .host_shutdown
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled);
        let deadline = if shutting_down {
            HOST_SHUTDOWN_DEADLINE
        } else {
            self.stop_deadline
        };
        let timed = tokio::time::timeout(deadline, serve);
        tokio::pin!(timed);
        let outcome = loop {
            tokio::select! {
                outcome = &mut timed => break outcome,
                () = tokio::time::sleep(PENDING_REPEAT), if shutting_down => {
                    sink.report(Phase::StopPending);
                }
            }
        };
        outcome.unwrap_or_else(|_| {
            Err(anyhow::anyhow!(
                "Woven did not stop within {} s",
                deadline.as_secs()
            ))
        })
    }
}

/// Cancel `stop` on Ctrl+C, and on SIGTERM on Unix (systemd's stop signal).
async fn cancel_on_signal(stop: CancellationToken) {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            Err(error) => {
                tracing::warn!(%error, "cannot watch SIGTERM; only Ctrl+C stops Woven");
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
    tracing::info!("stop requested");
    stop.cancel();
}

/// Logs phases; used in `--console` mode.
#[derive(Debug, Default)]
pub struct ConsoleSink;

impl StatusSink for ConsoleSink {
    fn report(&self, phase: Phase) {
        tracing::debug!(?phase, "service phase");
    }
}

/// Woven itself: checks its state on start and serves until stopped.
#[derive(Debug)]
pub struct Woven {
    paths: WovenPaths,
    config: WovenConfig,
    keystore: Arc<Keystore>,
    principal: Principal,
    state: Option<StateStore>,
    runtime: Option<Arc<dyn Runtime>>,
    reconciler: Option<Reconciler>,
    native_runtime: bool,
    host_shutdown: Option<CancellationToken>,
    supervisor: Option<Arc<Supervisor>>,
    console: Option<crate::console::Console>,
    update_boot: Option<crate::update::BootReport>,
}

impl Woven {
    /// Woven for the given paths and config; identity files are written for `principal`.
    pub fn new(
        paths: WovenPaths,
        config: WovenConfig,
        principal: Principal,
    ) -> anyhow::Result<Self> {
        let keystore = Arc::new(Keystore::new(paths.identity_dir(), principal)?);
        Ok(Self {
            paths,
            config,
            keystore,
            principal,
            state: None,
            runtime: None,
            reconciler: None,
            native_runtime: false,
            host_shutdown: None,
            supervisor: None,
            console: None,
            update_boot: None,
        })
    }

    /// Run game servers through the native runtime, built at start from the configuration.
    #[must_use]
    pub fn with_native_runtime(mut self) -> Self {
        self.native_runtime = true;
        self
    }

    /// Stop every game server when `host_shutdown` is canceled together with the stop (a
    /// Windows host shutdown). A plain stop leaves game servers running.
    #[must_use]
    pub fn with_host_shutdown(mut self, host_shutdown: CancellationToken) -> Self {
        self.host_shutdown = Some(host_shutdown);
        self
    }

    /// The shim event sink of the native runtime, once it runs; its console feed carries
    /// every server's output.
    pub fn supervisor(&self) -> Option<&Arc<Supervisor>> {
        self.supervisor.as_ref()
    }

    /// Start the native runtime when configured. Without it Woven still runs and leaves game
    /// servers alone.
    async fn start_runtime(&mut self, ipc_stop: &CancellationToken) -> Option<JoinHandle<()>> {
        if !self.native_runtime || self.runtime.is_some() {
            return None;
        }
        let state = self.state.as_ref()?;
        match crate::runtime::boot::start(&self.paths, &self.config, state, ipc_stop.clone()).await
        {
            Ok(stack) => {
                self.runtime = Some(stack.runtime as Arc<dyn Runtime>);
                self.supervisor = Some(stack.supervisor);
                self.console = Some(stack.console);
                Some(stack.ipc)
            }
            Err(message) => {
                crate::runtime::boot::host_warning(&state.outbox, None, message).await;
                None
            }
        }
    }

    /// At a host shutdown, stop every game server through the runtime before Woven ends.
    async fn stop_servers_for_shutdown(&self) {
        let shutting_down = self
            .host_shutdown
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled);
        let (true, Some(runtime), Some(state)) = (shutting_down, &self.runtime, &self.state) else {
            return;
        };
        let servers = match state.servers.list().await {
            Ok(servers) => servers,
            Err(error) => {
                tracing::error!(%error, "cannot list game servers to stop them at shutdown");
                return;
            }
        };
        tracing::info!(
            servers = servers.len(),
            "host shutting down; stopping game servers"
        );
        let stopped =
            crate::runtime::stop_all(runtime.as_ref(), &servers, HOST_SHUTDOWN_STOP_LIMIT).await;
        tracing::info!(stopped, "game servers stopped for the host shutdown");
    }

    /// Run game servers through `runtime`, which turns on reconciliation.
    #[must_use]
    pub fn with_runtime(mut self, runtime: Arc<dyn Runtime>) -> Self {
        self.runtime = Some(runtime);
        self
    }

    /// Re-attach to running game servers and reconcile once, before any server connection,
    /// so servers come back even while the server is unreachable.
    async fn boot_reconciler(&mut self) {
        let (Some(state), Some(runtime)) = (&self.state, &self.runtime) else {
            tracing::info!("no game server runtime; game servers are not reconciled");
            return;
        };
        let reconciler = Reconciler::new(
            state.clone(),
            Arc::clone(runtime),
            ReconcileConfig::default(),
        );
        let boot_id = reconcile::current_boot_id();
        if boot_id.is_none() {
            tracing::warn!("cannot read the host boot id; a host reboot will look like crashes");
        }
        match reconciler.boot(boot_id.as_deref()).await {
            Ok(report) => tracing::info!(?report, "game servers reconciled at start"),
            Err(error) => tracing::error!(%error, "cannot reconcile game servers at start"),
        }
        self.reconciler = Some(reconciler);
    }

    /// Wait until the host is enrolled, so `gw-woven enroll` works while the service runs;
    /// `false` when stopped first.
    async fn wait_for_enrollment(&self, stop: &CancellationToken) -> bool {
        let mut logged = false;
        loop {
            match self.keystore.status() {
                Ok(KeystoreStatus::Enrolled) => return true,
                Err(error) if !logged => {
                    tracing::error!(%error, "cannot read the identity; waiting for it to be fixed");
                    logged = true;
                }
                Ok(KeystoreStatus::NotEnrolled) | Err(_) => {}
            }
            tokio::select! {
                () = stop.cancelled() => return false,
                () = tokio::time::sleep(ENROLLMENT_POLL) => {}
            }
        }
    }

    fn connection_config(&self) -> ConnectionConfig {
        let (update_outcome, failed_versions) = self
            .update_boot
            .as_ref()
            .map_or_default(crate::update::BootReport::hello);
        ConnectionConfig {
            heartbeat: Duration::from_secs(self.config.heartbeat_secs),
            status_file: Some(self.paths.state_dir.join(client::STATUS_FILE_NAME)),
            capabilities: vec![
                capability::CONSOLE_STEPS.to_owned(),
                capability::START_PROFILE.to_owned(),
                capability::CONFIG_REMOVE.to_owned(),
            ],
            update_outcome,
            failed_versions,
            ..ConnectionConfig::default()
        }
    }
}

/// How often a service without an identity checks whether `gw-woven enroll` has run.
const ENROLLMENT_POLL: Duration = Duration::from_secs(10);

impl HostedService for Woven {
    async fn start(&mut self) -> anyhow::Result<()> {
        self.check_state()?;
        // Before woven.db opens: a rollback may need its pre-update snapshot restored first.
        let update_paths = crate::update::UpdatePaths::platform(&self.paths.state_dir);
        let principal = self.principal;
        let version = crate::update::running_version();
        self.update_boot = tokio::task::spawn_blocking(move || {
            crate::update::boot(
                &update_paths,
                &version,
                &crate::update::SystemHelper,
                principal,
            )
        })
        .await
        .ok();
        let state = StateStore::open(&self.paths.state_dir, self.principal)
            .await
            .context("cannot open Woven's local state")?;
        self.state = Some(state);
        Ok(())
    }

    async fn serve(&mut self, stop: CancellationToken) -> anyhow::Result<()> {
        tracing::info!(state = %self.paths.state_dir.display(), "Woven running");
        // The endpoint outlives the stop request, so a host shutdown can still stop servers.
        let ipc_stop = CancellationToken::new();
        let ipc = self.start_runtime(&ipc_stop).await;
        self.boot_reconciler().await;
        let reconcile_stop = stop.child_token();
        let reconciling = self
            .reconciler
            .clone()
            .map(|r| tokio::spawn(r.run(reconcile_stop.clone())));
        let result = match self.state.clone() {
            Some(state) if self.wait_for_enrollment(&stop).await => {
                self.connect(state, &stop).await
            }
            _ => {
                stop.cancelled().await;
                Ok(())
            }
        };
        reconcile_stop.cancel();
        if let Some(task) = reconciling {
            let _ = task.await;
        }
        self.stop_servers_for_shutdown().await;
        ipc_stop.cancel();
        if let Some(task) = ipc {
            let _ = task.await;
        }
        if let Some(state) = self.state.take() {
            state.close().await;
        }
        tracing::info!("Woven stopping");
        result
    }
}

impl Woven {
    /// Keep the server connection and execute its commands until `stop` is canceled.
    async fn connect(&self, state: StateStore, stop: &CancellationToken) -> anyhow::Result<()> {
        let session_stop = stop.child_token();
        let mut connection = client::start(
            Arc::clone(&self.keystore),
            self.connection_config(),
            session_stop.clone(),
        );
        let reporter_state = state.clone();
        let mut registry = HandlerRegistry::builtin();
        if let Some(runtime) = &self.runtime {
            crate::exec::handlers::lifecycle::register(
                &mut registry,
                &state,
                runtime,
                self.config.runtime.interpreters.java.clone(),
            );
            crate::exec::handlers::install_steam::register_for_host(
                &mut registry,
                &self.paths,
                &self.config,
                &state,
                runtime,
                &self.keystore,
            );
            // After Steam: a command that carries a manual plan is handled at once, anything
            // else falls through to the Steam installer.
            crate::exec::handlers::install_manual::register_for_host(
                &mut registry,
                &self.paths,
                &self.config,
                &state,
                runtime,
                &self.keystore,
            );
            crate::exec::handlers::mods::register_for_host(
                &mut registry,
                &self.paths,
                &self.config,
                &state,
                runtime,
                &self.keystore,
            );
            crate::exec::handlers::uninstall::register_for_host(
                &mut registry,
                &self.paths,
                &self.config,
                &state,
                runtime,
            );
        }
        if let Some(runtime) = &self.runtime {
            crate::exec::handlers::backup::register_for_host(
                &mut registry,
                &self.paths,
                &self.config,
                &state,
                runtime,
                self.console.as_ref().map(crate::console::Console::stdin),
                self.console
                    .as_ref()
                    .map(crate::console::Console::rcon_stop),
            );
        }
        crate::exec::handlers::logs::register_for_host(&mut registry, &self.paths, &self.config);
        crate::exec::handlers::woven_update::register_for_host(
            &mut registry,
            &self.paths,
            &self.keystore,
        );
        if let Some(console) = &self.console {
            console.register(&mut registry);
        }
        crate::exec::handlers::files::register_for_host(
            &mut registry,
            &self.paths,
            &self.config,
            &self.keystore,
        );
        if let Some(reconciler) = &self.reconciler {
            reconciler.install(&mut registry);
        }
        let exec = Exec::start(
            state,
            registry,
            Arc::new(connection.sender.clone()),
            ExecConfig::from_config(&self.config),
            stop,
        )
        .await;
        let exec = match exec {
            Ok(exec) => exec,
            Err(error) => {
                session_stop.cancel();
                let _ = connection.task.await;
                return Err(error).context("cannot start the command executor");
            }
        };
        if let Some(reconciler) = &self.reconciler {
            reconciler.attach_outbox(exec.outbox().clone());
        }
        if let Some(console) = &self.console {
            console.attach_outbox(exec.outbox().clone());
        }
        let reporter_stop = stop.child_token();
        let health = self
            .update_boot
            .as_ref()
            .filter(|boot| boot.confirms_health())
            .map(|_| {
                tokio::spawn(crate::update::confirm_when_stable(
                    crate::update::UpdatePaths::platform(&self.paths.state_dir).spool,
                    crate::update::running_version(),
                    connection.state.clone(),
                    crate::update::STABLE_SESSION,
                    reporter_stop.clone(),
                ))
            });
        let server_state = reporter_state.clone();
        let reporter = tokio::spawn(crate::metrics::run(
            exec.outbox().clone(),
            reporter_state,
            InventoryCollector::new(),
            connection.state.clone(),
            crate::metrics::Timing::default(),
            reporter_stop.clone(),
        ));
        let server_reporter = self.supervisor.as_ref().map(|supervisor| {
            tokio::spawn(crate::metrics_server::run(
                exec.outbox().clone(),
                server_state,
                supervisor.observed().clone(),
                crate::metrics_server::host_counters(),
                connection.state.clone(),
                crate::metrics_server::REPORT_INTERVAL,
                reporter_stop.clone(),
            ))
        });
        exec.run(&mut connection.events, stop).await;
        reporter_stop.cancel();
        let _ = reporter.await;
        if let Some(server_reporter) = server_reporter {
            let _ = server_reporter.await;
        }
        if let Some(health) = health {
            let _ = health.await;
        }
        drop(connection.events);
        match connection.task.await {
            Ok(ConnectionEnd::Revoked) => {
                // Running game servers are left alone; only the connection stops.
                stop.cancelled().await;
            }
            Ok(ConnectionEnd::Stopped) => {}
            Err(error) => tracing::error!(%error, "the connection task failed"),
        }
        Ok(())
    }
}

impl Woven {
    /// Log the configuration source, create the state dir and refuse an unprotected identity.
    fn check_state(&self) -> anyhow::Result<()> {
        tracing::info!(version = env!("CARGO_PKG_VERSION"), "Woven starting");
        match &self.config.source {
            ConfigSource::File(path) => {
                tracing::info!(config = %path.display(), "configuration loaded");
            }
            ConfigSource::Defaults(path) => {
                tracing::warn!(config = %path.display(), "no configuration file; using defaults");
            }
        }
        ensure_state_dir(&self.paths.state_dir)?;
        match self.keystore.status()? {
            KeystoreStatus::Enrolled => tracing::info!("client identity present and protected"),
            KeystoreStatus::NotEnrolled => {
                tracing::warn!(
                    "this host is not enrolled; run `gw-woven enroll` to connect it to a server"
                );
            }
        }
        Ok(())
    }
}

/// Create the state dir when missing; the package or installer normally creates it. On Unix it
/// is created 0700.
fn ensure_state_dir(dir: &std::path::Path) -> anyhow::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .create(dir)
        .with_context(|| format!("cannot create the state directory {}", dir.display()))
}

/// Everything `run` resolves before handing over to the service manager or the console.
#[derive(Debug)]
pub struct RunContext {
    /// Resolved paths.
    pub paths: WovenPaths,
    /// Loaded configuration.
    pub config: WovenConfig,
    /// Whose account identity files are written for.
    pub principal: Principal,
}

/// The `run` command.
pub fn run(args: &RunArgs) -> anyhow::Result<()> {
    let paths = WovenPaths::resolve(
        args.location.config.clone(),
        args.location.state_dir.clone(),
    )?;
    let config = WovenConfig::load(&paths, args.location.config.is_some());
    let level = config
        .as_ref()
        .map_or("info", |c| c.log.level.as_str())
        .to_owned();
    let target = log_target(args.console, &paths)?;
    let _guard = logging::init(&level, &target)?;
    let config =
        config.inspect_err(|error| tracing::error!(%error, "cannot load the configuration"))?;
    // A private state dir is a development run; its files belong to the user running it.
    let principal = if args.location.state_dir.is_some() {
        Principal::CurrentUser
    } else {
        Principal::WovenService
    };
    let context = RunContext {
        paths,
        config,
        principal,
    };
    if args.console {
        let woven =
            Woven::new(context.paths, context.config, context.principal)?.with_native_runtime();
        return ServiceHost::new(CancellationToken::new(), true).run(woven, &ConsoleSink);
    }
    platform_run(context)
}

#[cfg(unix)]
fn platform_run(context: RunContext) -> anyhow::Result<()> {
    systemd::run(context)
}

#[cfg(windows)]
fn platform_run(context: RunContext) -> anyhow::Result<()> {
    windows::run(context)
}

#[cfg_attr(not(windows), allow(clippy::unnecessary_wraps))]
fn log_target(console: bool, paths: &WovenPaths) -> anyhow::Result<LogTarget> {
    if console {
        return Ok(LogTarget::Console);
    }
    #[cfg(windows)]
    if let Some(dir) = &paths.log_dir {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("cannot create the log directory {}", dir.display()))?;
        return Ok(LogTarget::RollingFile(dir.clone()));
    }
    let _ = paths;
    Ok(LogTarget::Journal)
}

/// The `service` subcommands.
#[cfg(unix)]
pub fn manage(action: ServiceAction) -> anyhow::Result<()> {
    systemd::manage(action)
}

/// The `service` subcommands.
#[cfg(windows)]
pub fn manage(action: ServiceAction) -> anyhow::Result<()> {
    windows::manage(action)
}

/// Path of the running executable, for registering the service.
#[cfg_attr(not(windows), allow(dead_code))]
fn current_exe() -> anyhow::Result<PathBuf> {
    std::env::current_exe().context("cannot locate the gw-woven executable")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::sync::Mutex;
    use std::time::Instant;

    use super::*;

    #[derive(Debug, Default)]
    struct Recorder(Mutex<Vec<Phase>>);

    impl StatusSink for Recorder {
        fn report(&self, phase: Phase) {
            self.0.lock().unwrap().push(phase);
        }
    }

    impl Recorder {
        fn phases(&self) -> Vec<Phase> {
            self.0.lock().unwrap().clone()
        }
    }

    fn test_woven(state: &std::path::Path) -> Woven {
        let paths = WovenPaths {
            config_file: state.join("woven.toml"),
            state_dir: state.join("state"),
            log_dir: None,
            default_servers_root: state.join("servers"),
            default_backups_root: state.join("backups"),
        };
        let config = WovenConfig::load(&paths, false).unwrap();
        Woven::new(paths, config, Principal::CurrentUser).unwrap()
    }

    fn stop_after(stop: &CancellationToken, delay: Duration) -> std::thread::JoinHandle<()> {
        let stop = stop.clone();
        std::thread::spawn(move || {
            std::thread::sleep(delay);
            stop.cancel();
        })
    }

    #[test]
    fn console_host_starts_and_stops_woven_without_a_service_manager() {
        let dir = tempfile::tempdir().unwrap();
        let stop = CancellationToken::new();
        let recorder = Recorder::default();
        let started = Instant::now();
        std::thread::scope(|scope| {
            // Stop only once Woven reports Running; give up waiting after a generous limit so
            // a hang still ends the test.
            scope.spawn(|| {
                let limit = Instant::now() + Duration::from_secs(10);
                while !recorder.phases().contains(&Phase::Running) && Instant::now() < limit {
                    std::thread::sleep(Duration::from_millis(10));
                }
                stop.cancel();
            });
            ServiceHost::new(stop.clone(), false)
                .run(test_woven(dir.path()), &recorder)
                .unwrap();
        });
        assert!(started.elapsed() < Duration::from_secs(15));
        assert_eq!(
            recorder.phases(),
            [
                Phase::StartPending,
                Phase::Running,
                Phase::StopPending,
                Phase::Stopped { failed: false }
            ]
        );
        assert!(dir.path().join("state").is_dir());
    }

    struct Stubborn;

    impl HostedService for Stubborn {
        fn start(&mut self) -> impl Future<Output = anyhow::Result<()>> {
            std::future::ready(Ok(()))
        }

        async fn serve(&mut self, _stop: CancellationToken) -> anyhow::Result<()> {
            tokio::time::sleep(Duration::from_secs(60)).await;
            Ok(())
        }
    }

    #[test]
    fn a_service_that_ignores_stop_is_abandoned_after_the_deadline() {
        let stop = CancellationToken::new();
        let stopper = stop_after(&stop, Duration::from_millis(50));
        let recorder = Recorder::default();
        let mut host = ServiceHost::new(stop, false);
        host.stop_deadline = Duration::from_millis(200);
        let err = host.run(Stubborn, &recorder).unwrap_err();
        stopper.join().unwrap();
        assert!(err.to_string().contains("did not stop"), "{err}");
        assert_eq!(
            recorder.phases().last(),
            Some(&Phase::Stopped { failed: true })
        );
    }

    #[test]
    fn woven_reattaches_and_reconciles_before_any_server_connection() {
        use crate::runtime::fake::{Call, FakeRuntime};
        use crate::state::ServerRecord;

        let dir = tempfile::tempdir().unwrap();
        let woven = test_woven(dir.path());
        let running = uuid::Uuid::from_u128(1);
        let exited = uuid::Uuid::from_u128(2);
        std::fs::create_dir_all(&woven.paths.state_dir).unwrap();
        let state_dir = woven.paths.state_dir.clone();
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let state = StateStore::open(&state_dir, Principal::CurrentUser)
                .await
                .unwrap();
            for id in [running, exited] {
                state
                    .servers
                    .upsert(&ServerRecord {
                        server_id: id.to_string(),
                        game_id: "minecraft".to_owned(),
                        install_dir: "/srv/one".to_owned(),
                        desired_state: reconcile::DESIRED_RUNNING.to_owned(),
                        actual_state: "running".to_owned(),
                        build_version: None,
                        definition_json: "{}".to_owned(),
                        config_hash: String::new(),
                        updated_at: 1,
                    })
                    .await
                    .unwrap();
            }
            state.close().await;
        });
        let runtime = Arc::new(FakeRuntime::new());
        runtime.already_running(running);
        let woven = woven.with_runtime(Arc::clone(&runtime) as Arc<dyn Runtime>);

        let stop = CancellationToken::new();
        let stopper = stop_after(&stop, Duration::from_millis(300));
        ServiceHost::new(stop, false)
            .run(woven, &Recorder::default())
            .unwrap();
        stopper.join().unwrap();

        // The host is not enrolled, so no connection was ever made.
        assert_eq!(runtime.calls().first(), Some(&Call::AttachAll));
        assert_eq!(runtime.starts(running), 0);
        assert_eq!(runtime.starts(exited), 1);
    }

    #[test]
    fn a_failed_start_reports_a_failed_stop() {
        struct Broken;

        impl HostedService for Broken {
            fn start(&mut self) -> impl Future<Output = anyhow::Result<()>> {
                std::future::ready(Err(anyhow::anyhow!("broken")))
            }

            fn serve(
                &mut self,
                _stop: CancellationToken,
            ) -> impl Future<Output = anyhow::Result<()>> {
                std::future::ready(Ok(()))
            }
        }

        let recorder = Recorder::default();
        assert!(
            ServiceHost::new(CancellationToken::new(), false)
                .run(Broken, &recorder)
                .is_err()
        );
        assert_eq!(
            recorder.phases(),
            [Phase::StartPending, Phase::Stopped { failed: true }]
        );
    }

    #[cfg(unix)]
    #[test]
    fn woven_refuses_to_start_with_a_world_readable_key() {
        use std::os::unix::fs::PermissionsExt;

        use crate::keystore::IdentityFile;

        let dir = tempfile::tempdir().unwrap();
        let woven = test_woven(dir.path());
        std::fs::create_dir_all(&woven.paths.state_dir).unwrap();
        woven
            .keystore
            .write(IdentityFile::ClientKey, b"placeholder identity bytes")
            .unwrap();
        let key = woven.keystore.path(IdentityFile::ClientKey);
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o644)).unwrap();

        let recorder = Recorder::default();
        let err = ServiceHost::new(CancellationToken::new(), false)
            .run(woven, &recorder)
            .unwrap_err();
        assert!(err.to_string().contains("refuses"), "{err:#}");
        assert_eq!(
            recorder.phases(),
            [Phase::StartPending, Phase::Stopped { failed: true }]
        );
    }
}
