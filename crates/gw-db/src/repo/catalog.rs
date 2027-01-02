//! The game catalog's sync: which publish was accepted from which source, what the last runs
//! found, and the entry each game last got.
//!
//! Timestamps are fixed-width RFC 3339 UTC text supplied by the caller.

use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

/// One row of `catalog_trust`: the highest publish accepted from a source with one key.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct CatalogTrustRow {
    /// The source; sources that publish the same content share one scope.
    pub scope: String,
    /// Id of the signing key, 16 hex digits.
    pub key_id: String,
    /// The number of the publish.
    pub sequence: i64,
    /// SHA-256 of its index.
    pub digest: String,
    /// When it was accepted.
    pub accepted_at: String,
}

/// One row of `game_catalog`: what a game last got from its entry and what waits.
#[derive(Debug, Clone, Default, PartialEq, Eq, sqlx::FromRow)]
pub struct GameCatalogRow {
    /// The game.
    pub game_id: String,
    /// Digest of the entry the game has; empty when it never got one.
    pub applied_digest: String,
    /// The descriptive fields of that entry as JSON.
    pub applied_info: String,
    /// Its `paths_revision`.
    pub paths_revision: i64,
    /// Lowest Woven version that can run its definition; empty for any.
    pub min_woven_version: String,
    /// When the game got it.
    pub applied_at: Option<String>,
    /// Digest of the entry that was not applied; empty when nothing waits.
    pub held_digest: String,
    /// `new_issues`, `missing_ports`, `paths_changed` or `refused`; empty when nothing waits.
    pub held_reason: String,
    /// What stands in the way, as a JSON list.
    pub held_details: String,
    /// Since when this entry waits.
    pub held_at: Option<String>,
}

impl GameCatalogRow {
    /// The same row with nothing waiting.
    #[must_use]
    pub fn released(self) -> Self {
        Self {
            held_digest: String::new(),
            held_reason: String::new(),
            held_details: "[]".to_owned(),
            held_at: None,
            ..self
        }
    }
}

/// Storage of the catalog sync.
pub trait CatalogRepo: Send + Sync {
    /// The accepted publishes of a source, one per key.
    fn trust(
        &self,
        scope: &str,
    ) -> impl Future<Output = Result<Vec<CatalogTrustRow>, DbError>> + Send;
    /// Record an accepted publish. A stored number never goes down: a row with a lower or equal
    /// one changes nothing and answers `false`.
    fn accept(&self, row: &CatalogTrustRow) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// The document of the last runs; `None` before the first.
    fn sync_state(&self) -> impl Future<Output = Result<Option<String>, DbError>> + Send;
    /// Replace the document of the last runs.
    fn set_sync_state(
        &self,
        json: &str,
        at: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// The rows of every game that has one, by game id.
    fn games(&self) -> impl Future<Output = Result<Vec<GameCatalogRow>, DbError>> + Send;
    /// The rows of the games with one of `ids`.
    fn for_games(
        &self,
        ids: &[String],
    ) -> impl Future<Output = Result<Vec<GameCatalogRow>, DbError>> + Send;
    /// The row of one game.
    fn game(
        &self,
        game_id: &str,
    ) -> impl Future<Output = Result<Option<GameCatalogRow>, DbError>> + Send;
    /// [`Self::game`] inside `tx`.
    fn game_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
    ) -> impl Future<Output = Result<Option<GameCatalogRow>, DbError>> + Send;
    /// Insert or replace the row of a game.
    fn put_game_in(
        &self,
        tx: &mut Tx,
        row: &GameCatalogRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Drop the row of a game, which has no entry any more.
    fn forget_game_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
}

/// [`CatalogRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlCatalogRepo {
    db: Db,
}

impl SqlCatalogRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

macro_rules! game_columns {
    () => {
        "game_id, applied_digest, applied_info, paths_revision, min_woven_version, applied_at, \
         held_digest, held_reason, held_details, held_at"
    };
}

mod sql {
    pub const TRUST: &str = "SELECT scope, key_id, sequence, digest, accepted_at \
        FROM catalog_trust WHERE scope = $1 ORDER BY key_id";
    pub const ACCEPT: &str = "INSERT INTO catalog_trust (scope, key_id, sequence, digest, \
        accepted_at) VALUES ($1, $2, $3, $4, $5) ON CONFLICT (scope, key_id) DO UPDATE SET \
        sequence = excluded.sequence, digest = excluded.digest, \
        accepted_at = excluded.accepted_at WHERE excluded.sequence > catalog_trust.sequence";
    pub const STATE: &str = "SELECT state_json FROM catalog_sync WHERE id = 1";
    pub const SET_STATE: &str = "INSERT INTO catalog_sync (id, state_json, updated_at) \
        VALUES (1, $1, $2) ON CONFLICT (id) DO UPDATE SET state_json = excluded.state_json, \
        updated_at = excluded.updated_at";
    pub const GAMES: &str = concat!(
        "SELECT ",
        game_columns!(),
        " FROM game_catalog ORDER BY game_id"
    );
    pub const GAMES_IN: &str = concat!(
        "SELECT ",
        game_columns!(),
        " FROM game_catalog WHERE game_id IN ("
    );
    pub const GAME: &str = concat!(
        "SELECT ",
        game_columns!(),
        " FROM game_catalog WHERE game_id = $1"
    );
    pub const PUT_GAME: &str = concat!(
        "INSERT INTO game_catalog (",
        game_columns!(),
        ") VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) \
         ON CONFLICT (game_id) DO UPDATE SET applied_digest = excluded.applied_digest, \
         applied_info = excluded.applied_info, paths_revision = excluded.paths_revision, \
         min_woven_version = excluded.min_woven_version, applied_at = excluded.applied_at, \
         held_digest = excluded.held_digest, held_reason = excluded.held_reason, \
         held_details = excluded.held_details, held_at = excluded.held_at"
    );
    pub const FORGET_GAME: &str = "DELETE FROM game_catalog WHERE game_id = $1";
}

impl CatalogRepo for SqlCatalogRepo {
    async fn trust(&self, scope: &str) -> Result<Vec<CatalogTrustRow>, DbError> {
        macro_rules! run {
            ($pool:expr) => {
                sqlx::query_as(sql::TRUST)
                    .bind(scope)
                    .fetch_all($pool)
                    .await?
            };
        }
        Ok(match &self.db {
            Db::Sqlite(p) => run!(&p.reader),
            Db::Postgres(p) => run!(&p.pool),
        })
    }

    async fn accept(&self, row: &CatalogTrustRow) -> Result<bool, DbError> {
        macro_rules! run {
            ($pool:expr) => {
                sqlx::query(sql::ACCEPT)
                    .bind(&row.scope)
                    .bind(&row.key_id)
                    .bind(row.sequence)
                    .bind(&row.digest)
                    .bind(&row.accepted_at)
                    .execute($pool)
                    .await?
                    .rows_affected()
            };
        }
        let affected = match &self.db {
            Db::Sqlite(p) => run!(&p.writer),
            Db::Postgres(p) => run!(&p.pool),
        };
        Ok(affected > 0)
    }

    async fn sync_state(&self) -> Result<Option<String>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_scalar(sql::STATE)
                    .fetch_optional(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_scalar(sql::STATE)
                    .fetch_optional(&p.pool)
                    .await?
            }
        })
    }

    async fn set_sync_state(&self, json: &str, at: &str) -> Result<(), DbError> {
        macro_rules! run {
            ($pool:expr) => {
                sqlx::query(sql::SET_STATE)
                    .bind(json)
                    .bind(at)
                    .execute($pool)
                    .await?
                    .rows_affected()
            };
        }
        match &self.db {
            Db::Sqlite(p) => run!(&p.writer),
            Db::Postgres(p) => run!(&p.pool),
        };
        Ok(())
    }

    async fn games(&self) -> Result<Vec<GameCatalogRow>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => sqlx::query_as(sql::GAMES).fetch_all(&p.reader).await?,
            Db::Postgres(p) => sqlx::query_as(sql::GAMES).fetch_all(&p.pool).await?,
        })
    }

    async fn for_games(&self, ids: &[String]) -> Result<Vec<GameCatalogRow>, DbError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let marks: Vec<String> = (1..=ids.len()).map(|n| format!("${n}")).collect();
        let text = format!("{}{})", sql::GAMES_IN, marks.join(", "));
        macro_rules! run {
            ($pool:expr) => {{
                let mut query = sqlx::query_as(sqlx::AssertSqlSafe(text));
                for id in ids {
                    query = query.bind(id);
                }
                query.fetch_all($pool).await?
            }};
        }
        Ok(match &self.db {
            Db::Sqlite(p) => run!(&p.reader),
            Db::Postgres(p) => run!(&p.pool),
        })
    }

    async fn game(&self, game_id: &str) -> Result<Option<GameCatalogRow>, DbError> {
        macro_rules! run {
            ($pool:expr) => {
                sqlx::query_as(sql::GAME)
                    .bind(game_id)
                    .fetch_optional($pool)
                    .await?
            };
        }
        Ok(match &self.db {
            Db::Sqlite(p) => run!(&p.reader),
            Db::Postgres(p) => run!(&p.pool),
        })
    }

    async fn game_in(&self, tx: &mut Tx, game_id: &str) -> Result<Option<GameCatalogRow>, DbError> {
        macro_rules! run {
            ($c:expr) => {
                sqlx::query_as(sql::GAME)
                    .bind(game_id)
                    .fetch_optional($c)
                    .await?
            };
        }
        Ok(match tx.conn() {
            TxConn::Sqlite(c) => run!(c),
            TxConn::Postgres(c) => run!(c),
        })
    }

    async fn put_game_in(&self, tx: &mut Tx, row: &GameCatalogRow) -> Result<(), DbError> {
        macro_rules! run {
            ($c:expr) => {
                sqlx::query(sql::PUT_GAME)
                    .bind(&row.game_id)
                    .bind(&row.applied_digest)
                    .bind(&row.applied_info)
                    .bind(row.paths_revision)
                    .bind(&row.min_woven_version)
                    .bind(&row.applied_at)
                    .bind(&row.held_digest)
                    .bind(&row.held_reason)
                    .bind(&row.held_details)
                    .bind(&row.held_at)
                    .execute($c)
                    .await?
                    .rows_affected()
            };
        }
        match tx.conn() {
            TxConn::Sqlite(c) => run!(c),
            TxConn::Postgres(c) => run!(c),
        };
        Ok(())
    }

    async fn forget_game_in(&self, tx: &mut Tx, game_id: &str) -> Result<(), DbError> {
        macro_rules! run {
            ($c:expr) => {
                sqlx::query(sql::FORGET_GAME)
                    .bind(game_id)
                    .execute($c)
                    .await?
                    .rows_affected()
            };
        }
        match tx.conn() {
            TxConn::Sqlite(c) => run!(c),
            TxConn::Postgres(c) => run!(c),
        };
        Ok(())
    }
}
