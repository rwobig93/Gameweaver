//! The outbound email queue and the record of what the SMTP check has proven.
//!
//! Timestamps are fixed-width RFC 3339 UTC text supplied by the caller, so string comparison
//! orders them. SQL uses `$n` placeholders, which both dialects accept.

use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

/// Status of a message that waits for delivery or a retry.
pub const QUEUED: &str = "queued";
/// Status of a delivered message.
pub const SENT: &str = "sent";
/// Status of a message that ran out of attempts or was refused for good.
pub const FAILED: &str = "failed";

/// One row of `email_outbox`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct EmailOutboxRow {
    /// Row id (`UUIDv7`).
    pub id: String,
    /// The recipient address.
    pub to_address: String,
    /// Template id, such as `password_reset`.
    pub template: String,
    /// Template variables that are safe to keep, as JSON text.
    pub payload_json: String,
    /// Sealed variables needed at send time, removed once the message is done.
    pub secret_id: Option<String>,
    /// [`QUEUED`], [`SENT`] or [`FAILED`].
    pub status: String,
    /// Delivery attempts made so far.
    pub attempts: i64,
    /// When the message is due; while a worker holds it, the end of its lease.
    pub next_attempt_at: String,
    /// Short, secret-free reason of the last failure.
    pub last_error: Option<String>,
    /// Enqueue time.
    pub created_at: String,
    /// Delivery time.
    pub sent_at: Option<String>,
}

/// Messages per status.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OutboxCounts {
    /// Waiting for delivery or a retry.
    pub queued: u64,
    /// Delivered.
    pub sent: u64,
    /// Given up on.
    pub failed: u64,
}

/// Storage for the outbound email queue.
pub trait EmailOutboxRepo: Send + Sync {
    /// Queue a message without a sealed part.
    fn insert(&self, row: &EmailOutboxRow) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Queue a message inside `tx`; store its sealed secret in the same transaction first.
    fn insert_in(
        &self,
        tx: &mut Tx,
        row: &EmailOutboxRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// The message `id`.
    fn get(&self, id: &str)
    -> impl Future<Output = Result<Option<EmailOutboxRow>, DbError>> + Send;
    /// Up to `limit` queued messages due at `now`, oldest due first.
    fn list_due(
        &self,
        now: &str,
        limit: u32,
    ) -> impl Future<Output = Result<Vec<EmailOutboxRow>, DbError>> + Send;
    /// Take a due message for sending by pushing its due time to `lease_until`; `false`
    /// when another worker took it first or it is no longer due.
    fn claim(
        &self,
        id: &str,
        now: &str,
        lease_until: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Record a delivery inside `tx` and drop the secret reference.
    fn mark_sent_in(
        &self,
        tx: &mut Tx,
        id: &str,
        at: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Record a failed attempt and schedule the next one.
    fn mark_retry(
        &self,
        id: &str,
        next_attempt_at: &str,
        error: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Record a failed attempt inside `tx`, give up on the message and drop the secret
    /// reference.
    fn mark_failed_in(
        &self,
        tx: &mut Tx,
        id: &str,
        error: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Up to `limit` messages, newest first, only those with `status` when given.
    fn list(
        &self,
        status: Option<&str>,
        limit: u32,
    ) -> impl Future<Output = Result<Vec<EmailOutboxRow>, DbError>> + Send;
    /// How many messages each status has.
    fn counts(&self) -> impl Future<Output = Result<OutboxCounts, DbError>> + Send;
    /// How many messages were delivered at or after `since`.
    fn count_sent_since(&self, since: &str) -> impl Future<Output = Result<u64, DbError>> + Send;
    /// Delete delivered messages sent before `sent_before` and failed ones created before
    /// `failed_before`; returns how many.
    fn delete_finished_before(
        &self,
        sent_before: &str,
        failed_before: &str,
    ) -> impl Future<Output = Result<u64, DbError>> + Send;
}

/// [`EmailOutboxRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlEmailOutboxRepo {
    db: Db,
}

impl SqlEmailOutboxRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

/// One row of `email_status`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct EmailStateRow {
    /// `validated` or `verified`.
    pub kind: String,
    /// The sealed digest of the configuration the check passed for.
    pub secret_id: String,
    /// When the check passed.
    pub at: String,
}

/// Storage for what the SMTP check has proven.
pub trait EmailStateRepo: Send + Sync {
    /// The row of `kind`.
    fn get(
        &self,
        kind: &str,
    ) -> impl Future<Output = Result<Option<EmailStateRow>, DbError>> + Send;
    /// The row of `kind` inside `tx`.
    fn get_in(
        &self,
        tx: &mut Tx,
        kind: &str,
    ) -> impl Future<Output = Result<Option<EmailStateRow>, DbError>> + Send;
    /// Insert the row or replace the stored one of the same kind.
    fn upsert_in(
        &self,
        tx: &mut Tx,
        row: &EmailStateRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
}

/// [`EmailStateRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlEmailStateRepo {
    db: Db,
}

impl SqlEmailStateRepo {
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

macro_rules! on_tx {
    ($tx:expr, |$c:ident| $body:expr) => {
        match $tx.conn() {
            TxConn::Sqlite($c) => $body,
            TxConn::Postgres($c) => $body,
        }
    };
}

macro_rules! columns {
    () => {
        "id, to_address, template, payload_json, secret_id, status, attempts, next_attempt_at, last_error, created_at, sent_at"
    };
}

mod sql {
    pub const INSERT: &str = concat!(
        "INSERT INTO email_outbox (",
        columns!(),
        ") VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)"
    );
    pub const GET: &str = concat!("SELECT ", columns!(), " FROM email_outbox WHERE id = $1");
    pub const LIST_DUE: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM email_outbox WHERE status = 'queued' AND next_attempt_at <= $1 ORDER BY next_attempt_at, id LIMIT $2"
    );
    pub const CLAIM: &str = "UPDATE email_outbox SET next_attempt_at = $1 WHERE id = $2 AND status = 'queued' AND next_attempt_at <= $3";
    pub const MARK_SENT: &str = "UPDATE email_outbox SET status = 'sent', attempts = attempts + 1, sent_at = $1, secret_id = NULL, last_error = NULL WHERE id = $2 AND status = 'queued'";
    pub const MARK_RETRY: &str = "UPDATE email_outbox SET attempts = attempts + 1, next_attempt_at = $1, last_error = $2 WHERE id = $3 AND status = 'queued'";
    pub const MARK_FAILED: &str = "UPDATE email_outbox SET status = 'failed', attempts = attempts + 1, last_error = $1, secret_id = NULL WHERE id = $2 AND status = 'queued'";
    pub const LIST: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM email_outbox ORDER BY id DESC LIMIT $1"
    );
    pub const LIST_STATUS: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM email_outbox WHERE status = $1 ORDER BY id DESC LIMIT $2"
    );
    pub const COUNTS: &str = "SELECT status, COUNT(*) FROM email_outbox GROUP BY status";
    pub const COUNT_SENT_SINCE: &str =
        "SELECT COUNT(*) FROM email_outbox WHERE status = 'sent' AND sent_at >= $1";
    pub const DELETE_FINISHED: &str = "DELETE FROM email_outbox WHERE (status = 'sent' AND sent_at < $1) OR (status = 'failed' AND created_at < $2)";

    pub const STATE_GET: &str = "SELECT kind, secret_id, at FROM email_status WHERE kind = $1";
    pub const STATE_UPSERT: &str = "INSERT INTO email_status (kind, secret_id, at) VALUES ($1, $2, $3) ON CONFLICT (kind) DO UPDATE SET secret_id = excluded.secret_id, at = excluded.at";
}

macro_rules! bind_row {
    ($query:expr, $r:expr) => {
        $query
            .bind(&$r.id)
            .bind(&$r.to_address)
            .bind(&$r.template)
            .bind(&$r.payload_json)
            .bind(&$r.secret_id)
            .bind(&$r.status)
            .bind($r.attempts)
            .bind(&$r.next_attempt_at)
            .bind(&$r.last_error)
            .bind(&$r.created_at)
            .bind(&$r.sent_at)
    };
}

fn count(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

impl EmailOutboxRepo for SqlEmailOutboxRepo {
    async fn insert(&self, row: &EmailOutboxRow) -> Result<(), DbError> {
        on_writer!(&self.db, |e| {
            bind_row!(sqlx::query(sql::INSERT), row).execute(e).await?;
        });
        Ok(())
    }

    async fn insert_in(&self, tx: &mut Tx, row: &EmailOutboxRow) -> Result<(), DbError> {
        on_tx!(tx, |c| {
            bind_row!(sqlx::query(sql::INSERT), row).execute(c).await?;
        });
        Ok(())
    }

    async fn get(&self, id: &str) -> Result<Option<EmailOutboxRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::GET)
            .bind(id)
            .fetch_optional(e)
            .await?))
    }

    async fn list_due(&self, now: &str, limit: u32) -> Result<Vec<EmailOutboxRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::LIST_DUE)
            .bind(now)
            .bind(i64::from(limit))
            .fetch_all(e)
            .await?))
    }

    async fn claim(&self, id: &str, now: &str, lease_until: &str) -> Result<bool, DbError> {
        let affected = on_writer!(&self.db, |e| sqlx::query(sql::CLAIM)
            .bind(lease_until)
            .bind(id)
            .bind(now)
            .execute(e)
            .await?
            .rows_affected());
        Ok(affected > 0)
    }

    async fn mark_sent_in(&self, tx: &mut Tx, id: &str, at: &str) -> Result<(), DbError> {
        let affected = on_tx!(tx, |c| sqlx::query(sql::MARK_SENT)
            .bind(at)
            .bind(id)
            .execute(c)
            .await?
            .rows_affected());
        touched(affected)
    }

    async fn mark_retry(
        &self,
        id: &str,
        next_attempt_at: &str,
        error: &str,
    ) -> Result<(), DbError> {
        let affected = on_writer!(&self.db, |e| sqlx::query(sql::MARK_RETRY)
            .bind(next_attempt_at)
            .bind(error)
            .bind(id)
            .execute(e)
            .await?
            .rows_affected());
        touched(affected)
    }

    async fn mark_failed_in(&self, tx: &mut Tx, id: &str, error: &str) -> Result<(), DbError> {
        let affected = on_tx!(tx, |c| sqlx::query(sql::MARK_FAILED)
            .bind(error)
            .bind(id)
            .execute(c)
            .await?
            .rows_affected());
        touched(affected)
    }

    async fn list(&self, status: Option<&str>, limit: u32) -> Result<Vec<EmailOutboxRow>, DbError> {
        let limit = i64::from(limit);
        Ok(match status {
            Some(status) => {
                on_reader!(&self.db, |e| sqlx::query_as(sql::LIST_STATUS)
                    .bind(status)
                    .bind(limit)
                    .fetch_all(e)
                    .await?)
            }
            None => on_reader!(&self.db, |e| sqlx::query_as(sql::LIST)
                .bind(limit)
                .fetch_all(e)
                .await?),
        })
    }

    async fn counts(&self) -> Result<OutboxCounts, DbError> {
        let rows: Vec<(String, i64)> = on_reader!(&self.db, |e| sqlx::query_as(sql::COUNTS)
            .fetch_all(e)
            .await?);
        let mut counts = OutboxCounts::default();
        for (status, n) in rows {
            match status.as_str() {
                QUEUED => counts.queued = count(n),
                SENT => counts.sent = count(n),
                FAILED => counts.failed = count(n),
                _ => {}
            }
        }
        Ok(counts)
    }

    async fn count_sent_since(&self, since: &str) -> Result<u64, DbError> {
        let n: i64 = on_reader!(&self.db, |e| sqlx::query_scalar(sql::COUNT_SENT_SINCE)
            .bind(since)
            .fetch_one(e)
            .await?);
        Ok(count(n))
    }

    async fn delete_finished_before(
        &self,
        sent_before: &str,
        failed_before: &str,
    ) -> Result<u64, DbError> {
        Ok(on_writer!(&self.db, |e| sqlx::query(sql::DELETE_FINISHED)
            .bind(sent_before)
            .bind(failed_before)
            .execute(e)
            .await?
            .rows_affected()))
    }
}

impl EmailStateRepo for SqlEmailStateRepo {
    async fn get(&self, kind: &str) -> Result<Option<EmailStateRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::STATE_GET)
            .bind(kind)
            .fetch_optional(e)
            .await?))
    }

    async fn get_in(&self, tx: &mut Tx, kind: &str) -> Result<Option<EmailStateRow>, DbError> {
        Ok(on_tx!(tx, |c| sqlx::query_as(sql::STATE_GET)
            .bind(kind)
            .fetch_optional(c)
            .await?))
    }

    async fn upsert_in(&self, tx: &mut Tx, row: &EmailStateRow) -> Result<(), DbError> {
        on_tx!(tx, |c| {
            sqlx::query(sql::STATE_UPSERT)
                .bind(&row.kind)
                .bind(&row.secret_id)
                .bind(&row.at)
                .execute(c)
                .await?;
        });
        Ok(())
    }
}

/// A status change that matched no queued row means the message is gone or another worker
/// finished it first.
fn touched(affected: u64) -> Result<(), DbError> {
    if affected == 0 {
        Err(DbError::NotFound)
    } else {
        Ok(())
    }
}
