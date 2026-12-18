//! Runtime settings that differ from their defaults.
//!
//! A row holds either a plain JSON value or, for sensitive settings, the id of a sealed
//! secret. Timestamps are fixed-width RFC 3339 UTC text supplied by the caller.

use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

/// One row of `settings`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct SettingRow {
    /// Dotted setting key.
    pub key: String,
    /// The value as JSON text; absent for sealed values.
    pub value_json: Option<String>,
    /// The sealed secret holding the value; absent for plain values.
    pub secret_id: Option<String>,
    /// Starts at 1 and grows with every write.
    pub version: i64,
    /// Account that made the last change, when it still exists.
    pub updated_by: Option<String>,
    /// Time of the last change.
    pub updated_at: String,
}

/// Change marker of the whole table: it differs whenever any row was written or removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingsStamp {
    /// Rows in the table.
    pub rows: i64,
    /// Sum of the row versions.
    pub versions: i64,
}

/// Storage for runtime settings.
pub trait SettingRepo: Send + Sync {
    /// Every stored setting, ordered by key.
    fn list(&self) -> impl Future<Output = Result<Vec<SettingRow>, DbError>> + Send;
    /// The change marker of the table.
    fn stamp(&self) -> impl Future<Output = Result<SettingsStamp, DbError>> + Send;
    /// The stored setting `key` inside `tx`.
    fn get_in(
        &self,
        tx: &mut Tx,
        key: &str,
    ) -> impl Future<Output = Result<Option<SettingRow>, DbError>> + Send;
    /// Insert the row or replace the stored value, raising the version of an existing row.
    fn upsert_in(
        &self,
        tx: &mut Tx,
        row: &SettingRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Remove `key`; `false` when it was not stored.
    fn delete_in(
        &self,
        tx: &mut Tx,
        key: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
}

/// [`SettingRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlSettingRepo {
    db: Db,
}

impl SqlSettingRepo {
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
        "key, value_json, secret_id, version, updated_by, updated_at"
    };
}

mod sql {
    pub const LIST: &str = concat!("SELECT ", columns!(), " FROM settings ORDER BY key");
    pub const STAMP: &str =
        "SELECT COUNT(*), CAST(COALESCE(SUM(version), 0) AS BIGINT) FROM settings";
    pub const GET: &str = concat!("SELECT ", columns!(), " FROM settings WHERE key = $1");
    pub const UPSERT: &str = "INSERT INTO settings (key, value_json, secret_id, version, updated_by, updated_at) VALUES ($1, $2, $3, 1, $4, $5) ON CONFLICT (key) DO UPDATE SET value_json = excluded.value_json, secret_id = excluded.secret_id, version = settings.version + 1, updated_by = excluded.updated_by, updated_at = excluded.updated_at";
    pub const DELETE: &str = "DELETE FROM settings WHERE key = $1";
}

impl SettingRepo for SqlSettingRepo {
    async fn list(&self) -> Result<Vec<SettingRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::LIST)
            .fetch_all(e)
            .await?))
    }

    async fn stamp(&self) -> Result<SettingsStamp, DbError> {
        let (rows, versions): (i64, i64) = on_reader!(&self.db, |e| sqlx::query_as(sql::STAMP)
            .fetch_one(e)
            .await?);
        Ok(SettingsStamp { rows, versions })
    }

    async fn get_in(&self, tx: &mut Tx, key: &str) -> Result<Option<SettingRow>, DbError> {
        Ok(on_tx!(tx, |c| sqlx::query_as(sql::GET)
            .bind(key)
            .fetch_optional(c)
            .await?))
    }

    async fn upsert_in(&self, tx: &mut Tx, row: &SettingRow) -> Result<(), DbError> {
        on_tx!(tx, |c| {
            sqlx::query(sql::UPSERT)
                .bind(&row.key)
                .bind(&row.value_json)
                .bind(&row.secret_id)
                .bind(&row.updated_by)
                .bind(&row.updated_at)
                .execute(c)
                .await?;
        });
        Ok(())
    }

    async fn delete_in(&self, tx: &mut Tx, key: &str) -> Result<bool, DbError> {
        let affected = on_tx!(tx, |c| sqlx::query(sql::DELETE)
            .bind(key)
            .execute(c)
            .await?
            .rows_affected());
        Ok(affected > 0)
    }
}
