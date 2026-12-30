//! `server_install`, `server_update` and `server_rollback` for manual (non-Steam) games.
//!
//! The handler asks a [`PlanSource`] for the install plan of the command; on a real host that
//! is [`CommandPlans`], which reads the plan the server put in the command. A command that has
//! no manual plan (a Steam game) goes to the handler that was registered for the kind before
//! this one, so both installers can share the two kinds.

use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use gw_gamedef::Definition;
use gw_protocol::command::CommandKind;
use gw_protocol::event::ResultData;
use gw_protocol::install::ManualInstallPlan;
use gw_protocol::limits::Validate;

use super::{Handler, HandlerRegistry, HandlerResult};
use crate::conn::{EnrolledServer, Identity};
use crate::exec::{CommandContext, CommandError, codes};
use crate::install::manual::InstallerConfig;
use crate::install::{
    InstallError, IsolatedEnv, ManualInstalled, ManualInstaller, ManualPlan, NetSources,
    ProgressSink,
};
use crate::inventory::{self, InventoryCollector};
use crate::keystore::Keystore;

/// How often a long install tells the watchdog it is alive.
const TOUCH_INTERVAL: Duration = Duration::from_secs(5);

/// Longest progress message sent to the server.
const MAX_MESSAGE_CHARS: usize = 512;

/// Directory below the state directory that downloads are staged in.
const STAGING_DIR: &str = "staging";

/// Where the plan and definition of an install command come from.
pub trait PlanSource: Send + Sync + 'static {
    /// The plan of `kind`, or `None` when the command is not a manual install.
    fn plan<'a>(
        &'a self,
        ctx: &'a CommandContext,
        kind: &'a CommandKind,
    ) -> BoxFuture<'a, Result<Option<(ManualPlan, Definition)>, CommandError>>;
}

/// The plan the server sent in the command. An update takes the game id from the local server
/// record, so it only works for a server this host installed.
#[derive(Debug, Clone, Copy, Default)]
pub struct CommandPlans;

impl CommandPlans {
    fn invalid(message: impl std::fmt::Display) -> CommandError {
        CommandError::new("invalid_plan", format!("invalid install plan: {message}"))
    }

    /// The local plan of the wire plan `wire` for `server_id` and `game_id`.
    pub fn convert(
        server_id: uuid::Uuid,
        game_id: String,
        wire: &ManualInstallPlan,
    ) -> Result<(ManualPlan, Definition), CommandError> {
        wire.validate().map_err(Self::invalid)?;
        let text = serde_json::to_string(&wire.definition).map_err(Self::invalid)?;
        let definition = Definition::from_json(&text).map_err(Self::invalid)?;
        let plan = ManualPlan {
            server_id,
            game_id,
            version: wire.version.clone(),
            artifact: wire.artifact.clone(),
            layout: wire.layout.clone(),
            requires_acceptance: wire.requires_acceptance,
            acceptance: wire.acceptance.clone(),
            discovery: wire.discovery.clone(),
            stop_first: wire.stop_first,
        };
        plan.validate().map_err(CommandError::from)?;
        Ok((plan, definition))
    }
}

impl PlanSource for CommandPlans {
    fn plan<'a>(
        &'a self,
        ctx: &'a CommandContext,
        kind: &'a CommandKind,
    ) -> BoxFuture<'a, Result<Option<(ManualPlan, Definition)>, CommandError>> {
        Box::pin(async move {
            let (server_id, game_id, wire) = match kind {
                CommandKind::ServerInstall {
                    server_id,
                    game_id,
                    manual: Some(wire),
                    ..
                } => (*server_id, Some(game_id.clone()), wire),
                CommandKind::ServerUpdate {
                    server_id,
                    manual: Some(wire),
                    ..
                } => (*server_id, None, wire),
                _ => return Ok(None),
            };
            let game_id = match game_id {
                Some(id) => id,
                None => ctx
                    .state()
                    .servers
                    .get(&server_id.to_string())
                    .await
                    .map_err(|e| CommandError::state(&e))?
                    .map(|record| record.game_id)
                    .ok_or_else(|| {
                        CommandError::new(
                            codes::UNKNOWN_SERVER,
                            "the server is not installed on this host; install it first",
                        )
                    })?,
            };
            Self::convert(server_id, game_id, wire).map(Some)
        })
    }
}

/// Registers the manual installer for `server_install` and `server_update`, and the rollback
/// for `server_rollback`. A handler already registered for an install kind keeps answering
/// commands that have no manual plan.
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
    registry.register(
        "server_rollback",
        Arc::new(RollbackManual {
            installer: Arc::clone(installer),
        }),
    );
}

/// Registers the manual installer of this host: files from the server over this host's client
/// certificate, vendor downloads through the SSRF-guarded client, servers stopped through
/// `runtime`, ownership handed to the game account by the isolation policy. Register it after
/// the Steam installer so a command that carries its plan never waits for the Steam source.
pub fn register_for_host(
    registry: &mut HandlerRegistry,
    paths: &crate::paths::WovenPaths,
    config: &crate::config::WovenConfig,
    state: &crate::state::StateStore,
    runtime: &Arc<dyn crate::runtime::Runtime>,
    keystore: &Arc<Keystore>,
) {
    use crate::runtime::isolation::IsolationConfig;

    let server = match EnrolledServer::read(keystore).map(|s| s.map(|s| s.url())) {
        Ok(Some(Ok(server))) => server,
        Ok(None) => {
            tracing::warn!("manual installs are unavailable: this host is not enrolled");
            return;
        }
        Ok(Some(Err(error))) | Err(error) => {
            tracing::warn!(%error, "manual installs are unavailable: the server address is unreadable");
            return;
        }
    };
    let identity = Arc::clone(keystore);
    let sources = NetSources::new(server, move || {
        let unavailable = |e: &dyn std::fmt::Display| InstallError::Download(e.to_string());
        Identity::load(&identity)
            .map_err(|e| unavailable(&e))?
            .client_config()
            .map_err(|e| unavailable(&e))
    });
    let installer = ManualInstaller::new(
        Arc::clone(runtime),
        state.clone(),
        Arc::new(IsolatedEnv::new(IsolationConfig::from_woven(paths, config))),
        Arc::new(sources),
        InstallerConfig {
            staging_root: paths.state_dir.join(STAGING_DIR),
            java: config.runtime.interpreters.java.clone(),
            dotnet: config.runtime.interpreters.dotnet.clone(),
        },
    );
    let plans: Arc<dyn PlanSource> = Arc::new(CommandPlans);
    register(registry, &Arc::new(installer), &plans);
}

struct InstallManual {
    installer: Arc<ManualInstaller>,
    plans: Arc<dyn PlanSource>,
    fallback: Option<Arc<dyn Handler>>,
}

struct RollbackManual {
    installer: Arc<ManualInstaller>,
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

    fn is_canceled(&self) -> bool {
        self.0.is_canceled()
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

impl Handler for RollbackManual {
    fn run(&self, ctx: CommandContext, kind: CommandKind) -> BoxFuture<'static, HandlerResult> {
        let installer = Arc::clone(&self.installer);
        Box::pin(async move {
            let CommandKind::ServerRollback { server_id } = kind else {
                return Err(CommandError::new(
                    codes::UNSUPPORTED_COMMAND,
                    "not a rollback command",
                ));
            };
            // Not cancelable: a rollback stopped half way would leave a mix of both versions.
            let sink = ContextSink(&ctx);
            let rollback = installer.rollback(server_id, &sink);
            let mut rollback = std::pin::pin!(rollback);
            loop {
                tokio::select! {
                    done = &mut rollback => break done?,
                    () = tokio::time::sleep(TOUCH_INTERVAL) => ctx.touch(),
                }
            }
            // The result carries no version: the inventory tells the server which one is back.
            if let Err(error) =
                inventory::report(&InventoryCollector::default(), ctx.state(), ctx.outbox()).await
            {
                tracing::warn!(%error, "cannot report the version after a rollback");
            }
            Ok(None)
        })
    }
}
