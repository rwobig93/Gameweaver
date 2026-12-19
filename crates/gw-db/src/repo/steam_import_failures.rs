//! Steam apps the catalogue sync could not import, and which of them it skips.
//!
//! Timestamps are fixed-width RFC 3339 UTC text supplied by the caller. SQL uses `$n`
//! placeholders, which both dialects accept.

use std::future::Future;

use crate::{Db, DbError};

/// One row of `steam_import_failures`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct SteamImportFailureRow {
    /// Steam app id.
    pub app_id: i64,
    /// Name Steam gave the app; may be empty.
    pub name: String,
    /// `not_game`, `no_server`, `no_match`, `ambiguous` or `error`.
    pub reason: String,
    /// Failed attempts so far.
    pub failure_count: i32,
    /// When the last attempt failed.
    pub last_attempt_at: String,
    /// When an excluded app is tried again; none excludes it for good.
    pub next_recheck_at: Option<String>,
    /// Skipped by the sync while the recheck time is open or unset.
    pub excluded: bool,
}

/// Sort columns of [`SteamImportFailureRepo::list`]; each maps to a fixed column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureSort {
    /// Steam app id.
    AppId,
    /// Time of the last attempt.
    LastAttemptAt,
    /// Number of failures.
    FailureCount,
}

impl FailureSort {
    fn column(self) -> &'static str {
        match self {
            Self::AppId => "app_id",
            Self::LastAttemptAt => "last_attempt_at",
            Self::FailureCount => "failure_count",
        }
    }
}

/// Which rows [`SteamImportFailureRepo::list`] returns and in what order.
#[derive(Debug, Clone)]
pub struct FailureQuery {
    /// Only this reason.
    pub reason: Option<String>,
    /// Only excluded (`true`) or only not excluded (`false`) rows.
    pub excluded: Option<bool>,
    /// Sort column.
    pub sort: FailureSort,
    /// Descending order.
    pub descending: bool,
    /// Rows to skip.
    pub offset: u64,
    /// Rows to return.
    pub limit: u64,
}

/// Storage for the Steam import failures.
pub trait SteamImportFailureRepo: Send + Sync {
    /// One row, when the app has failed before.
    fn get(
        &self,
        app_id: i64,
    ) -> impl Future<Output = Result<Option<SteamImportFailureRow>, DbError>> + Send;
    /// Insert the row or replace the one of the same app id.
    fn upsert(
        &self,
        row: &SteamImportFailureRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Ids the sync skips at `now`: excluded rows whose recheck time is unset or later.
    fn skipped_ids(&self, now: &str) -> impl Future<Output = Result<Vec<i64>, DbError>> + Send;
    /// A page of rows and the number of rows matching the query.
    fn list(
        &self,
        query: &FailureQuery,
    ) -> impl Future<Output = Result<(Vec<SteamImportFailureRow>, u64), DbError>> + Send;
    /// Delete one row; returns whether it existed.
    fn clear(&self, app_id: i64) -> impl Future<Output = Result<bool, DbError>> + Send;
}

/// [`SteamImportFailureRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlSteamImportFailureRepo {
    db: Db,
}

impl SqlSteamImportFailureRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

const COLUMNS: &str =
    "app_id, name, reason, failure_count, last_attempt_at, next_recheck_at, excluded";

mod sql {
    pub const GET: &str = "SELECT app_id, name, reason, failure_count, last_attempt_at, \
        next_recheck_at, excluded FROM steam_import_failures WHERE app_id = $1";
    pub const UPSERT: &str = "INSERT INTO steam_import_failures (app_id, name, reason, \
        failure_count, last_attempt_at, next_recheck_at, excluded) \
        VALUES ($1, $2, $3, $4, $5, $6, $7) \
        ON CONFLICT (app_id) DO UPDATE SET name = excluded.name, reason = excluded.reason, \
        failure_count = excluded.failure_count, last_attempt_at = excluded.last_attempt_at, \
        next_recheck_at = excluded.next_recheck_at, excluded = excluded.excluded";
    pub const SKIPPED: &str = "SELECT app_id FROM steam_import_failures WHERE excluded \
        AND (next_recheck_at IS NULL OR next_recheck_at > $1)";
    pub const DELETE: &str = "DELETE FROM steam_import_failures WHERE app_id = $1";
}

/// The `WHERE` clause of a query; only fixed fragments, request values are bound.
fn filter(query: &FailureQuery) -> (String, Vec<String>) {
    let mut clauses = Vec::new();
    let mut binds = Vec::new();
    if let Some(reason) = &query.reason {
        binds.push(reason.clone());
        clauses.push(format!("reason = ${}", binds.len()));
    }
    match query.excluded {
        Some(true) => clauses.push("excluded = TRUE".to_owned()),
        Some(false) => clauses.push("excluded = FALSE".to_owned()),
        None => {}
    }
    let sql = if clauses.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", clauses.join(" AND "))
    };
    (sql, binds)
}

impl SteamImportFailureRepo for SqlSteamImportFailureRepo {
    async fn get(&self, app_id: i64) -> Result<Option<SteamImportFailureRow>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::GET)
                    .bind(app_id)
                    .fetch_optional(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::GET)
                    .bind(app_id)
                    .fetch_optional(&p.pool)
                    .await?
            }
        })
    }

    async fn upsert(&self, row: &SteamImportFailureRow) -> Result<(), DbError> {
        macro_rules! run {
            ($pool:expr) => {{
                sqlx::query(sql::UPSERT)
                    .bind(row.app_id)
                    .bind(&row.name)
                    .bind(&row.reason)
                    .bind(row.failure_count)
                    .bind(&row.last_attempt_at)
                    .bind(&row.next_recheck_at)
                    .bind(row.excluded)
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

    async fn skipped_ids(&self, now: &str) -> Result<Vec<i64>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_scalar(sql::SKIPPED)
                    .bind(now)
                    .fetch_all(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_scalar(sql::SKIPPED)
                    .bind(now)
                    .fetch_all(&p.pool)
                    .await?
            }
        })
    }

    async fn list(
        &self,
        query: &FailureQuery,
    ) -> Result<(Vec<SteamImportFailureRow>, u64), DbError> {
        let (clause, binds) = filter(query);
        let count_sql = format!("SELECT COUNT(*) FROM steam_import_failures{clause}");
        let list_sql = format!(
            "SELECT {COLUMNS} FROM steam_import_failures{clause} ORDER BY {} {}, app_id LIMIT {} OFFSET {}",
            query.sort.column(),
            if query.descending { "DESC" } else { "ASC" },
            query.limit,
            query.offset,
        );
        macro_rules! run {
            ($pool:expr) => {{
                let mut count = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(count_sql));
                let mut rows =
                    sqlx::query_as::<_, SteamImportFailureRow>(sqlx::AssertSqlSafe(list_sql));
                for bind in &binds {
                    count = count.bind(bind);
                    rows = rows.bind(bind);
                }
                (count.fetch_one($pool).await?, rows.fetch_all($pool).await?)
            }};
        }
        let (total, rows) = match &self.db {
            Db::Sqlite(p) => run!(&p.reader),
            Db::Postgres(p) => run!(&p.pool),
        };
        Ok((rows, u64::try_from(total).unwrap_or(0)))
    }

    async fn clear(&self, app_id: i64) -> Result<bool, DbError> {
        macro_rules! run {
            ($pool:expr) => {
                sqlx::query(sql::DELETE)
                    .bind(app_id)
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
}
