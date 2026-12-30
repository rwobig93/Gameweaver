//! Command execution: receiving commands from the server, running them under supervision and
//! delivering their results through the durable outbox.
//!
//! - [`executor`] journals each command (deduplicating on its id), answers `ack`, routes it
//!   to a handler and applies the concurrency rules: a global limit and one command at a time
//!   per server for mutating kinds.
//! - [`supervisor_tasks`] owns the tasks: a panic or an aborted task becomes a `failed`
//!   result, a watchdog ends commands that stop reporting progress, and every outcome is
//!   journaled and queued in the outbox.
//! - [`outbox_pump`] sends the outbox in order while a session is up and deletes rows only
//!   once the server receipted them.
//! - [`handlers`] is the registry of command handlers.
//!
//! [`Exec`] wires them to the connection's [`SessionEvent`]s.

pub mod executor;
pub mod handlers;
pub mod outbox_pump;
pub mod supervisor_tasks;

use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use gw_protocol::envelope::Body;
use gw_protocol::event::{Outcome, ResultData};
use gw_protocol::limits::{self, MAX_MESSAGE_BYTES};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::config::WovenConfig;
use crate::conn::client::{Delivery, FrameSender, SendError, SessionEvent};
use crate::runtime::RuntimeError;
use crate::state::{StateError, StateStore};

pub use executor::Executor;
pub use handlers::{CommandContext, Handler, HandlerRegistry, HandlerResult, Hold};
pub use outbox_pump::{OutboxPump, OutboxWriter};

/// Stable failure codes Woven reports in `failed` results.
pub mod codes {
    /// The command was running when Woven stopped; the server decides whether to retry it.
    pub const WOVEN_RESTARTED: &str = "woven_restarted";
    /// The command's task panicked or ended without an outcome.
    pub const WOVEN_TASK_CRASHED: &str = "woven_task_crashed";
    /// The command reported no progress for longer than its lease.
    pub const COMMAND_STALLED: &str = "command_stalled";
    /// The command names a server this host does not manage.
    pub const UNKNOWN_SERVER: &str = "unknown_server";
    /// No handler is registered for the command's kind on this Woven.
    pub const UNSUPPORTED_COMMAND: &str = "unsupported_command";
    /// The handler's result broke a protocol limit and was replaced by this failure.
    pub const INVALID_RESULT: &str = "invalid_result";
    /// A Steam Guard code named a command that is not running.
    pub const TARGET_NOT_RUNNING: &str = "target_not_running";
    /// Woven's local state could not be read or written.
    pub const STATE_ERROR: &str = "woven_state_error";
    /// Marks a handler that stopped because it was canceled; reported as `canceled`.
    pub const CANCELED: &str = "canceled";
    /// The game server runtime could not start, stop or kill the server.
    pub const RUNTIME_FAILED: &str = "runtime_failed";
    /// A file is missing that only the start of a person makes, so nothing was done.
    pub const FIRST_START_NEEDED: &str = "first_start_needed";
}

/// Why a handler did not finish its work. Every error becomes a `failed` result with a stable
/// code and a human message, except [`CommandError::canceled`], which becomes `canceled`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{code}: {message}")]
pub struct CommandError {
    /// Stable machine-readable code.
    pub code: String,
    /// Human-readable detail; never put secrets in it.
    pub message: String,
}

impl CommandError {
    /// An error with `code` and `message`.
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }

    /// The handler stopped because its command was canceled.
    pub fn canceled() -> Self {
        Self::new(codes::CANCELED, "the command was canceled")
    }

    /// Whether this is [`CommandError::canceled`].
    pub fn is_canceled(&self) -> bool {
        self.code == codes::CANCELED
    }

    /// Local state failed while the command ran.
    pub fn state(error: &StateError) -> Self {
        Self::new(
            codes::STATE_ERROR,
            format!("Woven's local state failed: {error}"),
        )
    }

    /// The `failed` outcome, with the code and message cut to protocol limits.
    pub fn into_outcome(self) -> Outcome {
        let code = if limits::name("code", &self.code).is_ok() {
            self.code
        } else {
            "handler_error".to_owned()
        };
        Outcome::Failed {
            code,
            message: truncate(self.message, MAX_MESSAGE_BYTES),
        }
    }
}

impl From<RuntimeError> for CommandError {
    fn from(error: RuntimeError) -> Self {
        match error {
            RuntimeError::State(error) => Self::state(&error),
            RuntimeError::Failed(message) => Self::new(codes::RUNTIME_FAILED, message),
            RuntimeError::FirstStartNeeded(_) => {
                Self::new(codes::FIRST_START_NEEDED, error.to_string())
            }
            RuntimeError::Canceled => Self::canceled(),
        }
    }
}

/// Cut `text` to at most `max` bytes on a character boundary.
fn truncate(mut text: String, max: usize) -> String {
    if text.len() > max {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

/// The data a handler returns on success.
pub type Data = ResultData;

/// Where the executor sends frames and publishes its running commands; the connection's
/// [`FrameSender`] in production, a recorder in tests.
pub trait Link: Send + Sync + 'static {
    /// Write `body` on the current session, answering frame `correlation_id` when set.
    fn send(
        &self,
        body: Body,
        correlation_id: Option<Uuid>,
    ) -> BoxFuture<'_, Result<Delivery, SendError>>;

    /// Set the command ids the next heartbeats list.
    fn set_running(&self, ids: Vec<Uuid>);
}

impl Link for FrameSender {
    fn send(
        &self,
        body: Body,
        correlation_id: Option<Uuid>,
    ) -> BoxFuture<'_, Result<Delivery, SendError>> {
        Box::pin(async move {
            match correlation_id {
                Some(id) => self.send_reply(id, body).await,
                None => FrameSender::send(self, body).await,
            }
        })
    }

    fn set_running(&self, ids: Vec<Uuid>) {
        FrameSender::set_running(self, ids);
    }
}

/// Timing and limits of execution and delivery.
#[derive(Debug, Clone)]
pub struct ExecConfig {
    /// Commands that may hold an execution slot at once; bypass kinds need none.
    pub max_parallel_commands: usize,
    /// How long a canceled or stalled handler may take to return before its task is
    /// aborted.
    pub cancel_grace: Duration,
    /// How often the watchdog checks running commands.
    pub watchdog_tick: Duration,
    /// How long the oldest frame sent may wait for the server's `receipt` before the
    /// outbox is sent again from that row on.
    pub resend_after: Duration,
    /// Outbox rows sent and not yet receipted at most; the pump waits for receipts beyond.
    pub max_in_flight: usize,
    /// First wait after a `busy` answer.
    pub busy_backoff_base: Duration,
    /// Longest wait after repeated `busy` answers.
    pub busy_backoff_cap: Duration,
    /// Outbox rows read per batch.
    pub batch: i64,
}

/// Default wait for a `receipt` before the outbox is sent again. The server receipts a frame
/// as soon as it stored it; with at most [`MAX_IN_FLIGHT`] frames outstanding, a receipt
/// missing this long was lost or withheld (the server could not store the frame).
pub const RESEND_AFTER: Duration = Duration::from_secs(30);
/// Default limit of frames waiting for a receipt; well below the server's per-handler
/// queue of 1024 frames, so a backlog replay never fills it.
pub const MAX_IN_FLIGHT: usize = 256;

impl Default for ExecConfig {
    fn default() -> Self {
        Self {
            max_parallel_commands: 4,
            cancel_grace: Duration::from_secs(10),
            watchdog_tick: Duration::from_secs(1),
            resend_after: RESEND_AFTER,
            max_in_flight: MAX_IN_FLIGHT,
            busy_backoff_base: Duration::from_secs(1),
            busy_backoff_cap: Duration::from_mins(1),
            batch: 32,
        }
    }
}

impl ExecConfig {
    /// The defaults with the limits from `woven.toml`.
    pub fn from_config(config: &WovenConfig) -> Self {
        Self {
            max_parallel_commands: usize::try_from(config.limits.max_parallel_commands)
                .unwrap_or(1)
                .max(1),
            ..Self::default()
        }
    }
}

/// Execution and delivery, attached to one connection.
pub struct Exec {
    executor: Executor,
    pump: OutboxPump,
    outbox: OutboxWriter,
}

impl std::fmt::Debug for Exec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Exec").finish_non_exhaustive()
    }
}

impl Exec {
    /// Recover from the last run (answer commands that were running with `woven_restarted`,
    /// requeue results missing from the outbox, prune the journal), then start the executor
    /// and the outbox pump. They run until `stop` is canceled or [`Exec::shutdown`].
    pub async fn start(
        state: StateStore,
        registry: HandlerRegistry,
        link: Arc<dyn Link>,
        config: ExecConfig,
        stop: &CancellationToken,
    ) -> Result<Self, StateError> {
        let stop = stop.child_token();
        let outbox = OutboxWriter::new(state.outbox.clone());
        let pump = OutboxPump::start(
            state.clone(),
            outbox.clone(),
            Arc::clone(&link),
            config.clone(),
            stop.clone(),
        );
        let executor = Executor::start(state, registry, link, outbox.clone(), config, stop);
        if let Err(error) = executor.recover().await {
            executor.shutdown().await;
            pump.shutdown().await;
            return Err(error);
        }
        Ok(Self {
            executor,
            pump,
            outbox,
        })
    }

    /// Feed one connection event: commands go to the executor, the rest to the pump.
    pub async fn on_event(&self, event: SessionEvent) {
        match event {
            SessionEvent::Frame { session, envelope } => match envelope.body {
                Body::Command(command) => self.executor.accept(envelope.id, command).await,
                Body::Busy(busy) => self.pump.busy(&busy),
                Body::Receipt(receipt) => self.pump.receipt(session, receipt.ids),
                _ => {}
            },
            SessionEvent::Connected(info) => self.pump.connected(info),
            SessionEvent::Disconnected { session, .. } => self.pump.disconnected(session),
        }
    }

    /// Feed `events` until `stop` is canceled or the connection ends, then shut down.
    pub async fn run(self, events: &mut mpsc::Receiver<SessionEvent>, stop: &CancellationToken) {
        loop {
            tokio::select! {
                () = stop.cancelled() => break,
                event = events.recv() => match event {
                    Some(event) => self.on_event(event).await,
                    None => break,
                },
            }
        }
        self.shutdown().await;
    }

    /// The executor, for tests and diagnostics.
    pub fn executor(&self) -> &Executor {
        &self.executor
    }

    /// Queue events and metrics for the server; they are delivered like results.
    pub fn outbox(&self) -> &OutboxWriter {
        &self.outbox
    }

    /// Stop the pump and abort running commands. Their journal rows stay open, so the next
    /// start reports them as `woven_restarted`.
    pub async fn shutdown(self) {
        self.executor.shutdown().await;
        self.pump.shutdown().await;
    }
}

#[cfg(test)]
mod tests;
