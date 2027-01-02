//! Backups of game servers and their schedules.
//!
//! A backup row survives its server (`server_id` becomes NULL); `source_server_id` keeps the
//! id its archive is stored under on the host, and `owner_id` the server's owner at the time
//! of the backup.

use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

/// Kind of a scheduled backup.
pub const KIND_SCHEDULED: &str = "scheduled";
/// Kind of a backup a user asked for.
pub const KIND_MANUAL: &str = "manual";
/// Kind of a backup taken before an update.
pub const KIND_PRE_UPDATE: &str = "pre_update";
/// The host has not reported the archive yet.
pub const STATUS_PENDING: &str = "pending";
/// The archive exists on the host.
pub const STATUS_READY: &str = "ready";
/// The backup failed.
pub const STATUS_FAILED: &str = "failed";
/// The host is removing the archive.
pub const STATUS_DELETING: &str = "deleting";

/// One backup.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct BackupRow {
    /// Id; also the archive's name on the host.
    pub id: String,
    /// The server, while it exists.
    pub server_id: Option<String>,
    /// The server the backup was taken of; never cleared.
    pub source_server_id: String,
    /// The server's owner when the backup was taken.
    pub owner_id: Option<String>,
    /// The server's name when the backup was taken.
    pub server_name_snapshot: String,
    /// The host holding the archive.
    pub host_id: String,
    /// The server's game.
    pub game_id: String,
    /// `scheduled`, `manual` or `pre_update`.
    pub kind: String,
    /// `pending`, `ready`, `failed` or `deleting`.
    pub status: String,
    /// Archive size in bytes.
    pub size: i64,
    /// SHA-256 of the archive, lowercase hex; empty until ready.
    pub sha256: String,
    /// Archive path relative to the host's `backups_root`.
    pub path_on_woven: String,
    /// JSON array of the included paths.
    pub include_json: String,
    /// Regular files archived.
    pub files: i64,
    /// JSON array of `{path, reason}` entries left out.
    pub skipped_json: String,
    /// Every entry left out.
    pub skipped_total: i64,
    /// JSON array of `{step, command, reason}`: save commands that did not reach the game.
    pub unsent_json: String,
    /// Note given by the user.
    pub note: String,
    /// Why it failed.
    pub error: Option<String>,
    /// The `backup_create` command.
    pub command_id: Option<String>,
    /// Creation time.
    pub created_at: String,
    /// Last change.
    pub updated_at: String,
}

/// What a finished `backup_create` reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupResult {
    /// `ready` or `failed`.
    pub status: String,
    /// Archive size in bytes.
    pub size: i64,
    /// SHA-256, lowercase hex; empty on failure.
    pub sha256: String,
    /// Regular files archived.
    pub files: i64,
    /// JSON array of entries left out.
    pub skipped_json: String,
    /// Every entry left out.
    pub skipped_total: i64,
    /// JSON array of the save commands that did not reach the game.
    pub unsent_json: String,
    /// Why it failed.
    pub error: Option<String>,
}

/// Backup settings of one server.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct BackupScheduleRow {
    /// The server.
    pub server_id: String,
    /// Five-field cron expression; `None` for no scheduled backups.
    pub cron: Option<String>,
    /// Scheduled backups to keep.
    pub keep_last: i64,
    /// Take a backup before every update.
    pub pre_update: bool,
    /// Next scheduled run.
    pub next_run_at: Option<String>,
    /// Last scheduled run.
    pub last_run_at: Option<String>,
    /// Last change.
    pub updated_at: String,
}

/// Storage for backups.
pub trait BackupRepo: Send + Sync {
    /// Store a new backup.
    fn insert_in(
        &self,
        tx: &mut Tx,
        row: &BackupRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// The backup `id`.
    fn get(&self, id: &str) -> impl Future<Output = Result<Option<BackupRow>, DbError>> + Send;
    /// The backup waiting for `command_id`.
    fn by_command(
        &self,
        command_id: &str,
    ) -> impl Future<Output = Result<Option<BackupRow>, DbError>> + Send;
    /// The backups of `server_id`, newest first.
    fn for_server(
        &self,
        server_id: &str,
    ) -> impl Future<Output = Result<Vec<BackupRow>, DbError>> + Send;
    /// Every backup taken of `source_server_id`, also after the server is gone, newest first.
    fn for_source(
        &self,
        source_server_id: &str,
    ) -> impl Future<Output = Result<Vec<BackupRow>, DbError>> + Send;
    /// The newest `limit` backups.
    fn recent(&self, limit: i64) -> impl Future<Output = Result<Vec<BackupRow>, DbError>> + Send;
    /// Backups in `status`, oldest first.
    fn with_status(
        &self,
        status: &str,
    ) -> impl Future<Output = Result<Vec<BackupRow>, DbError>> + Send;
    /// Record what the host reported for a pending backup; `false` when it was not pending.
    fn finish(
        &self,
        id: &str,
        result: &BackupResult,
        at: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Set the status of `id`.
    fn set_status(
        &self,
        id: &str,
        status: &str,
        at: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Set the status of `id` when it is `from`; `false` otherwise.
    fn swap_status(
        &self,
        id: &str,
        from: &str,
        to: &str,
        at: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Mark `id` as being deleted by `command_id`.
    fn mark_deleting(
        &self,
        id: &str,
        command_id: &str,
        at: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Remove the row of `id`.
    fn delete(&self, id: &str) -> impl Future<Output = Result<(), DbError>> + Send;
    /// The backup settings of `server_id`.
    fn schedule(
        &self,
        server_id: &str,
    ) -> impl Future<Output = Result<Option<BackupScheduleRow>, DbError>> + Send;
    /// Store the backup settings of a server.
    fn put_schedule(
        &self,
        row: &BackupScheduleRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Schedules whose next run is at or before `now`.
    fn due(
        &self,
        now: &str,
    ) -> impl Future<Output = Result<Vec<BackupScheduleRow>, DbError>> + Send;
    /// Record the scheduled run of `server_id` that was due at `due`: it ran at `at`, and when the
    /// next one is. `false` without a change when that run is not due any more, because it was
    /// recorded already or the schedule changed.
    fn mark_run_in(
        &self,
        tx: &mut Tx,
        server_id: &str,
        due: &str,
        at: &str,
        next_run_at: Option<&str>,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
}

/// [`BackupRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlBackupRepo {
    db: Db,
}

impl SqlBackupRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

mod sql {
    macro_rules! columns {
        () => {
            "id, server_id, source_server_id, owner_id, server_name_snapshot, host_id, game_id, \
             kind, status, size, sha256, path_on_woven, include_json, files, skipped_json, \
             skipped_total, unsent_json, note, error, command_id, created_at, updated_at"
        };
    }
    pub const INSERT: &str = concat!(
        "INSERT INTO backups (",
        columns!(),
        ") VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, \
         $18, $19, $20, $21, $22)"
    );
    pub const GET: &str = concat!("SELECT ", columns!(), " FROM backups WHERE id = $1");
    pub const BY_COMMAND: &str =
        concat!("SELECT ", columns!(), " FROM backups WHERE command_id = $1");
    pub const FOR_SERVER: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM backups WHERE server_id = $1 ORDER BY created_at DESC, id DESC"
    );
    pub const FOR_SOURCE: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM backups WHERE source_server_id = $1 ORDER BY created_at DESC, id DESC"
    );
    pub const RECENT: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM backups ORDER BY created_at DESC, id DESC LIMIT $1"
    );
    pub const WITH_STATUS: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM backups WHERE status = $1 ORDER BY created_at, id"
    );
    pub const FINISH: &str = "UPDATE backups SET status = $2, size = $3, sha256 = $4, files = $5, \
        skipped_json = $6, skipped_total = $7, unsent_json = $8, error = $9, updated_at = $10 \
        WHERE id = $1 AND status = 'pending'";
    pub const SET_STATUS: &str = "UPDATE backups SET status = $2, updated_at = $3 WHERE id = $1";
    pub const SWAP_STATUS: &str =
        "UPDATE backups SET status = $3, updated_at = $4 WHERE id = $1 AND status = $2";
    pub const DELETE: &str = "DELETE FROM backups WHERE id = $1";
    pub const MARK_DELETING: &str = "UPDATE backups SET status = 'deleting', command_id = $2, \
        updated_at = $3 WHERE id = $1";
    macro_rules! schedule_columns {
        () => {
            "server_id, cron, keep_last, pre_update, next_run_at, last_run_at, updated_at"
        };
    }
    pub const SCHEDULE: &str = concat!(
        "SELECT ",
        schedule_columns!(),
        " FROM backup_schedules WHERE server_id = $1"
    );
    pub const PUT_SCHEDULE: &str = concat!(
        "INSERT INTO backup_schedules (",
        schedule_columns!(),
        ") VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT (server_id) DO UPDATE SET \
         cron = excluded.cron, keep_last = excluded.keep_last, pre_update = excluded.pre_update, \
         next_run_at = excluded.next_run_at, last_run_at = excluded.last_run_at, \
         updated_at = excluded.updated_at"
    );
    pub const DUE: &str = concat!(
        "SELECT ",
        schedule_columns!(),
        " FROM backup_schedules WHERE cron IS NOT NULL AND next_run_at IS NOT NULL \
         AND next_run_at <= $1 ORDER BY next_run_at, server_id"
    );
    pub const MARK_RUN: &str = "UPDATE backup_schedules SET last_run_at = $2, next_run_at = $3 \
        WHERE server_id = $1 AND next_run_at = $4";
}

macro_rules! read {
    ($db:expr, |$pool:ident| $body:expr) => {
        match $db {
            Db::Sqlite(p) => {
                let $pool = &p.reader;
                $body
            }
            Db::Postgres(p) => {
                let $pool = &p.pool;
                $body
            }
        }
    };
}

macro_rules! on_writer {
    ($db:expr, |$pool:ident| $body:expr) => {
        match $db {
            Db::Sqlite(p) => {
                let $pool = &p.writer;
                $body
            }
            Db::Postgres(p) => {
                let $pool = &p.pool;
                $body
            }
        }
    };
}

macro_rules! in_tx {
    ($tx:expr, |$conn:ident| $body:expr) => {
        match $tx.conn() {
            TxConn::Sqlite($conn) => $body,
            TxConn::Postgres($conn) => $body,
        }
    };
}

impl BackupRepo for SqlBackupRepo {
    async fn insert_in(&self, tx: &mut Tx, r: &BackupRow) -> Result<(), DbError> {
        in_tx!(tx, |c| sqlx::query(sql::INSERT)
            .bind(&r.id)
            .bind(&r.server_id)
            .bind(&r.source_server_id)
            .bind(&r.owner_id)
            .bind(&r.server_name_snapshot)
            .bind(&r.host_id)
            .bind(&r.game_id)
            .bind(&r.kind)
            .bind(&r.status)
            .bind(r.size)
            .bind(&r.sha256)
            .bind(&r.path_on_woven)
            .bind(&r.include_json)
            .bind(r.files)
            .bind(&r.skipped_json)
            .bind(r.skipped_total)
            .bind(&r.unsent_json)
            .bind(&r.note)
            .bind(&r.error)
            .bind(&r.command_id)
            .bind(&r.created_at)
            .bind(&r.updated_at)
            .execute(c)
            .await?
            .rows_affected());
        Ok(())
    }

    async fn get(&self, id: &str) -> Result<Option<BackupRow>, DbError> {
        Ok(read!(&self.db, |p| sqlx::query_as(sql::GET)
            .bind(id)
            .fetch_optional(p)
            .await?))
    }

    async fn by_command(&self, command_id: &str) -> Result<Option<BackupRow>, DbError> {
        Ok(read!(&self.db, |p| sqlx::query_as(sql::BY_COMMAND)
            .bind(command_id)
            .fetch_optional(p)
            .await?))
    }

    async fn for_server(&self, server_id: &str) -> Result<Vec<BackupRow>, DbError> {
        Ok(read!(&self.db, |p| sqlx::query_as(sql::FOR_SERVER)
            .bind(server_id)
            .fetch_all(p)
            .await?))
    }

    async fn for_source(&self, source_server_id: &str) -> Result<Vec<BackupRow>, DbError> {
        Ok(read!(&self.db, |p| sqlx::query_as(sql::FOR_SOURCE)
            .bind(source_server_id)
            .fetch_all(p)
            .await?))
    }

    async fn recent(&self, limit: i64) -> Result<Vec<BackupRow>, DbError> {
        Ok(read!(&self.db, |p| sqlx::query_as(sql::RECENT)
            .bind(limit)
            .fetch_all(p)
            .await?))
    }

    async fn with_status(&self, status: &str) -> Result<Vec<BackupRow>, DbError> {
        Ok(read!(&self.db, |p| sqlx::query_as(sql::WITH_STATUS)
            .bind(status)
            .fetch_all(p)
            .await?))
    }

    async fn finish(&self, id: &str, r: &BackupResult, at: &str) -> Result<bool, DbError> {
        let affected = on_writer!(&self.db, |p| sqlx::query(sql::FINISH)
            .bind(id)
            .bind(&r.status)
            .bind(r.size)
            .bind(&r.sha256)
            .bind(r.files)
            .bind(&r.skipped_json)
            .bind(r.skipped_total)
            .bind(&r.unsent_json)
            .bind(&r.error)
            .bind(at)
            .execute(p)
            .await?
            .rows_affected());
        Ok(affected > 0)
    }

    async fn set_status(&self, id: &str, status: &str, at: &str) -> Result<(), DbError> {
        on_writer!(&self.db, |p| sqlx::query(sql::SET_STATUS)
            .bind(id)
            .bind(status)
            .bind(at)
            .execute(p)
            .await?
            .rows_affected());
        Ok(())
    }

    async fn swap_status(&self, id: &str, from: &str, to: &str, at: &str) -> Result<bool, DbError> {
        let affected = on_writer!(&self.db, |p| sqlx::query(sql::SWAP_STATUS)
            .bind(id)
            .bind(from)
            .bind(to)
            .bind(at)
            .execute(p)
            .await?
            .rows_affected());
        Ok(affected > 0)
    }

    async fn mark_deleting(&self, id: &str, command_id: &str, at: &str) -> Result<(), DbError> {
        on_writer!(&self.db, |p| sqlx::query(sql::MARK_DELETING)
            .bind(id)
            .bind(command_id)
            .bind(at)
            .execute(p)
            .await?
            .rows_affected());
        Ok(())
    }

    async fn delete(&self, id: &str) -> Result<(), DbError> {
        on_writer!(&self.db, |p| sqlx::query(sql::DELETE)
            .bind(id)
            .execute(p)
            .await?
            .rows_affected());
        Ok(())
    }

    async fn schedule(&self, server_id: &str) -> Result<Option<BackupScheduleRow>, DbError> {
        Ok(read!(&self.db, |p| sqlx::query_as(sql::SCHEDULE)
            .bind(server_id)
            .fetch_optional(p)
            .await?))
    }

    async fn put_schedule(&self, r: &BackupScheduleRow) -> Result<(), DbError> {
        on_writer!(&self.db, |p| sqlx::query(sql::PUT_SCHEDULE)
            .bind(&r.server_id)
            .bind(&r.cron)
            .bind(r.keep_last)
            .bind(r.pre_update)
            .bind(&r.next_run_at)
            .bind(&r.last_run_at)
            .bind(&r.updated_at)
            .execute(p)
            .await?
            .rows_affected());
        Ok(())
    }

    async fn due(&self, now: &str) -> Result<Vec<BackupScheduleRow>, DbError> {
        Ok(read!(&self.db, |p| sqlx::query_as(sql::DUE)
            .bind(now)
            .fetch_all(p)
            .await?))
    }

    async fn mark_run_in(
        &self,
        tx: &mut Tx,
        server_id: &str,
        due: &str,
        at: &str,
        next_run_at: Option<&str>,
    ) -> Result<bool, DbError> {
        let marked = in_tx!(tx, |c| sqlx::query(sql::MARK_RUN)
            .bind(server_id)
            .bind(at)
            .bind(next_run_at)
            .bind(due)
            .execute(c)
            .await?
            .rows_affected());
        Ok(marked > 0)
    }
}
