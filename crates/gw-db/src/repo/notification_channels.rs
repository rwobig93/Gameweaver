//! Outbound notification channels, their delivery queue and the per-user email subscriptions.
//!
//! Timestamps are fixed-width RFC 3339 UTC text supplied by the caller, so string comparison
//! orders them. SQL uses `$n` placeholders, which both dialects accept.

use crate::{Db, DbError, Tx, TxConn};

/// Status of a delivery that waits for an attempt or a retry.
pub const QUEUED: &str = "queued";
/// Status of a delivered message.
pub const SENT: &str = "sent";
/// Status of a delivery that ran out of attempts.
pub const FAILED: &str = "failed";

/// One row of `notification_channels`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ChannelRow {
    /// Row id (`UUIDv7`).
    pub id: String,
    /// `webhook` or `discord`.
    pub kind: String,
    /// Unique display name.
    pub name: String,
    /// Host name of the destination, for display only.
    pub host: String,
    /// The sealed destination URL and signing secret.
    pub secret_id: String,
    /// JSON array of the event type ids the channel receives.
    pub events: String,
    /// Disabled channels receive nothing.
    pub enabled: bool,
    /// The account the channel belongs to; `None` for an instance-wide channel.
    pub owner_id: Option<String>,
    /// The account that created the channel.
    pub created_by: Option<String>,
    /// Creation time.
    pub created_at: String,
    /// Last change time.
    pub updated_at: String,
    /// `ok` or `failed` after the latest delivery attempt.
    pub last_status: Option<String>,
    /// Short, secret-free reason of the latest failure.
    pub last_error: Option<String>,
    /// Time of the latest delivery attempt.
    pub last_attempt_at: Option<String>,
    /// Time of the latest successful delivery.
    pub last_success_at: Option<String>,
}

/// One row of `notification_deliveries`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct DeliveryRow {
    /// Row id (`UUIDv7`).
    pub id: String,
    /// The destination channel.
    pub channel_id: String,
    /// Event type id.
    pub event_type: String,
    /// The event as JSON; holds no secrets.
    pub payload_json: String,
    /// [`QUEUED`], [`SENT`] or [`FAILED`].
    pub status: String,
    /// Attempts made so far.
    pub attempts: i64,
    /// When the delivery is due; while a worker holds it, the end of its lease.
    pub next_attempt_at: String,
    /// Short, secret-free reason of the last failure.
    pub last_error: Option<String>,
    /// Enqueue time.
    pub created_at: String,
    /// Delivery time.
    pub sent_at: Option<String>,
}

/// Deliveries of one channel per status.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DeliveryCounts {
    /// Waiting for an attempt or a retry.
    pub queued: u64,
    /// Delivered.
    pub sent: u64,
    /// Given up on.
    pub failed: u64,
}

/// A user with a verified address who asked for an event by email.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct EmailSubscriber {
    /// The account id.
    pub user_id: String,
    /// The verified address.
    pub email: String,
}

/// Storage for channels, deliveries and subscriptions on the configured SQLite or
/// PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlNotificationChannelRepo {
    db: Db,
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

macro_rules! channel_columns {
    () => {
        "id, kind, name, host, secret_id, events, enabled, owner_id, created_by, created_at, updated_at, last_status, last_error, last_attempt_at, last_success_at"
    };
}

macro_rules! delivery_columns {
    () => {
        "id, channel_id, event_type, payload_json, status, attempts, next_attempt_at, last_error, created_at, sent_at"
    };
}

mod sql {
    pub const CHANNEL_INSERT: &str = concat!(
        "INSERT INTO notification_channels (",
        channel_columns!(),
        ") VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)"
    );
    pub const CHANNEL_GET: &str = concat!(
        "SELECT ",
        channel_columns!(),
        " FROM notification_channels WHERE id = $1"
    );
    pub const CHANNEL_LIST: &str = concat!(
        "SELECT ",
        channel_columns!(),
        " FROM notification_channels ORDER BY name, id"
    );
    pub const CHANNEL_LIST_OWNED: &str = concat!(
        "SELECT ",
        channel_columns!(),
        " FROM notification_channels WHERE owner_id = $1 ORDER BY name, id"
    );
    pub const OWNS_SERVER: &str = "SELECT id FROM game_servers WHERE owner_id = $1 LIMIT 1";
    pub const OWNS_HOST: &str = "SELECT id FROM hosts WHERE owner_id = $1 LIMIT 1";
    pub const CHANNEL_COUNT_UNOWNED: &str =
        "SELECT COUNT(*) FROM notification_channels WHERE owner_id IS NULL";
    pub const CHANNEL_LIST_ENABLED: &str = concat!(
        "SELECT ",
        channel_columns!(),
        " FROM notification_channels WHERE enabled = $1 ORDER BY id"
    );
    pub const CHANNEL_UPDATE: &str = "UPDATE notification_channels SET name = $1, host = $2, secret_id = $3, events = $4, enabled = $5, updated_at = $6 WHERE id = $7";
    pub const CHANNEL_DELETE: &str = "DELETE FROM notification_channels WHERE id = $1";
    pub const CHANNEL_ATTEMPT: &str = "UPDATE notification_channels SET last_status = $1, last_error = $2, last_attempt_at = $3, last_success_at = COALESCE($4, last_success_at) WHERE id = $5";

    pub const DELIVERY_INSERT: &str = concat!(
        "INSERT INTO notification_deliveries (",
        delivery_columns!(),
        ") VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)"
    );
    pub const DELIVERY_COUNT_QUEUED: &str =
        "SELECT COUNT(*) FROM notification_deliveries WHERE status = 'queued'";
    pub const DELIVERY_LIST_DUE: &str = concat!(
        "SELECT ",
        delivery_columns!(),
        " FROM notification_deliveries WHERE status = 'queued' AND next_attempt_at <= $1 ORDER BY next_attempt_at, id LIMIT $2"
    );
    pub const DELIVERY_CLAIM: &str = "UPDATE notification_deliveries SET next_attempt_at = $1 WHERE id = $2 AND status = 'queued' AND next_attempt_at <= $3";
    pub const DELIVERY_DEFER: &str = "UPDATE notification_deliveries SET next_attempt_at = $1 WHERE id = $2 AND status = 'queued'";
    pub const DELIVERY_SENT: &str = "UPDATE notification_deliveries SET status = 'sent', attempts = attempts + 1, sent_at = $1, last_error = NULL WHERE id = $2 AND status = 'queued'";
    pub const DELIVERY_RETRY: &str = "UPDATE notification_deliveries SET attempts = attempts + 1, next_attempt_at = $1, last_error = $2 WHERE id = $3 AND status = 'queued'";
    pub const DELIVERY_FAILED: &str = "UPDATE notification_deliveries SET status = 'failed', attempts = attempts + 1, last_error = $1 WHERE id = $2 AND status = 'queued'";
    pub const DELIVERY_COUNTS: &str = "SELECT channel_id, status, COUNT(*) FROM notification_deliveries GROUP BY channel_id, status";
    pub const DELIVERY_DELETE_FINISHED: &str = "DELETE FROM notification_deliveries WHERE (status = 'sent' AND sent_at < $1) OR (status = 'failed' AND created_at < $2)";

    pub const SUB_LIST: &str = "SELECT event_type FROM notification_subscriptions WHERE user_id = $1 AND channel = 'email' ORDER BY event_type";
    pub const SUB_DELETE: &str = "DELETE FROM notification_subscriptions WHERE user_id = $1";
    pub const SUB_INSERT: &str = "INSERT INTO notification_subscriptions (user_id, event_type, channel) VALUES ($1, $2, 'email')";
    pub const SUB_RECIPIENT: &str = "SELECT u.id AS user_id, u.email AS email FROM notification_subscriptions s JOIN users u ON u.id = s.user_id WHERE s.event_type = $1 AND s.channel = 'email' AND u.id = $2 AND u.disabled = $3 AND u.email IS NOT NULL AND u.email_verified_at IS NOT NULL";
}

fn count(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

fn touched(affected: u64) -> Result<(), DbError> {
    if affected == 0 {
        Err(DbError::NotFound)
    } else {
        Ok(())
    }
}

impl SqlNotificationChannelRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    /// Store a channel inside `tx`, after its sealed secret; [`DbError::Conflict`] when the
    /// name is taken.
    pub async fn insert_channel_in(&self, tx: &mut Tx, row: &ChannelRow) -> Result<(), DbError> {
        on_tx!(tx, |c| {
            sqlx::query(sql::CHANNEL_INSERT)
                .bind(&row.id)
                .bind(&row.kind)
                .bind(&row.name)
                .bind(&row.host)
                .bind(&row.secret_id)
                .bind(&row.events)
                .bind(row.enabled)
                .bind(&row.owner_id)
                .bind(&row.created_by)
                .bind(&row.created_at)
                .bind(&row.updated_at)
                .bind(&row.last_status)
                .bind(&row.last_error)
                .bind(&row.last_attempt_at)
                .bind(&row.last_success_at)
                .execute(c)
                .await?;
        });
        Ok(())
    }

    /// The channel `id`.
    pub async fn get_channel(&self, id: &str) -> Result<Option<ChannelRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::CHANNEL_GET)
            .bind(id)
            .fetch_optional(e)
            .await?))
    }

    /// Every channel by name.
    pub async fn list_channels(&self) -> Result<Vec<ChannelRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::CHANNEL_LIST)
            .fetch_all(e)
            .await?))
    }

    /// The channels owned by account `owner`, by name.
    pub async fn list_owned_channels(&self, owner: &str) -> Result<Vec<ChannelRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(
            sql::CHANNEL_LIST_OWNED
        )
        .bind(owner)
        .fetch_all(e)
        .await?))
    }

    /// Whether account `owner` owns a game server or a host.
    pub async fn owns_entities(&self, owner: &str) -> Result<bool, DbError> {
        for query in [sql::OWNS_SERVER, sql::OWNS_HOST] {
            let found: Option<String> = on_reader!(&self.db, |e| sqlx::query_scalar(query)
                .bind(owner)
                .fetch_optional(e)
                .await?);
            if found.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// How many instance-wide channels exist.
    pub async fn count_unowned_channels(&self) -> Result<u64, DbError> {
        let n: i64 = on_reader!(&self.db, |e| sqlx::query_scalar(sql::CHANNEL_COUNT_UNOWNED)
            .fetch_one(e)
            .await?);
        Ok(count(n))
    }

    /// Every enabled channel.
    pub async fn list_enabled_channels(&self) -> Result<Vec<ChannelRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(
            sql::CHANNEL_LIST_ENABLED
        )
        .bind(true)
        .fetch_all(e)
        .await?))
    }

    /// Replace the editable fields of `row` inside `tx`; [`DbError::NotFound`] when the
    /// channel is gone and [`DbError::Conflict`] when the new name is taken.
    pub async fn update_channel_in(&self, tx: &mut Tx, row: &ChannelRow) -> Result<(), DbError> {
        let affected = on_tx!(tx, |c| sqlx::query(sql::CHANNEL_UPDATE)
            .bind(&row.name)
            .bind(&row.host)
            .bind(&row.secret_id)
            .bind(&row.events)
            .bind(row.enabled)
            .bind(&row.updated_at)
            .bind(&row.id)
            .execute(c)
            .await?
            .rows_affected());
        touched(affected)
    }

    /// Delete a channel and, by cascade, its deliveries; `false` when it does not exist.
    pub async fn delete_channel_in(&self, tx: &mut Tx, id: &str) -> Result<bool, DbError> {
        let affected = on_tx!(tx, |c| sqlx::query(sql::CHANNEL_DELETE)
            .bind(id)
            .execute(c)
            .await?
            .rows_affected());
        Ok(affected > 0)
    }

    /// Record the outcome of an attempt on a channel.
    pub async fn record_attempt(
        &self,
        id: &str,
        error: Option<&str>,
        at: &str,
    ) -> Result<(), DbError> {
        let (status, success) = match error {
            None => ("ok", Some(at)),
            Some(_) => ("failed", None),
        };
        on_writer!(&self.db, |e| {
            sqlx::query(sql::CHANNEL_ATTEMPT)
                .bind(status)
                .bind(error)
                .bind(at)
                .bind(success)
                .bind(id)
                .execute(e)
                .await?;
        });
        Ok(())
    }

    /// Queue a delivery.
    pub async fn insert_delivery(&self, row: &DeliveryRow) -> Result<(), DbError> {
        on_writer!(&self.db, |e| {
            sqlx::query(sql::DELIVERY_INSERT)
                .bind(&row.id)
                .bind(&row.channel_id)
                .bind(&row.event_type)
                .bind(&row.payload_json)
                .bind(&row.status)
                .bind(row.attempts)
                .bind(&row.next_attempt_at)
                .bind(&row.last_error)
                .bind(&row.created_at)
                .bind(&row.sent_at)
                .execute(e)
                .await?;
        });
        Ok(())
    }

    /// How many deliveries wait in the queue.
    pub async fn count_queued(&self) -> Result<u64, DbError> {
        let n: i64 = on_reader!(&self.db, |e| sqlx::query_scalar(sql::DELIVERY_COUNT_QUEUED)
            .fetch_one(e)
            .await?);
        Ok(count(n))
    }

    /// Up to `limit` queued deliveries due at `now`, oldest due first.
    pub async fn list_due(&self, now: &str, limit: u32) -> Result<Vec<DeliveryRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(
            sql::DELIVERY_LIST_DUE
        )
        .bind(now)
        .bind(i64::from(limit))
        .fetch_all(e)
        .await?))
    }

    /// Take a due delivery by pushing its due time to `lease_until`; `false` when another
    /// worker took it first.
    pub async fn claim(&self, id: &str, now: &str, lease_until: &str) -> Result<bool, DbError> {
        let affected = on_writer!(&self.db, |e| sqlx::query(sql::DELIVERY_CLAIM)
            .bind(lease_until)
            .bind(id)
            .bind(now)
            .execute(e)
            .await?
            .rows_affected());
        Ok(affected > 0)
    }

    /// Push a delivery's due time to `until` without counting an attempt.
    pub async fn defer(&self, id: &str, until: &str) -> Result<(), DbError> {
        on_writer!(&self.db, |e| {
            sqlx::query(sql::DELIVERY_DEFER)
                .bind(until)
                .bind(id)
                .execute(e)
                .await?;
        });
        Ok(())
    }

    /// Record a delivery.
    pub async fn mark_sent(&self, id: &str, at: &str) -> Result<(), DbError> {
        let affected = on_writer!(&self.db, |e| sqlx::query(sql::DELIVERY_SENT)
            .bind(at)
            .bind(id)
            .execute(e)
            .await?
            .rows_affected());
        touched(affected)
    }

    /// Record a failed attempt and schedule the next one.
    pub async fn mark_retry(&self, id: &str, next: &str, error: &str) -> Result<(), DbError> {
        let affected = on_writer!(&self.db, |e| sqlx::query(sql::DELIVERY_RETRY)
            .bind(next)
            .bind(error)
            .bind(id)
            .execute(e)
            .await?
            .rows_affected());
        touched(affected)
    }

    /// Record a failed attempt and give up on the delivery.
    pub async fn mark_failed(&self, id: &str, error: &str) -> Result<(), DbError> {
        let affected = on_writer!(&self.db, |e| sqlx::query(sql::DELIVERY_FAILED)
            .bind(error)
            .bind(id)
            .execute(e)
            .await?
            .rows_affected());
        touched(affected)
    }

    /// Deliveries per channel and status.
    pub async fn delivery_counts(
        &self,
    ) -> Result<std::collections::HashMap<String, DeliveryCounts>, DbError> {
        let rows: Vec<(String, String, i64)> =
            on_reader!(&self.db, |e| sqlx::query_as(sql::DELIVERY_COUNTS)
                .fetch_all(e)
                .await?);
        let mut out: std::collections::HashMap<String, DeliveryCounts> =
            std::collections::HashMap::new();
        for (channel, status, n) in rows {
            let counts = out.entry(channel).or_default();
            match status.as_str() {
                QUEUED => counts.queued = count(n),
                SENT => counts.sent = count(n),
                FAILED => counts.failed = count(n),
                _ => {}
            }
        }
        Ok(out)
    }

    /// Delete delivered rows sent before `sent_before` and failed ones created before
    /// `failed_before`; returns how many.
    pub async fn delete_finished_before(
        &self,
        sent_before: &str,
        failed_before: &str,
    ) -> Result<u64, DbError> {
        Ok(on_writer!(&self.db, |e| sqlx::query(
            sql::DELIVERY_DELETE_FINISHED
        )
        .bind(sent_before)
        .bind(failed_before)
        .execute(e)
        .await?
        .rows_affected()))
    }

    /// The event types `user_id` also wants by email.
    pub async fn subscriptions(&self, user_id: &str) -> Result<Vec<String>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_scalar(sql::SUB_LIST)
            .bind(user_id)
            .fetch_all(e)
            .await?))
    }

    /// Replace the email subscriptions of `user_id` with `events`.
    pub async fn replace_subscriptions(
        &self,
        user_id: &str,
        events: &[String],
    ) -> Result<(), DbError> {
        let user_id = user_id.to_owned();
        let events = events.to_vec();
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    on_tx!(tx, |c| {
                        sqlx::query(sql::SUB_DELETE)
                            .bind(&user_id)
                            .execute(&mut *c)
                            .await?;
                        for event in &events {
                            sqlx::query(sql::SUB_INSERT)
                                .bind(&user_id)
                                .bind(event)
                                .execute(&mut *c)
                                .await?;
                        }
                    });
                    Ok(())
                })
            })
            .await
    }

    /// Of `user_ids`, those who asked for `event_type` by email and have an enabled
    /// account with a verified address.
    pub async fn email_subscribers(
        &self,
        event_type: &str,
        user_ids: &[String],
    ) -> Result<Vec<EmailSubscriber>, DbError> {
        let mut found = Vec::new();
        for id in user_ids {
            let row: Option<EmailSubscriber> =
                on_reader!(&self.db, |e| sqlx::query_as(sql::SUB_RECIPIENT)
                    .bind(event_type)
                    .bind(id)
                    .bind(false)
                    .fetch_optional(e)
                    .await?);
            found.extend(row);
        }
        Ok(found)
    }
}
