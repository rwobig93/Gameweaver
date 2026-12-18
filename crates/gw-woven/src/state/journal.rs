//! The command journal in `runtime.db`: every command Woven accepted and what became of it.
//!
//! A command id is applied at most once: [`CommandJournal::begin`] reports a repeat so the
//! executor answers from the stored result instead of acting again. The one exception is a
//! command that never ran to an end because Woven restarted: [`CommandJournal::reopen`] lets
//! the server's retry run it. Results the server has not acknowledged are replayed after a
//! reconnect to a server database that was restored.
//! Completed rows are pruned after [`RETENTION_SECS`].

use sqlx::sqlite::SqliteRow;
use sqlx::{Row, SqlitePool};

use super::StateError;

/// Completed rows are kept for 7 days.
pub const RETENTION_SECS: i64 = 7 * 24 * 60 * 60;

/// Where a command is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JournalStatus {
    /// Accepted, not started.
    Received,
    /// Executing.
    Running,
    /// Finished successfully.
    Succeeded,
    /// Finished with an error.
    Failed,
    /// Stopped by a cancel request before it finished.
    Cancelled,
}

impl JournalStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Received => "received",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    fn parse(text: &str) -> Result<Self, StateError> {
        match text {
            "received" => Ok(Self::Received),
            "running" => Ok(Self::Running),
            "succeeded" => Ok(Self::Succeeded),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            other => Err(StateError::invalid(
                "command status",
                format!("unknown status `{other}`"),
            )),
        }
    }

    /// Whether the command has finished.
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Cancelled)
    }
}

/// A journaled command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalEntry {
    /// Command id from the server.
    pub command_id: String,
    /// Command kind, for logs and replay.
    pub kind: String,
    /// Unix seconds when received.
    pub received_at: i64,
    /// Current status.
    pub status: JournalStatus,
    /// Execution attempts started.
    pub attempt: i64,
    /// Unix seconds when it finished.
    pub finished_at: Option<i64>,
    /// The result message to send, once finished.
    pub result_json: Option<String>,
    /// Unix seconds when the server acknowledged the result.
    pub acked_at: Option<i64>,
}

impl JournalEntry {
    fn from_row(row: &SqliteRow) -> Result<Self, StateError> {
        Ok(Self {
            command_id: row.try_get("command_id")?,
            kind: row.try_get("kind")?,
            received_at: row.try_get("received_at")?,
            status: JournalStatus::parse(&row.try_get::<String, _>("status")?)?,
            attempt: row.try_get("attempt")?,
            finished_at: row.try_get("finished_at")?,
            result_json: row.try_get("result_json")?,
            acked_at: row.try_get("acked_at")?,
        })
    }
}

const COLUMNS: &str =
    "command_id, kind, received_at, status, attempt, finished_at, result_json, acked_at";

/// Outcome of [`CommandJournal::begin`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Received {
    /// First time this id is seen; it is journaled as received.
    New,
    /// The id was seen before; the stored entry says what happened.
    Repeat(JournalEntry),
}

/// The journal.
#[derive(Debug, Clone)]
pub struct CommandJournal {
    pool: SqlitePool,
}

impl CommandJournal {
    pub(super) fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// Journal a newly received command, or report the entry of a repeated id.
    pub async fn begin(
        &self,
        command_id: &str,
        kind: &str,
        now: i64,
    ) -> Result<Received, StateError> {
        let mut tx = self.pool.begin().await?;
        let inserted = sqlx::query(
            "INSERT INTO command_journal (command_id, kind, received_at, status) \
             VALUES (?1, ?2, ?3, 'received') ON CONFLICT(command_id) DO NOTHING",
        )
        .bind(command_id)
        .bind(kind)
        .bind(now)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        let outcome = if inserted == 1 {
            Received::New
        } else {
            let row = sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT {COLUMNS} FROM command_journal WHERE command_id = ?1"
            )))
            .bind(command_id)
            .fetch_one(&mut *tx)
            .await?;
            Received::Repeat(JournalEntry::from_row(&row)?)
        };
        tx.commit().await?;
        Ok(outcome)
    }

    /// Mark the command as executing and count the attempt; returns the attempt number.
    pub async fn start_attempt(&self, command_id: &str) -> Result<i64, StateError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE command_journal SET status = 'running', attempt = attempt + 1 \
             WHERE command_id = ?1 AND finished_at IS NULL",
        )
        .bind(command_id)
        .execute(&mut *tx)
        .await?;
        let attempt =
            sqlx::query_scalar("SELECT attempt FROM command_journal WHERE command_id = ?1")
                .bind(command_id)
                .fetch_optional(&mut *tx)
                .await?
                .unwrap_or(0);
        tx.commit().await?;
        Ok(attempt)
    }

    /// Store the final status and result message; `status` must be terminal.
    pub async fn finish(
        &self,
        command_id: &str,
        status: JournalStatus,
        result_json: &str,
        now: i64,
    ) -> Result<(), StateError> {
        if !status.is_terminal() {
            return Err(StateError::invalid(
                "command status",
                "finish needs a terminal status",
            ));
        }
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE command_journal SET status = ?2, result_json = ?3, finished_at = ?4 \
             WHERE command_id = ?1",
        )
        .bind(command_id)
        .bind(status.as_str())
        .bind(result_json)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Record that the server acknowledged the result of `command_id`.
    pub async fn acknowledge(&self, command_id: &str, now: i64) -> Result<(), StateError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE command_journal SET acked_at = ?2 WHERE command_id = ?1 AND acked_at IS NULL",
        )
        .bind(command_id)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Clear the stored result of a finished command so it runs again under the same id;
    /// returns whether a row changed. Used only when the stored result says the command never
    /// ran to an end (Woven restarted while it was running) and the server sent it again.
    pub async fn reopen(&self, command_id: &str) -> Result<bool, StateError> {
        let mut tx = self.pool.begin().await?;
        let changed = sqlx::query(
            "UPDATE command_journal SET status = 'received', finished_at = NULL, \
             result_json = NULL, acked_at = NULL \
             WHERE command_id = ?1 AND finished_at IS NOT NULL",
        )
        .bind(command_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(changed > 0)
    }

    /// Forget every acknowledgement, so all retained results count as unacknowledged again;
    /// used after the server restored its database and may have lost any of them. Returns
    /// how many rows changed.
    pub async fn reset_acknowledgements(&self) -> Result<u64, StateError> {
        let mut tx = self.pool.begin().await?;
        let changed = sqlx::query(
            "UPDATE command_journal SET acked_at = NULL \
             WHERE finished_at IS NOT NULL AND acked_at IS NOT NULL",
        )
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(changed)
    }

    /// The entry for `command_id`.
    pub async fn get(&self, command_id: &str) -> Result<Option<JournalEntry>, StateError> {
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM command_journal WHERE command_id = ?1"
        )))
        .bind(command_id)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(JournalEntry::from_row).transpose()
    }

    /// Finished commands whose result the server has not acknowledged, oldest first; replayed
    /// after a reconnect.
    pub async fn unacknowledged_results(&self) -> Result<Vec<JournalEntry>, StateError> {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM command_journal \
             WHERE finished_at IS NOT NULL AND acked_at IS NULL ORDER BY finished_at, command_id"
        )))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(JournalEntry::from_row).collect()
    }

    /// Commands that were accepted or running when Woven last stopped, oldest first.
    pub async fn in_flight(&self) -> Result<Vec<JournalEntry>, StateError> {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM command_journal \
             WHERE finished_at IS NULL ORDER BY received_at, command_id"
        )))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(JournalEntry::from_row).collect()
    }

    /// Delete finished commands older than [`RETENTION_SECS`]; returns how many.
    pub async fn prune(&self, now: i64) -> Result<u64, StateError> {
        let mut tx = self.pool.begin().await?;
        let removed = sqlx::query(
            "DELETE FROM command_journal WHERE finished_at IS NOT NULL AND finished_at < ?1",
        )
        .bind(now - RETENTION_SECS)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(removed)
    }
}
