//! Reconciliation bookkeeping per server in `runtime.db`: the crash-loop counters, the
//! earliest next start, the hold after a host reboot and the stop after too many crashes.
//!
//! Unlike a runtime record, which belongs to one launch and is replaced or cleared with it,
//! this row is kept across launches, so crash-loop protection survives Woven restarts and the
//! exit of the process it counted.

use sqlx::sqlite::SqliteRow;
use sqlx::{AssertSqlSafe, Row, SqlitePool};

use super::StateError;

/// The reconciler's memory of one server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconcileRecord {
    /// Server id.
    pub server_id: String,
    /// Crashes counted inside the current window.
    pub restart_count: i64,
    /// Unix seconds when the current crash window began.
    pub window_started_at: Option<i64>,
    /// Unix seconds before which the reconciler does not start the server again.
    pub next_start_at: Option<i64>,
    /// Unix seconds since when the server is held stopped after a host reboot because
    /// `auto_start_on_boot` is off; cleared by a new desired state or a start command.
    pub held_since: Option<i64>,
    /// Unix seconds when the crash-loop limit stopped restarts; cleared like the hold.
    pub gave_up_at: Option<i64>,
    /// Unix seconds of the last change.
    pub updated_at: i64,
}

impl ReconcileRecord {
    /// A record with nothing counted.
    pub fn new(server_id: impl Into<String>, now: i64) -> Self {
        Self {
            server_id: server_id.into(),
            restart_count: 0,
            window_started_at: None,
            next_start_at: None,
            held_since: None,
            gave_up_at: None,
            updated_at: now,
        }
    }

    fn from_row(row: &SqliteRow) -> Result<Self, StateError> {
        Ok(Self {
            server_id: row.try_get("server_id")?,
            restart_count: row.try_get("restart_count")?,
            window_started_at: row.try_get("window_started_at")?,
            next_start_at: row.try_get("next_start_at")?,
            held_since: row.try_get("held_since")?,
            gave_up_at: row.try_get("gave_up_at")?,
            updated_at: row.try_get("updated_at")?,
        })
    }
}

// Named columns, so a newer runtime schema with extra columns still reads.
const COLUMNS: &str = "server_id, restart_count, window_started_at, next_start_at, held_since, \
    gave_up_at, updated_at";

/// Reconciliation rows.
#[derive(Debug, Clone)]
pub struct ReconcileRepo {
    pool: SqlitePool,
}

impl ReconcileRepo {
    pub(super) fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// The record of `server_id`.
    pub async fn get(&self, server_id: &str) -> Result<Option<ReconcileRecord>, StateError> {
        let row = sqlx::query(AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM server_reconcile WHERE server_id = ?1"
        )))
        .bind(server_id)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(ReconcileRecord::from_row).transpose()
    }

    /// The record of `server_id`, or a fresh one when none is stored.
    pub async fn get_or_new(
        &self,
        server_id: &str,
        now: i64,
    ) -> Result<ReconcileRecord, StateError> {
        Ok(self
            .get(server_id)
            .await?
            .unwrap_or_else(|| ReconcileRecord::new(server_id, now)))
    }

    /// Insert or replace the row of `record.server_id`.
    pub async fn put(&self, record: &ReconcileRecord) -> Result<(), StateError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO server_reconcile (server_id, restart_count, window_started_at, \
             next_start_at, held_since, gave_up_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
             ON CONFLICT(server_id) DO UPDATE SET restart_count = excluded.restart_count, \
             window_started_at = excluded.window_started_at, \
             next_start_at = excluded.next_start_at, held_since = excluded.held_since, \
             gave_up_at = excluded.gave_up_at, updated_at = excluded.updated_at",
        )
        .bind(&record.server_id)
        .bind(record.restart_count)
        .bind(record.window_started_at)
        .bind(record.next_start_at)
        .bind(record.held_since)
        .bind(record.gave_up_at)
        .bind(record.updated_at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Lift the hold, the crash-loop stop and the backoff of `server_id` because someone asked
    /// for a state again. The crash counters stay, so the crash-loop limit still holds.
    pub async fn release(&self, server_id: &str, now: i64) -> Result<(), StateError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE server_reconcile SET held_since = NULL, gave_up_at = NULL, \
             next_start_at = NULL, updated_at = ?2 WHERE server_id = ?1",
        )
        .bind(server_id)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Forget `server_id`; returns whether a row existed.
    pub async fn remove(&self, server_id: &str) -> Result<bool, StateError> {
        let mut tx = self.pool.begin().await?;
        let removed = sqlx::query("DELETE FROM server_reconcile WHERE server_id = ?1")
            .bind(server_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok(removed > 0)
    }
}
