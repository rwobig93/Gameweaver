//! The tasks commands run in, and what becomes of them.
//!
//! Every command runs in a task of one `JoinSet`. Its join result decides the outcome, so no
//! command is lost silently:
//!
//! - the handler returned: `succeeded` with its data, or `failed` with its code;
//! - the handler returned [`CommandError::cancelled`]: `cancelled`, or `failed`
//!   `command_stalled` when the watchdog stopped it;
//! - the task panicked: `failed` `woven_task_crashed`;
//! - the task was aborted after the cancel grace: `cancelled` or `command_stalled`, as above.
//!
//! The watchdog stops a started command that reported no progress for longer than its lease,
//! and aborts any stopped command whose handler has not returned within the grace. On
//! shutdown the set is dropped, which aborts every task without recording an outcome; their
//! journal rows stay open and the next start reports them as `woven_restarted`.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use gw_protocol::event::{CommandResult, Outcome};
use tokio::sync::{Mutex, mpsc};
use tokio::task::{JoinError, JoinHandle, JoinSet};
use tokio::time::{Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::executor::{EndReason, Shared};
use super::handlers::HandlerResult;
use super::{CommandError, codes};
use crate::state::unix_now;

/// How often finished journal rows past their retention are deleted.
const PRUNE_EVERY: Duration = Duration::from_hours(1);

/// A command task to start.
pub(super) struct Spawn {
    command_id: Uuid,
    future: BoxFuture<'static, HandlerResult>,
}

/// Starts command tasks on the supervisor.
#[derive(Debug)]
pub(super) struct SupervisorHandle {
    tx: mpsc::UnboundedSender<Spawn>,
    stop: CancellationToken,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl SupervisorHandle {
    /// Run `future` as the task of command `command_id`.
    pub(super) fn spawn(&self, command_id: Uuid, future: BoxFuture<'static, HandlerResult>) {
        if self.tx.send(Spawn { command_id, future }).is_err() {
            tracing::warn!(command = %command_id, "the supervisor has stopped; the command stays open");
        }
    }

    /// Stop the supervisor and abort every task.
    pub(super) async fn shutdown(&self) {
        self.stop.cancel();
        if let Some(task) = self.task.lock().await.take()
            && let Err(error) = task.await
        {
            tracing::error!(%error, "the command supervisor failed");
        }
    }
}

/// Owns the command tasks.
pub(super) struct Supervisor {
    shared: Arc<Shared>,
    rx: mpsc::UnboundedReceiver<Spawn>,
    stop: CancellationToken,
    tasks: JoinSet<HandlerResult>,
    ids: HashMap<tokio::task::Id, Uuid>,
}

impl Supervisor {
    /// Start supervising; runs until `stop` is cancelled.
    pub(super) fn start(shared: Arc<Shared>, stop: CancellationToken) -> SupervisorHandle {
        let (tx, rx) = mpsc::unbounded_channel();
        let supervisor = Self {
            shared,
            rx,
            stop: stop.clone(),
            tasks: JoinSet::new(),
            ids: HashMap::new(),
        };
        SupervisorHandle {
            tx,
            stop,
            task: Mutex::new(Some(tokio::spawn(supervisor.run()))),
        }
    }

    async fn run(mut self) {
        let mut watchdog = tokio::time::interval(self.shared.config.watchdog_tick);
        watchdog.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut prune = tokio::time::interval_at(Instant::now() + PRUNE_EVERY, PRUNE_EVERY);
        prune.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                () = self.stop.cancelled() => break,
                Some(spawn) = self.rx.recv() => self.start_task(spawn),
                Some(joined) = self.tasks.join_next_with_id(), if !self.tasks.is_empty() => {
                    match joined {
                        Ok((task, result)) => self.finish(task, Ok(result)).await,
                        Err(error) => self.finish(error.id(), Err(error)).await,
                    }
                }
                _ = watchdog.tick() => self.shared.watchdog(Instant::now()),
                _ = prune.tick() => {
                    if let Err(error) = self.shared.state.journal.prune(unix_now()).await {
                        tracing::warn!(%error, "cannot prune the command journal");
                    }
                }
            }
        }
        self.tasks.abort_all();
        while self.tasks.join_next().await.is_some() {}
    }

    fn start_task(&mut self, spawn: Spawn) {
        let handle = self.tasks.spawn(spawn.future);
        self.ids.insert(handle.id(), spawn.command_id);
        if let Some(entry) = self.shared.table().commands.get_mut(&spawn.command_id) {
            entry.abort = Some(handle);
        }
    }

    async fn finish(&mut self, task: tokio::task::Id, joined: Result<HandlerResult, JoinError>) {
        let Some(command_id) = self.ids.remove(&task) else {
            return;
        };
        let end = self
            .shared
            .table()
            .commands
            .get(&command_id)
            .and_then(|e| e.end);
        let stalled = || {
            CommandError::new(
                codes::COMMAND_STALLED,
                "the command reported no progress within its lease",
            )
            .into_outcome()
        };
        let crashed =
            |message: &str| CommandError::new(codes::WOVEN_TASK_CRASHED, message).into_outcome();
        let (outcome, data) = match joined {
            Ok(Ok(data)) => (Outcome::Succeeded, data),
            Ok(Err(error)) if error.is_cancelled() => match end {
                Some(EndReason::Stalled) => (stalled(), None),
                _ => (Outcome::Cancelled, None),
            },
            Ok(Err(error)) => (error.into_outcome(), None),
            Err(error) if error.is_panic() => {
                // The panic payload is not logged: it may quote command data.
                tracing::error!(command = %command_id, "a command task panicked");
                (crashed("the command's task panicked"), None)
            }
            Err(_) => match end {
                Some(EndReason::Cancelled) => (Outcome::Cancelled, None),
                Some(EndReason::Stalled) => (stalled(), None),
                None => (crashed("the command's task ended without an outcome"), None),
            },
        };
        self.shared
            .record_result(CommandResult {
                command_id,
                outcome,
                data,
            })
            .await;
        self.shared.retire(command_id);
    }
}
