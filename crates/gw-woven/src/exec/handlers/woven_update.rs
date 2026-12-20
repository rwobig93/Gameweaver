//! `woven_update`: verify, download, drain, snapshot and hand over to the update helper
//! through [`crate::update::Updater`]. The command never reports success itself: the helper
//! stops Woven, and the server settles the command from the next `hello`.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use gw_protocol::command::CommandKind;

use super::{Handler, HandlerRegistry, HandlerResult};
use crate::conn::{EnrolledServer, Identity};
use crate::exec::{CommandContext, CommandError, codes};
use crate::keystore::Keystore;
use crate::update::{
    Installed, ServerUpdates, SystemHelper, UpdateCommand, UpdateContext, UpdatePaths, Updater,
};

/// Longest progress message sent to the server.
const MAX_MESSAGE_CHARS: usize = 512;

/// Runs `woven_update` with an [`Updater`].
#[derive(Debug, Clone)]
pub struct WovenUpdate {
    updater: Arc<Updater>,
}

impl WovenUpdate {
    /// A handler over `updater`.
    pub fn new(updater: Arc<Updater>) -> Self {
        Self { updater }
    }
}

/// Registers the handler for this host: the helper's platform paths, the installed kind and
/// target, and downloads from the enrolled server over this host's client certificate.
pub fn register_for_host(
    registry: &mut HandlerRegistry,
    paths: &crate::paths::WovenPaths,
    keystore: &Arc<Keystore>,
) {
    let server = match EnrolledServer::read(keystore).map(|s| s.map(|s| s.url())) {
        Ok(Some(Ok(server))) => server,
        Ok(None) => {
            tracing::warn!("Woven updates are unavailable: this host is not enrolled");
            return;
        }
        Ok(Some(Err(error))) | Err(error) => {
            tracing::warn!(%error, "Woven updates are unavailable: the server address is unreadable");
            return;
        }
    };
    let identity = Arc::clone(keystore);
    let sources = ServerUpdates::new(server, move || {
        Identity::load(&identity)
            .map_err(|e| e.to_string())?
            .client_config()
            .map_err(|e| e.to_string())
    });
    let update_paths = UpdatePaths::platform(&paths.state_dir);
    let installed = Installed::detect(&update_paths);
    let updater = Updater::new(
        update_paths,
        installed,
        Arc::new(SystemHelper),
        Arc::new(sources),
    );
    registry.register(
        "woven_update",
        Arc::new(WovenUpdate::new(Arc::new(updater))),
    );
}

impl Handler for WovenUpdate {
    fn run(&self, ctx: CommandContext, kind: CommandKind) -> BoxFuture<'static, HandlerResult> {
        let updater = Arc::clone(&self.updater);
        Box::pin(async move {
            let CommandKind::WovenUpdate {
                manifest,
                signature,
                artifact_key,
                ..
            } = kind
            else {
                return Err(CommandError::new(
                    codes::UNSUPPORTED_COMMAND,
                    "not a woven_update command",
                ));
            };
            let command = UpdateCommand {
                manifest,
                signature,
                artifact_key,
            };
            updater.run(&Context(&ctx), &command).await?;
            Ok(None)
        })
    }
}

/// The command context as the updater sees it.
struct Context<'a>(&'a CommandContext);

impl UpdateContext for Context<'_> {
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
                tracing::debug!(%error, "cannot queue update progress");
            }
        })
    }

    fn touch(&self) {
        self.0.touch();
    }

    fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }

    fn drain(&self, timeout: Duration) -> BoxFuture<'_, Option<Box<dyn Send + Sync>>> {
        Box::pin(async move {
            self.0
                .drain(timeout)
                .await
                .map(|guard| Box::new(guard) as Box<dyn Send + Sync>)
        })
    }

    fn snapshot_woven<'a>(&'a self, dest: &'a Path) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            self.0
                .state()
                .snapshot_woven(dest)
                .await
                .map_err(|e| e.to_string())
        })
    }
}
