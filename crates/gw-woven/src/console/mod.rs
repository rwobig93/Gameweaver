//! Game server consoles: output capture for the server ([`capture`]), console input through
//! the shim's stdin and RCON commands ([`rcon`]).
//!
//! [`Console`] bundles what the command handlers (`console_input`, `rcon_command`, in
//! `exec::handlers::console`) and the capture pipeline need; the native runtime builds it at
//! start (`runtime::boot`) and Woven registers its handlers once the executor exists.

pub mod capture;
pub mod rcon;

use std::fmt;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use tokio::sync::broadcast;
use uuid::Uuid;

use self::capture::{CaptureConfig, CaptureSink, CaptureTask, ConsoleCapture, OutboxTarget};
use self::rcon::{LaunchValueTargets, RconClient};
use crate::exec::OutboxWriter;
use crate::exec::handlers::HandlerRegistry;
use crate::runtime::ipc_server::{IpcError, IpcHandle};
use crate::runtime::launch::LaunchValueSource;
use crate::runtime::native::RconStop;
use crate::runtime::state::Observed;
use crate::runtime::supervisor::ConsoleFeed;
use crate::state::StateStore;

/// Why a console line did not reach the game.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StdinError {
    /// No shim of the server is connected, so the game is not running under Woven.
    #[error("the server is not running")]
    NotRunning,
    /// The shim's input queue stayed full.
    #[error("the game is not reading its console input")]
    Busy,
    /// The line cannot be sent.
    #[error("{0}")]
    Invalid(&'static str),
}

/// Writes console lines to a game's stdin through its shim.
pub trait StdinLink: fmt::Debug + Send + Sync + 'static {
    /// Writes `line` to the stdin of `server_id`'s game.
    fn send_stdin<'a>(
        &'a self,
        server_id: Uuid,
        line: &'a str,
    ) -> BoxFuture<'a, Result<(), StdinError>>;
}

impl StdinLink for IpcHandle {
    fn send_stdin<'a>(
        &'a self,
        server_id: Uuid,
        line: &'a str,
    ) -> BoxFuture<'a, Result<(), StdinError>> {
        Box::pin(async move {
            Self::send_stdin(self, server_id, line)
                .await
                .map_err(|error| match error {
                    IpcError::NotAttached(_) => StdinError::NotRunning,
                    IpcError::Busy(_) => StdinError::Busy,
                    IpcError::InvalidInput(reason) => StdinError::Invalid(reason),
                    _ => StdinError::Invalid("the line cannot be sent"),
                })
        })
    }
}

/// The console parts of a running native runtime.
#[derive(Debug, Clone)]
pub struct Console {
    stdin: Arc<dyn StdinLink>,
    rcon: Arc<RconClient>,
    target: Arc<OutboxTarget>,
}

impl Console {
    /// The console of the native runtime: capture reads `feed` (subscribe before shims can
    /// attach) and writes to `state`'s outbox, input goes through `link`, RCON finds ports
    /// and passwords through `values`. Run the returned task until the endpoint stops.
    pub fn start(
        state: &StateStore,
        link: IpcHandle,
        observed: Observed,
        values: Arc<dyn LaunchValueSource>,
        feed: broadcast::Receiver<ConsoleFeed>,
    ) -> (Self, CaptureTask) {
        let target = Arc::new(OutboxTarget::new(state));
        let capture = ConsoleCapture::new(
            Arc::clone(&target) as Arc<dyn CaptureSink>,
            Arc::new(link.clone()),
            Arc::new(observed),
            Some(state.clone()),
            CaptureConfig::default(),
        );
        let task = capture.spawn(feed);
        let rcon = Arc::new(RconClient::new(Arc::new(LaunchValueTargets::new(
            state.clone(),
            values,
        ))));
        (Self::new(Arc::new(link), rcon, target), task)
    }

    /// The RCON client as the runtime's RCON stop.
    pub fn rcon_stop(&self) -> Arc<dyn RconStop> {
        Arc::clone(&self.rcon) as Arc<dyn RconStop>
    }

    /// Console input through `stdin`, RCON through `rcon`, capture writing to `target`.
    pub fn new(
        stdin: Arc<dyn StdinLink>,
        rcon: Arc<RconClient>,
        target: Arc<OutboxTarget>,
    ) -> Self {
        Self {
            stdin,
            rcon,
            target,
        }
    }

    /// Console input of running servers, for features that send their own commands.
    pub fn stdin(&self) -> Arc<dyn StdinLink> {
        Arc::clone(&self.stdin)
    }

    /// Registers `console_input` and `rcon_command`.
    pub fn register(&self, registry: &mut HandlerRegistry) {
        crate::exec::handlers::console::register(
            registry,
            Arc::clone(&self.stdin),
            Arc::clone(&self.rcon),
        );
    }

    /// Captured output goes through the executor's outbox writer from now on.
    pub fn attach_outbox(&self, writer: OutboxWriter) {
        self.target.attach(writer);
    }
}
