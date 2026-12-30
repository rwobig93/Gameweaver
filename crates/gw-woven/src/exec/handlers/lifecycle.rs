//! `server_start`, `server_stop`, `server_restart` and `server_kill`.
//!
//! The handlers are state based: starting a running server or stopping a stopped one
//! succeeds without doing anything. The reconciler wraps them (per-server lock and the
//! user's intent) and reports the resulting states.
//!
//! A start and a restart can bring the profile the server starts from; see
//! [`super::start_profile`].
//!
//! Only a start or restart that a person asked for (`first_start` in the command) may run the
//! step that makes a file the game needs. Any other one is refused while the file is missing, a
//! restart before the server is stopped.
//!
//! The runtime call runs in its own task, so a canceled or aborted command never leaves a
//! stop half done. The task keeps the server's lock until it ends. A start can be canceled
//! before it launches, also during the step before the first start; a stop, restart or kill
//! that has begun runs to the end, but for that step. A kill never waits for anything.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use gw_protocol::command::{CommandKind, StartProfile};
use gw_protocol::event::ResultData;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::start_profile::StartProfiles;
use super::{Handler, HandlerRegistry, HandlerResult};
use crate::exec::{CommandContext, CommandError, codes};
use crate::runtime::{Runtime, launch};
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

/// What a start brings.
struct Begin {
    /// The profile to start from; without one the server starts from what the host has.
    profile: Option<Box<StartProfile>>,
    /// A person asked, so the step before the first start may run.
    first_start: bool,
    cancel: CancellationToken,
}

/// Refuse when the start of `server` would need the step before the first start and nobody
/// asked for it.
fn check_first_start(
    runtime: &Arc<dyn Runtime>,
    server: &ServerRecord,
    begin: &Begin,
) -> Result<(), CommandError> {
    if begin.first_start {
        return Ok(());
    }
    let brought = begin.profile.as_deref().and_then(StartProfiles::definition);
    Ok(runtime.check_first_start(server, brought.as_ref())?)
}

/// Start `server`. One that runs already keeps what it runs with; the answer has data only when
/// that is the profile.
async fn start(
    state: &StateStore,
    runtime: &Arc<dyn Runtime>,
    profiles: &StartProfiles,
    server: &ServerRecord,
    begin: Begin,
) -> HandlerResult {
    if runtime.status(server).await?.is_alive() {
        let held = match begin.profile {
            Some(profile) => profiles.holds(server, &profile).await,
            None => false,
        };
        return Ok(held.then_some(ResultData::ProfileHeld));
    }
    check_first_start(runtime, server, &begin)?;
    let answer = if let Some(profile) = begin.profile {
        profiles.apply(server, &profile).await?;
        Some(ResultData::ProfileHeld)
    } else {
        profiles.finish(&server.server_id).await?;
        None
    };
    let id = Uuid::parse_str(&server.server_id)
        .map_err(|e| CommandError::new(codes::UNKNOWN_SERVER, e.to_string()))?;
    let server = self::server(state, id).await?;
    if begin.first_start {
        runtime.first_start(&server, &begin.cancel).await?;
    }
    runtime.start(&server).await?;
    Ok(answer)
}

impl Handler for Lifecycle {
    fn run(&self, ctx: CommandContext, kind: CommandKind) -> BoxFuture<'static, HandlerResult> {
        let op = self.op;
        let state = self.state.clone();
        let runtime = Arc::clone(&self.runtime);
        let profiles = self.profiles.clone();
        Box::pin(async move {
            let mut begin = Begin {
                profile: None,
                first_start: false,
                cancel: ctx.cancel_token(),
            };
            let (server_id, graceful) = match (op, kind) {
                (
                    Op::Start,
                    CommandKind::ServerStart {
                        server_id,
                        profile,
                        first_start,
                    },
                ) => {
                    (begin.profile, begin.first_start) = (profile, first_start);
                    (server_id, None)
                }
                (Op::Kill, CommandKind::ServerKill { server_id }) => (server_id, None),
                (
                    Op::Stop,
                    CommandKind::ServerStop {
                        server_id,
                        graceful_timeout_secs,
                    },
                ) => (server_id, Some(graceful_timeout_secs)),
                (
                    Op::Restart,
                    CommandKind::ServerRestart {
                        server_id,
                        graceful_timeout_secs,
                        profile,
                        first_start,
                    },
                ) => {
                    (begin.profile, begin.first_start) = (profile, first_start);
                    (server_id, Some(graceful_timeout_secs))
                }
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
            let hold = ctx.hold();
            let task = tokio::spawn(async move {
                let _hold = hold;
                match op {
                    Op::Start => start(&state, &runtime, &profiles, &server, begin).await,
                    Op::Stop => {
                        runtime.stop(&server, graceful).await?;
                        Ok(None)
                    }
                    Op::Restart => {
                        check_first_start(&runtime, &server, &begin)?;
                        runtime.stop(&server, graceful).await?;
                        start(&state, &runtime, &profiles, &server, begin).await
                    }
                    Op::Kill => {
                        runtime.kill(&server).await?;
                        Ok(None)
                    }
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
