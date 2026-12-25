//! The server's own copies of game art: which file belongs to which game, kind and source, and
//! when the next attempt to fetch it is due. The files themselves live in the data directory.

use std::future::Future;

use crate::{Db, DbError};

/// `kind` of a game's tall tile image.
pub const KIND_COVER: &str = "cover";
/// `kind` of a game's wide header image.
pub const KIND_HEADER: &str = "header";
/// `source` of the default from Steam.
pub const SOURCE_STEAM: &str = "steam";
/// `source` of the copy of a link an admin set.
pub const SOURCE_CUSTOM: &str = "custom";

/// One row of `game_images`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct GameImageRow {
    /// The game.
    pub game_id: String,
    /// [`KIND_COVER`] or [`KIND_HEADER`].
    pub kind: String,
    /// [`SOURCE_STEAM`] or [`SOURCE_CUSTOM`].
    pub source: String,
    /// What the copy was made for: `app:<id>`, `server:<id>` or the admin's link.
    pub origin: String,
    /// Address the stored copy was read from; empty without a copy.
    pub remote_url: String,
    /// Lower-case hex SHA-256 of the stored file; empty when there is no copy.
    pub sha256: String,
    /// Size of the stored file.
    pub size_bytes: i64,
    /// When the copy was last fetched or confirmed.
    pub fetched_at: Option<String>,
    /// Definite failures since the last success.
    pub failures: i32,
    /// When the image is looked at again.
    pub next_attempt_at: String,
}

/// Storage for the game image records.
pub trait GameImageRepo: Send + Sync {
    /// Insert the row or replace the one of the same game, kind and source. Fails when the game
    /// does not exist.
    fn upsert(&self, row: &GameImageRow) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Every row.
    fn all(&self) -> impl Future<Output = Result<Vec<GameImageRow>, DbError>> + Send;
    /// The rows of the games with one of `ids`.
    fn for_games(
        &self,
        ids: &[String],
    ) -> impl Future<Output = Result<Vec<GameImageRow>, DbError>> + Send;
    /// Delete the row of `game_id`, `kind` and `source` if it was made for `origin`; whether one
    /// was deleted.
    fn delete(
        &self,
        game_id: &str,
        kind: &str,
        source: &str,
        origin: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Bytes of the distinct files the rows name.
    fn stored_bytes(&self) -> impl Future<Output = Result<u64, DbError>> + Send;
}

/// [`GameImageRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlGameImageRepo {
    db: Db,
}

impl SqlGameImageRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

mod sql {
    pub const SELECT: &str = "SELECT game_id, kind, source, origin, remote_url, sha256, \
        size_bytes, fetched_at, failures, next_attempt_at FROM game_images";
    pub const UPSERT: &str = "INSERT INTO game_images (game_id, kind, source, origin, remote_url, \
        sha256, size_bytes, fetched_at, failures, next_attempt_at) \
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) \
        ON CONFLICT (game_id, kind, source) DO UPDATE SET origin = excluded.origin, \
        remote_url = excluded.remote_url, sha256 = excluded.sha256, \
        size_bytes = excluded.size_bytes, fetched_at = excluded.fetched_at, \
        failures = excluded.failures, next_attempt_at = excluded.next_attempt_at";
    pub const DELETE: &str = "DELETE FROM game_images \
        WHERE game_id = $1 AND kind = $2 AND source = $3 AND origin = $4";
    pub const STORED: &str = "SELECT CAST(COALESCE(SUM(size_bytes), 0) AS BIGINT) FROM \
        (SELECT DISTINCT sha256, size_bytes FROM game_images WHERE sha256 <> '') AS files";
}

impl GameImageRepo for SqlGameImageRepo {
    async fn upsert(&self, row: &GameImageRow) -> Result<(), DbError> {
        macro_rules! run {
            ($pool:expr) => {
                sqlx::query(sql::UPSERT)
                    .bind(&row.game_id)
                    .bind(&row.kind)
                    .bind(&row.source)
                    .bind(&row.origin)
                    .bind(&row.remote_url)
                    .bind(&row.sha256)
                    .bind(row.size_bytes)
                    .bind(&row.fetched_at)
                    .bind(row.failures)
                    .bind(&row.next_attempt_at)
                    .execute($pool)
                    .await?
            };
        }
        match &self.db {
            Db::Sqlite(p) => {
                run!(&p.writer);
            }
            Db::Postgres(p) => {
                run!(&p.pool);
            }
        }
        Ok(())
    }

    async fn all(&self) -> Result<Vec<GameImageRow>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => sqlx::query_as(sql::SELECT).fetch_all(&p.reader).await?,
            Db::Postgres(p) => sqlx::query_as(sql::SELECT).fetch_all(&p.pool).await?,
        })
    }

    async fn for_games(&self, ids: &[String]) -> Result<Vec<GameImageRow>, DbError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let marks: Vec<String> = (1..=ids.len()).map(|n| format!("${n}")).collect();
        let text = format!("{} WHERE game_id IN ({})", sql::SELECT, marks.join(", "));
        macro_rules! run {
            ($pool:expr) => {{
                let mut query = sqlx::query_as::<_, GameImageRow>(sqlx::AssertSqlSafe(text));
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

    async fn delete(
        &self,
        game_id: &str,
        kind: &str,
        source: &str,
        origin: &str,
    ) -> Result<bool, DbError> {
        macro_rules! run {
            ($pool:expr) => {
                sqlx::query(sql::DELETE)
                    .bind(game_id)
                    .bind(kind)
                    .bind(source)
                    .bind(origin)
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

    async fn stored_bytes(&self) -> Result<u64, DbError> {
        let total: i64 = match &self.db {
            Db::Sqlite(p) => sqlx::query_scalar(sql::STORED).fetch_one(&p.reader).await?,
            Db::Postgres(p) => sqlx::query_scalar(sql::STORED).fetch_one(&p.pool).await?,
        };
        Ok(u64::try_from(total).unwrap_or(0))
    }
}
