//! In-app notifications, one row per recipient.
//!
//! Ids are time-ordered, so listing by id descending is newest first and an id works as a
//! page cursor. Timestamps are fixed-width RFC 3339 UTC text supplied by the caller. SQL uses
//! `$n` placeholders, which both dialects accept.

use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

/// One row of `notifications`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct NotificationRow {
    /// Row id (`UUIDv7`).
    pub id: String,
    /// The recipient.
    pub user_id: String,
    /// `info`, `success`, `warning` or `error`.
    pub level: String,
    /// One-line summary.
    pub title: String,
    /// Longer text, possibly empty.
    pub body: String,
    /// In-app path to open.
    pub link: Option<String>,
    /// Creation time.
    pub created_at: String,
    /// When the recipient read it.
    pub read_at: Option<String>,
}

/// Storage for notifications.
pub trait NotificationRepo: Send + Sync {
    /// Store a notification; [`DbError::Conflict`] when the recipient does not exist.
    fn insert(&self, row: &NotificationRow) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Store a notification inside `tx`.
    fn insert_in(
        &self,
        tx: &mut Tx,
        row: &NotificationRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Up to `limit` notifications of `user_id`, newest first, only the unread ones when
    /// `unread_only`, and only those with an id below `before` when given.
    fn list_for_user(
        &self,
        user_id: &str,
        unread_only: bool,
        before: Option<&str>,
        limit: u32,
    ) -> impl Future<Output = Result<Vec<NotificationRow>, DbError>> + Send;
    /// How many notifications of `user_id` are unread.
    fn count_unread(&self, user_id: &str) -> impl Future<Output = Result<u64, DbError>> + Send;
    /// Mark one notification of `user_id` read at `at`, keeping an earlier read time;
    /// returns whether the user has such a notification.
    fn mark_read(
        &self,
        user_id: &str,
        id: &str,
        at: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Mark every unread notification of `user_id` read at `at`; returns how many changed.
    fn mark_all_read(
        &self,
        user_id: &str,
        at: &str,
    ) -> impl Future<Output = Result<u64, DbError>> + Send;
    /// Delete notifications created before `cutoff`; returns how many.
    fn delete_created_before(
        &self,
        cutoff: &str,
    ) -> impl Future<Output = Result<u64, DbError>> + Send;
}

/// [`NotificationRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlNotificationRepo {
    db: Db,
}

impl SqlNotificationRepo {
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
        "id, user_id, level, title, body, link, created_at, read_at"
    };
}

mod sql {
    pub const INSERT: &str = concat!(
        "INSERT INTO notifications (",
        columns!(),
        ") VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"
    );
    pub const LIST: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM notifications WHERE user_id = $1 ORDER BY id DESC LIMIT $2"
    );
    pub const LIST_BEFORE: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM notifications WHERE user_id = $1 AND id < $2 ORDER BY id DESC LIMIT $3"
    );
    pub const LIST_UNREAD: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM notifications WHERE user_id = $1 AND read_at IS NULL ORDER BY id DESC LIMIT $2"
    );
    pub const LIST_UNREAD_BEFORE: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM notifications WHERE user_id = $1 AND read_at IS NULL AND id < $2 ORDER BY id DESC LIMIT $3"
    );
    pub const COUNT_UNREAD: &str =
        "SELECT COUNT(*) FROM notifications WHERE user_id = $1 AND read_at IS NULL";
    pub const MARK_READ: &str =
        "UPDATE notifications SET read_at = COALESCE(read_at, $1) WHERE id = $2 AND user_id = $3";
    pub const MARK_ALL_READ: &str =
        "UPDATE notifications SET read_at = $1 WHERE user_id = $2 AND read_at IS NULL";
    pub const DELETE_BEFORE: &str = "DELETE FROM notifications WHERE created_at < $1";
}

macro_rules! bind_row {
    ($query:expr, $r:expr) => {
        $query
            .bind(&$r.id)
            .bind(&$r.user_id)
            .bind(&$r.level)
            .bind(&$r.title)
            .bind(&$r.body)
            .bind(&$r.link)
            .bind(&$r.created_at)
            .bind(&$r.read_at)
    };
}

impl NotificationRepo for SqlNotificationRepo {
    async fn insert(&self, row: &NotificationRow) -> Result<(), DbError> {
        on_writer!(&self.db, |e| {
            bind_row!(sqlx::query(sql::INSERT), row).execute(e).await?;
        });
        Ok(())
    }

    async fn insert_in(&self, tx: &mut Tx, row: &NotificationRow) -> Result<(), DbError> {
        on_tx!(tx, |c| {
            bind_row!(sqlx::query(sql::INSERT), row).execute(c).await?;
        });
        Ok(())
    }

    async fn list_for_user(
        &self,
        user_id: &str,
        unread_only: bool,
        before: Option<&str>,
        limit: u32,
    ) -> Result<Vec<NotificationRow>, DbError> {
        let limit = i64::from(limit);
        let rows = match (unread_only, before) {
            (false, None) => {
                on_reader!(&self.db, |e| sqlx::query_as(sql::LIST)
                    .bind(user_id)
                    .bind(limit)
                    .fetch_all(e)
                    .await?)
            }
            (false, Some(before)) => {
                on_reader!(&self.db, |e| sqlx::query_as(sql::LIST_BEFORE)
                    .bind(user_id)
                    .bind(before)
                    .bind(limit)
                    .fetch_all(e)
                    .await?)
            }
            (true, None) => {
                on_reader!(&self.db, |e| sqlx::query_as(sql::LIST_UNREAD)
                    .bind(user_id)
                    .bind(limit)
                    .fetch_all(e)
                    .await?)
            }
            (true, Some(before)) => {
                on_reader!(&self.db, |e| sqlx::query_as(sql::LIST_UNREAD_BEFORE)
                    .bind(user_id)
                    .bind(before)
                    .bind(limit)
                    .fetch_all(e)
                    .await?)
            }
        };
        Ok(rows)
    }

    async fn count_unread(&self, user_id: &str) -> Result<u64, DbError> {
        let count: i64 = on_reader!(&self.db, |e| sqlx::query_scalar(sql::COUNT_UNREAD)
            .bind(user_id)
            .fetch_one(e)
            .await?);
        Ok(u64::try_from(count).unwrap_or(0))
    }

    async fn mark_read(&self, user_id: &str, id: &str, at: &str) -> Result<bool, DbError> {
        let affected = on_writer!(&self.db, |e| sqlx::query(sql::MARK_READ)
            .bind(at)
            .bind(id)
            .bind(user_id)
            .execute(e)
            .await?
            .rows_affected());
        Ok(affected > 0)
    }

    async fn mark_all_read(&self, user_id: &str, at: &str) -> Result<u64, DbError> {
        Ok(on_writer!(&self.db, |e| sqlx::query(sql::MARK_ALL_READ)
            .bind(at)
            .bind(user_id)
            .execute(e)
            .await?
            .rows_affected()))
    }

    async fn delete_created_before(&self, cutoff: &str) -> Result<u64, DbError> {
        Ok(on_writer!(&self.db, |e| sqlx::query(sql::DELETE_BEFORE)
            .bind(cutoff)
            .execute(e)
            .await?
            .rows_affected()))
    }
}
