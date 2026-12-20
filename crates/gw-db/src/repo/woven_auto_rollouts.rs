//! Automatic Woven update rollouts and their hosts.
//!
//! One rollout per confirmed server version; at most one is open (`waiting`, `running` or
//! `paused`) at a time, which the single job that writes them keeps. Host rows record the
//! queue order, the batch a host was pushed in, the command and the outcome.

use std::future::Future;

use crate::{Db, DbError};

/// Waiting for its settle delay.
pub const WAITING: &str = "waiting";
/// Pushing batches.
pub const RUNNING: &str = "running";
/// Stopped by a failure until an admin resumes or cancels it.
pub const PAUSED: &str = "paused";
/// Every host reached a final state.
pub const COMPLETED: &str = "completed";
/// Stopped for good.
pub const CANCELLED: &str = "cancelled";
/// States of a rollout that is not over.
pub const OPEN: &[&str] = &[WAITING, RUNNING, PAUSED];

/// Host states.
pub mod host {
    /// Waiting for its batch.
    pub const QUEUED: &str = "queued";
    /// Its `woven_update` command is open.
    pub const PUSHED: &str = "pushed";
    /// The update succeeded.
    pub const SUCCEEDED: &str = "succeeded";
    /// The update failed or expired.
    pub const FAILED: &str = "failed";
    /// Not pushed; the reason says why.
    pub const SKIPPED: &str = "skipped";
}

/// One row of `woven_auto_rollouts`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct RolloutRow {
    /// Row id.
    pub id: String,
    /// The Woven version pushed: the server's own.
    pub version: String,
    /// One of the rollout states.
    pub state: String,
    /// Nothing is pushed before this time.
    pub settle_until: String,
    /// Why the rollout paused or was cancelled.
    pub pause_reason: Option<String>,
    /// Creation time.
    pub created_at: String,
    /// Last change.
    pub updated_at: String,
    /// When it completed or was cancelled.
    pub ended_at: Option<String>,
}

/// One row of `woven_auto_rollout_hosts`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct RolloutHostRow {
    /// The rollout.
    pub rollout_id: String,
    /// The host.
    pub host_id: String,
    /// Queue order.
    pub position: i64,
    /// The batch it was pushed in, counting from 1 for the canary.
    pub batch: Option<i64>,
    /// One of the [`host`] states.
    pub state: String,
    /// Why it was skipped, failed or re-queued.
    pub reason: Option<String>,
    /// The latest `woven_update` command.
    pub command_id: Option<String>,
    /// Pushes so far.
    pub attempts: i64,
    /// Last change.
    pub updated_at: String,
}

/// Storage for automatic Woven rollouts.
pub trait WovenAutoRolloutRepo: Send + Sync {
    /// Insert a rollout.
    fn create(&self, row: &RolloutRow) -> impl Future<Output = Result<(), DbError>> + Send;
    /// The open rollout, if any (the newest when there are several).
    fn open(&self) -> impl Future<Output = Result<Option<RolloutRow>, DbError>> + Send;
    /// The newest rollout in any state.
    fn latest(&self) -> impl Future<Output = Result<Option<RolloutRow>, DbError>> + Send;
    /// Set a rollout's state, pause reason and end time.
    fn set_state(
        &self,
        id: &str,
        state: &str,
        pause_reason: Option<&str>,
        now: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Hosts of a rollout in queue order.
    fn hosts(
        &self,
        rollout_id: &str,
    ) -> impl Future<Output = Result<Vec<RolloutHostRow>, DbError>> + Send;
    /// Add a host unless it is already part of the rollout; `true` when added.
    fn add_host(&self, row: &RolloutHostRow) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Replace a host row's position, batch, state, reason, command and attempts.
    fn update_host(&self, row: &RolloutHostRow)
    -> impl Future<Output = Result<(), DbError>> + Send;
    /// Mark every queued host of a rollout skipped with `reason`.
    fn skip_queued(
        &self,
        rollout_id: &str,
        reason: &str,
        now: &str,
    ) -> impl Future<Output = Result<u64, DbError>> + Send;
    /// Delete ended rollouts other than the newest `keep`.
    fn prune(&self, keep: i64) -> impl Future<Output = Result<u64, DbError>> + Send;
}

/// [`WovenAutoRolloutRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlWovenAutoRolloutRepo {
    db: Db,
}

impl SqlWovenAutoRolloutRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

mod sql {
    pub const CREATE: &str = "INSERT INTO woven_auto_rollouts \
        (id, version, state, settle_until, pause_reason, created_at, updated_at, ended_at) \
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8)";
    pub const OPEN: &str = "SELECT * FROM woven_auto_rollouts \
        WHERE state IN ('waiting', 'running', 'paused') ORDER BY created_at DESC, id DESC LIMIT 1";
    pub const LATEST: &str =
        "SELECT * FROM woven_auto_rollouts ORDER BY created_at DESC, id DESC LIMIT 1";
    pub const SET_STATE: &str = "UPDATE woven_auto_rollouts SET state = $2, pause_reason = $3, \
        updated_at = $4, ended_at = CASE WHEN $2 IN ('completed', 'cancelled') THEN $4 ELSE NULL END \
        WHERE id = $1";
    pub const HOSTS: &str = "SELECT rollout_id, host_id, CAST(position AS BIGINT) AS position, \
        CAST(batch AS BIGINT) AS batch, state, reason, command_id, CAST(attempts AS BIGINT) AS attempts, \
        updated_at FROM woven_auto_rollout_hosts WHERE rollout_id = $1 ORDER BY position, host_id";
    pub const ADD_HOST: &str = "INSERT INTO woven_auto_rollout_hosts \
        (rollout_id, host_id, position, batch, state, reason, command_id, attempts, updated_at) \
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) ON CONFLICT (rollout_id, host_id) DO NOTHING";
    pub const UPDATE_HOST: &str = "UPDATE woven_auto_rollout_hosts SET position = $3, batch = $4, \
        state = $5, reason = $6, command_id = $7, attempts = $8, updated_at = $9 \
        WHERE rollout_id = $1 AND host_id = $2";
    pub const SKIP_QUEUED: &str = "UPDATE woven_auto_rollout_hosts SET state = 'skipped', \
        reason = $2, updated_at = $3 WHERE rollout_id = $1 AND state = 'queued'";
    pub const PRUNE: &str = "DELETE FROM woven_auto_rollouts WHERE state IN ('completed', 'cancelled') \
        AND id NOT IN (SELECT id FROM woven_auto_rollouts ORDER BY created_at DESC, id DESC LIMIT $1)";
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

impl WovenAutoRolloutRepo for SqlWovenAutoRolloutRepo {
    async fn create(&self, row: &RolloutRow) -> Result<(), DbError> {
        on_writer!(&self.db, |e| sqlx::query(sql::CREATE)
            .bind(&row.id)
            .bind(&row.version)
            .bind(&row.state)
            .bind(&row.settle_until)
            .bind(&row.pause_reason)
            .bind(&row.created_at)
            .bind(&row.updated_at)
            .bind(&row.ended_at)
            .execute(e)
            .await
            .map(|_| ()))?;
        Ok(())
    }

    async fn open(&self) -> Result<Option<RolloutRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::OPEN)
            .fetch_optional(e)
            .await)?)
    }

    async fn latest(&self) -> Result<Option<RolloutRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::LATEST)
            .fetch_optional(e)
            .await)?)
    }

    async fn set_state(
        &self,
        id: &str,
        state: &str,
        pause_reason: Option<&str>,
        now: &str,
    ) -> Result<(), DbError> {
        on_writer!(&self.db, |e| sqlx::query(sql::SET_STATE)
            .bind(id)
            .bind(state)
            .bind(pause_reason)
            .bind(now)
            .execute(e)
            .await
            .map(|_| ()))?;
        Ok(())
    }

    async fn hosts(&self, rollout_id: &str) -> Result<Vec<RolloutHostRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::HOSTS)
            .bind(rollout_id)
            .fetch_all(e)
            .await)?)
    }

    async fn add_host(&self, row: &RolloutHostRow) -> Result<bool, DbError> {
        let done = on_writer!(&self.db, |e| sqlx::query(sql::ADD_HOST)
            .bind(&row.rollout_id)
            .bind(&row.host_id)
            .bind(row.position)
            .bind(row.batch)
            .bind(&row.state)
            .bind(&row.reason)
            .bind(&row.command_id)
            .bind(row.attempts)
            .bind(&row.updated_at)
            .execute(e)
            .await
            .map(|r| r.rows_affected()))?;
        Ok(done > 0)
    }

    async fn update_host(&self, row: &RolloutHostRow) -> Result<(), DbError> {
        on_writer!(&self.db, |e| sqlx::query(sql::UPDATE_HOST)
            .bind(&row.rollout_id)
            .bind(&row.host_id)
            .bind(row.position)
            .bind(row.batch)
            .bind(&row.state)
            .bind(&row.reason)
            .bind(&row.command_id)
            .bind(row.attempts)
            .bind(&row.updated_at)
            .execute(e)
            .await
            .map(|_| ()))?;
        Ok(())
    }

    async fn skip_queued(&self, rollout_id: &str, reason: &str, now: &str) -> Result<u64, DbError> {
        Ok(on_writer!(&self.db, |e| sqlx::query(sql::SKIP_QUEUED)
            .bind(rollout_id)
            .bind(reason)
            .bind(now)
            .execute(e)
            .await
            .map(|r| r.rows_affected()))?)
    }

    async fn prune(&self, keep: i64) -> Result<u64, DbError> {
        Ok(on_writer!(&self.db, |e| sqlx::query(sql::PRUNE)
            .bind(keep)
            .execute(e)
            .await
            .map(|r| r.rows_affected()))?)
    }
}
