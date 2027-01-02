//! Steam as a source of games: the catalog sync and the build version check.
//!
//! [`SteamCatalog`] holds what both jobs and the manual triggers need. The sync takes
//! the list of dedicated servers compiled into this server ([`servers::ServerList`]), looks new
//! entries up in a pipeline of [`sync_job::SyncStage`]s and adds them; the version check reads the
//! public build id of games that have servers. Everything goes through one shared, paced
//! [`client::SteamClient`].

pub mod branches;
pub mod client;
pub mod failures;
pub mod matcher;
pub mod servers;
pub mod settings;
pub mod sync_job;
pub mod version_job;

use std::sync::{Arc, OnceLock};

use gw_db::Db;

use crate::app::AppState;
use crate::error::ApiError;
use crate::events::EventBus;
use crate::jobs::Progress;
use crate::settings::Settings;

use client::{SteamClient, SteamError};
use matcher::Matcher;
use servers::ServerList;

use super::collection::Catalog;
use super::repo_sync::store::{CatalogStore, Selection};
use settings::SYNC_ENABLED_SETTING;
pub use settings::register_settings;
use sync_job::SyncStage;

static SHARED_CLIENT: OnceLock<Arc<SteamClient>> = OnceLock::new();

/// The process-wide client for the real Steam hosts; sharing it keeps the request pacing
/// across jobs and manual triggers.
pub fn shared_client() -> Result<Arc<SteamClient>, SteamError> {
    if let Some(client) = SHARED_CLIENT.get() {
        return Ok(Arc::clone(client));
    }
    let client = Arc::new(SteamClient::production()?);
    Ok(Arc::clone(SHARED_CLIENT.get_or_init(|| client)))
}

/// What the Steam jobs work with.
#[derive(Clone)]
pub struct SteamCatalog {
    pub(crate) db: Db,
    pub(crate) settings: Option<Arc<Settings>>,
    pub(crate) events: Arc<EventBus>,
    pub(crate) client: Arc<SteamClient>,
    pub(crate) stages: Vec<Arc<dyn SyncStage>>,
    pub(crate) matcher: Option<Matcher>,
    pub(crate) servers: Option<ServerList>,
    pub(crate) store: Option<Arc<CatalogStore>>,
    pub(crate) progress: Progress,
}

impl std::fmt::Debug for SteamCatalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SteamCatalog").finish_non_exhaustive()
    }
}

impl SteamCatalog {
    /// The catalog over `client` with the default sync stages.
    pub fn new(
        db: Db,
        settings: Option<Arc<Settings>>,
        events: Arc<EventBus>,
        client: Arc<SteamClient>,
    ) -> Self {
        Self {
            db,
            settings,
            events,
            client,
            stages: sync_job::default_stages(),
            matcher: None,
            servers: None,
            store: None,
            progress: Progress::detached(),
        }
    }

    /// Report to `progress` what the sync and the version check do.
    #[must_use]
    pub fn with_progress(mut self, progress: &Progress) -> Self {
        self.progress = progress.clone();
        self
    }

    /// The catalog of a running server, over the shared client.
    pub fn from_state(state: &AppState) -> Result<Self, ApiError> {
        let client = shared_client().map_err(ApiError::internal)?;
        Ok(Self::new(
            state.db()?.clone(),
            state.settings.clone(),
            Arc::clone(&state.events),
            client,
        )
        .with_catalog(Some(Arc::clone(&state.catalog))))
    }

    /// Take the list of servers and the entries of new games from the catalog in `store`.
    #[must_use]
    pub fn with_catalog(mut self, store: Option<Arc<CatalogStore>>) -> Self {
        self.store = store;
        self
    }

    /// The game catalog in use, if it can be read.
    pub(crate) async fn games_catalog(&self) -> Option<Arc<Catalog>> {
        let store = self.store.as_ref()?;
        match store
            .current(&Selection::of(self.settings.as_deref()))
            .await
        {
            Ok(catalog) => Some(catalog),
            Err(error) => {
                tracing::warn!(%error, "the Steam sync cannot read the game catalog");
                None
            }
        }
    }

    /// Replace the sync stages; the filter pipeline of the sync lives here.
    #[must_use]
    pub fn with_stages(mut self, stages: Vec<Arc<dyn SyncStage>>) -> Self {
        self.stages = stages;
        self
    }

    /// Whether the operator turned the sync on.
    pub fn sync_enabled(&self) -> bool {
        self.settings
            .as_ref()
            .and_then(|s| s.get::<bool>(SYNC_ENABLED_SETTING).ok())
            .unwrap_or(false)
    }

    /// Use `matcher` instead of the configured patterns.
    #[must_use]
    pub fn with_matcher(mut self, matcher: Matcher) -> Self {
        self.matcher = Some(matcher);
        self
    }

    /// Use `servers` instead of the list of the catalog.
    #[must_use]
    pub fn with_servers(mut self, servers: ServerList) -> Self {
        self.servers = Some(servers);
        self
    }

    /// The patterns that leave entries out.
    pub(crate) fn matcher(&self) -> Matcher {
        self.matcher
            .clone()
            .unwrap_or_else(|| settings::load_matcher(self.settings.as_ref()))
    }
}
