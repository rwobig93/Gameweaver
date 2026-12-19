//! `server_install` and `server_update` for Steam games.
//!
//! The command names the server only; the Steam side (app, login, branch, definition) is
//! fetched from the server for the running command ([`SourceFetch`]), so the Steam password
//! leaves the server only to the host running the command, and only after the server checked
//! the command is still active and the server's owner still owns the Steam account. A command
//! for a game that is not installed through Steam goes to the handler registered for the kind
//! before this one.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use gw_protocol::command::{CommandKind, Sensitive};
use gw_protocol::event::ResultData;
use gw_protocol::steam::{
    NOT_STEAM, STEAM_ACCOUNT_FORBIDDEN, STEAM_SOURCE_PATH, SteamSource, SteamSourceRequest,
};
use uuid::Uuid;

use super::{Handler, HandlerRegistry, HandlerResult};
use crate::conn::{EnrolledServer, HttpError, Identity, ListenerHttp};
use crate::exec::{CommandContext, CommandError, codes};
use crate::keystore::Keystore;
use crate::steamcmd::{RunEvents, SteamError, SteamInstaller, SteamJob};

/// Longest progress message sent to the server.
const MAX_MESSAGE_CHARS: usize = 512;

/// Where the Steam source of a command comes from.
pub trait SourceFetch: Send + Sync + 'static {
    /// The source of `command_id`, or `None` when its game is not a Steam game.
    fn fetch(&self, command_id: Uuid) -> BoxFuture<'_, Result<Option<SteamSource>, SteamError>>;
}

/// Asks the server over the Woven listener with this host's client certificate.
#[derive(Debug, Clone)]
pub struct ListenerSource {
    keystore: Arc<Keystore>,
}

impl ListenerSource {
    /// A source reading the identity from `keystore` for each request, so renewed
    /// certificates are used.
    pub fn new(keystore: Arc<Keystore>) -> Self {
        Self { keystore }
    }
}

impl SourceFetch for ListenerSource {
    fn fetch(&self, command_id: Uuid) -> BoxFuture<'_, Result<Option<SteamSource>, SteamError>> {
        Box::pin(async move {
            let unavailable =
                |e: &dyn std::fmt::Display| SteamError::SourceUnavailable(e.to_string());
            let identity = Identity::load(&self.keystore).map_err(|e| unavailable(&e))?;
            let server = EnrolledServer::read(&self.keystore)
                .map_err(|e| unavailable(&e))?
                .ok_or_else(|| unavailable(&"this host is not enrolled"))?
                .url()
                .map_err(|e| unavailable(&e))?;
            let tls = identity.client_config().map_err(|e| unavailable(&e))?;
            let http = ListenerHttp::new(&server, tls).map_err(|e| unavailable(&e))?;
            source_answer(
                http.post::<_, SteamSource>(STEAM_SOURCE_PATH, &SteamSourceRequest { command_id })
                    .await,
            )
        })
    }
}

/// Maps the server's answer: `404 not_steam` is no Steam source, `steam_account_forbidden`
/// is [`SteamError::AccountForbidden`], anything else is unavailable.
pub fn source_answer(
    answer: Result<SteamSource, HttpError>,
) -> Result<Option<SteamSource>, SteamError> {
    match answer {
        Ok(source) => Ok(Some(source)),
        Err(HttpError::Refused {
            status: 404, code, ..
        }) if code == NOT_STEAM => Ok(None),
        Err(HttpError::Refused { code, .. }) if code == STEAM_ACCOUNT_FORBIDDEN => {
            Err(SteamError::AccountForbidden)
        }
        Err(error) => Err(SteamError::SourceUnavailable(error.to_string())),
    }
}

/// Registers the Steam installer for `server_install` and `server_update`. A handler already
/// registered for a kind keeps answering commands whose game is not a Steam game.
pub fn register(
    registry: &mut HandlerRegistry,
    installer: &Arc<SteamInstaller>,
    sources: &Arc<dyn SourceFetch>,
) {
    for kind in ["server_install", "server_update"] {
        let handler = InstallSteam {
            installer: Arc::clone(installer),
            sources: Arc::clone(sources),
            fallback: registry.get(kind),
        };
        registry.register(kind, Arc::new(handler));
    }
}

/// Registers the Steam installer of this host: `SteamCMD` as its account through the
/// isolation launcher, servers stopped through `runtime`, the source fetched from the server.
/// Without a usable launcher (a missing account) Steam installs fail with a clear error from
/// the handler registered before, and a warning is logged.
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

    let isolation = IsolationConfig::from_woven(paths, config);
    let launcher = match IsolationLauncher::new(isolation.clone()) {
        Ok(launcher) => launcher,
        Err(error) => {
            tracing::warn!(%error, "Steam installs are unavailable: the isolation launcher cannot start");
            return;
        }
    };
    let layout = SteamLayout::for_host(&isolation);
    let bootstrap = Bootstrap::new(
        layout.clone(),
        state.settings.clone(),
        Arc::new(ValveDownload),
    );
    let runner = Runner::new(layout, Arc::new(IsolatedSteam(launcher)));
    let installer = SteamInstaller::new(
        Arc::clone(runtime),
        state.clone(),
        Arc::new(crate::install::IsolatedEnv::new(isolation)),
        bootstrap,
        runner,
    )
    .with_min_free_gb(config.steamcmd.min_free_gb);
    let sources: Arc<dyn SourceFetch> = Arc::new(ListenerSource::new(Arc::clone(keystore)));
    register(registry, &Arc::new(installer), &sources);
}

struct InstallSteam {
    installer: Arc<SteamInstaller>,
    sources: Arc<dyn SourceFetch>,
    fallback: Option<Arc<dyn Handler>>,
}

/// [`RunEvents`] of a running command.
pub struct ContextEvents<'a>(pub &'a CommandContext);

impl RunEvents for ContextEvents<'_> {
    fn progress<'a>(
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
                tracing::debug!(%error, "cannot queue Steam install progress");
            }
        })
    }

    fn guard_code(&self) -> BoxFuture<'_, Option<Sensitive<String>>> {
        Box::pin(self.0.steam_guard_code())
    }

    fn cancelled(&self) -> BoxFuture<'_, ()> {
        Box::pin(self.0.cancelled())
    }

    fn touch(&self) {
        self.0.touch();
    }
}

impl Handler for InstallSteam {
    fn run(&self, ctx: CommandContext, kind: CommandKind) -> BoxFuture<'static, HandlerResult> {
        let installer = Arc::clone(&self.installer);
        let sources = Arc::clone(&self.sources);
        let fallback = self.fallback.clone();
        Box::pin(async move {
            let (server_id, game_id, branch, validate) = match &kind {
                CommandKind::ServerInstall {
                    server_id,
                    game_id,
                    branch,
                    ..
                } => (*server_id, Some(game_id.clone()), branch.clone(), false),
                CommandKind::ServerUpdate {
                    server_id,
                    branch,
                    validate,
                    ..
                } => (*server_id, None, branch.clone(), *validate),
                _ => {
                    return Err(CommandError::new(
                        codes::UNSUPPORTED_COMMAND,
                        "not an install command",
                    ));
                }
            };
            let Some(source) = sources.fetch(ctx.command_id()).await? else {
                return match fallback {
                    Some(handler) => handler.run(ctx, kind).await,
                    None => Err(CommandError::new(
                        codes::UNSUPPORTED_COMMAND,
                        "this host has no installer for the game",
                    )),
                };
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
            let job = SteamJob {
                server_id,
                game_id,
                source,
                branch,
                validate,
            };
            let done = installer.install(&job, &ContextEvents(&ctx)).await?;
            Ok(Some(ResultData::SteamInstalled {
                build_version: done.build_version,
                app_id: done.app_id,
                removed_links: done.removed_links,
            }))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_answers_map_to_sources() {
        let refused = |status, code: &str| HttpError::Refused {
            status,
            code: code.to_owned(),
            message: String::new(),
            retry_after_secs: None,
        };
        assert_eq!(source_answer(Err(refused(404, NOT_STEAM))), Ok(None));
        assert_eq!(
            source_answer(Err(refused(403, STEAM_ACCOUNT_FORBIDDEN))),
            Err(SteamError::AccountForbidden)
        );
        assert!(matches!(
            source_answer(Err(refused(404, "not_found"))),
            Err(SteamError::SourceUnavailable(_))
        ));
        assert!(matches!(
            source_answer(Err(HttpError::Malformed("x".into()))),
            Err(SteamError::SourceUnavailable(_))
        ));
    }
}
