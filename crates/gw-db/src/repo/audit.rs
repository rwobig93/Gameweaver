//! Append-only audit trail.
//!
//! Rows are inserted (idempotently by id, so a restore can re-append them) and deleted only
//! by retention; there is no update path. Ids are time-ordered `UUIDv7` text, so ordering by
//! id orders by time and doubles as the pagination cursor. Timestamps are fixed-width RFC
//! 3339 UTC text, so string comparison orders them.

use std::future::Future;

use sqlx::QueryBuilder;

use crate::{Db, DbError, Tx, TxConn};

/// One row of `audit_events`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct AuditRow {
    /// Time-ordered row id.
    pub id: String,
    /// When the action happened.
    pub at: String,
    /// `user`, `service`, `woven`, `system` or `anonymous`.
    pub actor_type: String,
    /// Account or host id of the actor, when there is one.
    pub actor_id: Option<String>,
    /// Human-readable actor name, control characters escaped.
    pub actor_display: String,
    /// Dotted action name, for example `role.create`.
    pub action: String,
    /// Kind of the affected entity.
    pub target_type: Option<String>,
    /// Id of the affected entity.
    pub target_id: Option<String>,
    /// `success`, `denied` or `error`.
    pub outcome: String,
    /// Client address for HTTP actions.
    pub ip: Option<String>,
    /// Id of the request that caused the action.
    pub request_id: Option<String>,
    /// Short detail without secrets, control characters escaped.
    pub summary: String,
    /// JSON text of the field-level before and after values, secrets redacted.
    pub changes: Option<String>,
}

/// Filters of [`AuditRepo::query`]; unset filters match everything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuditQuery {
    /// Matches the actor id or the actor display name exactly.
    pub actor: Option<String>,
    /// Exact action name.
    pub action: Option<String>,
    /// Exact target type.
    pub target_type: Option<String>,
    /// Exact target id.
    pub target_id: Option<String>,
    /// Exact request id.
    pub request_id: Option<String>,
    /// Exact outcome (`success`, `denied`, `error`).
    pub outcome: Option<String>,
    /// Inclusive lower bound on `at`.
    pub from: Option<String>,
    /// Exclusive upper bound on `at`.
    pub to: Option<String>,
    /// Return only rows with an id lower than this one (newest first paging).
    pub before_id: Option<String>,
    /// Maximum rows returned.
    pub limit: u32,
}

/// Storage for the audit trail.
pub trait AuditRepo: Send + Sync {
    /// Insert `rows` in one transaction; rows whose id already exists are skipped.
    fn insert_batch(&self, rows: &[AuditRow]) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Insert one row inside `tx`; an existing id is skipped.
    fn insert_in(
        &self,
        tx: &mut Tx,
        row: &AuditRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Rows matching `query`, newest first.
    fn query(
        &self,
        query: &AuditQuery,
    ) -> impl Future<Output = Result<Vec<AuditRow>, DbError>> + Send;
    /// Delete rows recorded before `cutoff`; returns how many. Used only by retention.
    fn purge_before(&self, cutoff: &str) -> impl Future<Output = Result<u64, DbError>> + Send;
}

/// [`AuditRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlAuditRepo {
    db: Db,
}

impl SqlAuditRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

mod sql {
    pub const INSERT_SQLITE: &str = "INSERT INTO audit_events (id, at, actor_type, actor_id, actor_display, action, target_type, target_id, outcome, ip, request_id, summary, changes) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT (id) DO NOTHING";
    pub const INSERT_PG: &str = "INSERT INTO audit_events (id, at, actor_type, actor_id, actor_display, action, target_type, target_id, outcome, ip, request_id, summary, changes) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13) ON CONFLICT (id) DO NOTHING";
    pub const PURGE_SQLITE: &str = "DELETE FROM audit_events WHERE at < ?";
    pub const PURGE_PG: &str = "DELETE FROM audit_events WHERE at < $1";
}

macro_rules! bind_row {
    ($query:expr, $r:expr) => {
        $query
            .bind(&$r.id)
            .bind(&$r.at)
            .bind(&$r.actor_type)
            .bind(&$r.actor_id)
            .bind(&$r.actor_display)
            .bind(&$r.action)
            .bind(&$r.target_type)
            .bind(&$r.target_id)
            .bind(&$r.outcome)
            .bind(&$r.ip)
            .bind(&$r.request_id)
            .bind(&$r.summary)
            .bind(&$r.changes)
    };
}

/// Build the filtered select for either dialect; `push_bind` writes the right placeholder.
macro_rules! build_query {
    ($db:ty, $q:expr) => {{
        let q: &AuditQuery = $q;
        let mut b = QueryBuilder::<$db>::new("SELECT id, at, actor_type, actor_id, actor_display, action, target_type, target_id, outcome, ip, request_id, summary, changes FROM audit_events WHERE 1 = 1");
        if let Some(v) = &q.actor {
            b.push(" AND (actor_id = ").push_bind(v.clone());
            b.push(" OR actor_display = ").push_bind(v.clone());
            b.push(")");
        }
        if let Some(v) = &q.action {
            b.push(" AND action = ").push_bind(v.clone());
        }
        if let Some(v) = &q.target_type {
            b.push(" AND target_type = ").push_bind(v.clone());
        }
        if let Some(v) = &q.target_id {
            b.push(" AND target_id = ").push_bind(v.clone());
        }
        if let Some(v) = &q.request_id {
            b.push(" AND request_id = ").push_bind(v.clone());
        }
        if let Some(v) = &q.outcome {
            b.push(" AND outcome = ").push_bind(v.clone());
        }
        if let Some(v) = &q.from {
            b.push(" AND at >= ").push_bind(v.clone());
        }
        if let Some(v) = &q.to {
            b.push(" AND at < ").push_bind(v.clone());
        }
        if let Some(v) = &q.before_id {
            b.push(" AND id < ").push_bind(v.clone());
        }
        b.push(" ORDER BY id DESC LIMIT ").push_bind(i64::from(q.limit));
        b
    }};
}

impl AuditRepo for SqlAuditRepo {
    async fn insert_batch(&self, rows: &[AuditRow]) -> Result<(), DbError> {
        let rows = rows.to_vec();
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    for row in &rows {
                        insert_row(tx, row).await?;
                    }
                    Ok(())
                })
            })
            .await
    }

    async fn insert_in(&self, tx: &mut Tx, row: &AuditRow) -> Result<(), DbError> {
        insert_row(tx, row).await
    }

    async fn query(&self, query: &AuditQuery) -> Result<Vec<AuditRow>, DbError> {
        let rows = match &self.db {
            Db::Sqlite(p) => {
                let mut b = build_query!(sqlx::Sqlite, query);
                b.build_query_as::<AuditRow>().fetch_all(&p.reader).await?
            }
            Db::Postgres(p) => {
                let mut b = build_query!(sqlx::Postgres, query);
                b.build_query_as::<AuditRow>().fetch_all(&p.pool).await?
            }
        };
        Ok(rows)
    }

    async fn purge_before(&self, cutoff: &str) -> Result<u64, DbError> {
        let affected = match &self.db {
            Db::Sqlite(p) => sqlx::query(sql::PURGE_SQLITE)
                .bind(cutoff)
                .execute(&p.writer)
                .await?
                .rows_affected(),
            Db::Postgres(p) => sqlx::query(sql::PURGE_PG)
                .bind(cutoff)
                .execute(&p.pool)
                .await?
                .rows_affected(),
        };
        Ok(affected)
    }
}

async fn insert_row(tx: &mut Tx, row: &AuditRow) -> Result<(), DbError> {
    match tx.conn() {
        TxConn::Sqlite(c) => {
            bind_row!(sqlx::query(sql::INSERT_SQLITE), row)
                .execute(c)
                .await?;
        }
        TxConn::Postgres(c) => {
            bind_row!(sqlx::query(sql::INSERT_PG), row)
                .execute(c)
                .await?;
        }
    }
    Ok(())
}
