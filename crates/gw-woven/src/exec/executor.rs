//! Receiving commands: journal, acknowledge, route and schedule.
//!
//! Each command is journaled before anything else. A repeated id is answered from the journal
//! (the stored result, or another `ack` while it still runs) and never executed twice, with
//! one exception: a command whose stored result is `woven_restarted` never ran to an end, so
//! the server's retry runs it again under the same id.
//!
//! Concurrency follows the server's kind policy:
//!
//! - mutating kinds of one server run one at a time, in the order received, and hold one of
//!   the `limits.max_parallel_commands` execution slots;
//! - read-only kinds (`file_list`, `file_read`, `log_fetch`, `inventory_refresh`,
//!   `desired_state_sync`) skip the per-server order and hold a slot;
//! - bypass kinds (`server_kill`, `cancel`, `steam_guard_code`, `console_input`,
//!   `rcon_command`) skip both, so they are never stuck behind long work and a Steam Guard
//!   code always reaches an install that holds a slot.
//!
//! Commands naming a server that is not in local state fail with `unknown_server`, except
//! `server_install`, `server_uninstall` (a repeat after the server was forgotten succeeds) and
//! `backup_delete` and `backup_read` (backups outlive their server).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use gw_protocol::command::{Command, CommandKind, Sensitive};
use gw_protocol::envelope::{Body, Envelope};
use gw_protocol::event::{Ack, CommandResult, Outcome};
use gw_protocol::version::PROTOCOL_VERSION;
use tokio::sync::{Notify, Semaphore, mpsc, watch};
use tokio::task::AbortHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::handlers::{CommandContext, HandlerRegistry, HandlerResult};
use super::outbox_pump::{OutboxWriter, requeue_unacknowledged};
use super::supervisor_tasks::{Supervisor, SupervisorHandle};
use super::{CommandError, ExecConfig, Link, codes};
use crate::state::{JournalStatus, Received, StateError, StateStore, unix_now};

/// Steam Guard codes waiting for one command.
const STEAM_GUARD_QUEUE: usize = 4;
/// Extra time a `cancel` waits for its target beyond the cancel grace.
const CANCEL_WAIT_SLACK: Duration = Duration::from_secs(5);

/// How a kind is scheduled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Schedule {
    /// One at a time per server, in order, with an execution slot.
    Mutating,
    /// An execution slot only.
    ReadOnly,
    /// Neither.
    Bypass,
}

impl Schedule {
    /// The schedule of `kind`, matching the server's kind policy.
    pub const fn of(kind: &CommandKind) -> Self {
        use CommandKind as K;
        match kind {
            K::ServerKill { .. }
            | K::Cancel { .. }
            | K::SteamGuardCode { .. }
            | K::ConsoleInput { .. }
            | K::RconCommand { .. } => Self::Bypass,
            K::FileList { .. }
            | K::BackupRead { .. }
            | K::FileRead { .. }
            | K::LogFetch { .. }
            | K::InventoryRefresh
            | K::DesiredStateSync { .. }
            | K::PortStatus { .. }
            | K::DiscoveryScan { .. } => Self::ReadOnly,
            K::ServerInstall { .. }
            | K::ServerUpdate { .. }
            | K::ServerUninstall { .. }
            | K::ServerRollback { .. }
            | K::ServerStart { .. }
            | K::ServerStop { .. }
            | K::ServerRestart { .. }
            | K::ConfigApply { .. }
            | K::LaunchValuesSet { .. }
            | K::BackupCreate { .. }
            | K::BackupRestore { .. }
            | K::BackupDelete { .. }
            | K::FileWrite { .. }
            | K::FileDelete { .. }
            | K::ModInstall { .. }
            | K::ModUninstall { .. }
            | K::FileRename { .. }
            | K::FileMkdir { .. }
            | K::RepairPermissions { .. }
            | K::WovenUpdate { .. } => Self::Mutating,
        }
    }
}

/// Whether `kind` fails with `unknown_server` when its server is not in local state. Installs
/// create the server, an uninstall of a forgotten server has nothing left to do, and the
/// archives of a deleted server stay on the host until the server deletes them.
const fn needs_known_server(kind: &CommandKind) -> bool {
    !matches!(
        kind,
        CommandKind::ServerInstall { .. }
            | CommandKind::ServerUninstall { .. }
            | CommandKind::BackupDelete { .. }
            | CommandKind::BackupRead { .. }
    )
}

/// Why a command was told to stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EndReason {
    /// A `cancel` command asked for it.
    Canceled,
    /// The watchdog saw no progress for longer than the lease.
    Stalled,
}

/// A command accepted and not finished.
#[derive(Debug)]
pub(super) struct Entry {
    pub(super) kind: &'static str,
    bypass: bool,
    server_tail: Option<(Uuid, u64)>,
    pub(super) cancel: CancellationToken,
    pub(super) done: CancellationToken,
    pub(super) end: Option<EndReason>,
    started: bool,
    last_activity: Instant,
    lease: Duration,
    abort_at: Option<Instant>,
    pub(super) abort: Option<AbortHandle>,
    steam_guard: mpsc::Sender<Sensitive<String>>,
}

/// The last command queued for a server; the next one waits for it.
#[derive(Debug)]
struct Tail {
    seq: u64,
    done: CancellationToken,
}

#[derive(Debug, Default)]
pub(super) struct Table {
    pub(super) commands: HashMap<Uuid, Entry>,
    tails: HashMap<Uuid, Tail>,
    next_seq: u64,
}

/// State shared by the executor, the supervisor and handler contexts.
pub(crate) struct Shared {
    pub(crate) state: StateStore,
    pub(crate) outbox: OutboxWriter,
    pub(super) link: Arc<dyn Link>,
    pub(super) config: ExecConfig,
    registry: HandlerRegistry,
    permits: Arc<Semaphore>,
    table: Mutex<Table>,
    /// While set, commands that need an execution slot wait before they start.
    draining: watch::Sender<bool>,
    /// Signaled whenever a command is retired.
    retired: Notify,
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shared").finish_non_exhaustive()
    }
}

impl Shared {
    pub(super) fn table(&self) -> MutexGuard<'_, Table> {
        self.table.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Reset the watchdog of `id`.
    pub(crate) fn touch(&self, id: Uuid) {
        if let Some(entry) = self.table().commands.get_mut(&id) {
            entry.last_activity = Instant::now();
        }
    }

    fn mark_started(&self, id: Uuid) {
        if let Some(entry) = self.table().commands.get_mut(&id) {
            entry.started = true;
            entry.last_activity = Instant::now();
        }
    }

    /// List every accepted command in the heartbeat, waiting ones included: Woven holds them,
    /// so their leases must not lapse.
    pub(super) fn publish_running(&self) {
        let mut ids: Vec<Uuid> = self.table().commands.keys().copied().collect();
        ids.sort_unstable();
        self.link.set_running(ids);
    }

    /// Ask `id` to stop for `reason`; its task is aborted if it has not returned after the
    /// cancel grace. Returns the token that fires once it has finished.
    pub(super) fn stop_command(&self, id: Uuid, reason: EndReason) -> Option<CancellationToken> {
        let mut table = self.table();
        let entry = table.commands.get_mut(&id)?;
        if entry.end.is_none() {
            entry.end = Some(reason);
        }
        entry.cancel.cancel();
        entry
            .abort_at
            .get_or_insert(Instant::now() + self.config.cancel_grace);
        Some(entry.done.clone())
    }

    /// Fail stalled commands and abort the ones past their grace.
    pub(super) fn watchdog(&self, now: Instant) {
        let mut stalled = Vec::new();
        {
            let mut table = self.table();
            for (id, entry) in &mut table.commands {
                if entry.started
                    && entry.end.is_none()
                    && now.duration_since(entry.last_activity) > entry.lease
                {
                    stalled.push((*id, entry.kind));
                }
                if entry.abort_at.is_some_and(|at| now >= at)
                    && let Some(abort) = &entry.abort
                {
                    abort.abort();
                }
            }
        }
        for (id, kind) in stalled {
            tracing::warn!(command = %id, kind, "no progress within the lease; stopping the command");
            self.stop_command(id, EndReason::Stalled);
        }
    }

    /// Remove a finished command, release the next command of its server and update the
    /// heartbeat list.
    pub(super) fn retire(&self, id: Uuid) -> Option<Entry> {
        let entry = {
            let mut table = self.table();
            let entry = table.commands.remove(&id);
            if let Some((server, seq)) = entry.as_ref().and_then(|e| e.server_tail)
                && table.tails.get(&server).is_some_and(|t| t.seq == seq)
            {
                table.tails.remove(&server);
            }
            entry
        };
        if let Some(entry) = &entry {
            entry.done.cancel();
        }
        self.retired.notify_waiters();
        self.publish_running();
        entry
    }

    /// Whether a command other than `except` that needs an execution slot is running.
    fn others_running(&self, except: Uuid) -> bool {
        self.table()
            .commands
            .iter()
            .any(|(id, e)| *id != except && e.started && !e.bypass)
    }

    /// Hold new commands that need an execution slot, then wait until every other running
    /// one has finished, for at most `timeout`. Bypass kinds (kills, cancels, console input)
    /// keep running. On timeout the hold is lifted again and `false` is returned.
    pub(super) async fn drain(&self, except: Uuid, timeout: Duration) -> bool {
        self.draining.send_replace(true);
        let deadline = Instant::now() + timeout;
        loop {
            let retired = self.retired.notified();
            if !self.others_running(except) {
                return true;
            }
            if tokio::time::timeout_at(deadline, retired).await.is_err() {
                if self.others_running(except) {
                    self.draining.send_replace(false);
                    return false;
                }
                return true;
            }
        }
    }

    /// Let held commands start.
    pub(super) fn end_drain(&self) {
        self.draining.send_replace(false);
    }

    /// Wait while a drain holds new commands.
    async fn wait_for_drain(&self) {
        let mut draining = self.draining.subscribe();
        let _ = draining.wait_for(|on| !*on).await;
    }

    /// Journal and queue the result of `id`. A result that breaks a protocol limit is
    /// replaced by an `invalid_result` failure, so the command still gets exactly one result.
    pub(super) async fn record_result(&self, mut result: CommandResult) {
        if let Err(reason) = encodable(&result) {
            tracing::error!(command = %result.command_id, %reason, "a handler produced an invalid result");
            result.outcome = CommandError::new(
                codes::INVALID_RESULT,
                "the command's result breaks a protocol limit",
            )
            .into_outcome();
            result.data = None;
        }
        let status = match result.outcome {
            Outcome::Succeeded => JournalStatus::Succeeded,
            Outcome::Failed { .. } => JournalStatus::Failed,
            Outcome::Canceled => JournalStatus::Canceled,
        };
        let id = result.command_id.to_string();
        let json = match serde_json::to_string(&result) {
            Ok(json) => json,
            Err(error) => {
                tracing::error!(%error, command = %id, "cannot serialize a result");
                return;
            }
        };
        if let Err(error) = self
            .state
            .journal
            .finish(&id, status, &json, unix_now())
            .await
        {
            tracing::error!(%error, command = %id, "cannot journal a result");
        }
        if let Err(error) = self.outbox.push_result(&result).await {
            tracing::error!(%error, command = %id, "cannot queue a result");
        }
    }
}

/// Whether `result` fits in a frame and passes validation.
fn encodable(result: &CommandResult) -> Result<(), String> {
    Envelope {
        v: PROTOCOL_VERSION,
        id: Uuid::nil(),
        correlation_id: None,
        seq: 1,
        sent_at: 0,
        body: Body::Result(result.clone()),
    }
    .encode()
    .map(|_| ())
    .map_err(|e| e.to_string())
}

fn failed(command_id: Uuid, error: CommandError) -> CommandResult {
    CommandResult {
        command_id,
        outcome: error.into_outcome(),
        data: None,
    }
}

/// Accepts commands and schedules them on the supervisor. Cheap to clone.
#[derive(Debug, Clone)]
pub struct Executor {
    shared: Arc<Shared>,
    supervisor: Arc<SupervisorHandle>,
}

impl Executor {
    /// Start the executor and its supervisor; they run until `stop` is canceled.
    pub fn start(
        state: StateStore,
        registry: HandlerRegistry,
        link: Arc<dyn Link>,
        outbox: OutboxWriter,
        config: ExecConfig,
        stop: CancellationToken,
    ) -> Self {
        let permits = Arc::new(Semaphore::new(config.max_parallel_commands.max(1)));
        let shared = Arc::new(Shared {
            state,
            outbox,
            link,
            config,
            registry,
            permits,
            table: Mutex::new(Table::default()),
            draining: watch::channel(false).0,
            retired: Notify::new(),
        });
        let supervisor = Arc::new(Supervisor::start(Arc::clone(&shared), stop));
        Self { shared, supervisor }
    }

    /// Answer every command that was open when Woven last stopped with `woven_restarted`,
    /// except `woven_update`, which the server settles from the next `hello`; queue journal
    /// results missing from the outbox; prune old journal rows.
    pub async fn recover(&self) -> Result<(), StateError> {
        let state = &self.shared.state;
        for entry in state.journal.in_flight().await? {
            if entry.kind == "woven_update" {
                continue;
            }
            let Ok(command_id) = Uuid::parse_str(&entry.command_id) else {
                tracing::warn!(command = %entry.command_id, "skipping a journal row with a malformed id");
                continue;
            };
            tracing::info!(command = %command_id, kind = %entry.kind, "reporting a command interrupted by a restart");
            self.shared
                .record_result(failed(
                    command_id,
                    CommandError::new(
                        codes::WOVEN_RESTARTED,
                        "Woven restarted while the command was running",
                    ),
                ))
                .await;
        }
        let requeued = requeue_unacknowledged(state, &self.shared.outbox).await?;
        if requeued > 0 {
            tracing::info!(requeued, "queued journal results missing from the outbox");
        }
        state.journal.prune(unix_now()).await?;
        Ok(())
    }

    /// Ids of the commands accepted and not finished.
    pub fn running(&self) -> Vec<Uuid> {
        let mut ids: Vec<Uuid> = self.shared.table().commands.keys().copied().collect();
        ids.sort_unstable();
        ids
    }

    /// Handle a `command` frame `frame_id`.
    pub async fn accept(&self, frame_id: Uuid, command: Command) {
        let id = command.command_id;
        let kind_name = command.kind.name();
        let received = match self
            .shared
            .state
            .journal
            .begin(&id.to_string(), kind_name, unix_now())
            .await
        {
            Ok(received) => received,
            Err(error) => {
                // Without a journal row the command is not acknowledged; the server's lease
                // lapses and it tries again.
                tracing::error!(%error, command = %id, "cannot journal a command");
                return;
            }
        };
        let repeat = match received {
            Received::New => Repeat::Run,
            Received::Repeat(entry) => self.repeat(id, &entry).await,
        };
        if repeat != Repeat::Answered {
            self.ack(frame_id, id);
        }
        if repeat == Repeat::Run {
            self.schedule(command).await;
        }
    }

    /// Handle a repeated id.
    async fn repeat(&self, id: Uuid, entry: &crate::state::JournalEntry) -> Repeat {
        if !entry.status.is_terminal() {
            tracing::debug!(command = %id, "repeated command is still open; acknowledging again");
            return Repeat::Open;
        }
        let stored = entry
            .result_json
            .as_deref()
            .and_then(|json| serde_json::from_str::<CommandResult>(json).ok());
        let restarted = stored.as_ref().is_some_and(|r| {
            matches!(&r.outcome, Outcome::Failed { code, .. } if code == codes::WOVEN_RESTARTED)
        });
        if restarted {
            match self.shared.state.journal.reopen(&id.to_string()).await {
                Ok(_) => {
                    tracing::info!(command = %id, "running a command again after a restart");
                    return Repeat::Run;
                }
                Err(error) => tracing::error!(%error, command = %id, "cannot reopen a command"),
            }
        }
        if let Some(result) = stored {
            tracing::debug!(command = %id, "repeated command already finished; sending its result again");
            if let Err(error) = self.shared.outbox.push_result(&result).await {
                tracing::error!(%error, command = %id, "cannot queue a stored result");
            }
        }
        Repeat::Answered
    }

    /// Send `ack` without holding up the event loop: the connection's event queue and its
    /// writer are the same task.
    fn ack(&self, frame_id: Uuid, command_id: Uuid) {
        let link = Arc::clone(&self.shared.link);
        tokio::spawn(async move {
            let _ = link
                .send(Body::Ack(Ack { command_id }), Some(frame_id))
                .await;
        });
    }

    async fn schedule(&self, command: Command) {
        let id = command.command_id;
        let Command {
            kind,
            attempt,
            lease_secs,
            ..
        } = command;
        if let CommandKind::SteamGuardCode {
            command_id: target,
            code,
        } = kind
        {
            let result = match self.relay_steam_guard(target, code) {
                Ok(()) => CommandResult {
                    command_id: id,
                    outcome: Outcome::Succeeded,
                    data: None,
                },
                Err(error) => failed(id, error),
            };
            self.shared.record_result(result).await;
            return;
        }
        if let Some(server) = kind.server_id()
            && needs_known_server(&kind)
        {
            match self.shared.state.servers.get(&server.to_string()).await {
                Ok(Some(_)) => {}
                Ok(None) => {
                    let error = CommandError::new(
                        codes::UNKNOWN_SERVER,
                        format!("server {server} is not managed by this host"),
                    );
                    self.shared.record_result(failed(id, error)).await;
                    return;
                }
                Err(error) => {
                    self.shared
                        .record_result(failed(id, CommandError::state(&error)))
                        .await;
                    return;
                }
            }
        }
        let work = match kind {
            CommandKind::Cancel { command_id: target } => Work::Cancel(target),
            kind => {
                let Some(handler) = self.shared.registry.get(kind.name()) else {
                    let error = CommandError::new(
                        codes::UNSUPPORTED_COMMAND,
                        format!("this Woven cannot run {} commands", kind.name()),
                    );
                    self.shared.record_result(failed(id, error)).await;
                    return;
                };
                Work::Handler(handler, kind)
            }
        };
        self.spawn(
            id,
            attempt,
            Duration::from_secs(u64::from(lease_secs)),
            work,
        );
    }

    fn relay_steam_guard(&self, target: Uuid, code: Sensitive<String>) -> Result<(), CommandError> {
        let sender = self
            .shared
            .table()
            .commands
            .get(&target)
            .filter(|e| e.end.is_none())
            .map(|e| e.steam_guard.clone());
        let Some(sender) = sender else {
            return Err(CommandError::new(
                codes::TARGET_NOT_RUNNING,
                "the command waiting for the code is not running on this host",
            ));
        };
        sender.try_send(code).map_err(|_| {
            CommandError::new(
                codes::TARGET_NOT_RUNNING,
                "the command is not taking Steam Guard codes",
            )
        })
    }

    fn spawn(&self, id: Uuid, attempt: u32, lease: Duration, work: Work) {
        let schedule = match &work {
            Work::Cancel(_) => Schedule::Bypass,
            Work::Handler(_, kind) => Schedule::of(kind),
        };
        let kind = match &work {
            Work::Cancel(_) => "cancel",
            Work::Handler(_, kind) => kind.name(),
        };
        let server = match &work {
            Work::Handler(_, kind) if schedule == Schedule::Mutating => kind.server_id(),
            _ => None,
        };
        let cancel = CancellationToken::new();
        let done = CancellationToken::new();
        let (steam_tx, steam_rx) = mpsc::channel(STEAM_GUARD_QUEUE);
        let previous = {
            let mut table = self.shared.table();
            let mut previous = None;
            let mut server_tail = None;
            if let Some(server) = server {
                table.next_seq += 1;
                let seq = table.next_seq;
                previous = table
                    .tails
                    .insert(
                        server,
                        Tail {
                            seq,
                            done: done.clone(),
                        },
                    )
                    .map(|t| t.done);
                server_tail = Some((server, seq));
            }
            table.commands.insert(
                id,
                Entry {
                    kind,
                    bypass: schedule == Schedule::Bypass,
                    server_tail,
                    cancel: cancel.clone(),
                    done,
                    end: None,
                    started: false,
                    last_activity: Instant::now(),
                    lease,
                    abort_at: None,
                    abort: None,
                    steam_guard: steam_tx,
                },
            );
            previous
        };
        self.shared.publish_running();

        let shared = Arc::clone(&self.shared);
        let slot = (schedule != Schedule::Bypass).then(|| Arc::clone(&self.shared.permits));
        let slot_held = slot.is_some();
        let future = async move {
            if let Some(previous) = previous {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => return Err(CommandError::canceled()),
                    () = previous.cancelled() => {}
                }
            }
            let _permit = match slot {
                Some(permits) => tokio::select! {
                    biased;
                    () = cancel.cancelled() => return Err(CommandError::canceled()),
                    permit = permits.acquire_owned() => permit.ok(),
                },
                None => None,
            };
            if slot_held {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => return Err(CommandError::canceled()),
                    () = shared.wait_for_drain() => {}
                }
            }
            if cancel.is_cancelled() {
                return Err(CommandError::canceled());
            }
            shared.mark_started(id);
            if let Err(error) = shared.state.journal.start_attempt(&id.to_string()).await {
                return Err(CommandError::state(&error));
            }
            match work {
                Work::Cancel(target) => cancel_target(&shared, target).await,
                Work::Handler(handler, kind) => {
                    let ctx = CommandContext {
                        command_id: id,
                        attempt,
                        cancel,
                        shared: Arc::clone(&shared),
                        steam_guard: tokio::sync::Mutex::new(steam_rx),
                        hold: super::handlers::Hold::default(),
                    };
                    handler.run(ctx, kind).await
                }
            }
        };
        self.supervisor.spawn(id, Box::pin(future));
    }

    /// Stop the supervisor and abort every running command, leaving their journal rows open.
    pub async fn shutdown(&self) {
        self.supervisor.shutdown().await;
    }
}

/// What to do with a received command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Repeat {
    /// Acknowledge and run it.
    Run,
    /// It is still open here; acknowledge again.
    Open,
    /// It finished; its stored result was queued again.
    Answered,
}

/// What a scheduled command runs.
enum Work {
    Handler(Arc<dyn super::Handler>, CommandKind),
    Cancel(Uuid),
}

/// Stop `target` and wait until it has finished; a target that is unknown or already finished
/// is ignored.
async fn cancel_target(shared: &Shared, target: Uuid) -> HandlerResult {
    if let Some(done) = shared.stop_command(target, EndReason::Canceled) {
        let wait = shared.config.cancel_grace + CANCEL_WAIT_SLACK;
        if tokio::time::timeout(wait, done.cancelled()).await.is_err() {
            tracing::warn!(command = %target, "a canceled command did not end in time");
        }
    }
    Ok(None)
}
