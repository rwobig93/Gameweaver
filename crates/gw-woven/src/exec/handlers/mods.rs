//! `mod_install` and `mod_uninstall`.
//!
//! The install plan travels in the command: a workshop item (downloaded anonymously with
//! `SteamCMD` as its own account) or a file verified by its hash (from the server's file store
//! over this host's client certificate, or an allowlisted vendor host through the SSRF-guarded
//! client). [`ModInstaller`](crate::mods::ModInstaller) places and records the files;
//! uninstall removes exactly what was recorded.

use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use gw_protocol::command::CommandKind;
use gw_protocol::event::ResultData;

use super::install_steam::ContextEvents;
use super::{Handler, HandlerRegistry, HandlerResult};
use crate::conn::{EnrolledServer, Identity};
use crate::exec::{CommandContext, CommandError, codes};
use crate::install::{InstallError, IsolatedEnv, NetSources};
use crate::keystore::Keystore;
use crate::mods::{ModInstaller, Workshop};

/// How often a long mod change tells the watchdog it is alive.
const TOUCH_INTERVAL: Duration = Duration::from_secs(5);

/// Directory below the state directory that mod downloads are staged in.
const STAGING_DIR: &str = "staging-mods";

/// Registers `installer` for `mod_install` and `mod_uninstall`.
pub fn register(registry: &mut HandlerRegistry, installer: &Arc<ModInstaller>) {
    registry.register(
        "mod_install",
        Arc::new(InstallMod {
            installer: Arc::clone(installer),
        }),
    );
    registry.register(
        "mod_uninstall",
        Arc::new(UninstallMod {
            installer: Arc::clone(installer),
        }),
    );
}

/// Registers the mod installer of this host: files from the server over this host's client
/// certificate or from allowlisted vendor hosts, workshop items through `SteamCMD` as its
/// account when the isolation launcher can start it, servers stopped through `runtime`.
/// Without an enrolment it registers nothing and mod commands fail as unsupported.
pub fn register_for_host(
    registry: &mut HandlerRegistry,
    paths: &crate::paths::WovenPaths,
    config: &crate::config::WovenConfig,
    state: &crate::state::StateStore,
    runtime: &Arc<dyn crate::runtime::Runtime>,
    keystore: &Arc<Keystore>,
) {
    use crate::runtime::isolation::{IsolationConfig, IsolationLauncher};
    use crate::steamcmd::SteamLayout;
    use crate::steamcmd::bootstrap::{Bootstrap, ValveDownload};
    use crate::steamcmd::runner::{IsolatedSteam, Runner};

    let server = match EnrolledServer::read(keystore).map(|s| s.map(|s| s.url())) {
        Ok(Some(Ok(server))) => server,
        Ok(None) => {
            tracing::warn!("mods are unavailable: this host is not enrolled");
            return;
        }
        Ok(Some(Err(error))) | Err(error) => {
            tracing::warn!(%error, "mods are unavailable: the server address is unreadable");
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
    let isolation = IsolationConfig::from_woven(paths, config);
    let mut installer = ModInstaller::new(
        Arc::clone(runtime),
        state.clone(),
        Arc::new(IsolatedEnv::new(isolation.clone())),
        Arc::new(sources),
        paths.state_dir.join(STAGING_DIR),
    );
    match IsolationLauncher::new(isolation.clone()) {
        Ok(launcher) => {
            let layout = SteamLayout::for_host(&isolation);
            let bootstrap = Bootstrap::new(
                layout.clone(),
                state.settings.clone(),
                Arc::new(ValveDownload),
            );
            let runner = Runner::new(layout, Arc::new(IsolatedSteam(launcher)));
            installer = installer.with_workshop(Workshop::new(bootstrap, runner));
        }
        Err(error) => {
            tracing::warn!(%error, "workshop mods are unavailable: the isolation launcher cannot start");
        }
    }
    register(registry, &Arc::new(installer));
}

struct InstallMod {
    installer: Arc<ModInstaller>,
}

struct UninstallMod {
    installer: Arc<ModInstaller>,
}

impl Handler for InstallMod {
    fn run(&self, ctx: CommandContext, kind: CommandKind) -> BoxFuture<'static, HandlerResult> {
        let installer = Arc::clone(&self.installer);
        Box::pin(async move {
            let CommandKind::ModInstall { server_id, plan } = kind else {
                return Err(CommandError::new(
                    codes::UNSUPPORTED_COMMAND,
                    "not a mod install",
                ));
            };
            let events = ContextEvents(&ctx);
            let install = installer.install(ctx.command_id(), server_id, &plan, &events);
            let mut install = std::pin::pin!(install);
            let done = loop {
                tokio::select! {
                    done = &mut install => break done?,
                    () = tokio::time::sleep(TOUCH_INTERVAL) => ctx.touch(),
                }
            };
            Ok(Some(ResultData::ModInstalled {
                mod_id: plan.mod_id,
                version: done.version,
                files: done.files,
            }))
        })
    }
}

impl Handler for UninstallMod {
    fn run(&self, ctx: CommandContext, kind: CommandKind) -> BoxFuture<'static, HandlerResult> {
        let installer = Arc::clone(&self.installer);
        Box::pin(async move {
            let CommandKind::ModUninstall {
                server_id,
                mod_id,
                stop_first,
            } = kind
            else {
                return Err(CommandError::new(
                    codes::UNSUPPORTED_COMMAND,
                    "not a mod uninstall",
                ));
            };
            // Not cancellable: a half-removed mod is worse than either state.
            let uninstall = installer.uninstall(server_id, mod_id, stop_first);
            let mut uninstall = std::pin::pin!(uninstall);
            let done = loop {
                tokio::select! {
                    done = &mut uninstall => break done?,
                    () = tokio::time::sleep(TOUCH_INTERVAL) => ctx.touch(),
                }
            };
            Ok(Some(ResultData::ModUninstalled {
                mod_id,
                removed: done.removed,
                kept: done.kept,
            }))
        })
    }
}
