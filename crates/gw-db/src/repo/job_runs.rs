//! Background job history, operator settings and execution leases.
//!
//! Timestamps are fixed-width RFC 3339 UTC text supplied by the caller, so string comparison
//! orders them.

use std::future::Future;

use crate::{Db, DbError};

/// How a job run ended, or `running` while it is in progress.
pub mod outcome {
    /// The run is in progress.
    pub const RUNNING: &str = "running";
    /// The run finished without error.
    pub const SUCCESS: &str = "success";
    /// The run returned an error.
    pub const FAILED: &str = "failed";
    /// The run exceeded its time limit.
    pub const TIMEOUT: &str = "timeout";
    /// The run was stopped by a server shutdown.
    pub const CANCELLED: &str = "cancelled";
    /// The server stopped while the run was in progress.
    pub const INTERRUPTED: &str = "interrupted";
}

/// What started a job run.
pub mod trigger {
    /// The job's own schedule.
    pub const SCHEDULE: &str = "schedule";
    /// An operator through the API.
    pub const MANUAL: &str = "manual";
}

/// One row of `job_runs`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct JobRunRow {
    /// Unique id of the run.
    pub id: String,
    /// Job name.
    pub job: String,
    /// Start time.
    pub started_at: String,
    /// End time; absent while running.
    pub finished_at: Option<String>,
    /// One of the [`outcome`] values.
    pub outcome: String,
    /// Short result or error text without secrets.
    pub message: String,
    /// One of the [`trigger`] values.
    pub trigger_kind: String,
}

/// One row of `job_settings`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct JobSettingRow {
    /// Job name.
    pub job: String,
    /// Whether the schedule runs the job; a manual run is still allowed when off.
    pub enabled: bool,
    /// Replacement schedule text, when the operator set one.
    pub schedule_override: Option<String>,
    /// Last change.
    pub updated_at: String,
}

/// Storage for job runs, settings and leases.
pub trait JobRunRepo: Send + Sync {
    /// Record a run that has started.
    fn insert_run(&self, run: &JobRunRow) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Record how a run ended.
    fn finish_run(
        &self,
        id: &str,
        finished_at: &str,
        outcome: &str,
        message: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// The most recent run of `job` by start time.
    fn last_run(
        &self,
        job: &str,
    ) -> impl Future<Output = Result<Option<JobRunRow>, DbError>> + Send;
    /// Up to `limit` runs of `job`, newest first.
    fn list_runs(
        &self,
        job: &str,
        limit: i64,
    ) -> impl Future<Output = Result<Vec<JobRunRow>, DbError>> + Send;
    /// Delete runs that started before `cutoff`; returns how many.
    fn prune_runs(&self, cutoff: &str) -> impl Future<Output = Result<u64, DbError>> + Send;
    /// Mark runs left `running` by a stopped process as interrupted, unless their job's lease
    /// is still held at `now`; returns how many.
    fn interrupt_orphans(&self, now: &str) -> impl Future<Output = Result<u64, DbError>> + Send;

    /// The settings of `job`, if an operator changed any.
    fn get_setting(
        &self,
        job: &str,
    ) -> impl Future<Output = Result<Option<JobSettingRow>, DbError>> + Send;
    /// Every stored setting.
    fn list_settings(&self) -> impl Future<Output = Result<Vec<JobSettingRow>, DbError>> + Send;
    /// Insert or replace the settings of a job.
    fn upsert_setting(
        &self,
        setting: &JobSettingRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;

    /// Take the lease on `job` for `holder` until `until`. Succeeds when nobody holds it, the
    /// holder's own lease is renewed, or the previous lease ended before `now`.
    fn acquire_lease(
        &self,
        job: &str,
        holder: &str,
        now: &str,
        until: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Give up the lease when `holder` still owns it.
    fn release_lease(
        &self,
        job: &str,
        holder: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
}

/// [`JobRunRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlJobRunRepo {
    db: Db,
}

impl SqlJobRunRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

macro_rules! run_columns {
    () => {
        "id, job, started_at, finished_at, outcome, message, trigger_kind"
    };
}

mod sql {
    pub const INSERT_RUN_SQLITE: &str = concat!(
        "INSERT INTO job_runs (",
        run_columns!(),
        ") VALUES (?, ?, ?, ?, ?, ?, ?)"
    );
    pub const INSERT_RUN_PG: &str = concat!(
        "INSERT INTO job_runs (",
        run_columns!(),
        ") VALUES ($1, $2, $3, $4, $5, $6, $7)"
    );
    pub const FINISH_SQLITE: &str =
        "UPDATE job_runs SET finished_at = ?, outcome = ?, message = ? WHERE id = ?";
    pub const FINISH_PG: &str =
        "UPDATE job_runs SET finished_at = $1, outcome = $2, message = $3 WHERE id = $4";
    pub const LIST_SQLITE: &str = concat!(
        "SELECT ",
        run_columns!(),
        " FROM job_runs WHERE job = ? ORDER BY started_at DESC, id DESC LIMIT ?"
    );
    pub const LIST_PG: &str = concat!(
        "SELECT ",
        run_columns!(),
        " FROM job_runs WHERE job = $1 ORDER BY started_at DESC, id DESC LIMIT $2"
    );
    pub const PRUNE_SQLITE: &str = "DELETE FROM job_runs WHERE started_at < ?";
    pub const PRUNE_PG: &str = "DELETE FROM job_runs WHERE started_at < $1";
    pub const ORPHANS_SQLITE: &str = "UPDATE job_runs SET outcome = 'interrupted', finished_at = ?, message = 'server stopped during the run' WHERE outcome = 'running' AND job NOT IN (SELECT job FROM job_locks WHERE until > ?)";
    pub const ORPHANS_PG: &str = "UPDATE job_runs SET outcome = 'interrupted', finished_at = $1, message = 'server stopped during the run' WHERE outcome = 'running' AND job NOT IN (SELECT job FROM job_locks WHERE until > $2)";

    pub const GET_SETTING_SQLITE: &str =
        "SELECT job, enabled, schedule_override, updated_at FROM job_settings WHERE job = ?";
    pub const GET_SETTING_PG: &str =
        "SELECT job, enabled, schedule_override, updated_at FROM job_settings WHERE job = $1";
    pub const LIST_SETTINGS: &str =
        "SELECT job, enabled, schedule_override, updated_at FROM job_settings ORDER BY job";
    pub const UPSERT_SETTING_SQLITE: &str = "INSERT INTO job_settings (job, enabled, schedule_override, updated_at) VALUES (?, ?, ?, ?) ON CONFLICT (job) DO UPDATE SET enabled = excluded.enabled, schedule_override = excluded.schedule_override, updated_at = excluded.updated_at";
    pub const UPSERT_SETTING_PG: &str = "INSERT INTO job_settings (job, enabled, schedule_override, updated_at) VALUES ($1, $2, $3, $4) ON CONFLICT (job) DO UPDATE SET enabled = excluded.enabled, schedule_override = excluded.schedule_override, updated_at = excluded.updated_at";

    pub const ACQUIRE_SQLITE: &str = "INSERT INTO job_locks (job, holder, until) VALUES (?, ?, ?) ON CONFLICT (job) DO UPDATE SET holder = excluded.holder, until = excluded.until WHERE job_locks.holder = excluded.holder OR job_locks.until <= ?";
    pub const ACQUIRE_PG: &str = "INSERT INTO job_locks (job, holder, until) VALUES ($1, $2, $3) ON CONFLICT (job) DO UPDATE SET holder = excluded.holder, until = excluded.until WHERE job_locks.holder = excluded.holder OR job_locks.until <= $4";
    pub const RELEASE_SQLITE: &str = "DELETE FROM job_locks WHERE job = ? AND holder = ?";
    pub const RELEASE_PG: &str = "DELETE FROM job_locks WHERE job = $1 AND holder = $2";
}

impl JobRunRepo for SqlJobRunRepo {
    async fn insert_run(&self, run: &JobRunRow) -> Result<(), DbError> {
        match &self.db {
            Db::Sqlite(p) => {
                sqlx::query(sql::INSERT_RUN_SQLITE)
                    .bind(&run.id)
                    .bind(&run.job)
                    .bind(&run.started_at)
                    .bind(&run.finished_at)
                    .bind(&run.outcome)
                    .bind(&run.message)
                    .bind(&run.trigger_kind)
                    .execute(&p.writer)
                    .await?;
            }
            Db::Postgres(p) => {
                sqlx::query(sql::INSERT_RUN_PG)
                    .bind(&run.id)
                    .bind(&run.job)
                    .bind(&run.started_at)
                    .bind(&run.finished_at)
                    .bind(&run.outcome)
                    .bind(&run.message)
                    .bind(&run.trigger_kind)
                    .execute(&p.pool)
                    .await?;
            }
        }
        Ok(())
    }

    async fn finish_run(
        &self,
        id: &str,
        finished_at: &str,
        outcome: &str,
        message: &str,
    ) -> Result<(), DbError> {
        let affected = match &self.db {
            Db::Sqlite(p) => sqlx::query(sql::FINISH_SQLITE)
                .bind(finished_at)
                .bind(outcome)
                .bind(message)
                .bind(id)
                .execute(&p.writer)
                .await?
                .rows_affected(),
            Db::Postgres(p) => sqlx::query(sql::FINISH_PG)
                .bind(finished_at)
                .bind(outcome)
                .bind(message)
                .bind(id)
                .execute(&p.pool)
                .await?
                .rows_affected(),
        };
        if affected == 0 {
            Err(DbError::NotFound)
        } else {
            Ok(())
        }
    }

    async fn last_run(&self, job: &str) -> Result<Option<JobRunRow>, DbError> {
        Ok(self.list_runs(job, 1).await?.pop())
    }

    async fn list_runs(&self, job: &str, limit: i64) -> Result<Vec<JobRunRow>, DbError> {
        let rows = match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::LIST_SQLITE)
                    .bind(job)
                    .bind(limit)
                    .fetch_all(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::LIST_PG)
                    .bind(job)
                    .bind(limit)
                    .fetch_all(&p.pool)
                    .await?
            }
        };
        Ok(rows)
    }

    async fn prune_runs(&self, cutoff: &str) -> Result<u64, DbError> {
        let affected = match &self.db {
            Db::Sqlite(p) => sqlx::query(sql::PRUNE_SQLITE)
                .bind(cutoff)
                .execute(&p.writer)
                .await?
                .rows_affected(),
            Db::Postgres(p) => sqlx::query(sql::PRUNE_PG)
                .bind(cutoff)
                .execute(&p.pool)
                .await?
                .rows_affected(),
        };
        Ok(affected)
    }

    async fn interrupt_orphans(&self, now: &str) -> Result<u64, DbError> {
        let affected = match &self.db {
            Db::Sqlite(p) => sqlx::query(sql::ORPHANS_SQLITE)
                .bind(now)
                .bind(now)
                .execute(&p.writer)
                .await?
                .rows_affected(),
            Db::Postgres(p) => sqlx::query(sql::ORPHANS_PG)
                .bind(now)
                .bind(now)
                .execute(&p.pool)
                .await?
                .rows_affected(),
        };
        Ok(affected)
    }

    async fn get_setting(&self, job: &str) -> Result<Option<JobSettingRow>, DbError> {
        let row = match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::GET_SETTING_SQLITE)
                    .bind(job)
                    .fetch_optional(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::GET_SETTING_PG)
                    .bind(job)
                    .fetch_optional(&p.pool)
                    .await?
            }
        };
        Ok(row)
    }

    async fn list_settings(&self) -> Result<Vec<JobSettingRow>, DbError> {
        let rows = match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::LIST_SETTINGS)
                    .fetch_all(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::LIST_SETTINGS)
                    .fetch_all(&p.pool)
                    .await?
            }
        };
        Ok(rows)
    }

    async fn upsert_setting(&self, setting: &JobSettingRow) -> Result<(), DbError> {
        match &self.db {
            Db::Sqlite(p) => {
                sqlx::query(sql::UPSERT_SETTING_SQLITE)
                    .bind(&setting.job)
                    .bind(setting.enabled)
                    .bind(&setting.schedule_override)
                    .bind(&setting.updated_at)
                    .execute(&p.writer)
                    .await?;
            }
            Db::Postgres(p) => {
                sqlx::query(sql::UPSERT_SETTING_PG)
                    .bind(&setting.job)
                    .bind(setting.enabled)
                    .bind(&setting.schedule_override)
                    .bind(&setting.updated_at)
                    .execute(&p.pool)
                    .await?;
            }
        }
        Ok(())
    }

    async fn acquire_lease(
        &self,
        job: &str,
        holder: &str,
        now: &str,
        until: &str,
    ) -> Result<bool, DbError> {
        let affected = match &self.db {
            Db::Sqlite(p) => sqlx::query(sql::ACQUIRE_SQLITE)
                .bind(job)
                .bind(holder)
                .bind(until)
                .bind(now)
                .execute(&p.writer)
                .await?
                .rows_affected(),
            Db::Postgres(p) => sqlx::query(sql::ACQUIRE_PG)
                .bind(job)
                .bind(holder)
                .bind(until)
                .bind(now)
                .execute(&p.pool)
                .await?
                .rows_affected(),
        };
        Ok(affected > 0)
    }

    async fn release_lease(&self, job: &str, holder: &str) -> Result<(), DbError> {
        match &self.db {
            Db::Sqlite(p) => {
                sqlx::query(sql::RELEASE_SQLITE)
                    .bind(job)
                    .bind(holder)
                    .execute(&p.writer)
                    .await?;
            }
            Db::Postgres(p) => {
                sqlx::query(sql::RELEASE_PG)
                    .bind(job)
                    .bind(holder)
                    .execute(&p.pool)
                    .await?;
            }
        }
        Ok(())
    }
}
