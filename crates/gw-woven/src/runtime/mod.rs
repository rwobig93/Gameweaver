//! The game server runtime seam: how Woven starts, stops, kills, observes and re-attaches to
//! game servers.
//!
//! The native runtime runs each server under `gw-shim`, owned by the OS service manager so
//! game servers outlive Woven (docs/dev/adr/0003). The reconciler and the lifecycle handlers
//! only see the [`Runtime`] trait.
//!
//! Contract every implementation keeps:
//!
//! - It only acts on servers it is handed from validated local state, and never signals a
//!   process whose identity does not match its runtime record.
//! - `start`, `stop` and `kill` are state based: a server already in the target state is a
//!   success without action, so a repeated call never starts a second copy or kills twice.
//! - `start` returns once the server is launched and its runtime record is stored; it does
//!   not wait for readiness.
//! - `status` reports [`ActualState::Crashed`] for a server whose last launch ended without a
//!   stop request, until the next `start`, `stop` or `kill`. A stop requested through the
//!   runtime, the unit or a service shutdown is [`ActualState::Stopped`].
//! - `attach_all` runs once at Woven start, before anything else touches a server.
//! - `orphans` never kills anything.

#[cfg(test)]
pub mod fake;
pub mod ipc_auth;
pub mod ipc_server;
#[cfg(windows)]
mod ipc_windows_ffi;
pub mod isolation;
#[cfg(unix)]
mod isolation_linux;
#[cfg(windows)]
mod isolation_windows;
#[cfg(windows)]
mod isolation_windows_ffi;
pub mod probe;

use std::fmt;
use std::time::Duration;

use futures_util::future::BoxFuture;
use gw_protocol::event::ServerRunState;
use uuid::Uuid;

use crate::state::{ServerRecord, StateError};

/// What the runtime observes of a server's process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActualState {
    /// Launched and not ready yet.
    Starting,
    /// Running.
    Running,
    /// Asked to stop and still running.
    Stopping,
    /// Not running: never started, or stopped on request.
    Stopped,
    /// The last launch ended without a stop request.
    Crashed {
        /// Exit code of the process, when known.
        exit_code: Option<i32>,
    },
}

impl ActualState {
    /// Whether a process of the server is alive.
    pub const fn is_alive(self) -> bool {
        matches!(self, Self::Starting | Self::Running | Self::Stopping)
    }

    /// The state as reported to the server.
    pub const fn run_state(self) -> ServerRunState {
        match self {
            Self::Starting => ServerRunState::Starting,
            Self::Running => ServerRunState::Running,
            Self::Stopping => ServerRunState::Stopping,
            Self::Stopped => ServerRunState::Stopped,
            Self::Crashed { .. } => ServerRunState::Crashed,
        }
    }
}

/// What re-attaching found for one runtime record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachOutcome {
    /// The server kept running while Woven was down and is attached again.
    Attached {
        /// The server.
        server_id: Uuid,
    },
    /// The server ended while Woven was down; its record is cleared.
    Exited {
        /// The server.
        server_id: Uuid,
        /// Exit code from the shim's exit record, when there is one.
        exit_code: Option<i32>,
        /// The exit followed a stop request (the unit or the service manager stopped it).
        requested: bool,
        /// Unix seconds of the exit, when known.
        exited_at: Option<i64>,
    },
    /// The recorded identity belongs to something else now (a reused process id or another
    /// unit invocation). Nothing was signalled and the record is cleared.
    Mismatch {
        /// The server.
        server_id: Uuid,
        /// What did not match, for the host log.
        detail: String,
    },
}

impl AttachOutcome {
    /// The server the outcome is about.
    pub const fn server_id(&self) -> Uuid {
        match self {
            Self::Attached { server_id }
            | Self::Exited { server_id, .. }
            | Self::Mismatch { server_id, .. } => *server_id,
        }
    }
}

/// A game server process or unit with no runtime record. Reported, never killed
/// automatically.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Orphan {
    /// The server it claims to belong to, when its name carries one.
    pub server_id: Option<Uuid>,
    /// Its process id, when known.
    pub pid: Option<u32>,
    /// What was found, for the host page.
    pub detail: String,
}

/// A runtime call that failed.
#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    /// Woven's local state failed.
    #[error(transparent)]
    State(#[from] StateError),
    /// The operation failed; the message is safe to show and log.
    #[error("{0}")]
    Failed(String),
}

/// Starts, stops and observes game servers.
pub trait Runtime: fmt::Debug + Send + Sync + 'static {
    /// Re-attach to every server with a runtime record and report what was found, one
    /// outcome per record.
    fn attach_all(&self) -> BoxFuture<'_, Result<Vec<AttachOutcome>, RuntimeError>>;

    /// Launch `server`; a server that is already running is left alone.
    fn start<'a>(&'a self, server: &'a ServerRecord) -> BoxFuture<'a, Result<(), RuntimeError>>;

    /// Stop `server` gracefully, killing it after `graceful_timeout`; a stopped server is
    /// left alone.
    fn stop<'a>(
        &'a self,
        server: &'a ServerRecord,
        graceful_timeout: Duration,
    ) -> BoxFuture<'a, Result<(), RuntimeError>>;

    /// Kill `server` at once; a stopped server is left alone.
    fn kill<'a>(&'a self, server: &'a ServerRecord) -> BoxFuture<'a, Result<(), RuntimeError>>;

    /// What the process of `server` is doing now.
    fn status<'a>(
        &'a self,
        server: &'a ServerRecord,
    ) -> BoxFuture<'a, Result<ActualState, RuntimeError>>;

    /// Game server processes or units that have no runtime record.
    fn orphans(&self) -> BoxFuture<'_, Result<Vec<Orphan>, RuntimeError>>;
}
