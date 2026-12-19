//! `server_start`, `server_stop`, `server_restart` and `server_kill`.
//!
//! The handlers are state based: starting a running server or stopping a stopped one
//! succeeds without doing anything. The reconciler wraps them (per-server lock and the
//! user's intent) and reports the resulting states.
//!
//! The runtime call runs in its own task, so a cancelled or aborted command never leaves a
//! stop half done. A start can be cancelled before it launches; a stop, restart or kill
//! that has begun runs to the end. A kill never waits for anything.

use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use gw_protocol::command::CommandKind;
use uuid::Uuid;

use super::{Handler, HandlerRegistry, HandlerResult};
use crate::exec::{CommandContext, CommandError, codes};
use crate::runtime::{Runtime, RuntimeError, launch};
use crate::state::{ServerRecord, StateStore};

/// How often a long stop tells the watchdog it is alive.
const TOUCH_INTERVAL: Duration = Duration::from_secs(5);

/// Registers the four lifecycle handlers over `runtime`.
pub fn register(registry: &mut HandlerRegistry, state: &StateStore, runtime: &Arc<dyn Runtime>) {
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
}

impl Handler for Lifecycle {
    fn run(&self, ctx: CommandContext, kind: CommandKind) -> BoxFuture<'static, HandlerResult> {
        let op = self.op;
        let state = self.state.clone();
        let runtime = Arc::clone(&self.runtime);
        Box::pin(async move {
            let (server_id, graceful) = match (op, kind) {
                (Op::Start, CommandKind::ServerStart { server_id })
                | (Op::Kill, CommandKind::ServerKill { server_id }) => (server_id, None),
                (
                    Op::Stop,
                    CommandKind::ServerStop {
                        server_id,
                        graceful_timeout_secs,
                    },
                )
                | (
                    Op::Restart,
                    CommandKind::ServerRestart {
                        server_id,
                        graceful_timeout_secs,
                    },
                ) => (server_id, Some(graceful_timeout_secs)),
                _ => {
                    return Err(CommandError::new(
                        codes::UNSUPPORTED_COMMAND,
                        "not a lifecycle command",
                    ));
                }
            };
            let server = server(&state, server_id).await?;
            if op == Op::Start && ctx.is_cancelled() {
                return Err(CommandError::cancelled());
            }
            let graceful = graceful.filter(|secs| *secs > 0).map_or_else(
                || launch::graceful_timeout(&server),
                |secs| Duration::from_secs(u64::from(secs)),
            );
            let task = tokio::spawn(async move {
                match op {
                    Op::Start => runtime.start(&server).await,
                    Op::Stop => runtime.stop(&server, graceful).await,
                    Op::Restart => {
                        runtime.stop(&server, graceful).await?;
                        runtime.start(&server).await
                    }
                    Op::Kill => runtime.kill(&server).await,
                }
            });
            let mut task = std::pin::pin!(task);
            let outcome = loop {
                tokio::select! {
                    joined = &mut task => break joined,
                    () = tokio::time::sleep(TOUCH_INTERVAL) => ctx.touch(),
                }
            };
            match outcome {
                Ok(Ok(())) => Ok(None),
                Ok(Err(RuntimeError::State(error))) => Err(CommandError::state(&error)),
                Ok(Err(RuntimeError::Failed(message))) => {
                    Err(CommandError::new(codes::RUNTIME_FAILED, message))
                }
                Err(_) => Err(CommandError::new(
                    codes::WOVEN_TASK_CRASHED,
                    "the lifecycle task ended without an outcome",
                )),
            }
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
