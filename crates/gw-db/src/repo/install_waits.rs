//! Installs that wait until the server has the file of their game.
//!
//! A row holds back the queued command it names: [`super::commands::CommandRepo`] neither lists it
//! for dispatch nor lets it be claimed. [`InstallWaitRepo::resume_in`] gives the command its real
//! payload and removes the row in one step, and a command that ends takes its row along, so a
//! command without a file is never handed to a host.

use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

/// Phase of an install that waits for the check of its game.
pub const PHASE_WAITING: &str = "waiting_for_game_file";
/// Phase of an install whose file is being downloaded.
pub const PHASE_DOWNLOADING: &str = "downloading_game_file";

/// The check of the game ended well.
pub const DONE: &str = "done";
/// The check or the download for the system of the host failed.
pub const FAILED: &str = "failed";

/// One row of `install_waits`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct InstallWaitRow {
    /// The queued install.
    pub command_id: String,
    /// The server it installs; a server waits once.
    pub server_id: String,
    /// The game whose file it needs.
    pub game_id: String,
    /// The system of the host: `windows` or `linux`.
    pub os: String,
    /// The game had a file when the wait began, which the install takes when no newer one comes.
    pub has_file: bool,
    /// When it stops waiting.
    pub wait_until: String,
    /// [`DONE`] or [`FAILED`] once the check it waited for ended.
    pub outcome: Option<String>,
    /// When the wait began.
    pub created_at: String,
}

/// Storage for waiting installs.
pub trait InstallWaitRepo: Send + Sync {
    /// Hold back the command of `row`, which was queued in the same transaction.
    /// [`DbError::Conflict`] when its server waits already.
    fn create_in(
        &self,
        tx: &mut Tx,
        row: &InstallWaitRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Every waiting install, oldest first.
    fn list(&self) -> impl Future<Output = Result<Vec<InstallWaitRow>, DbError>> + Send;
    /// The waiting install of a server.
    fn of_server(
        &self,
        server_id: &str,
    ) -> impl Future<Output = Result<Option<InstallWaitRow>, DbError>> + Send;
    /// [`Self::of_server`] inside `tx`.
    fn of_server_in(
        &self,
        tx: &mut Tx,
        server_id: &str,
    ) -> impl Future<Output = Result<Option<InstallWaitRow>, DbError>> + Send;
    /// Record how the check of `game_id` ended, for the installs on `os` (on every system when
    /// `None`) that have no outcome yet.
    fn settle_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
        os: Option<&str>,
        outcome: &str,
    ) -> impl Future<Output = Result<u64, DbError>> + Send;
    /// Show `phase` and `percent` on the installs of `game_id` on `os` (on every system when
    /// `None`) that wait for the check.
    fn show(
        &self,
        game_id: &str,
        os: Option<&str>,
        phase: &str,
        percent: Option<i64>,
        at: &str,
    ) -> impl Future<Output = Result<u64, DbError>> + Send;
    /// Let the command go on with `payload_json`. [`DbError::NotFound`], which has to undo `tx`, when
    /// it does not wait any more.
    fn resume_in(
        &self,
        tx: &mut Tx,
        command_id: &str,
        payload_json: &str,
        at: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
}

/// [`InstallWaitRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlInstallWaitRepo {
    db: Db,
}

impl SqlInstallWaitRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

mod sql {
    pub const INSERT: &str = "INSERT INTO install_waits (command_id, server_id, game_id, os, \
        has_file, wait_until, outcome, created_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)";
    pub const LIST: &str = "SELECT * FROM install_waits ORDER BY command_id";
    pub const OF_SERVER: &str = "SELECT * FROM install_waits WHERE server_id = $1";
    pub const SETTLE: &str = "UPDATE install_waits SET outcome = $1 WHERE game_id = $2 \
        AND (os = $3 OR $3 = '') AND outcome IS NULL";
    pub const SHOW: &str = "UPDATE commands SET phase = $1, percent = $2, updated_at = $3 \
        WHERE state = 'queued' AND id IN (SELECT command_id FROM install_waits \
        WHERE game_id = $4 AND (os = $5 OR $5 = '') AND outcome IS NULL)";
    pub const RESUME: &str = "UPDATE commands SET payload_json = $1, phase = NULL, \
        percent = NULL, updated_at = $2 WHERE id = $3 AND state = 'queued' \
        AND EXISTS (SELECT 1 FROM install_waits w WHERE w.command_id = commands.id)";
    pub const DELETE: &str = "DELETE FROM install_waits WHERE command_id = $1";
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

macro_rules! in_tx {
    ($tx:expr, |$c:ident| $body:expr) => {
        match $tx.conn() {
            TxConn::Sqlite($c) => $body,
            TxConn::Postgres($c) => $body,
        }
    };
}

impl InstallWaitRepo for SqlInstallWaitRepo {
    async fn create_in(&self, tx: &mut Tx, row: &InstallWaitRow) -> Result<(), DbError> {
        in_tx!(tx, |c| {
            sqlx::query(sql::INSERT)
                .bind(&row.command_id)
                .bind(&row.server_id)
                .bind(&row.game_id)
                .bind(&row.os)
                .bind(row.has_file)
                .bind(&row.wait_until)
                .bind(&row.outcome)
                .bind(&row.created_at)
                .execute(c)
                .await?;
        });
        Ok(())
    }

    async fn list(&self) -> Result<Vec<InstallWaitRow>, DbError> {
        Ok(read!(&self.db, |p| sqlx::query_as(sql::LIST)
            .fetch_all(p)
            .await?))
    }

    async fn of_server(&self, server_id: &str) -> Result<Option<InstallWaitRow>, DbError> {
        Ok(read!(&self.db, |p| sqlx::query_as(sql::OF_SERVER)
            .bind(server_id)
            .fetch_optional(p)
            .await?))
    }

    async fn of_server_in(
        &self,
        tx: &mut Tx,
        server_id: &str,
    ) -> Result<Option<InstallWaitRow>, DbError> {
        Ok(in_tx!(tx, |c| sqlx::query_as(sql::OF_SERVER)
            .bind(server_id)
            .fetch_optional(c)
            .await?))
    }

    async fn settle_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
        os: Option<&str>,
        outcome: &str,
    ) -> Result<u64, DbError> {
        Ok(in_tx!(tx, |c| sqlx::query(sql::SETTLE)
            .bind(outcome)
            .bind(game_id)
            .bind(os.unwrap_or_default())
            .execute(c)
            .await?
            .rows_affected()))
    }

    async fn show(
        &self,
        game_id: &str,
        os: Option<&str>,
        phase: &str,
        percent: Option<i64>,
        at: &str,
    ) -> Result<u64, DbError> {
        macro_rules! run {
            ($pool:expr) => {
                sqlx::query(sql::SHOW)
                    .bind(phase)
                    .bind(percent)
                    .bind(at)
                    .bind(game_id)
                    .bind(os.unwrap_or_default())
                    .execute($pool)
                    .await?
                    .rows_affected()
            };
        }
        Ok(match &self.db {
            Db::Sqlite(p) => run!(&p.writer),
            Db::Postgres(p) => run!(&p.pool),
        })
    }

    async fn resume_in(
        &self,
        tx: &mut Tx,
        command_id: &str,
        payload_json: &str,
        at: &str,
    ) -> Result<(), DbError> {
        let resumed = in_tx!(tx, |c| sqlx::query(sql::RESUME)
            .bind(payload_json)
            .bind(at)
            .bind(command_id)
            .execute(c)
            .await?
            .rows_affected());
        // PostgreSQL may let the statement above pass when another process was first. Only one can
        // remove the row.
        let removed = in_tx!(tx, |c| sqlx::query(sql::DELETE)
            .bind(command_id)
            .execute(c)
            .await?
            .rows_affected());
        if resumed == 0 || removed == 0 {
            return Err(DbError::NotFound);
        }
        Ok(())
    }
}
