//! Background job history, operator settings and execution leases.
//!
//! Timestamps are fixed-width RFC 3339 UTC text supplied by the caller, so string comparison
//! orders them. A lease holds no time: its holder raises a counter, and whoever wants to take it
//! over has to watch that the counter stands still.

use std::future::Future;

use super::job_run_log::SqlJobRunLogRepo;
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
    /// The run was stopped: by an operator, by a server shutdown or because its lease was lost.
    pub const CANCELED: &str = "canceled";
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
#[derive(Debug, Clone, Default, PartialEq, Eq, sqlx::FromRow)]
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
    /// Short result or error text without secrets; what the job does now while it runs.
    pub message: String,
    /// One of the [`trigger`] values.
    pub trigger_kind: String,
    /// The account that started a [`trigger::MANUAL`] run; absent when the server did.
    pub started_by: Option<String>,
    /// The name of that account; read only, absent when the account is gone.
    pub started_by_name: Option<String>,
    /// What the run is busy with; empty when the job reports none.
    pub stage: String,
    /// Items of the stage that are done.
    pub done: i64,
    /// Items of the stage, when the job knows.
    pub total: Option<i64>,
    /// Counts the job reports, as a JSON object of numbers.
    pub counters: String,
    /// Number of the last log line.
    pub log_lines: i64,
    /// Log lines that were left out of the middle of the log.
    pub log_dropped: i64,
    /// When the progress was last written.
    pub progress_at: Option<String>,
}

/// What [`JobRunRepo::find_runs`] looks for.
#[derive(Debug, Clone, Default)]
pub struct JobRunQuery {
    /// Job name.
    pub job: String,
    /// Only runs that ended this way.
    pub outcome: Option<String>,
    /// Rows to skip.
    pub offset: u64,
    /// Rows to return.
    pub limit: u64,
}

/// One row of `job_locks`: the run that has the job to itself.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct JobLeaseRow {
    /// Job name.
    pub job: String,
    /// The scheduler that holds the lease.
    pub holder: String,
    /// The run it holds the lease for.
    pub run_id: String,
    /// Raised by the holder with every renewal.
    pub beat: i64,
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
    /// Record how a run ended; `false` when it is not running any more, and then nothing changes.
    fn finish_run(
        &self,
        id: &str,
        finished_at: &str,
        outcome: &str,
        message: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// The run with `id`.
    fn get_run(&self, id: &str) -> impl Future<Output = Result<Option<JobRunRow>, DbError>> + Send;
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
    /// A page of runs, newest first, and how many there are in total.
    fn find_runs(
        &self,
        query: &JobRunQuery,
    ) -> impl Future<Output = Result<(Vec<JobRunRow>, u64), DbError>> + Send;
    /// Delete runs that started before `cutoff` with their logs; returns how many.
    fn prune_runs(&self, cutoff: &str) -> impl Future<Output = Result<u64, DbError>> + Send;
    /// The runs that are recorded as running while no lease names them, so no process works on
    /// them any more.
    fn running_without_lease(&self)
    -> impl Future<Output = Result<Vec<JobRunRow>, DbError>> + Send;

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

    /// Every lease.
    fn leases(&self) -> impl Future<Output = Result<Vec<JobLeaseRow>, DbError>> + Send;
    /// Take the lease on `job` for `run_id`; `false` when there is one already, whoever holds it.
    fn claim_lease(
        &self,
        job: &str,
        holder: &str,
        run_id: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Raise the counter of the lease `run_id` has on `job`; `false` when it has none any more.
    fn renew_lease(
        &self,
        job: &str,
        run_id: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Remove `lease` if it is still exactly as it was read; `false` when it was renewed, given
    /// up or taken since.
    fn remove_lease(
        &self,
        lease: &JobLeaseRow,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Give up the lease `run_id` has on `job`.
    fn release_lease(
        &self,
        job: &str,
        run_id: &str,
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

    /// The logs of the runs in the same database.
    pub fn log(&self) -> SqlJobRunLogRepo {
        SqlJobRunLogRepo::new(self.db.clone())
    }
}

macro_rules! select_runs {
    ($rest:literal) => {
        concat!(
            "SELECT r.id, r.job, r.started_at, r.finished_at, r.outcome, r.message, \
             r.trigger_kind, r.started_by, u.username AS started_by_name, r.stage, r.done, \
             r.total, r.counters, r.log_lines, r.log_dropped, r.progress_at \
             FROM job_runs r LEFT JOIN users u ON u.id = r.started_by ",
            $rest
        )
    };
}

mod sql {
    pub const INSERT_RUN: &str = "INSERT INTO job_runs (id, job, started_at, finished_at, outcome, message, trigger_kind, started_by) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)";
    pub const FINISH: &str = "UPDATE job_runs SET finished_at = $1, outcome = $2, message = $3 WHERE id = $4 AND outcome = 'running'";
    pub const GET: &str = select_runs!("WHERE r.id = $1");
    pub const LIST: &str =
        select_runs!("WHERE r.job = $1 ORDER BY r.started_at DESC, r.id DESC LIMIT $2");
    pub const FIND: &str = select_runs!(
        "WHERE r.job = $1 AND ($2 = '' OR r.outcome = $2) ORDER BY r.started_at DESC, r.id DESC LIMIT $3 OFFSET $4"
    );
    pub const COUNT: &str =
        "SELECT COUNT(*) FROM job_runs WHERE job = $1 AND ($2 = '' OR outcome = $2)";
    pub const ABANDONED: &str = select_runs!(
        "WHERE r.outcome = 'running' AND NOT EXISTS (SELECT 1 FROM job_locks l WHERE l.run_id = r.id)"
    );
    pub const PRUNE_SQLITE: &str = "DELETE FROM job_runs WHERE started_at < ?";
    pub const PRUNE_PG: &str = "DELETE FROM job_runs WHERE started_at < $1";

    pub const GET_SETTING_SQLITE: &str =
        "SELECT job, enabled, schedule_override, updated_at FROM job_settings WHERE job = ?";
    pub const GET_SETTING_PG: &str =
        "SELECT job, enabled, schedule_override, updated_at FROM job_settings WHERE job = $1";
    pub const LIST_SETTINGS: &str =
        "SELECT job, enabled, schedule_override, updated_at FROM job_settings ORDER BY job";
    pub const UPSERT_SETTING_SQLITE: &str = "INSERT INTO job_settings (job, enabled, schedule_override, updated_at) VALUES (?, ?, ?, ?) ON CONFLICT (job) DO UPDATE SET enabled = excluded.enabled, schedule_override = excluded.schedule_override, updated_at = excluded.updated_at";
    pub const UPSERT_SETTING_PG: &str = "INSERT INTO job_settings (job, enabled, schedule_override, updated_at) VALUES ($1, $2, $3, $4) ON CONFLICT (job) DO UPDATE SET enabled = excluded.enabled, schedule_override = excluded.schedule_override, updated_at = excluded.updated_at";

    pub const LEASES: &str = "SELECT job, holder, run_id, beat FROM job_locks ORDER BY job";
    pub const CLAIM: &str = "INSERT INTO job_locks (job, holder, run_id, beat) VALUES ($1, $2, $3, 0) ON CONFLICT (job) DO NOTHING";
    pub const RENEW: &str = "UPDATE job_locks SET beat = beat + 1 WHERE job = $1 AND run_id = $2";
    pub const REMOVE: &str =
        "DELETE FROM job_locks WHERE job = $1 AND holder = $2 AND run_id = $3 AND beat = $4";
    pub const RELEASE: &str = "DELETE FROM job_locks WHERE job = $1 AND run_id = $2";
}

/// Run `$query` on the writer with `$bind` values; the number of rows it changed.
macro_rules! execute {
    ($db:expr, $query:expr, $($bind:expr),+ $(,)?) => {
        match $db {
            Db::Sqlite(p) => sqlx::query($query)$(.bind($bind))+.execute(&p.writer).await?.rows_affected(),
            Db::Postgres(p) => sqlx::query($query)$(.bind($bind))+.execute(&p.pool).await?.rows_affected(),
        }
    };
}

/// Run the `query_as` expression `$query` with `$fetch` on a reader.
macro_rules! read {
    ($db:expr, $query:expr, $fetch:ident) => {
        match $db {
            Db::Sqlite(p) => $query.$fetch(&p.reader).await?,
            Db::Postgres(p) => $query.$fetch(&p.pool).await?,
        }
    };
}

impl JobRunRepo for SqlJobRunRepo {
    async fn insert_run(&self, run: &JobRunRow) -> Result<(), DbError> {
        execute!(
            &self.db,
            sql::INSERT_RUN,
            &run.id,
            &run.job,
            &run.started_at,
            &run.finished_at,
            &run.outcome,
            &run.message,
            &run.trigger_kind,
            &run.started_by,
        );
        Ok(())
    }

    async fn finish_run(
        &self,
        id: &str,
        finished_at: &str,
        outcome: &str,
        message: &str,
    ) -> Result<bool, DbError> {
        let changed = execute!(&self.db, sql::FINISH, finished_at, outcome, message, id);
        Ok(changed > 0)
    }

    async fn get_run(&self, id: &str) -> Result<Option<JobRunRow>, DbError> {
        Ok(read!(
            &self.db,
            sqlx::query_as(sql::GET).bind(id),
            fetch_optional
        ))
    }

    async fn last_run(&self, job: &str) -> Result<Option<JobRunRow>, DbError> {
        Ok(self.list_runs(job, 1).await?.pop())
    }

    async fn list_runs(&self, job: &str, limit: i64) -> Result<Vec<JobRunRow>, DbError> {
        Ok(read!(
            &self.db,
            sqlx::query_as(sql::LIST).bind(job).bind(limit),
            fetch_all
        ))
    }

    async fn find_runs(&self, query: &JobRunQuery) -> Result<(Vec<JobRunRow>, u64), DbError> {
        let outcome = query.outcome.as_deref().unwrap_or_default();
        let rows = read!(
            &self.db,
            sqlx::query_as(sql::FIND)
                .bind(&query.job)
                .bind(outcome)
                .bind(i64::try_from(query.limit).unwrap_or(i64::MAX))
                .bind(i64::try_from(query.offset).unwrap_or(i64::MAX)),
            fetch_all
        );
        let (total,): (i64,) = read!(
            &self.db,
            sqlx::query_as(sql::COUNT).bind(&query.job).bind(outcome),
            fetch_one
        );
        Ok((rows, u64::try_from(total).unwrap_or_default()))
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

    async fn running_without_lease(&self) -> Result<Vec<JobRunRow>, DbError> {
        Ok(read!(&self.db, sqlx::query_as(sql::ABANDONED), fetch_all))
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

    async fn leases(&self) -> Result<Vec<JobLeaseRow>, DbError> {
        Ok(read!(&self.db, sqlx::query_as(sql::LEASES), fetch_all))
    }

    async fn claim_lease(&self, job: &str, holder: &str, run_id: &str) -> Result<bool, DbError> {
        Ok(execute!(&self.db, sql::CLAIM, job, holder, run_id) > 0)
    }

    async fn renew_lease(&self, job: &str, run_id: &str) -> Result<bool, DbError> {
        Ok(execute!(&self.db, sql::RENEW, job, run_id) > 0)
    }

    async fn remove_lease(&self, lease: &JobLeaseRow) -> Result<bool, DbError> {
        let removed = execute!(
            &self.db,
            sql::REMOVE,
            &lease.job,
            &lease.holder,
            &lease.run_id,
            lease.beat
        );
        Ok(removed > 0)
    }

    async fn release_lease(&self, job: &str, run_id: &str) -> Result<(), DbError> {
        execute!(&self.db, sql::RELEASE, job, run_id);
        Ok(())
    }
}
