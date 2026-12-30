//! The Steam branches the servers of a game are installed from, with their newest builds.
//!
//! Rows go with the game. The default branch has none; its build is the version of the game.

use std::future::Future;

use crate::{Db, DbError};

/// One row of `game_steam_branches`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct SteamBranchRow {
    /// The game.
    pub game_id: String,
    /// The hosts it is for: `windows` or `linux`.
    pub os: String,
    /// Name of the branch.
    pub branch: String,
    /// Newest build; empty until a check found one.
    pub build_id: String,
    /// When a check last found the branch.
    pub checked_at: Option<String>,
}

/// Storage for the Steam branches of games.
pub trait SteamBranchRepo: Send + Sync {
    /// The branches of a game.
    fn list(
        &self,
        game_id: &str,
    ) -> impl Future<Output = Result<Vec<SteamBranchRow>, DbError>> + Send;
    /// Remember a branch that an install is about to use; a known one stays as it is.
    /// [`DbError::Conflict`] when the game is unknown.
    fn note(
        &self,
        game_id: &str,
        os: &str,
        branch: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Store what a check found. [`DbError::Conflict`] when the game is unknown.
    fn record(&self, row: &SteamBranchRow) -> impl Future<Output = Result<(), DbError>> + Send;
}

const LIST: &str = "SELECT game_id, os, branch, build_id, checked_at FROM game_steam_branches \
    WHERE game_id = $1 ORDER BY os, branch";
const NOTE: &str = "INSERT INTO game_steam_branches (game_id, os, branch) VALUES ($1, $2, $3) \
    ON CONFLICT (game_id, os, branch) DO NOTHING";
const RECORD: &str = "INSERT INTO game_steam_branches (game_id, os, branch, build_id, checked_at) \
    VALUES ($1, $2, $3, $4, $5) ON CONFLICT (game_id, os, branch) DO UPDATE SET \
    build_id = excluded.build_id, checked_at = excluded.checked_at";

/// [`SteamBranchRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlSteamBranchRepo {
    db: Db,
}

impl SqlSteamBranchRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

impl SteamBranchRepo for SqlSteamBranchRepo {
    async fn list(&self, game_id: &str) -> Result<Vec<SteamBranchRow>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(LIST)
                    .bind(game_id)
                    .fetch_all(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(LIST)
                    .bind(game_id)
                    .fetch_all(&p.pool)
                    .await?
            }
        })
    }

    async fn note(&self, game_id: &str, os: &str, branch: &str) -> Result<(), DbError> {
        macro_rules! run {
            ($pool:expr) => {{
                sqlx::query(NOTE)
                    .bind(game_id)
                    .bind(os)
                    .bind(branch)
                    .execute($pool)
                    .await?;
            }};
        }
        match &self.db {
            Db::Sqlite(p) => run!(&p.writer),
            Db::Postgres(p) => run!(&p.pool),
        }
        Ok(())
    }

    async fn record(&self, row: &SteamBranchRow) -> Result<(), DbError> {
        macro_rules! run {
            ($pool:expr) => {{
                sqlx::query(RECORD)
                    .bind(&row.game_id)
                    .bind(&row.os)
                    .bind(&row.branch)
                    .bind(&row.build_id)
                    .bind(&row.checked_at)
                    .execute($pool)
                    .await?;
            }};
        }
        match &self.db {
            Db::Sqlite(p) => run!(&p.writer),
            Db::Postgres(p) => run!(&p.pool),
        }
        Ok(())
    }
}
