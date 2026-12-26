//! The server's own copies of game art: which file belongs to which game, kind and source, and
//! when the next attempt to fetch it is due. The files themselves live in the data directory.
//!
//! Images an admin uploaded are kept here with their bytes, because nothing could fetch them
//! again. A game has an upload or a link for a kind, never both: every method that sets one
//! locks the game first and removes the other in the same transaction, and
//! [`GameRepo::update_in`](super::games::GameRepo::update_in) drops a link that meets an upload.

use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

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

/// Most bytes of an uploaded image, as stored.
pub const MAX_UPLOAD_BYTES: usize = 4 * 1024 * 1024;

/// One row of `game_image_uploads` without the image itself.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct GameImageUpload {
    /// The game.
    pub game_id: String,
    /// [`KIND_COVER`] or [`KIND_HEADER`].
    pub kind: String,
    /// Lower-case hex SHA-256 of the image.
    pub sha256: String,
    /// When it was uploaded.
    pub uploaded_at: String,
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
    /// Bytes of the distinct files the rows name; uploads are not among them.
    fn stored_bytes(&self) -> impl Future<Output = Result<u64, DbError>> + Send;
    /// Every upload, without the images.
    fn uploads(&self) -> impl Future<Output = Result<Vec<GameImageUpload>, DbError>> + Send;
    /// The uploads of the games with one of `ids`, without the images.
    fn uploads_for(
        &self,
        ids: &[String],
    ) -> impl Future<Output = Result<Vec<GameImageUpload>, DbError>> + Send;
    /// The bytes of the uploaded image of `game_id` and `kind` while its hash is `sha256`.
    fn upload_bytes(
        &self,
        game_id: &str,
        kind: &str,
        sha256: &str,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, DbError>> + Send;
    /// Make `bytes` the image of a game instead of an earlier upload or a link, and mark the game
    /// as changed; [`DbError::NotFound`] when the game is unknown.
    fn put_upload_in(
        &self,
        tx: &mut Tx,
        upload: &GameImageUpload,
        bytes: &[u8],
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Remove the upload of `game_id` and `kind`; whether there was one.
    /// [`DbError::NotFound`] when the game is unknown.
    fn delete_upload_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
        kind: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Remove the upload or the link of `game_id` and `kind` and mark the game as changed at
    /// `at`; whether there was one. [`DbError::NotFound`] when the game is unknown.
    fn clear_custom_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
        kind: &str,
        at: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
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
    pub const UPLOADS: &str = "SELECT game_id, kind, sha256, uploaded_at FROM game_image_uploads";
    pub const UPLOAD_BYTES: &str = "SELECT bytes FROM game_image_uploads \
        WHERE game_id = $1 AND kind = $2 AND sha256 = $3";
    pub const PUT_UPLOAD: &str = "INSERT INTO game_image_uploads \
        (game_id, kind, sha256, uploaded_at, bytes) VALUES ($1, $2, $3, $4, $5) \
        ON CONFLICT (game_id, kind) DO UPDATE SET sha256 = excluded.sha256, \
        uploaded_at = excluded.uploaded_at, bytes = excluded.bytes";
    pub const DELETE_UPLOAD: &str =
        "DELETE FROM game_image_uploads WHERE game_id = $1 AND kind = $2";
    /// The write transaction of SQLite already excludes every other writer.
    pub const LOCK_SQLITE: &str = "SELECT id FROM games WHERE id = $1";
    pub const LOCK_PG: &str = "SELECT id FROM games WHERE id = $1 FOR UPDATE";
    pub const CLEAR_COVER: &str = "UPDATE games SET cover_image_url = '' \
        WHERE id = $1 AND cover_image_url <> ''";
    pub const CLEAR_HEADER: &str = "UPDATE games SET header_image_url = '' \
        WHERE id = $1 AND header_image_url <> ''";
    pub const TOUCH: &str = "UPDATE games SET updated_at = $2 WHERE id = $1";
}

/// The statement that removes the link of `kind`.
fn clear_link(kind: &str) -> Result<&'static str, DbError> {
    match kind {
        KIND_COVER => Ok(sql::CLEAR_COVER),
        KIND_HEADER => Ok(sql::CLEAR_HEADER),
        _ => Err(DbError::NotFound),
    }
}

/// Keep every other change of the game out until the transaction ends. Taken before any row of
/// `game_image_uploads`, so two changes of one game wait for each other instead of deadlocking.
async fn lock_game(tx: &mut Tx, game_id: &str) -> Result<(), DbError> {
    let found: Option<String> = match tx.conn() {
        TxConn::Sqlite(c) => {
            sqlx::query_scalar(sql::LOCK_SQLITE)
                .bind(game_id)
                .fetch_optional(c)
                .await?
        }
        TxConn::Postgres(c) => {
            sqlx::query_scalar(sql::LOCK_PG)
                .bind(game_id)
                .fetch_optional(c)
                .await?
        }
    };
    found.map(|_| ()).ok_or(DbError::NotFound)
}

/// Run `statement` with text parameters; how many rows it changed.
async fn change(tx: &mut Tx, statement: &'static str, binds: &[&str]) -> Result<u64, DbError> {
    macro_rules! run {
        ($c:expr) => {{
            let mut query = sqlx::query(statement);
            for bind in binds {
                query = query.bind(*bind);
            }
            query.execute($c).await?.rows_affected()
        }};
    }
    Ok(match tx.conn() {
        TxConn::Sqlite(c) => run!(c),
        TxConn::Postgres(c) => run!(c),
    })
}

/// The rows `$select` finds for the games with one of `$ids`.
macro_rules! of_games {
    ($db:expr, $select:expr, $ids:expr) => {{
        if $ids.is_empty() {
            return Ok(Vec::new());
        }
        let marks: Vec<String> = (1..=$ids.len()).map(|n| format!("${n}")).collect();
        let text = format!("{} WHERE game_id IN ({})", $select, marks.join(", "));
        macro_rules! run {
            ($pool:expr) => {{
                let mut query = sqlx::query_as(sqlx::AssertSqlSafe(text));
                for id in $ids {
                    query = query.bind(id);
                }
                query.fetch_all($pool).await?
            }};
        }
        Ok(match $db {
            Db::Sqlite(p) => run!(&p.reader),
            Db::Postgres(p) => run!(&p.pool),
        })
    }};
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
        of_games!(&self.db, sql::SELECT, ids)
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

    async fn uploads(&self) -> Result<Vec<GameImageUpload>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => sqlx::query_as(sql::UPLOADS).fetch_all(&p.reader).await?,
            Db::Postgres(p) => sqlx::query_as(sql::UPLOADS).fetch_all(&p.pool).await?,
        })
    }

    async fn uploads_for(&self, ids: &[String]) -> Result<Vec<GameImageUpload>, DbError> {
        of_games!(&self.db, sql::UPLOADS, ids)
    }

    async fn upload_bytes(
        &self,
        game_id: &str,
        kind: &str,
        sha256: &str,
    ) -> Result<Option<Vec<u8>>, DbError> {
        macro_rules! run {
            ($pool:expr) => {
                sqlx::query_scalar(sql::UPLOAD_BYTES)
                    .bind(game_id)
                    .bind(kind)
                    .bind(sha256)
                    .fetch_optional($pool)
                    .await?
            };
        }
        Ok(match &self.db {
            Db::Sqlite(p) => run!(&p.reader),
            Db::Postgres(p) => run!(&p.pool),
        })
    }

    async fn put_upload_in(
        &self,
        tx: &mut Tx,
        upload: &GameImageUpload,
        bytes: &[u8],
    ) -> Result<(), DbError> {
        lock_game(tx, &upload.game_id).await?;
        change(tx, clear_link(&upload.kind)?, &[&upload.game_id]).await?;
        macro_rules! run {
            ($c:expr) => {
                sqlx::query(sql::PUT_UPLOAD)
                    .bind(&upload.game_id)
                    .bind(&upload.kind)
                    .bind(&upload.sha256)
                    .bind(&upload.uploaded_at)
                    .bind(bytes)
                    .execute($c)
                    .await
                    .map(|_| ())?
            };
        }
        match tx.conn() {
            TxConn::Sqlite(c) => run!(c),
            TxConn::Postgres(c) => run!(c),
        }
        change(tx, sql::TOUCH, &[&upload.game_id, &upload.uploaded_at]).await?;
        Ok(())
    }

    async fn delete_upload_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
        kind: &str,
    ) -> Result<bool, DbError> {
        lock_game(tx, game_id).await?;
        Ok(change(tx, sql::DELETE_UPLOAD, &[game_id, kind]).await? > 0)
    }

    async fn clear_custom_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
        kind: &str,
        at: &str,
    ) -> Result<bool, DbError> {
        let upload = self.delete_upload_in(tx, game_id, kind).await?;
        let link = change(tx, clear_link(kind)?, &[game_id]).await? > 0;
        if upload || link {
            change(tx, sql::TOUCH, &[game_id, at]).await?;
        }
        Ok(upload || link)
    }
}
