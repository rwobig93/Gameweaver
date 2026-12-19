//! Idempotency keys of server creation.
//!
//! One row per `(actor, key)` holds a hash of the request and the result of the create that
//! first used the key. Rows older than the window are ignored by lookups and replaced or
//! purged when a create records its key.

use std::future::Future;

use crate::{DbError, Tx, TxConn};

/// One stored key.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct IdempotencyRow {
    /// The account that sent the key.
    pub actor_id: String,
    /// The key as the client sent it.
    pub key: String,
    /// Hash of the request the key was first used with.
    pub request_hash: String,
    /// The server the first request created.
    pub server_id: String,
    /// Its install activity.
    pub activity_id: String,
    /// When the key was stored, RFC 3339 UTC with fixed width.
    pub created_at: String,
}

/// Storage for idempotency keys; every call runs in the create transaction.
pub trait IdempotencyRepo: Send + Sync {
    /// The key of `actor_id` if it was stored at or after `not_before`.
    fn find_in(
        &self,
        tx: &mut Tx,
        actor_id: &str,
        key: &str,
        not_before: &str,
    ) -> impl Future<Output = Result<Option<IdempotencyRow>, DbError>> + Send;
    /// Drop every key stored before `before`.
    fn purge_before_in(
        &self,
        tx: &mut Tx,
        before: &str,
    ) -> impl Future<Output = Result<u64, DbError>> + Send;
    /// Store `row`; [`DbError::Conflict`] when the actor already holds the key.
    fn insert_in(
        &self,
        tx: &mut Tx,
        row: &IdempotencyRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
}

/// [`IdempotencyRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone, Default)]
pub struct SqlIdempotencyRepo;

impl SqlIdempotencyRepo {
    /// The repository.
    pub fn new() -> Self {
        Self
    }
}

mod sql {
    pub const FIND: &str = "SELECT actor_id, key, request_hash, server_id, activity_id, created_at \
        FROM idempotency_keys WHERE actor_id = $1 AND key = $2 AND created_at >= $3";
    pub const PURGE: &str = "DELETE FROM idempotency_keys WHERE created_at < $1";
    pub const INSERT: &str = "INSERT INTO idempotency_keys \
        (actor_id, key, request_hash, server_id, activity_id, created_at) \
        VALUES ($1, $2, $3, $4, $5, $6)";
}

macro_rules! in_tx {
    ($tx:expr, |$conn:ident| $body:expr) => {
        match $tx.conn() {
            TxConn::Sqlite($conn) => $body,
            TxConn::Postgres($conn) => $body,
        }
    };
}

impl IdempotencyRepo for SqlIdempotencyRepo {
    async fn find_in(
        &self,
        tx: &mut Tx,
        actor_id: &str,
        key: &str,
        not_before: &str,
    ) -> Result<Option<IdempotencyRow>, DbError> {
        Ok(in_tx!(tx, |c| sqlx::query_as(sql::FIND)
            .bind(actor_id)
            .bind(key)
            .bind(not_before)
            .fetch_optional(c)
            .await?))
    }

    async fn purge_before_in(&self, tx: &mut Tx, before: &str) -> Result<u64, DbError> {
        Ok(in_tx!(tx, |c| sqlx::query(sql::PURGE)
            .bind(before)
            .execute(c)
            .await?
            .rows_affected()))
    }

    async fn insert_in(&self, tx: &mut Tx, row: &IdempotencyRow) -> Result<(), DbError> {
        let _ = in_tx!(tx, |c| sqlx::query(sql::INSERT)
            .bind(&row.actor_id)
            .bind(&row.key)
            .bind(&row.request_hash)
            .bind(&row.server_id)
            .bind(&row.activity_id)
            .bind(&row.created_at)
            .execute(c)
            .await?
            .rows_affected());
        Ok(())
    }
}
