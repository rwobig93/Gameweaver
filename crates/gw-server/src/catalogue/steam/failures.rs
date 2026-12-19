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
/// Time before an excluded app, except a non-game, is tried again.
pub const RECHECK_AFTER: SignedDuration = SignedDuration::from_hours(24 * 7);

/// Why an app was not imported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureReason {
    /// The store says it is not a game (DLC, demo, soundtrack and so on).
    NotGame,
    /// A game without a dedicated server.
    NoServer,
    /// A server app without a base game.
    NoMatch,
    /// A server app with several possible base games.
    Ambiguous,
    /// Fetching or reading the app failed.
    Error,
}

impl FailureReason {
    /// Stored and wire form.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotGame => "not_game",
            Self::NoServer => "no_server",
            Self::NoMatch => "no_match",
            Self::Ambiguous => "ambiguous",
            Self::Error => "error",
        }
    }
}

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

    /// Record one failure of `app_id`. A non-game, and a server app that is no dedicated
    /// server, is excluded at once (the latter until the recheck time); any other reason
    /// excludes the app after [`EXCLUDE_AFTER`] failures until the recheck time.
    pub async fn record(
        &self,
        app_id: i64,
        name: &str,
        reason: FailureReason,
        now: Timestamp,
    ) -> Result<(), DbError> {
        let count = self
            .repo
            .get(app_id)
            .await?
            .map_or(1, |row| row.failure_count.saturating_add(1));
        let excluded = matches!(reason, FailureReason::NotGame | FailureReason::NoServer)
            || count >= EXCLUDE_AFTER;
        let next_recheck_at = match (reason, excluded) {
            (FailureReason::NotGame, _) => None,
            (_, true) => now.checked_add(RECHECK_AFTER).ok().map(stamp),
            (_, false) => now.checked_add(RETRY_AFTER).ok().map(stamp),
        };
        self.repo
            .upsert(&SteamImportFailureRow {
                app_id,
                name: super::client::clean_text(name, 128, false),
                reason: reason.as_str().to_owned(),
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
