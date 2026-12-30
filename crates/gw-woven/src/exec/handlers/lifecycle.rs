//! `server_start`, `server_stop`, `server_restart` and `server_kill`.
//!
//! The handlers are state based: starting a running server or stopping a stopped one
//! succeeds without doing anything. The reconciler wraps them (per-server lock and the
//! user's intent) and reports the resulting states.
//!
//! A start and a restart can bring the profile the server starts from; see
//! [`super::start_profile`].
//!
//! The runtime call runs in its own task, so a canceled or aborted command never leaves a
//! stop half done. A start can be canceled before it launches; a stop, restart or kill
//! that has begun runs to the end. A kill never waits for anything.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use gw_protocol::command::{CommandKind, StartProfile};
use gw_protocol::event::ResultData;
use uuid::Uuid;

use super::start_profile::StartProfiles;
use super::{Handler, HandlerRegistry, HandlerResult};
use crate::exec::{CommandContext, CommandError, codes};
use crate::runtime::{Runtime, RuntimeError, launch};
use crate::state::{ServerRecord, StateStore};

/// How often a long stop tells the watchdog it is alive.
const TOUCH_INTERVAL: Duration = Duration::from_secs(5);

/// Registers the four lifecycle handlers over `runtime`.
pub fn register(
    registry: &mut HandlerRegistry,
    state: &StateStore,
    runtime: &Arc<dyn Runtime>,
    java: Option<PathBuf>,
) {
    let profiles = StartProfiles::new(state).with_java(java);
    for (kind, op) in [
        ("server_start", Op::Start),
        ("server_stop", Op::Stop),
        ("server_restart", Op::Restart),
        ("server_kill", Op::Kill),
    ] {
        registry.register(
            kind,
            Arc::new(Lifecycle {
                op,
                state: state.clone(),
                runtime: Arc::clone(runtime),
                profiles: profiles.clone(),
            }),
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Start,
    Stop,
    Restart,
    Kill,
}

struct Lifecycle {
    op: Op,
    state: StateStore,
    runtime: Arc<dyn Runtime>,
    profiles: StartProfiles,
}

/// Start `server` from `profile`, or from what the host has. A server that runs already keeps
/// what it runs with; the answer has data only when that is the profile.
async fn start(
    state: &StateStore,
    runtime: &Arc<dyn Runtime>,
    profiles: &StartProfiles,
    server: &ServerRecord,
    profile: Option<Box<StartProfile>>,
) -> HandlerResult {
    if runtime
        .status(server)
        .await
        .map_err(runtime_error)?
        .is_alive()
    {
        let held = match profile {
            Some(profile) => profiles.holds(server, &profile).await,
            None => false,
        };
        return Ok(held.then_some(ResultData::ProfileHeld));
    }
    let answer = if let Some(profile) = profile {
        profiles.apply(server, &profile).await?;
        Some(ResultData::ProfileHeld)
    } else {
        profiles.finish(&server.server_id).await?;
        None
    };
    let id = Uuid::parse_str(&server.server_id)
        .map_err(|e| CommandError::new(codes::UNKNOWN_SERVER, e.to_string()))?;
    let server = self::server(state, id).await?;
    runtime.first_start(&server).await.map_err(runtime_error)?;
    runtime.start(&server).await.map_err(runtime_error)?;
    Ok(answer)
}

fn runtime_error(error: RuntimeError) -> CommandError {
    match error {
        RuntimeError::State(error) => CommandError::state(&error),
        RuntimeError::Failed(message) => CommandError::new(codes::RUNTIME_FAILED, message),
    }
}

impl Handler for Lifecycle {
    fn run(&self, ctx: CommandContext, kind: CommandKind) -> BoxFuture<'static, HandlerResult> {
        let op = self.op;
        let state = self.state.clone();
        let runtime = Arc::clone(&self.runtime);
        let profiles = self.profiles.clone();
        Box::pin(async move {
            let (server_id, graceful, profile) = match (op, kind) {
                (Op::Start, CommandKind::ServerStart { server_id, profile }) => {
                    (server_id, None, profile)
                }
                (Op::Kill, CommandKind::ServerKill { server_id }) => (server_id, None, None),
                (
                    Op::Stop,
                    CommandKind::ServerStop {
                        server_id,
                        graceful_timeout_secs,
                    },
                ) => (server_id, Some(graceful_timeout_secs), None),
                (
                    Op::Restart,
                    CommandKind::ServerRestart {
                        server_id,
                        graceful_timeout_secs,
                        profile,
                    },
                ) => (server_id, Some(graceful_timeout_secs), profile),
                _ => {
                    return Err(CommandError::new(
                        codes::UNSUPPORTED_COMMAND,
                        "not a lifecycle command",
                    ));
                }
            };
            let server = server(&state, server_id).await?;
            if op == Op::Start && ctx.is_canceled() {
                return Err(CommandError::canceled());
            }
            let graceful = graceful.filter(|secs| *secs > 0).map_or_else(
                || launch::graceful_timeout(&server),
                |secs| Duration::from_secs(u64::from(secs)),
            );
            let task = tokio::spawn(async move {
                match op {
                    Op::Start => start(&state, &runtime, &profiles, &server, profile).await,
                    Op::Stop => runtime
                        .stop(&server, graceful)
                        .await
                        .map(|()| None)
                        .map_err(runtime_error),
                    Op::Restart => {
                        runtime
                            .stop(&server, graceful)
                            .await
                            .map_err(runtime_error)?;
                        start(&state, &runtime, &profiles, &server, profile).await
                    }
                    Op::Kill => runtime
                        .kill(&server)
                        .await
                        .map(|()| None)
                        .map_err(runtime_error),
                }
            });
            let mut task = std::pin::pin!(task);
            let outcome = loop {
                tokio::select! {
                    joined = &mut task => break joined,
                    () = tokio::time::sleep(TOUCH_INTERVAL) => ctx.touch(),
                }
            };
            outcome.unwrap_or_else(|_| {
                Err(CommandError::new(
                    codes::WOVEN_TASK_CRASHED,
                    "the lifecycle task ended without an outcome",
                ))
            })
        })
    }
}

async fn server(state: &StateStore, server_id: Uuid) -> Result<ServerRecord, CommandError> {
    state
        .servers
        .get(&server_id.to_string())
        .await
        .map_err(|e| CommandError::state(&e))?
        .ok_or_else(|| {
            CommandError::new(
                codes::UNKNOWN_SERVER,
                format!("server {server_id} is not managed by this host"),
            )
        })
}
