//! The outbound queue in `woven.db`: messages for the server that could not be sent yet.
//!
//! Rows are delivered in id order, survive restarts and are removed once the server
//! receipted them. The queue holds at most
//! [`OUTBOX_CAP`] rows; when full it drops the oldest metrics, then the oldest events, and
//! never a command result.

use sqlx::{Row, SqlitePool};

use super::StateError;

/// Most rows kept.
pub const OUTBOX_CAP: i64 = 10_000;

/// How droppable a message is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboxClass {
    /// A command result; never dropped.
    Result,
    /// A lifecycle or status event; dropped only after every metric is gone.
    Event,
    /// A metric sample; dropped first.
    Metric,
}

impl OutboxClass {
    fn as_str(self) -> &'static str {
        match self {
            Self::Result => "result",
            Self::Event => "event",
            Self::Metric => "metric",
        }
    }

    fn parse(text: &str) -> Result<Self, StateError> {
        match text {
            "result" => Ok(Self::Result),
            "event" => Ok(Self::Event),
            "metric" => Ok(Self::Metric),
            other => Err(StateError::invalid(
                "outbox class",
                format!("unknown class `{other}`"),
            )),
        }
    }
}

/// A queued message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxRow {
    /// Position in the queue; grows with every push, also across restarts.
    pub id: i64,
    /// Droppability.
    pub class: OutboxClass,
    /// The serialized message body (`{"type", "data"}`); the connection wraps it in a fresh
    /// envelope each time it is sent.
    pub envelope_json: String,
    /// Unix seconds when queued.
    pub created_at: i64,
    /// Delivery attempts so far.
    pub attempts: i64,
}

/// The outbox.
#[derive(Debug, Clone)]
pub struct Outbox {
    pool: SqlitePool,
}

impl Outbox {
    pub(super) fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// Queue a message and apply the cap; returns its id, or `None` when the cap dropped
    /// the new message itself (a metric or event pushed while the queue holds only
    /// results).
    pub async fn push(
        &self,
        class: OutboxClass,
        envelope_json: &str,
        now: i64,
    ) -> Result<Option<i64>, StateError> {
        self.push_capped(class, envelope_json, now, OUTBOX_CAP)
            .await
    }

    pub(super) async fn push_capped(
        &self,
        class: OutboxClass,
        envelope_json: &str,
        now: i64,
        cap: i64,
    ) -> Result<Option<i64>, StateError> {
        let mut tx = self.pool.begin().await?;
        let id = sqlx::query(
            "INSERT INTO outbox (class, envelope_json, created_at) VALUES (?1, ?2, ?3)",
        )
        .bind(class.as_str())
        .bind(envelope_json)
        .bind(now)
        .execute(&mut *tx)
        .await?
        .last_insert_rowid();
        for droppable in ["metric", "event"] {
            let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM outbox")
                .fetch_one(&mut *tx)
                .await?;
            if count <= cap {
                break;
            }
            sqlx::query(
                "DELETE FROM outbox WHERE id IN \
                 (SELECT id FROM outbox WHERE class = ?1 ORDER BY id LIMIT ?2)",
            )
            .bind(droppable)
            .bind(count - cap)
            .execute(&mut *tx)
            .await?;
        }
        let kept: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM outbox WHERE id = ?1)")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(kept.then_some(id))
    }

    /// The oldest `limit` messages in delivery order.
    pub async fn peek(&self, limit: i64) -> Result<Vec<OutboxRow>, StateError> {
        let rows = sqlx::query(
            "SELECT id, class, envelope_json, created_at, attempts FROM outbox \
             ORDER BY id LIMIT ?1",
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(row_of).collect()
    }

    /// The oldest `limit` messages after `after_id`, in delivery order.
    pub async fn peek_after(
        &self,
        after_id: i64,
        limit: i64,
    ) -> Result<Vec<OutboxRow>, StateError> {
        let rows = sqlx::query(
            "SELECT id, class, envelope_json, created_at, attempts FROM outbox \
             WHERE id > ?1 ORDER BY id LIMIT ?2",
        )
        .bind(after_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(row_of).collect()
    }

    /// Remove one message that can never be delivered; returns whether it existed.
    pub async fn delete(&self, id: i64) -> Result<bool, StateError> {
        let mut tx = self.pool.begin().await?;
        let removed = sqlx::query("DELETE FROM outbox WHERE id = ?1")
            .bind(id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok(removed > 0)
    }

    /// Remove the messages `ids` once the server receipted them; returns how many were
    /// removed.
    pub async fn remove(&self, ids: &[i64]) -> Result<u64, StateError> {
        let mut tx = self.pool.begin().await?;
        let mut removed = 0;
        for id in ids {
            removed += sqlx::query("DELETE FROM outbox WHERE id = ?1")
                .bind(id)
                .execute(&mut *tx)
                .await?
                .rows_affected();
        }
        tx.commit().await?;
        Ok(removed)
    }

    /// Count one delivery attempt for every message up to and including `through_id`.
    pub async fn record_attempt(&self, through_id: i64) -> Result<(), StateError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("UPDATE outbox SET attempts = attempts + 1 WHERE id <= ?1")
            .bind(through_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Remove every message up to and including `through_id` once the server acknowledged
    /// them; returns how many were removed.
    pub async fn ack_through(&self, through_id: i64) -> Result<u64, StateError> {
        let mut tx = self.pool.begin().await?;
        let removed = sqlx::query("DELETE FROM outbox WHERE id <= ?1")
            .bind(through_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok(removed)
    }

    /// Messages waiting.
    pub async fn count(&self) -> Result<i64, StateError> {
        Ok(sqlx::query_scalar("SELECT COUNT(*) FROM outbox")
            .fetch_one(&self.pool)
            .await?)
    }
}

fn row_of(row: &sqlx::sqlite::SqliteRow) -> Result<OutboxRow, StateError> {
    Ok(OutboxRow {
        id: row.try_get("id")?,
        class: OutboxClass::parse(&row.try_get::<String, _>("class")?)?,
        envelope_json: row.try_get("envelope_json")?,
        created_at: row.try_get("created_at")?,
        attempts: row.try_get("attempts")?,
    })
}
