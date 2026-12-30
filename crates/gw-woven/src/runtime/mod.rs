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
//! - `orphans` never kills anything it cannot prove inert (a Windows shim that never ran a
//!   game, left suspended by an interrupted launch); everything else is only reported.
//! - `condition`, `last_lines` and `changes` only describe; they never act.
//!
//! [`native::NativeRuntime`] is the implementation Woven runs; `fake::FakeRuntime` is the
//! in-memory one the reconciler tests use.

pub mod attach;
pub mod boot;
#[cfg(test)]
pub mod fake;
pub mod first_start;
pub mod host;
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
pub mod launch;
pub mod launch_values;
pub mod native;
#[cfg(windows)]
mod net_windows_ffi;
pub mod port_check;
pub mod probe;
pub mod readiness;
pub mod state;
pub mod supervisor;

use std::fmt;
use std::time::Duration;

use futures_util::future::BoxFuture;
use gw_gamedef::Definition;
use gw_protocol::event::{ConsoleLine, ServerRunState};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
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
    /// unit invocation). Nothing was signaled and the record is cleared.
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

/// Something about a live server that its state alone does not say. Reported, never acted
/// on: Woven does not kill a stalled or unresponsive server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Condition {
    /// Still starting after the definition's stall timeout.
    Stalled,
    /// Ready earlier, but its query probe has failed for several health checks in a row.
    Unresponsive,
    /// The primary launch step runs, another launch step of the server does not.
    Degraded,
}

impl Condition {
    /// The wire name, used as the state report's `detail`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stalled => "stalled",
            Self::Unresponsive => "unresponsive",
            Self::Degraded => "degraded",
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
    /// A file is missing that only a start of a person makes; see [`Runtime::first_start`].
    #[error(
        "{0}; the launch step that makes a new one runs only when a person starts the server. To keep what you had, restore a backup or put the file back first"
    )]
    FirstStartNeeded(String),
    /// The call ended because its command was canceled.
    #[error("canceled")]
    Canceled,
}

/// Starts, stops and observes game servers.
pub trait Runtime: fmt::Debug + Send + Sync + 'static {
    /// Re-attach to every server with a runtime record and report what was found, one
    /// outcome per record.
    fn attach_all(&self) -> BoxFuture<'_, Result<Vec<AttachOutcome>, RuntimeError>>;

    /// Before a start that a person asked for: runs the step that makes a file the game needs,
    /// while the file is missing. Everything else that starts a server only refuses then, so a
    /// lost world is never replaced behind the back of its owner. `cancel` ends the step.
    fn first_start<'a>(
        &'a self,
        _server: &'a ServerRecord,
        _cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<(), RuntimeError>> {
        Box::pin(std::future::ready(Ok(())))
    }

    /// Refuses with [`RuntimeError::FirstStartNeeded`] when a start of `server` with
    /// `definition` would need [`Runtime::first_start`]; without one its own definition counts.
    /// Asked before anything stops a server that has to start again without a person.
    fn check_first_start(
        &self,
        _server: &ServerRecord,
        _definition: Option<&Definition>,
    ) -> Result<(), RuntimeError> {
        Ok(())
    }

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

    /// A condition of the live server `server_id` worth reporting, such as a stall.
    fn condition(&self, _server_id: Uuid) -> Option<Condition> {
        None
    }

    /// Keys of the launch steps of the live server `server_id` that are not running while its
    /// primary step runs ([`Condition::Degraded`]), in start order.
    fn degraded_steps(&self, _server_id: Uuid) -> Vec<String> {
        Vec::new()
    }

    /// The last console lines of the server's most recent launch, oldest first, for a crash
    /// report. At most [`gw_protocol::limits::MAX_CRASH_TAIL_LINES`].
    fn last_lines(&self, _server_id: Uuid) -> Vec<ConsoleLine> {
        Vec::new()
    }

    /// A counter that moves whenever a server's observed state or condition changes, so the
    /// reconciler can report it without waiting for its next pass.
    fn changes(&self) -> Option<watch::Receiver<u64>> {
        None
    }
}

/// Stops every server in `servers` that is running, in parallel, each with the graceful
/// timeout of its definition, and gives up waiting after `limit`. Used when the host shuts
/// down (Windows service pre-shutdown); returns how many stops finished in time.
pub async fn stop_all(runtime: &dyn Runtime, servers: &[ServerRecord], limit: Duration) -> usize {
    let stops = servers.iter().map(|server| async move {
        match runtime.status(server).await {
            Ok(actual) if actual.is_alive() => {}
            Ok(_) => return true,
            Err(error) => {
                tracing::warn!(%error, server = %server.server_id, "cannot read a server's state at shutdown");
                return false;
            }
        }
        let graceful = launch::graceful_timeout(server);
        match runtime.stop(server, graceful).await {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(%error, server = %server.server_id, "cannot stop a server at shutdown");
                false
            }
        }
    });
    if let Ok(done) = tokio::time::timeout(limit, futures_util::future::join_all(stops)).await {
        done.into_iter().filter(|ok| *ok).count()
    } else {
        tracing::warn!(
            limit_secs = limit.as_secs(),
            "game servers did not all stop before the shutdown limit"
        );
        0
    }
}
