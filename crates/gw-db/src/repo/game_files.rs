//! Files of manual games and the per-game version check configuration.
//!
//! Timestamps are fixed-width RFC 3339 UTC text supplied by the caller. A game has at most one
//! current file for every host and one for each operating system;
//! [`GameFileRepo::set_current_in`] moves the flag inside the caller's transaction so readers
//! never see two or none.

use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

/// One row of `game_files`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct GameFileRow {
    /// Row id (`UUIDv7`); also the stored file's name.
    pub id: String,
    /// The game.
    pub game_id: String,
    /// Version the file carries.
    pub version: String,
    /// The hosts it is for: `windows`, `linux` or empty for all.
    pub os: String,
    /// Name the upload had; metadata only, never a path.
    pub filename: String,
    /// `binary`, `zip`, `tar_gz` or `tar_xz`.
    pub format: String,
    /// Size in bytes.
    pub size: i64,
    /// SHA-256 of the content, lowercase hex.
    pub sha256: String,
    /// Location below the data directory.
    pub storage_path: String,
    /// The account that uploaded it; `None` when the server fetched it or the account is gone.
    pub uploaded_by: Option<String>,
    /// Creation time.
    pub created_at: String,
    /// The file servers install now, on the hosts it is for.
    pub is_current: bool,
    /// Free text.
    pub notes: String,
}

/// One row of `game_version_checks`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct VersionCheckRow {
    /// The game.
    pub game_id: String,
    /// The hourly job checks this game while it has a server.
    pub enabled: bool,
    /// A new version's artifact is downloaded into `game_files`.
    pub auto_fetch: bool,
    /// URL and selectors as JSON.
    pub config_json: String,
    /// Allowed download hosts as a JSON array of text.
    pub allowed_download_hosts: String,
    /// The account told about new versions.
    pub configured_by: Option<String>,
    /// Last change of the configuration.
    pub updated_at: String,
    /// When the last check ran.
    pub last_checked_at: Option<String>,
    /// Why the last check failed; empty when it did not.
    pub last_error: String,
}

/// Storage for manual game files and version checks.
pub trait GameFileRepo: Send + Sync {
    /// Insert a file row; [`DbError::Conflict`] when the id exists, the game is unknown or the
    /// row is current while another file of the game for the same hosts is.
    fn create_in(
        &self,
        tx: &mut Tx,
        row: &GameFileRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// One file of a game; [`DbError::NotFound`] when the pair is unknown.
    fn get(
        &self,
        game_id: &str,
        id: &str,
    ) -> impl Future<Output = Result<GameFileRow, DbError>> + Send;
    /// One file by id alone, for the Woven download; [`DbError::NotFound`] when unknown.
    fn get_any(&self, id: &str) -> impl Future<Output = Result<GameFileRow, DbError>> + Send;
    /// A game's files, newest first.
    fn list(&self, game_id: &str)
    -> impl Future<Output = Result<Vec<GameFileRow>, DbError>> + Send;
    /// Change version and notes; [`DbError::NotFound`] when the pair is unknown.
    fn update_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
        id: &str,
        version: &str,
        notes: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Make one file current. A file for every host replaces all current files of the game, a
    /// file for one operating system only that of the system. [`DbError::NotFound`] when the
    /// pair is unknown.
    fn set_current_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
        id: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Delete a file row; [`DbError::NotFound`] when the pair is unknown.
    fn delete_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
        id: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// The version check configuration of a game.
    fn check(
        &self,
        game_id: &str,
    ) -> impl Future<Output = Result<Option<VersionCheckRow>, DbError>> + Send;
    /// [`Self::check`] inside `tx`.
    fn check_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
    ) -> impl Future<Output = Result<Option<VersionCheckRow>, DbError>> + Send;
    /// Insert or replace the configuration; the last check outcome is kept.
    fn put_check_in(
        &self,
        tx: &mut Tx,
        row: &VersionCheckRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// The enabled configurations of games that have a server. One that is being deleted does not
    /// count, one on a disabled host does.
    fn wanted_checks(&self) -> impl Future<Output = Result<Vec<VersionCheckRow>, DbError>> + Send;
    /// The configuration of `game_id` when it is one of [`Self::wanted_checks`].
    fn wanted_check(
        &self,
        game_id: &str,
    ) -> impl Future<Output = Result<Option<VersionCheckRow>, DbError>> + Send;
    /// [`Self::wanted_check`] inside `tx`.
    fn wanted_check_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
    ) -> impl Future<Output = Result<Option<VersionCheckRow>, DbError>> + Send;
    /// Whether `game_id` has a server, as [`Self::wanted_checks`] counts them.
    fn has_server(&self, game_id: &str) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Make file `id` of `game_id` a current one when hosts that run `os` have none; whether it
    /// did. Unlike [`Self::set_current_in`] it takes the place of no other file, so the current
    /// file of another system stays.
    fn fill_current_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
        id: &str,
        os: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Whether file `id` of `game_id` is a current one, inside `tx`.
    fn is_current_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
        id: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Record the outcome of a check; an empty `error` means success.
    fn record_check_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
        at: &str,
        error: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
}

/// [`GameFileRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlGameFileRepo {
    db: Db,
}

impl SqlGameFileRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

mod sql {
    pub const INSERT: &str = "INSERT INTO game_files (id, game_id, version, os, filename, format, \
        size, sha256, storage_path, uploaded_by, created_at, is_current, notes) \
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)";
    pub const GET: &str = "SELECT id, game_id, version, os, filename, format, size, sha256, \
        storage_path, uploaded_by, created_at, is_current, notes \
        FROM game_files WHERE game_id = $1 AND id = $2";
    pub const GET_ANY: &str = "SELECT id, game_id, version, os, filename, format, size, sha256, \
        storage_path, uploaded_by, created_at, is_current, notes FROM game_files WHERE id = $1";
    pub const LIST: &str = "SELECT id, game_id, version, os, filename, format, size, sha256, \
        storage_path, uploaded_by, created_at, is_current, notes \
        FROM game_files WHERE game_id = $1 ORDER BY created_at DESC, id DESC";
    pub const UPDATE: &str =
        "UPDATE game_files SET version = $3, notes = $4 WHERE game_id = $1 AND id = $2";
    /// A file for every host replaces each current file, another one that of its system.
    pub const CLEAR_CURRENT: &str = "UPDATE game_files SET is_current = FALSE \
        WHERE game_id = $1 AND is_current \
        AND (SELECT made.os FROM game_files made WHERE made.id = $2) IN ('', game_files.os)";
    pub const SET_CURRENT: &str =
        "UPDATE game_files SET is_current = TRUE WHERE game_id = $1 AND id = $2";
    pub const FILL_CURRENT: &str = "UPDATE game_files SET is_current = TRUE \
        WHERE game_id = $1 AND id = $2 AND os IN ('', $3) AND NOT EXISTS (SELECT 1 \
        FROM game_files used WHERE used.game_id = $1 AND used.is_current \
        AND used.os IN ('', $3))";
    pub const DELETE: &str = "DELETE FROM game_files WHERE game_id = $1 AND id = $2";
    pub const CHECK: &str = "SELECT game_id, enabled, auto_fetch, config_json, \
        allowed_download_hosts, configured_by, updated_at, last_checked_at, last_error \
        FROM game_version_checks WHERE game_id = $1";
    pub const CHECKS_WANTED: &str = "SELECT game_id, enabled, auto_fetch, config_json, \
        allowed_download_hosts, configured_by, updated_at, last_checked_at, last_error \
        FROM game_version_checks c WHERE enabled AND EXISTS (SELECT 1 FROM game_servers s \
        WHERE s.game_id = c.game_id AND s.delete_requested_at IS NULL) ORDER BY game_id";
    pub const CHECK_WANTED: &str = "SELECT game_id, enabled, auto_fetch, config_json, \
        allowed_download_hosts, configured_by, updated_at, last_checked_at, last_error \
        FROM game_version_checks c WHERE game_id = $1 AND enabled AND EXISTS (SELECT 1 \
        FROM game_servers s WHERE s.game_id = c.game_id AND s.delete_requested_at IS NULL)";
    pub const HAS_SERVER: &str = "SELECT COUNT(*) FROM game_servers \
        WHERE game_id = $1 AND delete_requested_at IS NULL";
    pub const IS_CURRENT: &str =
        "SELECT COUNT(*) FROM game_files WHERE game_id = $1 AND id = $2 AND is_current";
    pub const PUT_CHECK: &str = "INSERT INTO game_version_checks (game_id, enabled, auto_fetch, \
        config_json, allowed_download_hosts, configured_by, updated_at) \
        VALUES ($1, $2, $3, $4, $5, $6, $7) \
        ON CONFLICT (game_id) DO UPDATE SET enabled = excluded.enabled, \
        auto_fetch = excluded.auto_fetch, config_json = excluded.config_json, \
        allowed_download_hosts = excluded.allowed_download_hosts, \
        configured_by = excluded.configured_by, updated_at = excluded.updated_at";
    pub const RECORD_CHECK: &str = "UPDATE game_version_checks SET last_checked_at = $2, \
        last_error = $3 WHERE game_id = $1";
}

fn one(affected: u64) -> Result<(), DbError> {
    if affected == 0 {
        Err(DbError::NotFound)
    } else {
        Ok(())
    }
}

impl GameFileRepo for SqlGameFileRepo {
    async fn create_in(&self, tx: &mut Tx, row: &GameFileRow) -> Result<(), DbError> {
        macro_rules! run {
            ($c:expr) => {
                sqlx::query(sql::INSERT)
                    .bind(&row.id)
                    .bind(&row.game_id)
                    .bind(&row.version)
                    .bind(&row.os)
                    .bind(&row.filename)
                    .bind(&row.format)
                    .bind(row.size)
                    .bind(&row.sha256)
                    .bind(&row.storage_path)
                    .bind(&row.uploaded_by)
                    .bind(&row.created_at)
                    .bind(row.is_current)
                    .bind(&row.notes)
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

    async fn get(&self, game_id: &str, id: &str) -> Result<GameFileRow, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::GET)
                    .bind(game_id)
                    .bind(id)
                    .fetch_one(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::GET)
                    .bind(game_id)
                    .bind(id)
                    .fetch_one(&p.pool)
                    .await?
            }
        })
    }

    async fn get_any(&self, id: &str) -> Result<GameFileRow, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::GET_ANY)
                    .bind(id)
                    .fetch_one(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::GET_ANY)
                    .bind(id)
                    .fetch_one(&p.pool)
                    .await?
            }
        })
    }

    async fn list(&self, game_id: &str) -> Result<Vec<GameFileRow>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::LIST)
                    .bind(game_id)
                    .fetch_all(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::LIST)
                    .bind(game_id)
                    .fetch_all(&p.pool)
                    .await?
            }
        })
    }

    async fn update_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
        id: &str,
        version: &str,
        notes: &str,
    ) -> Result<(), DbError> {
        macro_rules! run {
            ($c:expr) => {
                sqlx::query(sql::UPDATE)
                    .bind(game_id)
                    .bind(id)
                    .bind(version)
                    .bind(notes)
                    .execute($c)
                    .await?
                    .rows_affected()
            };
        }
        one(match tx.conn() {
            TxConn::Sqlite(c) => run!(c),
            TxConn::Postgres(c) => run!(c),
        })
    }

    async fn set_current_in(&self, tx: &mut Tx, game_id: &str, id: &str) -> Result<(), DbError> {
        macro_rules! run {
            ($c:expr) => {{
                sqlx::query(sql::CLEAR_CURRENT)
                    .bind(game_id)
                    .bind(id)
                    .execute(&mut *$c)
                    .await?;
                sqlx::query(sql::SET_CURRENT)
                    .bind(game_id)
                    .bind(id)
                    .execute(&mut *$c)
                    .await?
                    .rows_affected()
            }};
        }
        one(match tx.conn() {
            TxConn::Sqlite(c) => run!(c),
            TxConn::Postgres(c) => run!(c),
        })
    }

    async fn fill_current_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
        id: &str,
        os: &str,
    ) -> Result<bool, DbError> {
        macro_rules! run {
            ($c:expr) => {
                sqlx::query(sql::FILL_CURRENT)
                    .bind(game_id)
                    .bind(id)
                    .bind(os)
                    .execute($c)
                    .await?
                    .rows_affected()
            };
        }
        let filled = match tx.conn() {
            TxConn::Sqlite(c) => run!(c),
            TxConn::Postgres(c) => run!(c),
        };
        Ok(filled > 0)
    }

    async fn delete_in(&self, tx: &mut Tx, game_id: &str, id: &str) -> Result<(), DbError> {
        macro_rules! run {
            ($c:expr) => {
                sqlx::query(sql::DELETE)
                    .bind(game_id)
                    .bind(id)
                    .execute($c)
                    .await?
                    .rows_affected()
            };
        }
        one(match tx.conn() {
            TxConn::Sqlite(c) => run!(c),
            TxConn::Postgres(c) => run!(c),
        })
    }

    async fn check(&self, game_id: &str) -> Result<Option<VersionCheckRow>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::CHECK)
                    .bind(game_id)
                    .fetch_optional(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::CHECK)
                    .bind(game_id)
                    .fetch_optional(&p.pool)
                    .await?
            }
        })
    }

    async fn check_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
    ) -> Result<Option<VersionCheckRow>, DbError> {
        macro_rules! run {
            ($c:expr) => {
                sqlx::query_as(sql::CHECK)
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

    async fn put_check_in(&self, tx: &mut Tx, row: &VersionCheckRow) -> Result<(), DbError> {
        macro_rules! run {
            ($c:expr) => {
                sqlx::query(sql::PUT_CHECK)
                    .bind(&row.game_id)
                    .bind(row.enabled)
                    .bind(row.auto_fetch)
                    .bind(&row.config_json)
                    .bind(&row.allowed_download_hosts)
                    .bind(&row.configured_by)
                    .bind(&row.updated_at)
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

    async fn wanted_checks(&self) -> Result<Vec<VersionCheckRow>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::CHECKS_WANTED)
                    .fetch_all(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::CHECKS_WANTED)
                    .fetch_all(&p.pool)
                    .await?
            }
        })
    }

    async fn wanted_check(&self, game_id: &str) -> Result<Option<VersionCheckRow>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::CHECK_WANTED)
                    .bind(game_id)
                    .fetch_optional(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::CHECK_WANTED)
                    .bind(game_id)
                    .fetch_optional(&p.pool)
                    .await?
            }
        })
    }

    async fn wanted_check_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
    ) -> Result<Option<VersionCheckRow>, DbError> {
        macro_rules! run {
            ($c:expr) => {
                sqlx::query_as(sql::CHECK_WANTED)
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

    async fn has_server(&self, game_id: &str) -> Result<bool, DbError> {
        let servers: i64 = match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_scalar(sql::HAS_SERVER)
                    .bind(game_id)
                    .fetch_one(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_scalar(sql::HAS_SERVER)
                    .bind(game_id)
                    .fetch_one(&p.pool)
                    .await?
            }
        };
        Ok(servers > 0)
    }

    async fn is_current_in(&self, tx: &mut Tx, game_id: &str, id: &str) -> Result<bool, DbError> {
        macro_rules! run {
            ($c:expr) => {
                sqlx::query_scalar(sql::IS_CURRENT)
                    .bind(game_id)
                    .bind(id)
                    .fetch_one($c)
                    .await?
            };
        }
        let current: i64 = match tx.conn() {
            TxConn::Sqlite(c) => run!(c),
            TxConn::Postgres(c) => run!(c),
        };
        Ok(current > 0)
    }

    async fn record_check_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
        at: &str,
        error: &str,
    ) -> Result<(), DbError> {
        macro_rules! run {
            ($c:expr) => {
                sqlx::query(sql::RECORD_CHECK)
                    .bind(game_id)
                    .bind(at)
                    .bind(error)
                    .execute($c)
                    .await?
                    .rows_affected()
            };
        }
        one(match tx.conn() {
            TxConn::Sqlite(c) => run!(c),
            TxConn::Postgres(c) => run!(c),
        })
    }
}
