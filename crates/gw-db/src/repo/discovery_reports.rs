//! Install discovery reports: what a scan of a server's directory found, until a person
//! accepts or dismisses it.

use std::future::Future;

use crate::{Db, DbError};

/// A report nobody has decided on yet.
pub const STATE_PENDING: &str = "pending";
/// A report whose suggestions were accepted (all or in part) into the default profile.
pub const STATE_ACCEPTED: &str = "accepted";
/// A report that was dismissed.
pub const STATE_DISMISSED: &str = "dismissed";

/// Decided reports kept per game; older ones are deleted when a new report is stored.
pub const KEEP_RESOLVED: i64 = 10;

/// One report.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct DiscoveryReportRow {
    /// Id.
    pub id: String,
    /// The game the scanned server runs.
    pub game_id: String,
    /// The scanned server; null once it was deleted.
    pub server_id: Option<String>,
    /// `linux` or `windows`: the host the scan ran on.
    pub host_os: String,
    /// The reported files as JSON.
    pub files_json: String,
    /// The host had more candidates than one report carries.
    pub truncated: bool,
    /// Files the host left out.
    pub skipped: i64,
    /// `pending`, `accepted` or `dismissed`.
    pub state: String,
    /// When the report was stored.
    pub created_at: String,
    /// When it was decided.
    pub resolved_at: Option<String>,
    /// The account that decided.
    pub resolved_by: Option<String>,
}

/// Storage for discovery reports.
pub trait DiscoveryReportRepo: Send + Sync {
    /// Store a report; an earlier pending report of the same server is replaced and decided
    /// reports beyond [`KEEP_RESOLVED`] per game are deleted.
    fn insert(&self, row: &DiscoveryReportRow) -> impl Future<Output = Result<(), DbError>> + Send;
    /// The report `id`.
    fn get(
        &self,
        id: &str,
    ) -> impl Future<Output = Result<Option<DiscoveryReportRow>, DbError>> + Send;
    /// The reports of a game, newest first; only those in `state` when given.
    fn for_game(
        &self,
        game_id: &str,
        state: Option<&str>,
        limit: i64,
    ) -> impl Future<Output = Result<Vec<DiscoveryReportRow>, DbError>> + Send;
    /// Decide a pending report; `false` when it does not exist or was decided already.
    fn resolve(
        &self,
        id: &str,
        state: &str,
        by: Option<&str>,
        at: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
}

/// [`DiscoveryReportRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlDiscoveryReportRepo {
    db: Db,
}

impl SqlDiscoveryReportRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

mod sql {
    macro_rules! columns {
        () => {
            "id, game_id, server_id, host_os, files_json, truncated, skipped, state, \
             created_at, resolved_at, resolved_by"
        };
    }
    pub const INSERT: &str = concat!(
        "INSERT INTO discovery_reports (",
        columns!(),
        ") VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)"
    );
    pub const DROP_PENDING: &str =
        "DELETE FROM discovery_reports WHERE server_id = $1 AND state = 'pending'";
    pub const PRUNE: &str = "DELETE FROM discovery_reports WHERE game_id = $1 \
        AND state <> 'pending' AND id NOT IN (SELECT id FROM discovery_reports \
        WHERE game_id = $1 AND state <> 'pending' ORDER BY created_at DESC, id DESC LIMIT $2)";
    pub const GET: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM discovery_reports WHERE id = $1"
    );
    pub const FOR_GAME: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM discovery_reports WHERE game_id = $1 ORDER BY created_at DESC, id DESC LIMIT $2"
    );
    pub const FOR_GAME_IN_STATE: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM discovery_reports WHERE game_id = $1 AND state = $3 \
         ORDER BY created_at DESC, id DESC LIMIT $2"
    );
    pub const RESOLVE: &str = "UPDATE discovery_reports SET state = $2, resolved_by = $3, \
        resolved_at = $4 WHERE id = $1 AND state = 'pending'";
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

impl DiscoveryReportRepo for SqlDiscoveryReportRepo {
    async fn insert(&self, r: &DiscoveryReportRow) -> Result<(), DbError> {
        if let Some(server) = &r.server_id {
            on_writer!(&self.db, |p| sqlx::query(sql::DROP_PENDING)
                .bind(server)
                .execute(p)
                .await?
                .rows_affected());
        }
        on_writer!(&self.db, |p| sqlx::query(sql::INSERT)
            .bind(&r.id)
            .bind(&r.game_id)
            .bind(&r.server_id)
            .bind(&r.host_os)
            .bind(&r.files_json)
            .bind(r.truncated)
            .bind(r.skipped)
            .bind(&r.state)
            .bind(&r.created_at)
            .bind(&r.resolved_at)
            .bind(&r.resolved_by)
            .execute(p)
            .await?
            .rows_affected());
        on_writer!(&self.db, |p| sqlx::query(sql::PRUNE)
            .bind(&r.game_id)
            .bind(KEEP_RESOLVED)
            .execute(p)
            .await?
            .rows_affected());
        Ok(())
    }

    async fn get(&self, id: &str) -> Result<Option<DiscoveryReportRow>, DbError> {
        Ok(read!(&self.db, |p| sqlx::query_as(sql::GET)
            .bind(id)
            .fetch_optional(p)
            .await?))
    }

    async fn for_game(
        &self,
        game_id: &str,
        state: Option<&str>,
        limit: i64,
    ) -> Result<Vec<DiscoveryReportRow>, DbError> {
        Ok(match state {
            Some(state) => {
                read!(&self.db, |p| sqlx::query_as(sql::FOR_GAME_IN_STATE)
                    .bind(game_id)
                    .bind(limit)
                    .bind(state)
                    .fetch_all(p)
                    .await?)
            }
            None => read!(&self.db, |p| sqlx::query_as(sql::FOR_GAME)
                .bind(game_id)
                .bind(limit)
                .fetch_all(p)
                .await?),
        })
    }

    async fn resolve(
        &self,
        id: &str,
        state: &str,
        by: Option<&str>,
        at: &str,
    ) -> Result<bool, DbError> {
        let affected = on_writer!(&self.db, |p| sqlx::query(sql::RESOLVE)
            .bind(id)
            .bind(state)
            .bind(by)
            .bind(at)
            .execute(p)
            .await?
            .rows_affected());
        Ok(affected > 0)
    }
}
