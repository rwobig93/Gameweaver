//! One-time Woven enrollment tokens.
//!
//! Only the SHA-256 of a token is stored. A token is consumed by setting `used_at` in a single
//! conditional update, so it enrolls at most one host even under races; the row then records
//! which host it enrolled. Timestamps are fixed-width RFC 3339 UTC text supplied by the
//! caller. SQL uses `$n` placeholders, which both dialects accept.

use std::fmt;
use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

/// One row of `enroll_tokens`.
#[derive(Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct EnrollTokenRow {
    /// Row id (`UUIDv7`).
    pub id: String,
    /// SHA-256 of the token handed to the operator.
    pub token_hash: Vec<u8>,
    /// The account that created the token; it owns the host the token enrolls.
    pub created_by: String,
    /// Free-text label, used as the host name when set.
    pub label: String,
    /// Issue time.
    pub created_at: String,
    /// The token is refused at or after this time.
    pub expires_at: String,
    /// When the token was consumed.
    pub used_at: Option<String>,
    /// The host the token enrolled.
    pub used_by_host: Option<String>,
}

impl fmt::Debug for EnrollTokenRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnrollTokenRow")
            .field("id", &self.id)
            .field("created_by", &self.created_by)
            .field("expires_at", &self.expires_at)
            .field("used_at", &self.used_at)
            .finish_non_exhaustive()
    }
}

/// Storage for enrollment tokens.
pub trait EnrollTokenRepo: Send + Sync {
    /// Store a token; [`DbError::Conflict`] when the hash exists or the creator is unknown.
    fn insert_in(
        &self,
        tx: &mut Tx,
        token: &EnrollTokenRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Mark the unused token with `token_hash` as used at `now` and return it, when it had
    /// not expired at `now`; `None` for unknown, used and expired tokens alike.
    fn consume_in(
        &self,
        tx: &mut Tx,
        token_hash: &[u8],
        now: &str,
    ) -> impl Future<Output = Result<Option<EnrollTokenRow>, DbError>> + Send;
    /// Record the host a consumed token enrolled; [`DbError::NotFound`] for an unknown id.
    fn set_used_by_in(
        &self,
        tx: &mut Tx,
        id: &str,
        host_id: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Unused tokens of `user_id` that are still valid at `now`.
    fn count_pending_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
        now: &str,
    ) -> impl Future<Output = Result<i64, DbError>> + Send;
    /// One token by id; [`DbError::NotFound`] when the id is unknown.
    fn get(&self, id: &str) -> impl Future<Output = Result<EnrollTokenRow, DbError>> + Send;
    /// Delete unused tokens that expired at or before `now`; returns how many.
    fn delete_expired_unused(&self, now: &str)
    -> impl Future<Output = Result<u64, DbError>> + Send;
}

/// [`EnrollTokenRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlEnrollTokenRepo {
    db: Db,
}

impl SqlEnrollTokenRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

macro_rules! columns {
    () => {
        "id, token_hash, created_by, label, created_at, expires_at, used_at, used_by_host"
    };
}

mod sql {
    pub const INSERT: &str = concat!(
        "INSERT INTO enroll_tokens (",
        columns!(),
        ") VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"
    );
    pub const CONSUME: &str = "UPDATE enroll_tokens SET used_at = $2 WHERE token_hash = $1 AND used_at IS NULL AND expires_at > $2";
    pub const BY_HASH: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM enroll_tokens WHERE token_hash = $1"
    );
    pub const GET: &str = concat!("SELECT ", columns!(), " FROM enroll_tokens WHERE id = $1");
    pub const SET_USED_BY: &str = "UPDATE enroll_tokens SET used_by_host = $2 WHERE id = $1";
    pub const COUNT_PENDING: &str = "SELECT COUNT(*) FROM enroll_tokens WHERE created_by = $1 AND used_at IS NULL AND expires_at > $2";
    pub const DELETE_EXPIRED: &str =
        "DELETE FROM enroll_tokens WHERE used_at IS NULL AND expires_at <= $1";
}

impl EnrollTokenRepo for SqlEnrollTokenRepo {
    async fn insert_in(&self, tx: &mut Tx, token: &EnrollTokenRow) -> Result<(), DbError> {
        macro_rules! run {
            ($c:expr) => {
                sqlx::query(sql::INSERT)
                    .bind(&token.id)
                    .bind(&token.token_hash)
                    .bind(&token.created_by)
                    .bind(&token.label)
                    .bind(&token.created_at)
                    .bind(&token.expires_at)
                    .bind(&token.used_at)
                    .bind(&token.used_by_host)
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

    async fn consume_in(
        &self,
        tx: &mut Tx,
        token_hash: &[u8],
        now: &str,
    ) -> Result<Option<EnrollTokenRow>, DbError> {
        macro_rules! run {
            ($c:expr) => {{
                let c = $c;
                let updated = sqlx::query(sql::CONSUME)
                    .bind(token_hash)
                    .bind(now)
                    .execute(&mut *c)
                    .await?
                    .rows_affected();
                if updated == 1 {
                    sqlx::query_as(sql::BY_HASH)
                        .bind(token_hash)
                        .fetch_optional(&mut *c)
                        .await?
                } else {
                    None
                }
            }};
        }
        Ok(match tx.conn() {
            TxConn::Sqlite(c) => run!(c),
            TxConn::Postgres(c) => run!(c),
        })
    }

    async fn set_used_by_in(&self, tx: &mut Tx, id: &str, host_id: &str) -> Result<(), DbError> {
        macro_rules! run {
            ($c:expr) => {
                sqlx::query(sql::SET_USED_BY)
                    .bind(id)
                    .bind(host_id)
                    .execute($c)
                    .await?
                    .rows_affected()
            };
        }
        let affected = match tx.conn() {
            TxConn::Sqlite(c) => run!(c),
            TxConn::Postgres(c) => run!(c),
        };
        if affected == 0 {
            Err(DbError::NotFound)
        } else {
            Ok(())
        }
    }

    async fn count_pending_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
        now: &str,
    ) -> Result<i64, DbError> {
        Ok(match tx.conn() {
            TxConn::Sqlite(c) => {
                sqlx::query_scalar(sql::COUNT_PENDING)
                    .bind(user_id)
                    .bind(now)
                    .fetch_one(c)
                    .await?
            }
            TxConn::Postgres(c) => {
                sqlx::query_scalar(sql::COUNT_PENDING)
                    .bind(user_id)
                    .bind(now)
                    .fetch_one(c)
                    .await?
            }
        })
    }

    async fn get(&self, id: &str) -> Result<EnrollTokenRow, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::GET)
                    .bind(id)
                    .fetch_one(&p.reader)
                    .await?
            }
            Db::Postgres(p) => sqlx::query_as(sql::GET).bind(id).fetch_one(&p.pool).await?,
        })
    }

    async fn delete_expired_unused(&self, now: &str) -> Result<u64, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => sqlx::query(sql::DELETE_EXPIRED)
                .bind(now)
                .execute(&p.writer)
                .await?
                .rows_affected(),
            Db::Postgres(p) => sqlx::query(sql::DELETE_EXPIRED)
                .bind(now)
                .execute(&p.pool)
                .await?
                .rows_affected(),
        })
    }
}
