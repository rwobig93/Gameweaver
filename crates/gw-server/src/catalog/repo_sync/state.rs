//! What the runs of the sync leave for the next one and for the people who look.

use std::collections::BTreeMap;

use gw_db::Db;
use gw_db::DbError;
use gw_db::repo::catalog::{CatalogRepo, SqlCatalogRepo};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::fetch::Site;
use crate::auth::{now, timestamp};
use crate::catalog::collection::Edition;
use crate::servers::unusable;

/// How the last run ended.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = CatalogSyncStatus)]
pub enum Status {
    /// The sync has not run yet.
    #[default]
    Never,
    /// `catalog.source` is `off`.
    Off,
    /// `catalog.source` is `custom` and there is no address.
    NotConfigured,
    /// The custom source has no key and nobody confirmed that it may be used without one.
    ConfirmationNeeded,
    /// Nothing was published yet.
    NotPublished,
    /// The server has the newest catalog.
    Current,
    /// Every address that answered has an older catalog than the server.
    Behind,
    /// The newest catalog needs a newer server.
    NeedsNewerServer,
    /// No address gave a usable catalog.
    Failed,
}

/// What one address last answered.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SiteState {
    /// The address; another one starts anew.
    pub url: String,
    /// What to ask with, for the archive of `digest`.
    pub etag: Option<String>,
    /// Digest of the copy it had.
    pub digest: String,
    /// Key that signed it.
    pub key_id: String,
    /// Number of its publish.
    pub sequence: u64,
    /// When that was made.
    pub created_at: Option<Timestamp>,
    /// When it was last asked.
    pub checked_at: Option<String>,
    /// Why it gave nothing usable; empty when it did.
    pub error: String,
}

/// The document of the last runs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncState {
    /// How the last run ended.
    pub status: Status,
    /// In words, without secrets.
    pub message: String,
    /// When it ran.
    pub last_run_at: Option<String>,
    /// When a run last found a usable catalog.
    pub last_success_at: Option<String>,
    /// Runs without one since then.
    pub failures: u32,
    /// The source these numbers are about.
    pub scope: String,
    /// The address that gave the catalog in use.
    pub used: Option<Site>,
    /// The addresses by name.
    pub sites: BTreeMap<Site, SiteState>,
    /// When both public addresses were last compared.
    pub compared_at: Option<String>,
    /// What admins were told, by subject, so they hear of each thing once.
    pub told: BTreeMap<String, String>,
}

impl SyncState {
    /// The stored state; an unreadable one starts anew.
    pub async fn load(db: &Db) -> Result<Self, DbError> {
        let stored = SqlCatalogRepo::new(db.clone()).sync_state().await?;
        Ok(stored
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default())
    }

    /// Store it.
    pub async fn save(&self, db: &Db) -> Result<(), DbError> {
        let text = serde_json::to_string(self).unwrap_or_else(|_| "{}".to_owned());
        SqlCatalogRepo::new(db.clone())
            .set_sync_state(&text, &timestamp(now()))
            .await
    }

    /// The state for a run over `scope`; what is known about another source says nothing here.
    #[must_use]
    pub fn for_scope(mut self, scope: &str) -> Self {
        if self.scope != scope {
            self.failures = 0;
            self.last_success_at = None;
            self.used = None;
            scope.clone_into(&mut self.scope);
            self.told
                .retain(|subject, _| subject.starts_with("game:") || subject == unusable::SUBJECT);
        }
        self
    }

    /// What is known about `site` at `url`.
    pub fn site(&self, site: Site, url: &str) -> SiteState {
        self.sites
            .get(&site)
            .filter(|known| known.url == url)
            .cloned()
            .unwrap_or_else(|| SiteState {
                url: url.to_owned(),
                ..SiteState::default()
            })
    }

    /// Whether admins still have to hear `what` about `subject`; it counts as told from now on.
    pub fn tell(&mut self, subject: &str, what: &str) -> bool {
        self.told.insert(subject.to_owned(), what.to_owned()) != Some(what.to_owned())
    }

    /// `subject` is fine again, so the next trouble with it is news.
    pub fn settled(&mut self, subject: &str) {
        self.told.remove(subject);
    }
}

impl SiteState {
    /// The publish it had when it was last asked.
    pub fn edition(&self, rank: usize) -> Edition {
        Edition {
            rank,
            sequence: self.sequence,
            created_at: self.created_at,
            commit: String::new(),
            key_id: self.key_id.clone(),
            digest: self.digest.clone(),
        }
    }

    /// It has `edition` and `etag` names its archive.
    pub fn has(&mut self, edition: &Edition, etag: Option<String>) {
        self.etag = etag;
        self.digest.clone_from(&edition.digest);
        self.key_id.clone_from(&edition.key_id);
        self.sequence = edition.sequence;
        self.created_at = edition.created_at;
        self.error.clear();
    }

    /// It gave nothing usable because of `reason`.
    pub fn failed(&mut self, reason: &str) {
        self.etag = None;
        reason.clone_into(&mut self.error);
    }
}
