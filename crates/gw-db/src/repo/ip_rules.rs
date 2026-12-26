//! IP allow and deny rules of the browser and API listener.
//!
//! One row per `(cidr, action)`. The server validates and normalizes `cidr`; this layer stores
//! it as given. Timestamps are fixed-width RFC 3339 UTC text supplied by the caller, so they
//! compare correctly as strings.

use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

/// `action` of a rule that lets matching addresses in.
pub const ACTION_ALLOW: &str = "allow";
/// `action` of a rule that refuses matching addresses.
pub const ACTION_DENY: &str = "deny";
/// `source` of a rule added by a person or the recovery CLI.
pub const SOURCE_MANUAL: &str = "manual";
/// `source` of a temporary deny added after repeated failures.
pub const SOURCE_AUTO: &str = "auto";

/// One stored rule.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct IpRuleRow {
    /// Row id.
    pub id: String,
    /// Normalized network, such as `192.0.2.0/24` or `2001:db8::/64`.
    pub cidr: String,
    /// [`ACTION_ALLOW`] or [`ACTION_DENY`].
    pub action: String,
    /// [`SOURCE_MANUAL`] or [`SOURCE_AUTO`].
    pub source: String,
    /// Free text, at most 256 characters.
    pub reason: String,
    /// The rule stops applying at this time; `None` never expires. Always set on automatic
    /// rules.
    pub expires_at: Option<String>,
    /// The account that added a manual rule; `None` for automatic rules, the recovery CLI and
    /// deleted accounts.
    pub created_by: Option<String>,
    /// When the rule was added; for an automatic rule, when its current block started.
    pub created_at: String,
    /// Requests the rule decided, flushed periodically.
    pub hits: i64,
}

/// A rule with the username of its creator, for listings.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct IpRuleEntry {
    /// The rule.
    #[sqlx(flatten)]
    pub rule: IpRuleRow,
    /// Username of `created_by`, when the account still exists.
    pub created_by_name: Option<String>,
}

/// Storage for IP rules.
pub trait IpRuleRepo: Send + Sync {
    /// Every rule with its creator's name, oldest first.
    fn list(&self) -> impl Future<Output = Result<Vec<IpRuleEntry>, DbError>> + Send;
    /// The rule with `id`.
    fn get(&self, id: &str) -> impl Future<Output = Result<Option<IpRuleRow>, DbError>> + Send;
    /// The rule for `cidr` and `action`.
    fn find_in(
        &self,
        tx: &mut Tx,
        cidr: &str,
        action: &str,
    ) -> impl Future<Output = Result<Option<IpRuleRow>, DbError>> + Send;
    /// The rule for `cidr` and `action`, outside a transaction.
    fn find(
        &self,
        cidr: &str,
        action: &str,
    ) -> impl Future<Output = Result<Option<IpRuleRow>, DbError>> + Send;
    /// Store `row`; [`DbError::Conflict`] when a rule for the same cidr and action exists.
    fn insert_in(
        &self,
        tx: &mut Tx,
        row: &IpRuleRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Delete the rule with `id`; returns whether there was one.
    fn delete_in(
        &self,
        tx: &mut Tx,
        id: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Store an automatic deny, or restart the block of the automatic rule for the same cidr
    /// with the new `created_at`, `expires_at` and `reason`. A manual rule for the cidr is
    /// left alone; returns whether a row was written.
    fn upsert_auto(&self, row: &IpRuleRow) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Delete every rule, or only the automatic ones; returns how many were deleted.
    fn delete_all(&self, auto_only: bool) -> impl Future<Output = Result<u64, DbError>> + Send;
    /// Add the counted hits to each rule; rules deleted meanwhile are skipped.
    fn add_hits(&self, hits: &[(String, i64)]) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Delete manual rules that expired before `manual_before` and automatic rules that
    /// expired before `auto_before`; returns how many were deleted.
    fn purge_expired(
        &self,
        manual_before: &str,
        auto_before: &str,
    ) -> impl Future<Output = Result<u64, DbError>> + Send;
    /// How many rules of `source` exist.
    fn count(&self, source: &str) -> impl Future<Output = Result<i64, DbError>> + Send;
}

/// [`IpRuleRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlIpRuleRepo {
    db: Db,
}

impl SqlIpRuleRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

macro_rules! on_reader {
    ($db:expr, |$e:ident| $body:expr) => {
        match $db {
            Db::Sqlite(p) => {
                let $e = &p.reader;
                $body
            }
            Db::Postgres(p) => {
                let $e = &p.pool;
                $body
            }
        }
    };
}

macro_rules! on_writer {
    ($db:expr, |$e:ident| $body:expr) => {
        match $db {
            Db::Sqlite(p) => {
                let $e = &p.writer;
                $body
            }
            Db::Postgres(p) => {
                let $e = &p.pool;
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

mod sql {
    macro_rules! columns {
        () => {
            "r.id, r.cidr, r.action, r.source, r.reason, r.expires_at, r.created_by, r.created_at, r.hits"
        };
    }
    pub const LIST: &str = concat!(
        "SELECT ",
        columns!(),
        ", u.username AS created_by_name FROM ip_rules r \
         LEFT JOIN users u ON u.id = r.created_by ORDER BY r.created_at, r.id"
    );
    pub const GET: &str = concat!("SELECT ", columns!(), " FROM ip_rules r WHERE r.id = $1");
    pub const FIND: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM ip_rules r WHERE r.cidr = $1 AND r.action = $2"
    );
    pub const INSERT: &str = "INSERT INTO ip_rules \
        (id, cidr, action, source, reason, expires_at, created_by, created_at, hits) \
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)";
    pub const DELETE: &str = "DELETE FROM ip_rules WHERE id = $1";
    pub const UPSERT_AUTO: &str = "INSERT INTO ip_rules \
        (id, cidr, action, source, reason, expires_at, created_by, created_at, hits) \
        VALUES ($1, $2, 'deny', 'auto', $3, $4, NULL, $5, 0) \
        ON CONFLICT (cidr, action) DO UPDATE SET reason = excluded.reason, \
        expires_at = excluded.expires_at, created_at = excluded.created_at \
        WHERE ip_rules.source = 'auto'";
    pub const DELETE_ALL: &str = "DELETE FROM ip_rules";
    pub const DELETE_AUTO: &str = "DELETE FROM ip_rules WHERE source = 'auto'";
    pub const ADD_HITS: &str = "UPDATE ip_rules SET hits = hits + $1 WHERE id = $2";
    pub const PURGE: &str = "DELETE FROM ip_rules WHERE expires_at IS NOT NULL AND \
        ((source = 'manual' AND expires_at < $1) OR (source = 'auto' AND expires_at < $2))";
    pub const COUNT: &str = "SELECT COUNT(*) FROM ip_rules WHERE source = $1";
}

impl IpRuleRepo for SqlIpRuleRepo {
    async fn list(&self) -> Result<Vec<IpRuleEntry>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::LIST)
            .fetch_all(e)
            .await?))
    }

    async fn get(&self, id: &str) -> Result<Option<IpRuleRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::GET)
            .bind(id)
            .fetch_optional(e)
            .await?))
    }

    async fn find_in(
        &self,
        tx: &mut Tx,
        cidr: &str,
        action: &str,
    ) -> Result<Option<IpRuleRow>, DbError> {
        Ok(in_tx!(tx, |c| sqlx::query_as(sql::FIND)
            .bind(cidr)
            .bind(action)
            .fetch_optional(c)
            .await?))
    }

    async fn find(&self, cidr: &str, action: &str) -> Result<Option<IpRuleRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::FIND)
            .bind(cidr)
            .bind(action)
            .fetch_optional(e)
            .await?))
    }

    async fn insert_in(&self, tx: &mut Tx, row: &IpRuleRow) -> Result<(), DbError> {
        in_tx!(tx, |c| {
            sqlx::query(sql::INSERT)
                .bind(&row.id)
                .bind(&row.cidr)
                .bind(&row.action)
                .bind(&row.source)
                .bind(&row.reason)
                .bind(&row.expires_at)
                .bind(&row.created_by)
                .bind(&row.created_at)
                .bind(row.hits)
                .execute(c)
                .await?;
        });
        Ok(())
    }

    async fn delete_in(&self, tx: &mut Tx, id: &str) -> Result<bool, DbError> {
        let affected = in_tx!(tx, |c| sqlx::query(sql::DELETE)
            .bind(id)
            .execute(c)
            .await?
            .rows_affected());
        Ok(affected > 0)
    }

    async fn upsert_auto(&self, row: &IpRuleRow) -> Result<bool, DbError> {
        let affected = on_writer!(&self.db, |e| sqlx::query(sql::UPSERT_AUTO)
            .bind(&row.id)
            .bind(&row.cidr)
            .bind(&row.reason)
            .bind(&row.expires_at)
            .bind(&row.created_at)
            .execute(e)
            .await?
            .rows_affected());
        Ok(affected > 0)
    }

    async fn delete_all(&self, auto_only: bool) -> Result<u64, DbError> {
        let query = if auto_only {
            sql::DELETE_AUTO
        } else {
            sql::DELETE_ALL
        };
        Ok(on_writer!(&self.db, |e| sqlx::query(query)
            .execute(e)
            .await?
            .rows_affected()))
    }

    async fn add_hits(&self, hits: &[(String, i64)]) -> Result<(), DbError> {
        if hits.is_empty() {
            return Ok(());
        }
        let hits = hits.to_vec();
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    for (id, count) in &hits {
                        in_tx!(tx, |c| {
                            sqlx::query(sql::ADD_HITS)
                                .bind(*count)
                                .bind(id)
                                .execute(c)
                                .await?;
                        });
                    }
                    Ok(())
                })
            })
            .await
    }

    async fn purge_expired(&self, manual_before: &str, auto_before: &str) -> Result<u64, DbError> {
        Ok(on_writer!(&self.db, |e| sqlx::query(sql::PURGE)
            .bind(manual_before)
            .bind(auto_before)
            .execute(e)
            .await?
            .rows_affected()))
    }

    async fn count(&self, source: &str) -> Result<i64, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_scalar(sql::COUNT)
            .bind(source)
            .fetch_one(e)
            .await?))
    }
}
