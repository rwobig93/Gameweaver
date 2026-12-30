//! The handler registry: which code runs each command kind.
//!
//! A handler gets the typed [`CommandKind`] and a [`CommandContext`] and returns
//! `Ok(data)` or a [`CommandError`]. It must watch [`CommandContext::canceled`] and return
//! [`CommandError::canceled`] promptly when asked to stop, and report progress (or call
//! [`CommandContext::touch`]) at least once per command lease, or the watchdog fails it.
//!
//! `cancel` and `steam_guard_code` are handled by the executor itself. A kind without a
//! handler fails with `unsupported_command`.

pub mod backup;
pub mod config_apply;
pub mod console;
pub mod files;
pub mod install_manual;
pub mod install_steam;
pub mod lifecycle;
pub mod logs;
pub mod mods;
pub mod ports;
pub mod start_profile;
pub mod uninstall;
pub mod woven_update;

use std::any::Any;
use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use gw_protocol::command::{CommandKind, Sensitive};
use gw_protocol::envelope::Body;
use gw_protocol::event::Progress;
use gw_protocol::limits::Validate;
use tokio::sync::{Mutex, mpsc};
use tokio_util::sync::{CancellationToken, WaitForCancellationFuture};
use uuid::Uuid;

use super::executor::Shared;
use super::{CommandError, Data};
use crate::state::{OutboxClass, StateStore};

/// What a handler returns.
pub type HandlerResult = Result<Option<Data>, CommandError>;

/// Runs commands of one kind.
pub trait Handler: Send + Sync + 'static {
    /// Execute `kind` (always of the kind the handler is registered for).
    fn run(&self, ctx: CommandContext, kind: CommandKind) -> BoxFuture<'static, HandlerResult>;
}

/// A handler made from an async closure.
struct FnHandler<F>(F);

impl<F, Fut> Handler for FnHandler<F>
where
    F: Fn(CommandContext, CommandKind) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = HandlerResult> + Send + 'static,
{
    fn run(&self, ctx: CommandContext, kind: CommandKind) -> BoxFuture<'static, HandlerResult> {
        Box::pin((self.0)(ctx, kind))
    }
}

/// Handlers by command kind name (`server_start`, ...).
#[derive(Clone, Default)]
pub struct HandlerRegistry {
    handlers: HashMap<&'static str, Arc<dyn Handler>>,
}

impl std::fmt::Debug for HandlerRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut kinds: Vec<_> = self.handlers.keys().collect();
        kinds.sort();
        f.debug_struct("HandlerRegistry")
            .field("kinds", &kinds)
            .finish()
    }
}

impl HandlerRegistry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Run commands of kind `kind` (the wire tag, as [`CommandKind::name`] returns it) with
    /// `handler`, replacing any earlier registration.
    pub fn register(&mut self, kind: &'static str, handler: Arc<dyn Handler>) -> &mut Self {
        self.handlers.insert(kind, handler);
        self
    }

    /// Like [`HandlerRegistry::register`] with an async closure.
    pub fn register_fn<F, Fut>(&mut self, kind: &'static str, handler: F) -> &mut Self
    where
        F: Fn(CommandContext, CommandKind) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = HandlerResult> + Send + 'static,
    {
        self.register(kind, Arc::new(FnHandler(handler)))
    }

    /// The handler for `kind`.
    pub fn get(&self, kind: &str) -> Option<Arc<dyn Handler>> {
        self.handlers.get(kind).cloned()
    }

    /// Every handler Woven ships. Each feature adds one registration line below; do not
    /// reorder or rewrite the others.
    pub fn builtin() -> Self {
        // Registrations: one line per handler. Handlers that need the game server runtime
        // (`lifecycle`) are registered by Woven once the runtime exists.
        let mut registry = Self::new();
        registry.register(
            "inventory_refresh",
            Arc::new(crate::inventory::RefreshHandler::default()),
        );
        registry.register(
            "config_apply",
            Arc::new(config_apply::ConfigApply::for_games()),
        );
        registry.register("launch_values_set", Arc::new(ports::LaunchValuesSet));
        registry.register("port_status", Arc::new(ports::PortStatus));
        registry
    }
}

/// How often a draining command tells the watchdog it is alive.
const DRAIN_TOUCH: std::time::Duration = std::time::Duration::from_secs(5);

/// Holds new commands while it lives; see [`CommandContext::drain`].
#[derive(Debug)]
pub struct DrainGuard(Arc<Shared>);

impl Drop for DrainGuard {
    fn drop(&mut self) {
        self.0.end_drain();
    }
}

/// What a command keeps from others while it works, such as the lock of its server. It lasts
/// until the last clone is gone, so work that goes on after the command was given up takes one
/// along.
#[derive(Clone, Default)]
pub struct Hold(#[allow(dead_code)] Option<Arc<dyn Any + Send + Sync>>);

impl std::fmt::Debug for Hold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Hold").field(&self.0.is_some()).finish()
    }
}

impl Hold {
    /// Keeps `what` until the last clone is dropped.
    pub fn of(what: impl Any + Send + Sync) -> Self {
        Self(Some(Arc::new(what)))
    }
}

/// What a running handler can use besides its payload.
pub struct CommandContext {
    pub(super) command_id: Uuid,
    pub(super) attempt: u32,
    pub(super) cancel: CancellationToken,
    pub(super) shared: Arc<Shared>,
    pub(super) steam_guard: Mutex<mpsc::Receiver<Sensitive<String>>>,
    pub(super) hold: Hold,
}

impl std::fmt::Debug for CommandContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CommandContext")
            .field("command_id", &self.command_id)
            .field("attempt", &self.attempt)
            .finish_non_exhaustive()
    }
}

impl CommandContext {
    /// The command's id.
    pub fn command_id(&self) -> Uuid {
        self.command_id
    }

    /// The server's delivery attempt, from 1.
    pub fn attempt(&self) -> u32 {
        self.attempt
    }

    /// Resolves when the command is canceled, stalled or Woven stops.
    pub fn canceled(&self) -> WaitForCancellationFuture<'_> {
        self.cancel.cancelled()
    }

    /// Whether the command was asked to stop.
    pub fn is_canceled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// A token that fires when the command is asked to stop, for work in a task of its own.
    pub fn cancel_token(&self) -> CancellationToken {
        self.cancel.clone()
    }

    /// What the command keeps from others. A handler moves a clone into every task that goes on
    /// when the command is given up.
    pub fn hold(&self) -> Hold {
        self.hold.clone()
    }

    /// The same command, keeping `hold`.
    #[must_use]
    pub fn holding(mut self, hold: Hold) -> Self {
        self.hold = hold;
        self
    }

    /// Woven's local state.
    pub fn state(&self) -> &StateStore {
        &self.shared.state
    }

    /// The outbox, for handlers that queue events and metrics of their own.
    pub fn outbox(&self) -> &super::OutboxWriter {
        &self.shared.outbox
    }

    /// Report progress to the server (held in the outbox like results) and reset the
    /// watchdog.
    pub async fn progress(
        &self,
        phase: &str,
        percent: Option<u8>,
        message: &str,
    ) -> Result<(), CommandError> {
        self.touch();
        let progress = Progress {
            command_id: self.command_id,
            phase: phase.to_owned(),
            percent,
            message: message.to_owned(),
        };
        progress
            .validate()
            .map_err(|e| CommandError::new(super::codes::INVALID_RESULT, e.to_string()))?;
        self.shared
            .outbox
            .push(OutboxClass::Event, &Body::Progress(progress))
            .await
            .map_err(|e| CommandError::state(&e))?;
        Ok(())
    }

    /// Reset the watchdog without telling the server; for steps that are alive but have
    /// nothing to report.
    pub fn touch(&self) {
        self.shared.touch(self.command_id);
    }

    /// Stop starting new commands that need an execution slot and wait until every other
    /// running one has finished, for at most `timeout`; bypass kinds keep running. The hold
    /// lasts until the returned guard is dropped. `None` when others still run at the
    /// deadline (the hold is lifted then).
    pub async fn drain(&self, timeout: std::time::Duration) -> Option<DrainGuard> {
        let drain = self.shared.drain(self.command_id, timeout);
        let mut drain = std::pin::pin!(drain);
        loop {
            tokio::select! {
                done = &mut drain => {
                    return done.then(|| DrainGuard(Arc::clone(&self.shared)));
                }
                () = tokio::time::sleep(DRAIN_TOUCH) => self.touch(),
            }
        }
    }

    /// The next Steam Guard code relayed for this command; `None` once the command is
    /// canceled.
    pub async fn steam_guard_code(&self) -> Option<Sensitive<String>> {
        let mut codes = self.steam_guard.lock().await;
        tokio::select! {
            code = codes.recv() => code,
            () = self.cancel.cancelled() => None,
        }
    }
}
