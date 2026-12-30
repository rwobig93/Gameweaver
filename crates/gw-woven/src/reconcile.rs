//! Reconciliation: Woven keeps each game server's actual state at its desired state, at start
//! and every 10 seconds, whether or not the server is reachable.
//!
//! - The desired state (`running` or `stopped`) comes from the server's `desired_state_sync`
//!   commands and from user commands (start, restart, stop, kill), and is stored in
//!   `woven.db`. Reconciliation only acts on servers in that
//!   validated local state; it never fetches anything.
//! - At start, [`Reconciler::boot`] re-attaches to running servers first, classifies the ones
//!   that ended while Woven was down, then runs one pass, all before the server connection.
//!   Running servers are adopted, never restarted or duplicated.
//! - A server that should run and is not running is started, subject to the crash-loop
//!   [`RestartPolicy`]. A server that runs although it should be stopped is reported as drift,
//!   never stopped: Woven restarts never stop game servers.
//! - A server with a command in progress is skipped. Commands that change a server and the
//!   reconciler take the same per-server [`ServerGate`].
//! - A host reboot (a changed boot id) is not a crash: no crash count and no crash event.
//!   A server that should run is started again, under the same [`RestartPolicy`].
//! - `server_state` events are sent on transitions only, with the [`Reason`] in `detail`. A
//!   runtime [`Condition`] (stalled, unresponsive) is sent as the `detail` of the unchanged
//!   state when it appears or clears; a crash carries the last console lines.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures_util::future::BoxFuture;
use gw_protocol::command::{CommandKind, DesiredServer};
use gw_protocol::envelope::Body;
use gw_protocol::event::{Event, LogLevel, ServerRunState};
use gw_protocol::limits::Validate;
use tokio::sync::{Notify, OwnedMutexGuard, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::exec::handlers::start_profile::StartProfiles;
use crate::exec::{
    CommandContext, CommandError, Handler, HandlerRegistry, HandlerResult, Hold, OutboxWriter,
    codes,
};
use crate::runtime::{ActualState, AttachOutcome, Condition, Runtime, RuntimeError};
use crate::state::{Outbox, OutboxClass, ServerRecord, StateError, StateStore, unix_now};

/// How long a start the server announced is waited for before the host starts the game with the
/// profile it has. The time counts from the end of the server's last command before that start.
const START_EXPECTED_SECS: i64 = 600;
/// Stored desired state of a server that should run.
pub const DESIRED_RUNNING: &str = "running";
/// Stored desired state of a server that should not run.
pub const DESIRED_STOPPED: &str = "stopped";
/// How often the reconciler checks every server.
pub const INTERVAL: Duration = Duration::from_secs(10);
/// How long a server may run against a stopped desired state before Woven reports it.
pub const DRIFT_GRACE_SECS: i64 = 30;
/// How often a command that waits for its server tells the watchdog it is alive.
const WAIT_TOUCH: Duration = Duration::from_secs(5);
/// Prefix of boot ids derived from the boot time, on hosts without a kernel boot id.
const BOOT_TIME_PREFIX: &str = "boot_time:";
/// Boot times are derived from the uptime, so two readings of one boot can differ slightly.
const BOOT_TIME_TOLERANCE_SECS: i64 = 60;
/// A sync further behind the newest one than this is not a late duplicate but a server
/// whose clock went back, and is applied.
const STALE_SYNC_WINDOW_MS: u64 = 10 * 60 * 1000;
/// Kinds that change a server and therefore exclude the reconciler while they run. They are
/// the kinds the executor serializes per server.
const EXCLUSIVE_KINDS: [&str; 19] = [
    "server_install",
    "server_update",
    "server_uninstall",
    "server_rollback",
    "server_start",
    "server_stop",
    "server_restart",
    "config_apply",
    "launch_values_set",
    "backup_create",
    "backup_restore",
    "backup_delete",
    "file_write",
    "file_delete",
    "mod_install",
    "mod_uninstall",
    "file_rename",
    "file_mkdir",
    "repair_permissions",
];
/// Actual states set by install and update work, which the reconciler leaves alone.
const BUSY_STATES: [&str; 3] = ["not_installed", "installing", "updating"];

/// Why a server changed state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// A user command.
    User,
    /// The reconciler, while Woven runs.
    Reconcile,
    /// The process ended without a stop request.
    Crash,
    /// The reconciler, when Woven started.
    Boot,
    /// The host rebooted.
    HostReboot,
    /// Woven re-attached to a server that kept running.
    Reattached,
}

impl Reason {
    /// The wire name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Reconcile => "reconcile",
            Self::Crash => "crash",
            Self::Boot => "boot",
            Self::HostReboot => "host_reboot",
            Self::Reattached => "reattached",
        }
    }
}

/// Crash-loop protection: how often a crashed server is started again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestartPolicy {
    /// Restarts allowed inside one window; the next crash stops restarts.
    pub max_restarts: i64,
    /// Length of the window in seconds, from its first crash.
    pub window_secs: i64,
    /// Wait before each restart in the window, in seconds; the last value repeats.
    pub backoff_secs: Vec<i64>,
}

impl Default for RestartPolicy {
    fn default() -> Self {
        Self {
            max_restarts: 5,
            window_secs: 600,
            backoff_secs: vec![5, 15, 45, 120, 300],
        }
    }
}

impl RestartPolicy {
    /// Count a crash (or failed start) at `at` into `record`. Returns `false` and marks the
    /// record as given up when the window already holds the maximum.
    pub fn count(&self, record: &mut crate::state::ReconcileRecord, at: i64, now: i64) -> bool {
        if record
            .window_started_at
            .is_none_or(|start| at - start >= self.window_secs)
        {
            record.window_started_at = Some(at);
            record.restart_count = 0;
        }
        record.updated_at = now;
        if record.restart_count >= self.max_restarts {
            record.gave_up_at = Some(now);
            record.next_start_at = None;
            return false;
        }
        let delay = usize::try_from(record.restart_count)
            .ok()
            .and_then(|i| self.backoff_secs.get(i))
            .or(self.backoff_secs.last())
            .copied()
            .unwrap_or(0);
        record.restart_count += 1;
        record.next_start_at = Some(at + delay);
        true
    }
}

/// Timing and limits of reconciliation.
#[derive(Debug, Clone)]
pub struct ReconcileConfig {
    /// Time between passes.
    pub interval: Duration,
    /// Seconds a server may run against a stopped desired state before it is reported.
    pub drift_grace_secs: i64,
    /// Crash-loop protection.
    pub policy: RestartPolicy,
}

impl Default for ReconcileConfig {
    fn default() -> Self {
        Self {
            interval: INTERVAL,
            drift_grace_secs: DRIFT_GRACE_SECS,
            policy: RestartPolicy::default(),
        }
    }
}

/// The time source of reconciliation, in Unix seconds.
pub trait Clock: fmt::Debug + Send + Sync + 'static {
    /// Now.
    fn now(&self) -> i64;
}

/// The system clock.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> i64 {
        unix_now()
    }
}

/// One lock per server, shared by the reconciler and the commands that change a server, so
/// they never act on the same server at once.
#[derive(Debug, Clone, Default)]
pub struct ServerGate {
    locks: Arc<Mutex<HashMap<Uuid, Arc<tokio::sync::Mutex<()>>>>>,
}

impl ServerGate {
    fn entry(&self, server: Uuid) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.locks.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(locks.entry(server).or_default())
    }

    /// Wait for the server's lock; commands use this.
    pub async fn lock(&self, server: Uuid) -> OwnedMutexGuard<()> {
        self.entry(server).lock_owned().await
    }

    /// The server's lock if nothing holds it; the reconciler skips the server otherwise.
    pub fn try_lock(&self, server: Uuid) -> Option<OwnedMutexGuard<()>> {
        self.entry(server).try_lock_owned().ok()
    }
}

/// A reconciliation step that failed.
#[derive(Debug, thiserror::Error)]
pub enum ReconcileError {
    /// Woven's local state failed.
    #[error(transparent)]
    State(#[from] StateError),
    /// The runtime failed.
    #[error("the game server runtime failed: {0}")]
    Runtime(RuntimeError),
}

impl From<RuntimeError> for ReconcileError {
    fn from(error: RuntimeError) -> Self {
        match error {
            RuntimeError::State(error) => Self::State(error),
            other => Self::Runtime(other),
        }
    }
}

/// What [`Reconciler::boot`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BootReport {
    /// The host boot id differs from the one stored at the previous start.
    pub host_rebooted: bool,
    /// Servers that kept running and were adopted.
    pub attached: usize,
    /// Servers that ended while Woven was down.
    pub exited: usize,
    /// Records whose process is something else now.
    pub mismatched: usize,
    /// Game server processes or units without a record.
    pub orphans: usize,
}

/// What a desired state sync changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncReport {
    /// Servers whose desired state was stored.
    pub applied: usize,
    /// Servers this host does not manage, ignored.
    pub unknown: usize,
    /// The sync was older than one already applied and was ignored.
    pub stale: bool,
}

/// Where events go: straight into the outbox before the executor runs, through its writer
/// (which wakes the delivery pump) afterward.
#[derive(Debug, Clone)]
enum Sink {
    Store(Outbox),
    Writer(OutboxWriter),
}

/// The starts that bring a new profile, by server.
#[derive(Debug, Default)]
struct Starts {
    /// The ones on their way.
    expected: HashMap<Uuid, Expected>,
    /// The last start or restart that ended. A sync that was sent before the end may still name it.
    ended: HashMap<Uuid, Uuid>,
}

/// A start on its way.
#[derive(Debug, Clone, Copy)]
struct Expected {
    command: Option<Uuid>,
    /// Until when it is waited for. `None` while the server runs: if the game ends by itself it
    /// is restarted as ever, and only the end of a command begins the wait.
    until: Option<i64>,
}

#[derive(Debug, Clone, Copy)]
struct Drift {
    since: i64,
    reported: bool,
}

struct Inner {
    state: StateStore,
    runtime: Arc<dyn Runtime>,
    gate: ServerGate,
    config: ReconcileConfig,
    clock: Arc<dyn Clock>,
    sink: Mutex<Sink>,
    wake: Notify,
    drift: Mutex<HashMap<Uuid, Drift>>,
    user: Mutex<HashSet<Uuid>>,
    conditions: Mutex<HashMap<Uuid, Seen>>,
    newest_sync: tokio::sync::Mutex<u64>,
    starts: Mutex<Starts>,
}

/// The last reported condition and degraded launch steps of a live server.
type Seen = (Option<Condition>, Vec<String>);

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Keeps actual state at desired state. Cheap to clone.
#[derive(Clone)]
pub struct Reconciler {
    inner: Arc<Inner>,
}

impl fmt::Debug for Reconciler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Reconciler")
            .field("runtime", &self.inner.runtime)
            .finish_non_exhaustive()
    }
}

impl Reconciler {
    /// A reconciler over `state` driving `runtime`, on the system clock.
    pub fn new(state: StateStore, runtime: Arc<dyn Runtime>, config: ReconcileConfig) -> Self {
        Self::with_clock(state, runtime, config, Arc::new(SystemClock))
    }

    /// Like [`Reconciler::new`] with another clock.
    pub fn with_clock(
        state: StateStore,
        runtime: Arc<dyn Runtime>,
        config: ReconcileConfig,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let sink = Sink::Store(state.outbox.clone());
        Self {
            inner: Arc::new(Inner {
                state,
                runtime,
                gate: ServerGate::default(),
                config,
                clock,
                sink: Mutex::new(sink),
                wake: Notify::new(),
                drift: Mutex::new(HashMap::new()),
                user: Mutex::new(HashSet::new()),
                conditions: Mutex::new(HashMap::new()),
                newest_sync: tokio::sync::Mutex::new(0),
                starts: Mutex::default(),
            }),
        }
    }

    /// The per-server lock shared with commands.
    pub fn gate(&self) -> &ServerGate {
        &self.inner.gate
    }

    /// Run a pass now instead of at the next interval.
    pub fn wake(&self) {
        self.inner.wake.notify_one();
    }

    /// Queue events through the executor's writer from now on, so they are sent promptly.
    pub fn attach_outbox(&self, writer: OutboxWriter) {
        *locked(&self.inner.sink) = Sink::Writer(writer);
    }

    /// Take part in command execution: commands that change a server wait for the server's
    /// lock and record the user's intent (start and restart mean running, stop and kill mean
    /// stopped), and `desired_state_sync` stores the server's desired state. Call once, after
    /// every handler is registered.
    pub fn install(&self, registry: &mut HandlerRegistry) {
        for kind in EXCLUSIVE_KINDS {
            if let Some(handler) = registry.get(kind) {
                registry.register(kind, Arc::new(self.gated(handler, true)));
            }
        }
        // A kill must never wait for other work, so it records the intent without the lock.
        if let Some(handler) = registry.get("server_kill") {
            registry.register("server_kill", Arc::new(self.gated(handler, false)));
        }
        registry.register("desired_state_sync", Arc::new(SyncHandler(self.clone())));
    }

    fn gated(&self, handler: Arc<dyn Handler>, exclusive: bool) -> Gated {
        Gated {
            handler,
            reconciler: self.clone(),
            exclusive,
        }
    }

    /// Pass after pass until `stop` is canceled, every interval, whenever woken and whenever
    /// the runtime reports a change. Runs with or without a server connection.
    pub async fn run(self, stop: CancellationToken) {
        let mut changes = self.inner.runtime.changes();
        loop {
            tokio::select! {
                biased;
                () = stop.cancelled() => return,
                () = self.inner.wake.notified() => {}
                () = next_change(&mut changes) => {}
                () = tokio::time::sleep(self.inner.config.interval) => {}
            }
            if let Err(error) = self.pass().await {
                tracing::warn!(%error, "reconciliation failed; trying again on the next pass");
            }
        }
    }

    /// Woven start: store the boot id, re-attach to running servers, settle the ones that
    /// ended while Woven was down, report orphans, then reconcile once. `boot_id` is `None`
    /// when the host's boot id cannot be read; nothing is then treated as a host reboot.
    pub async fn boot(&self, boot_id: Option<&str>) -> Result<BootReport, ReconcileError> {
        let inner = &self.inner;
        let now = inner.clock.now();
        let previous = match boot_id {
            Some(id) => inner.state.host_boot.record(id, now).await?,
            None => None,
        };
        let host_rebooted = match (boot_id, &previous) {
            (Some(current), Some(previous)) => !same_boot(&previous.boot_id, current),
            _ => false,
        };
        let mut report = BootReport {
            host_rebooted,
            ..BootReport::default()
        };
        let outcomes = inner.runtime.attach_all().await?;
        match inner.runtime.orphans().await {
            Ok(orphans) => {
                for orphan in orphans {
                    report.orphans += 1;
                    let pid = orphan
                        .pid
                        .map_or_else(String::new, |p| format!(" (pid {p})"));
                    self.log(
                        LogLevel::Warn,
                        format!(
                            "found a game server process without a record{pid}: {}; it was left running",
                            orphan.detail
                        ),
                        orphan.server_id,
                    )
                    .await;
                }
            }
            Err(error) => tracing::warn!(%error, "cannot list orphaned game servers"),
        }

        let servers = managed(inner.state.servers.list().await?);
        let mut seen = HashSet::new();
        let mut start_reasons = HashMap::new();
        for outcome in &outcomes {
            let id = outcome.server_id();
            let Some(server) = servers.get(&id) else {
                self.log(
                    LogLevel::Warn,
                    format!(
                        "the runtime holds a record of server {id}, which this host does not manage"
                    ),
                    Some(id),
                )
                .await;
                continue;
            };
            seen.insert(id);
            match outcome {
                AttachOutcome::Attached { .. } => {
                    report.attached += 1;
                    let actual = match inner.runtime.status(server).await {
                        Ok(actual) if actual.is_alive() => actual,
                        Ok(_) | Err(_) => ActualState::Running,
                    };
                    self.report(server, actual.run_state(), Reason::Reattached, None, true)
                        .await?;
                }
                AttachOutcome::Exited {
                    exit_code,
                    requested,
                    exited_at,
                    ..
                } => {
                    report.exited += 1;
                    let gone = Gone {
                        host_rebooted,
                        exit_code: *exit_code,
                        requested: *requested,
                        at: exited_at.unwrap_or(now),
                    };
                    self.gone(server, id, gone, now, &mut start_reasons).await?;
                }
                AttachOutcome::Mismatch { detail, .. } => {
                    report.mismatched += 1;
                    self.log(
                        LogLevel::Warn,
                        format!(
                            "server {id} no longer matches its runtime record ({detail}); that process was left alone"
                        ),
                        Some(id),
                    )
                    .await;
                    let gone = Gone {
                        host_rebooted,
                        exit_code: None,
                        requested: false,
                        at: now,
                    };
                    self.gone(server, id, gone, now, &mut start_reasons).await?;
                }
            }
        }
        if host_rebooted {
            for (id, server) in &servers {
                if !seen.contains(id) && reconcilable(server) {
                    let gone = Gone {
                        host_rebooted,
                        exit_code: None,
                        requested: true,
                        at: now,
                    };
                    self.gone(server, *id, gone, now, &mut start_reasons)
                        .await?;
                }
            }
        }
        self.pass_with(Reason::Boot, &start_reasons).await?;
        Ok(report)
    }

    /// One reconciliation of every managed server.
    pub async fn pass(&self) -> Result<(), StateError> {
        self.pass_with(Reason::Reconcile, &HashMap::new()).await
    }

    async fn pass_with(
        &self,
        start_reason: Reason,
        start_reasons: &HashMap<Uuid, Reason>,
    ) -> Result<(), StateError> {
        let state = &self.inner.state;
        for listed in state.servers.list().await? {
            let Ok(id) = Uuid::parse_str(&listed.server_id) else {
                tracing::warn!(server = %listed.server_id, "skipping a server with a malformed id");
                continue;
            };
            if !reconcilable(&listed) {
                continue;
            }
            let Some(_guard) = self.inner.gate.try_lock(id) else {
                tracing::debug!(server = %id, "a command is changing the server; skipping it");
                continue;
            };
            // Read again under the lock: a command that just finished may have changed it.
            let Some(server) = state.servers.get(&listed.server_id).await? else {
                continue;
            };
            let reason = start_reasons.get(&id).copied().unwrap_or(start_reason);
            match self.reconcile_one(&server, id, reason).await {
                Ok(()) => {}
                Err(ReconcileError::State(error)) => return Err(error),
                Err(ReconcileError::Runtime(error)) => {
                    tracing::warn!(%error, server = %id, "cannot reconcile a server");
                }
            }
        }
        Ok(())
    }

    async fn reconcile_one(
        &self,
        server: &ServerRecord,
        id: Uuid,
        start_reason: Reason,
    ) -> Result<(), ReconcileError> {
        let now = self.inner.clock.now();
        let actual = self.inner.runtime.status(server).await?;
        let desired_running = server.desired_state == DESIRED_RUNNING;
        let by_user = locked(&self.inner.user).remove(&id);
        let observed = if by_user { Reason::User } else { start_reason };
        if actual.is_alive() {
            if let Some(expected) = locked(&self.inner.starts).expected.get_mut(&id) {
                expected.until = None;
            }
            let condition = self.inner.runtime.condition(id);
            let degraded = self.inner.runtime.degraded_steps(id);
            let changed = {
                let mut conditions = locked(&self.inner.conditions);
                let seen = (condition, degraded.clone());
                let previous = if condition.is_none() && degraded.is_empty() {
                    conditions.remove(&id)
                } else {
                    conditions.insert(id, seen.clone())
                };
                previous.unwrap_or_default() != seen
            };
            match condition {
                Some(Condition::Degraded) if changed => {
                    let detail = format!("degraded: {}", degraded.join(", "));
                    self.report_detail(server, actual.run_state(), &detail, None, true)
                        .await?;
                }
                Some(condition) if changed => {
                    self.report_detail(server, actual.run_state(), condition.as_str(), None, true)
                        .await?;
                }
                _ => {
                    self.report(server, actual.run_state(), observed, None, changed)
                        .await?;
                }
            }
            if desired_running || by_user {
                locked(&self.inner.drift).remove(&id);
            } else {
                self.drift(id, now).await;
            }
            return Ok(());
        }
        locked(&self.inner.drift).remove(&id);
        locked(&self.inner.conditions).remove(&id);
        let mut reason = start_reason;
        // A crash that waits for its restart keeps its state until the restart.
        let pending =
            desired_running && matches!(server.actual_state.as_str(), "crashed" | "failed");
        match actual {
            ActualState::Crashed { exit_code } if desired_running => {
                if server.actual_state != state_name(ServerRunState::Crashed) {
                    self.count_crash(server, id, now, now, exit_code).await?;
                }
                reason = Reason::Crash;
            }
            ActualState::Crashed { exit_code } => {
                self.report(
                    server,
                    ServerRunState::Crashed,
                    Reason::Crash,
                    exit_code,
                    false,
                )
                .await?;
            }
            _ if pending => reason = Reason::Crash,
            _ => {
                self.report(server, ServerRunState::Stopped, observed, None, false)
                    .await?;
            }
        }
        if desired_running {
            self.start_if_due(server, id, now, reason).await?;
        }
        Ok(())
    }

    /// Whether the server said that a start with a new profile is on its way.
    fn start_expected(&self, id: Uuid, now: i64) -> bool {
        locked(&self.inner.starts)
            .expected
            .get(&id)
            .and_then(|expected| expected.until)
            .is_some_and(|until| now < until)
    }

    /// Take from `desired` whether a start is on its way; `ended` says that it has ended.
    fn note_start(&self, desired: &DesiredServer, ended: bool, now: i64) {
        let (id, command) = (desired.server_id, desired.start_command);
        let mut starts = locked(&self.inner.starts);
        // The ids of a server's commands grow in the order they run.
        let ended = ended || command.is_some_and(|c| starts.ended.get(&id) >= Some(&c));
        if ended || !desired.running || !desired.start_pending {
            starts.expected.remove(&id);
        } else if starts.expected.get(&id).map(|e| e.command) != Some(command) {
            let until = Some(now + START_EXPECTED_SECS);
            starts.expected.insert(id, Expected { command, until });
        }
    }

    /// A command that kept `server` to itself has ended; `start` is its id when it was a start.
    fn command_ended(&self, server: Uuid, start: Option<Uuid>) {
        let mut starts = locked(&self.inner.starts);
        let Some(start) = start else {
            if let Some(expected) = starts.expected.get_mut(&server) {
                expected.until = Some(self.inner.clock.now() + START_EXPECTED_SECS);
            }
            return;
        };
        starts.ended.insert(server, start);
        if let Some(expected) = starts.expected.get(&server)
            && expected.command.is_none_or(|command| command <= start)
        {
            starts.expected.remove(&server);
        }
    }

    /// Start `server` from a whole profile: one that a crash interrupted is finished first.
    async fn start(&self, server: &ServerRecord) -> Result<(), RuntimeError> {
        let id = &server.server_id;
        StartProfiles::new(&self.inner.state)
            .finish(id)
            .await
            .map_err(|e| RuntimeError::Failed(e.message))?;
        let current = self.inner.state.servers.get(id).await?;
        self.inner
            .runtime
            .start(current.as_ref().unwrap_or(server))
            .await
    }

    async fn start_if_due(
        &self,
        server: &ServerRecord,
        id: Uuid,
        now: i64,
        reason: Reason,
    ) -> Result<(), ReconcileError> {
        let state = &self.inner.state;
        let mut record = state.reconcile.get_or_new(&server.server_id, now).await?;
        if record.gave_up_at.is_some() {
            return Ok(());
        }
        if record.next_start_at.is_some_and(|at| now < at) {
            return Ok(());
        }
        if self.start_expected(id, now) {
            return Ok(());
        }
        match self.start(server).await {
            Ok(()) => {
                if record.next_start_at.take().is_some() {
                    record.updated_at = now;
                    state.reconcile.put(&record).await?;
                }
                self.report(server, ServerRunState::Starting, reason, None, false)
                    .await?;
                Ok(())
            }
            Err(RuntimeError::State(error)) => Err(error.into()),
            Err(error) => {
                let allowed = self.inner.config.policy.count(&mut record, now, now);
                state.reconcile.put(&record).await?;
                self.log(
                    LogLevel::Warn,
                    format!("cannot start server {id}: {error}"),
                    Some(id),
                )
                .await;
                if !allowed {
                    self.report(server, ServerRunState::Failed, reason, None, false)
                        .await?;
                    self.gave_up(id).await;
                }
                Ok(())
            }
        }
    }

    async fn count_crash(
        &self,
        server: &ServerRecord,
        id: Uuid,
        at: i64,
        now: i64,
        exit_code: Option<i32>,
    ) -> Result<(), StateError> {
        let state = &self.inner.state;
        let mut record = state.reconcile.get_or_new(&server.server_id, now).await?;
        let allowed = self.inner.config.policy.count(&mut record, at, now);
        state.reconcile.put(&record).await?;
        self.report(
            server,
            ServerRunState::Crashed,
            Reason::Crash,
            exit_code,
            false,
        )
        .await?;
        if !allowed {
            self.gave_up(id).await;
        }
        Ok(())
    }

    async fn gave_up(&self, id: Uuid) {
        let policy = &self.inner.config.policy;
        self.log(
            LogLevel::Error,
            format!(
                "server {id} failed {} times within {} minutes; Woven stopped restarting it until it is started again",
                policy.max_restarts + 1,
                policy.window_secs / 60
            ),
            Some(id),
        )
        .await;
    }

    /// Settle a server that is not running at Woven start although it may have been.
    async fn gone(
        &self,
        server: &ServerRecord,
        id: Uuid,
        gone: Gone,
        now: i64,
        start_reasons: &mut HashMap<Uuid, Reason>,
    ) -> Result<(), StateError> {
        let desired_running = server.desired_state == DESIRED_RUNNING;
        if gone.host_rebooted {
            self.report(
                server,
                ServerRunState::Stopped,
                Reason::HostReboot,
                None,
                false,
            )
            .await?;
            if desired_running {
                start_reasons.insert(id, Reason::HostReboot);
            }
            return Ok(());
        }
        if gone.requested || !desired_running {
            self.report(
                server,
                ServerRunState::Stopped,
                Reason::Boot,
                gone.exit_code,
                false,
            )
            .await?;
            return Ok(());
        }
        self.count_crash(server, id, gone.at, now, gone.exit_code)
            .await
    }

    async fn drift(&self, id: Uuid, now: i64) {
        let grace = self.inner.config.drift_grace_secs;
        let due = {
            let mut drift = locked(&self.inner.drift);
            let entry = drift.entry(id).or_insert(Drift {
                since: now,
                reported: false,
            });
            let due = !entry.reported && now - entry.since >= grace;
            entry.reported |= due;
            due
        };
        if due {
            self.log(
                LogLevel::Warn,
                format!(
                    "server {id} is running although it should be stopped; Woven does not stop servers on its own"
                ),
                Some(id),
            )
            .await;
        }
    }

    /// Store the desired state of the listed servers; a changed desired state lifts a
    /// crash-loop stop. A sync older than one already applied is ignored.
    pub async fn apply_desired(
        &self,
        servers: &[DesiredServer],
        generation: u64,
    ) -> Result<SyncReport, StateError> {
        let mut newest = self.inner.newest_sync.lock().await;
        if generation > 0 {
            if generation < *newest && *newest - generation < STALE_SYNC_WINDOW_MS {
                return Ok(SyncReport {
                    stale: true,
                    ..SyncReport::default()
                });
            }
            *newest = generation;
        }
        let state = &self.inner.state;
        let now = self.inner.clock.now();
        let mut report = SyncReport::default();
        for desired in servers {
            let id = desired.server_id.to_string();
            let ended = match desired.start_command {
                Some(command) => state
                    .journal
                    .get(&command.to_string())
                    .await?
                    .is_some_and(|entry| entry.status.is_terminal()),
                None => false,
            };
            self.note_start(desired, ended, now);
            let value = if desired.running {
                DESIRED_RUNNING
            } else {
                DESIRED_STOPPED
            };
            match state.servers.set_desired(&id, value, now).await? {
                None => report.unknown += 1,
                Some(previous) => {
                    report.applied += 1;
                    if previous != value {
                        state.reconcile.release(&id, now).await?;
                    }
                }
            }
        }
        drop(newest);
        self.wake();
        Ok(report)
    }

    /// Record that a user asked for `server_id` to run or stop: store the desired state and
    /// lift a crash-loop stop. Returns whether the server is managed.
    pub async fn record_intent(&self, server_id: Uuid, running: bool) -> Result<bool, StateError> {
        let state = &self.inner.state;
        let id = server_id.to_string();
        let now = self.inner.clock.now();
        let value = if running {
            DESIRED_RUNNING
        } else {
            DESIRED_STOPPED
        };
        locked(&self.inner.starts).expected.remove(&server_id);
        let known = state.servers.set_desired(&id, value, now).await?.is_some();
        if known {
            state.reconcile.release(&id, now).await?;
            locked(&self.inner.user).insert(server_id);
        }
        Ok(known)
    }

    /// Store `state` as the server's actual state and report it, unless it is already the
    /// stored state and `force` is off.
    async fn report(
        &self,
        server: &ServerRecord,
        run_state: ServerRunState,
        reason: Reason,
        exit_code: Option<i32>,
        force: bool,
    ) -> Result<(), StateError> {
        self.report_detail(server, run_state, reason.as_str(), exit_code, force)
            .await
    }

    /// [`Self::report`] with any `detail`, such as a runtime condition.
    async fn report_detail(
        &self,
        server: &ServerRecord,
        run_state: ServerRunState,
        detail: &str,
        exit_code: Option<i32>,
        force: bool,
    ) -> Result<(), StateError> {
        let state = &self.inner.state;
        let name = state_name(run_state);
        let Some(current) = state.servers.get(&server.server_id).await? else {
            return Ok(());
        };
        if current.actual_state == name && !force {
            return Ok(());
        }
        state
            .servers
            .set_actual_state(&server.server_id, &name, self.inner.clock.now())
            .await?;
        let Ok(server_id) = Uuid::parse_str(&server.server_id) else {
            return Ok(());
        };
        tracing::info!(server = %server_id, state = %name, reason = detail, "server state");
        let console_tail = if run_state == ServerRunState::Crashed {
            self.inner.runtime.last_lines(server_id)
        } else {
            Vec::new()
        };
        let config_hash = Some(current.config_hash)
            .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()));
        let degraded_steps = if matches!(
            run_state,
            ServerRunState::Starting | ServerRunState::Running
        ) {
            self.inner.runtime.degraded_steps(server_id)
        } else {
            Vec::new()
        };
        self.emit(Event::ServerState {
            server_id,
            state: run_state,
            detail: Some(detail.to_owned()),
            exit_code,
            config_hash,
            console_tail,
            degraded_steps,
        })
        .await;
        Ok(())
    }

    async fn log(&self, level: LogLevel, message: String, server_id: Option<Uuid>) {
        match level {
            LogLevel::Error => tracing::error!(server = ?server_id, "{message}"),
            LogLevel::Warn => tracing::warn!(server = ?server_id, "{message}"),
            LogLevel::Info | LogLevel::Debug => tracing::info!(server = ?server_id, "{message}"),
        }
        self.emit(Event::Log {
            level,
            message,
            server_id,
        })
        .await;
    }

    async fn emit(&self, event: Event) {
        if let Err(error) = event.validate() {
            tracing::warn!(%error, "dropping an event that breaks a protocol limit");
            return;
        }
        let body = Body::Event(event);
        let sink = locked(&self.inner.sink).clone();
        let queued = match sink {
            Sink::Writer(writer) => writer.push(OutboxClass::Event, &body).await.map(|_| ()),
            Sink::Store(outbox) => match serde_json::to_string(&body) {
                Ok(json) => outbox
                    .push(OutboxClass::Event, &json, self.inner.clock.now())
                    .await
                    .map(|_| ()),
                Err(error) => Err(StateError::invalid("outbox message", error.to_string())),
            },
        };
        if let Err(error) = queued {
            tracing::warn!(%error, "cannot queue an event for the server");
        }
    }
}

/// Resolves when the runtime reports a change; never when it reports none.
async fn next_change(changes: &mut Option<watch::Receiver<u64>>) {
    let Some(receiver) = changes else {
        return std::future::pending().await;
    };
    if receiver.changed().await.is_err() {
        *changes = None;
        std::future::pending::<()>().await;
    }
}

/// How a server ended while Woven was down.
#[derive(Debug, Clone, Copy)]
struct Gone {
    host_rebooted: bool,
    exit_code: Option<i32>,
    requested: bool,
    at: i64,
}

/// Servers by id; rows with a malformed id are skipped.
fn managed(servers: Vec<ServerRecord>) -> HashMap<Uuid, ServerRecord> {
    servers
        .into_iter()
        .filter_map(|s| Uuid::parse_str(&s.server_id).ok().map(|id| (id, s)))
        .collect()
}

fn reconcilable(server: &ServerRecord) -> bool {
    !BUSY_STATES.contains(&server.actual_state.as_str())
}

/// The stored and wire name of a state, such as `running`.
fn state_name(state: ServerRunState) -> String {
    serde_json::to_value(state)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// The state a command records as the user's wish, for kinds that express one.
const fn intent_of(kind: &CommandKind) -> Option<bool> {
    match kind {
        CommandKind::ServerStart { .. } | CommandKind::ServerRestart { .. } => Some(true),
        CommandKind::ServerStop { .. } | CommandKind::ServerKill { .. } => Some(false),
        _ => None,
    }
}

/// Notes the end of a command, also when its task is aborted.
struct Ending {
    reconciler: Reconciler,
    server: Uuid,
    start: Option<Uuid>,
}

impl Drop for Ending {
    fn drop(&mut self) {
        self.reconciler.command_ended(self.server, self.start);
    }
}

/// A handler run under the server's lock (when `exclusive`) after recording the intent of
/// its command.
struct Gated {
    handler: Arc<dyn Handler>,
    reconciler: Reconciler,
    exclusive: bool,
}

impl Handler for Gated {
    fn run(&self, ctx: CommandContext, kind: CommandKind) -> BoxFuture<'static, HandlerResult> {
        let handler = Arc::clone(&self.handler);
        let reconciler = self.reconciler.clone();
        let exclusive = self.exclusive;
        Box::pin(async move {
            let server = kind.server_id();
            let guard = match server.filter(|_| exclusive) {
                Some(id) => {
                    let mut lock = std::pin::pin!(reconciler.gate().lock(id));
                    loop {
                        tokio::select! {
                            biased;
                            () = ctx.canceled() => return Err(CommandError::canceled()),
                            guard = &mut lock => break Some(guard),
                            // Work of a command that was given up can keep the lock for long.
                            () = tokio::time::sleep(WAIT_TOUCH) => ctx.touch(),
                        }
                    }
                }
                None => None,
            };
            // Fields drop in order: the end is noted before the lock is free, so the next pass
            // knows of it.
            let kept = server.zip(guard).map(|(server, guard)| {
                let ending = Ending {
                    reconciler: reconciler.clone(),
                    server,
                    start: (intent_of(&kind) == Some(true)).then(|| ctx.command_id()),
                };
                Hold::of((ending, guard))
            });
            // Kept here too: a handler may drop its context early.
            let hold = kept.unwrap_or_default();
            let ctx = ctx.holding(hold.clone());
            ctx.touch();
            if let (Some(id), Some(running)) = (server, intent_of(&kind)) {
                reconciler
                    .record_intent(id, running)
                    .await
                    .map_err(|e| CommandError::state(&e))?;
            }
            let result = handler.run(ctx, kind).await;
            drop(hold);
            reconciler.wake();
            result
        })
    }
}

/// Stores the server's desired state.
struct SyncHandler(Reconciler);

impl Handler for SyncHandler {
    fn run(&self, _ctx: CommandContext, kind: CommandKind) -> BoxFuture<'static, HandlerResult> {
        let reconciler = self.0.clone();
        Box::pin(async move {
            let CommandKind::DesiredStateSync {
                servers,
                generation,
            } = kind
            else {
                return Err(CommandError::new(
                    codes::UNSUPPORTED_COMMAND,
                    "not a desired state sync",
                ));
            };
            let report = reconciler
                .apply_desired(&servers, generation)
                .await
                .map_err(|e| CommandError::state(&e))?;
            if report.unknown > 0 {
                tracing::warn!(
                    unknown = report.unknown,
                    "the desired state names servers this host does not manage"
                );
            }
            if report.stale {
                tracing::debug!(generation, "ignored a desired state older than one applied");
            }
            Ok(None)
        })
    }
}

/// Whether two boot ids name the same boot. Ids derived from the boot time match within a
/// small tolerance, because the boot time is computed from the uptime.
pub fn same_boot(previous: &str, current: &str) -> bool {
    let time = |id: &str| {
        id.strip_prefix(BOOT_TIME_PREFIX)
            .and_then(|v| v.parse::<i64>().ok())
    };
    match (time(previous), time(current)) {
        (Some(a), Some(b)) => (a - b).abs() <= BOOT_TIME_TOLERANCE_SECS,
        _ => previous == current,
    }
}

/// The id of the current host boot: the kernel boot id on Linux, the boot time elsewhere.
pub fn current_boot_id() -> Option<String> {
    #[cfg(target_os = "linux")]
    if let Ok(text) = std::fs::read_to_string("/proc/sys/kernel/random/boot_id") {
        let id = text.trim();
        if !id.is_empty() {
            return Some(id.to_owned());
        }
    }
    match sysinfo::System::boot_time() {
        Ok(secs) if secs > 0 => Some(format!("{BOOT_TIME_PREFIX}{secs}")),
        Ok(_) => None,
        Err(error) => {
            tracing::warn!(%error, "cannot read the host boot time");
            None
        }
    }
}

#[cfg(test)]
mod tests;
