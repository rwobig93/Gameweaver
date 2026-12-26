//! Records the Steam apps the sync could not import, so later runs skip them.

use std::collections::HashSet;

use gw_db::repo::steam_import_failures::{
    SqlSteamImportFailureRepo, SteamImportFailureRepo, SteamImportFailureRow,
};
use gw_db::{Db, DbError};
use jiff::{SignedDuration, Timestamp};

use crate::jobs::clock::stamp;

/// Failures after which an app is excluded.
pub const EXCLUDE_AFTER: i32 = 3;
/// Time before an app that failed but is not excluded is tried again.
pub const RETRY_AFTER: SignedDuration = SignedDuration::from_hours(24);
/// Time before an excluded app is tried again.
pub const RECHECK_AFTER: SignedDuration = SignedDuration::from_hours(24 * 7);

/// Why an app was not added: fetching or reading it failed. The table once held other reasons too.
pub const REASON_ERROR: &str = "error";

/// The failure table with the sync's exclusion rules.
#[derive(Debug, Clone)]
pub struct FailureLog {
    repo: SqlSteamImportFailureRepo,
}

impl FailureLog {
    /// The log over `db`.
    pub fn new(db: Db) -> Self {
        Self {
            repo: SqlSteamImportFailureRepo::new(db),
        }
    }

    /// App ids the sync leaves alone at `now`.
    pub async fn skipped(&self, now: Timestamp) -> Result<HashSet<i64>, DbError> {
        Ok(self
            .repo
            .skipped_ids(&stamp(now))
            .await?
            .into_iter()
            .collect())
    }

    /// Record one failure of `app_id`; after [`EXCLUDE_AFTER`] of them the app is excluded until
    /// the recheck time.
    pub async fn record(&self, app_id: i64, name: &str, now: Timestamp) -> Result<(), DbError> {
        let count = self
            .repo
            .get(app_id)
            .await?
            .map_or(1, |row| row.failure_count.saturating_add(1));
        let excluded = count >= EXCLUDE_AFTER;
        let wait = if excluded { RECHECK_AFTER } else { RETRY_AFTER };
        let next_recheck_at = now.checked_add(wait).ok().map(stamp);
        self.repo
            .upsert(&SteamImportFailureRow {
                app_id,
                name: super::client::clean_text(name, 128, false),
                reason: REASON_ERROR.to_owned(),
                failure_count: count,
                last_attempt_at: stamp(now),
                next_recheck_at,
                excluded,
            })
            .await
    }

    /// Forget the failures of `app_id`, for example after it was imported.
    pub async fn forget(&self, app_id: i64) -> Result<bool, DbError> {
        self.repo.clear(app_id).await
    }
}
