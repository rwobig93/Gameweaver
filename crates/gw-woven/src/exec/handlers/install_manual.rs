//! `server_install` and `server_update` for manual (non-Steam) games.
//!
//! The handler asks a [`PlanSource`] for the install plan of the command. A command that has
//! no manual plan (a Steam game) goes to the handler that was registered for the kind before
//! this one, so both installers can share the two kinds.

use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use gw_gamedef::Definition;
use gw_protocol::command::CommandKind;
use gw_protocol::event::ResultData;

use super::{Handler, HandlerRegistry, HandlerResult};
use crate::exec::{CommandContext, CommandError, codes};
use crate::install::{ManualInstalled, ManualInstaller, ManualPlan, ProgressSink};

/// How often a long install tells the watchdog it is alive.
const TOUCH_INTERVAL: Duration = Duration::from_secs(5);

/// Longest progress message sent to the server.
const MAX_MESSAGE_CHARS: usize = 512;

/// Where the plan and definition of an install command come from.
pub trait PlanSource: Send + Sync + 'static {
    /// The plan of `kind`, or `None` when the command is not a manual install.
    fn plan<'a>(
        &'a self,
        ctx: &'a CommandContext,
        kind: &'a CommandKind,
    ) -> BoxFuture<'a, Result<Option<(ManualPlan, Definition)>, CommandError>>;
}

/// Registers the manual installer for `server_install` and `server_update`. A handler already
/// registered for a kind keeps answering commands that have no manual plan.
pub fn register(
    registry: &mut HandlerRegistry,
    installer: &Arc<ManualInstaller>,
    plans: &Arc<dyn PlanSource>,
) {
    for kind in ["server_install", "server_update"] {
        let handler = InstallManual {
            installer: Arc::clone(installer),
            plans: Arc::clone(plans),
            fallback: registry.get(kind),
        };
        registry.register(kind, Arc::new(handler));
    }
}

struct InstallManual {
    installer: Arc<ManualInstaller>,
    plans: Arc<dyn PlanSource>,
    fallback: Option<Arc<dyn Handler>>,
}

struct ContextSink<'a>(&'a CommandContext);

impl ProgressSink for ContextSink<'_> {
    fn report<'a>(
        &'a self,
        phase: &'a str,
        percent: Option<u8>,
        message: &'a str,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let message: String = message
                .chars()
                .filter(|c| !c.is_control())
                .take(MAX_MESSAGE_CHARS)
                .collect();
            if let Err(error) = self.0.progress(phase, percent, &message).await {
                tracing::debug!(%error, "cannot queue install progress");
            }
        })
    }

    fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }
}

impl Handler for InstallManual {
    fn run(&self, ctx: CommandContext, kind: CommandKind) -> BoxFuture<'static, HandlerResult> {
        let installer = Arc::clone(&self.installer);
        let plans = Arc::clone(&self.plans);
        let fallback = self.fallback.clone();
        Box::pin(async move {
            let Some((plan, definition)) = plans.plan(&ctx, &kind).await? else {
                return match fallback {
                    Some(handler) => handler.run(ctx, kind).await,
                    None => Err(CommandError::new(
                        codes::UNSUPPORTED_COMMAND,
                        "this host has no installer for the game",
                    )),
                };
            };
            let sink = ContextSink(&ctx);
            let install = installer.install(ctx.command_id(), &plan, &definition, &sink);
            let mut install = std::pin::pin!(install);
            let outcome = loop {
                tokio::select! {
                    done = &mut install => break done,
                    () = tokio::time::sleep(TOUCH_INTERVAL) => ctx.touch(),
                }
            };
            let ManualInstalled {
                build_version,
                artifact_sha256,
                previous_kept,
                discovered_files,
            } = outcome?;
            Ok(Some(ResultData::ManualInstalled {
                build_version,
                artifact_sha256,
                previous_kept,
                discovered_files,
            }))
        })
    }
}
