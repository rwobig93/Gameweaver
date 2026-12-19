//! Scheduled tasks of game servers and their bounded run history.

use std::future::Future;

use crate::{Db, DbError};

/// Schedule kind: five-field cron expression.
pub const KIND_CRON: &str = "cron";
/// Schedule kind: a time of day, `HH:MM`.
pub const KIND_DAILY_AT: &str = "daily_at";

/// A run that is waiting for its command to finish.
pub const OUTCOME_RUNNING: &str = "running";
/// A run whose command succeeded.
pub const OUTCOME_SUCCEEDED: &str = "succeeded";
/// A run that could not be queued or whose command failed.
pub const OUTCOME_FAILED: &str = "failed";
/// A run left out because an earlier run of the server was still active.
pub const OUTCOME_SKIPPED: &str = "skipped";
/// A run that came due during downtime and was left out by the missed-run policy.
pub const OUTCOME_MISSED: &str = "missed";

/// One scheduled task.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ServerScheduleRow {
    /// Id.
    pub id: String,
    /// The server it acts on.
    pub server_id: String,
    /// Name shown to users.
    pub name: String,
    /// `cron` or `daily_at`.
    pub schedule_kind: String,
    /// The cron fields or `HH:MM`.
    pub schedule: String,
    /// IANA time zone the schedule is evaluated in.
    pub tz: String,
    /// `restart`, `command`, `rcon`, `backup`, `update` or `cleanup`.
    pub action: String,
    /// The action's parameters as JSON.
    pub params_json: String,
    /// Seconds ahead of a run to send the warning; 0 for none.
    pub warn_before_secs: i64,
    /// The warning's text with `{seconds}`, `{minutes}` and `{action}` placeholders.
    pub warn_command_template: String,
    /// `console` or `rcon`.
    pub warn_via: String,
    /// `skip` or `run_once`.
    pub missed_policy: String,
    /// Whether the schedule runs.
    pub enabled: bool,
    /// Why the schedule was disabled by the server.
    pub disabled_reason: Option<String>,
    /// The account that created it.
    pub created_by: Option<String>,
    /// The account whose permissions it needs.
    pub run_as: Option<String>,
    /// The next run.
    pub next_run_at: Option<String>,
    /// The `next_run_at` the warning was sent for.
    pub warned_for: Option<String>,
    /// The last run that was started.
    pub last_run_at: Option<String>,
    /// Outcome of the last run.
    pub last_outcome: Option<String>,
    /// Creation time.
    pub created_at: String,
    /// Last change.
    pub updated_at: String,
}

/// One run of a schedule.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ServerScheduleRunRow {
    /// Id.
    pub id: String,
    /// The schedule.
    pub schedule_id: String,
    /// The server.
    pub server_id: String,
    /// The time the run was due.
    pub scheduled_for: String,
    /// When it started.
    pub started_at: String,
    /// When it ended.
    pub finished_at: Option<String>,
    /// `running`, `succeeded`, `failed`, `skipped` or `missed`.
    pub outcome: String,
    /// Short summary or failure reason, without secrets.
    pub message: String,
    /// The command whose end ends the run.
    pub command_id: Option<String>,
}

/// Storage for scheduled tasks.
pub trait ServerScheduleRepo: Send + Sync {
    /// Store a new schedule.
    fn insert(&self, row: &ServerScheduleRow) -> impl Future<Output = Result<(), DbError>> + Send;
    /// The schedule `id`.
    fn get(
        &self,
        id: &str,
    ) -> impl Future<Output = Result<Option<ServerScheduleRow>, DbError>> + Send;
    /// The schedules of a server, oldest first.
    fn for_server(
        &self,
        server_id: &str,
    ) -> impl Future<Output = Result<Vec<ServerScheduleRow>, DbError>> + Send;
    /// Replace the editable fields, the next run and the warning mark of a schedule; `false`
    /// when it does not exist.
    fn update(&self, row: &ServerScheduleRow)
    -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Remove a schedule and its runs; `false` when it does not exist.
    fn delete(&self, id: &str) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Every enabled schedule with a next run, oldest next run first.
    fn active(&self) -> impl Future<Output = Result<Vec<ServerScheduleRow>, DbError>> + Send;
    /// Record that a run started: its time, the next run and its outcome.
    fn mark_run(
        &self,
        id: &str,
        last_run_at: &str,
        next_run_at: Option<&str>,
        outcome: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Record that the warning for the run due at `warned_for` was sent.
    fn set_warned(
        &self,
        id: &str,
        warned_for: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Record the outcome of the last run.
    fn set_outcome(
        &self,
        id: &str,
        outcome: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Disable a schedule and say why.
    fn disable(
        &self,
        id: &str,
        reason: &str,
        at: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Store a run.
    fn insert_run(
        &self,
        row: &ServerScheduleRunRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Record the command a `running` run waits for and its summary.
    fn attach_command(
        &self,
        id: &str,
        command_id: &str,
        message: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// End a run that is still `running`; `false` when it was not.
    fn finish_run(
        &self,
        id: &str,
        outcome: &str,
        message: &str,
        at: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// The newest `limit` runs of a schedule, newest first.
    fn runs(
        &self,
        schedule_id: &str,
        limit: i64,
    ) -> impl Future<Output = Result<Vec<ServerScheduleRunRow>, DbError>> + Send;
    /// Every run that is still `running`, oldest first.
    fn running(&self) -> impl Future<Output = Result<Vec<ServerScheduleRunRow>, DbError>> + Send;
    /// Runs of a server that are still `running`.
    fn running_for_server(
        &self,
        server_id: &str,
    ) -> impl Future<Output = Result<Vec<ServerScheduleRunRow>, DbError>> + Send;
    /// Delete the runs of a schedule beyond its newest `keep`; returns how many.
    fn prune_runs(
        &self,
        schedule_id: &str,
        keep: i64,
    ) -> impl Future<Output = Result<u64, DbError>> + Send;
}

/// [`ServerScheduleRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlServerScheduleRepo {
    db: Db,
}

impl SqlServerScheduleRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

mod sql {
    macro_rules! columns {
        () => {
            "id, server_id, name, schedule_kind, schedule, tz, action, params_json, \
             warn_before_secs, warn_command_template, warn_via, missed_policy, enabled, \
             disabled_reason, created_by, run_as, next_run_at, warned_for, last_run_at, \
             last_outcome, created_at, updated_at"
        };
    }
    macro_rules! run_columns {
        () => {
            "id, schedule_id, server_id, scheduled_for, started_at, finished_at, outcome, \
             message, command_id"
        };
    }
    pub const INSERT: &str = concat!(
        "INSERT INTO server_schedules (",
        columns!(),
        ") VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, \
         $18, $19, $20, $21, $22)"
    );
    pub const GET: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM server_schedules WHERE id = $1"
    );
    pub const FOR_SERVER: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM server_schedules WHERE server_id = $1 ORDER BY created_at, id"
    );
    pub const UPDATE: &str = "UPDATE server_schedules SET name = $2, schedule_kind = $3, \
        schedule = $4, tz = $5, action = $6, params_json = $7, warn_before_secs = $8, \
        warn_command_template = $9, warn_via = $10, missed_policy = $11, enabled = $12, \
        disabled_reason = $13, run_as = $14, next_run_at = $15, warned_for = $16, \
        updated_at = $17 WHERE id = $1";
    pub const DELETE: &str = "DELETE FROM server_schedules WHERE id = $1";
    pub const ACTIVE: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM server_schedules WHERE enabled AND next_run_at IS NOT NULL \
         ORDER BY next_run_at, id"
    );
    pub const MARK_RUN: &str = "UPDATE server_schedules SET last_run_at = $2, next_run_at = $3, \
        last_outcome = $4 WHERE id = $1";
    pub const SET_WARNED: &str = "UPDATE server_schedules SET warned_for = $2 WHERE id = $1";
    pub const SET_OUTCOME: &str = "UPDATE server_schedules SET last_outcome = $2 WHERE id = $1";
    pub const DISABLE: &str = "UPDATE server_schedules SET enabled = FALSE, \
        disabled_reason = $2, updated_at = $3 WHERE id = $1";
    pub const INSERT_RUN: &str = concat!(
        "INSERT INTO server_schedule_runs (",
        run_columns!(),
        ") VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)"
    );
    pub const ATTACH_COMMAND: &str = "UPDATE server_schedule_runs SET command_id = $2, \
        message = $3 WHERE id = $1 AND outcome = 'running'";
    pub const FINISH_RUN: &str = "UPDATE server_schedule_runs SET outcome = $2, message = $3, \
        finished_at = $4 WHERE id = $1 AND outcome = 'running'";
    pub const RUNS: &str = concat!(
        "SELECT ",
        run_columns!(),
        " FROM server_schedule_runs WHERE schedule_id = $1 \
         ORDER BY started_at DESC, id DESC LIMIT $2"
    );
    pub const RUNNING: &str = concat!(
        "SELECT ",
        run_columns!(),
        " FROM server_schedule_runs WHERE outcome = 'running' ORDER BY started_at, id"
    );
    pub const RUNNING_FOR_SERVER: &str = concat!(
        "SELECT ",
        run_columns!(),
        " FROM server_schedule_runs WHERE server_id = $1 AND outcome = 'running' \
         ORDER BY started_at, id"
    );
    pub const PRUNE_RUNS: &str = "DELETE FROM server_schedule_runs WHERE schedule_id = $1 \
        AND id NOT IN (SELECT id FROM server_schedule_runs WHERE schedule_id = $1 \
        ORDER BY started_at DESC, id DESC LIMIT $2)";
}

macro_rules! read {
    ($db:expr, |$pool:ident| $body:expr) => {
        match $db {
            Db::Sqlite(p) => {
                let $pool = &p.reader;
                $body
            }
            Db::Postgres(p) => {
                let $pool = &p.pool;
                $body
            }
        }
    };
}

macro_rules! on_writer {
    ($db:expr, |$pool:ident| $body:expr) => {
        match $db {
            Db::Sqlite(p) => {
                let $pool = &p.writer;
                $body
            }
            Db::Postgres(p) => {
                let $pool = &p.pool;
                $body
            }
        }
    };
}

impl ServerScheduleRepo for SqlServerScheduleRepo {
    async fn insert(&self, r: &ServerScheduleRow) -> Result<(), DbError> {
        on_writer!(&self.db, |p| sqlx::query(sql::INSERT)
            .bind(&r.id)
            .bind(&r.server_id)
            .bind(&r.name)
            .bind(&r.schedule_kind)
            .bind(&r.schedule)
            .bind(&r.tz)
            .bind(&r.action)
            .bind(&r.params_json)
            .bind(r.warn_before_secs)
            .bind(&r.warn_command_template)
            .bind(&r.warn_via)
            .bind(&r.missed_policy)
            .bind(r.enabled)
            .bind(&r.disabled_reason)
            .bind(&r.created_by)
            .bind(&r.run_as)
            .bind(&r.next_run_at)
            .bind(&r.warned_for)
            .bind(&r.last_run_at)
            .bind(&r.last_outcome)
            .bind(&r.created_at)
            .bind(&r.updated_at)
            .execute(p)
            .await?
            .rows_affected());
        Ok(())
    }

    async fn get(&self, id: &str) -> Result<Option<ServerScheduleRow>, DbError> {
        Ok(read!(&self.db, |p| sqlx::query_as(sql::GET)
            .bind(id)
            .fetch_optional(p)
            .await?))
    }

    async fn for_server(&self, server_id: &str) -> Result<Vec<ServerScheduleRow>, DbError> {
        Ok(read!(&self.db, |p| sqlx::query_as(sql::FOR_SERVER)
            .bind(server_id)
            .fetch_all(p)
            .await?))
    }

    async fn update(&self, r: &ServerScheduleRow) -> Result<bool, DbError> {
        let affected = on_writer!(&self.db, |p| sqlx::query(sql::UPDATE)
            .bind(&r.id)
            .bind(&r.name)
            .bind(&r.schedule_kind)
            .bind(&r.schedule)
            .bind(&r.tz)
            .bind(&r.action)
            .bind(&r.params_json)
            .bind(r.warn_before_secs)
            .bind(&r.warn_command_template)
            .bind(&r.warn_via)
            .bind(&r.missed_policy)
            .bind(r.enabled)
            .bind(&r.disabled_reason)
            .bind(&r.run_as)
            .bind(&r.next_run_at)
            .bind(&r.warned_for)
            .bind(&r.updated_at)
            .execute(p)
            .await?
            .rows_affected());
        Ok(affected > 0)
    }

    async fn delete(&self, id: &str) -> Result<bool, DbError> {
        let affected = on_writer!(&self.db, |p| sqlx::query(sql::DELETE)
            .bind(id)
            .execute(p)
            .await?
            .rows_affected());
        Ok(affected > 0)
    }

    async fn active(&self) -> Result<Vec<ServerScheduleRow>, DbError> {
        Ok(read!(&self.db, |p| sqlx::query_as(sql::ACTIVE)
            .fetch_all(p)
            .await?))
    }

    async fn mark_run(
        &self,
        id: &str,
        last_run_at: &str,
        next_run_at: Option<&str>,
        outcome: &str,
    ) -> Result<(), DbError> {
        on_writer!(&self.db, |p| sqlx::query(sql::MARK_RUN)
            .bind(id)
            .bind(last_run_at)
            .bind(next_run_at)
            .bind(outcome)
            .execute(p)
            .await?
            .rows_affected());
        Ok(())
    }

    async fn set_warned(&self, id: &str, warned_for: &str) -> Result<(), DbError> {
        on_writer!(&self.db, |p| sqlx::query(sql::SET_WARNED)
            .bind(id)
            .bind(warned_for)
            .execute(p)
            .await?
            .rows_affected());
        Ok(())
    }

    async fn set_outcome(&self, id: &str, outcome: &str) -> Result<(), DbError> {
        on_writer!(&self.db, |p| sqlx::query(sql::SET_OUTCOME)
            .bind(id)
            .bind(outcome)
            .execute(p)
            .await?
            .rows_affected());
        Ok(())
    }

    async fn disable(&self, id: &str, reason: &str, at: &str) -> Result<(), DbError> {
        on_writer!(&self.db, |p| sqlx::query(sql::DISABLE)
            .bind(id)
            .bind(reason)
            .bind(at)
            .execute(p)
            .await?
            .rows_affected());
        Ok(())
    }

    async fn insert_run(&self, r: &ServerScheduleRunRow) -> Result<(), DbError> {
        on_writer!(&self.db, |p| sqlx::query(sql::INSERT_RUN)
            .bind(&r.id)
            .bind(&r.schedule_id)
            .bind(&r.server_id)
            .bind(&r.scheduled_for)
            .bind(&r.started_at)
            .bind(&r.finished_at)
            .bind(&r.outcome)
            .bind(&r.message)
            .bind(&r.command_id)
            .execute(p)
            .await?
            .rows_affected());
        Ok(())
    }

    async fn attach_command(
        &self,
        id: &str,
        command_id: &str,
        message: &str,
    ) -> Result<(), DbError> {
        on_writer!(&self.db, |p| sqlx::query(sql::ATTACH_COMMAND)
            .bind(id)
            .bind(command_id)
            .bind(message)
            .execute(p)
            .await?
            .rows_affected());
        Ok(())
    }

    async fn finish_run(
        &self,
        id: &str,
        outcome: &str,
        message: &str,
        at: &str,
    ) -> Result<bool, DbError> {
        let affected = on_writer!(&self.db, |p| sqlx::query(sql::FINISH_RUN)
            .bind(id)
            .bind(outcome)
            .bind(message)
            .bind(at)
            .execute(p)
            .await?
            .rows_affected());
        Ok(affected > 0)
    }

    async fn runs(
        &self,
        schedule_id: &str,
        limit: i64,
    ) -> Result<Vec<ServerScheduleRunRow>, DbError> {
        Ok(read!(&self.db, |p| sqlx::query_as(sql::RUNS)
            .bind(schedule_id)
            .bind(limit)
            .fetch_all(p)
            .await?))
    }

    async fn running(&self) -> Result<Vec<ServerScheduleRunRow>, DbError> {
        Ok(read!(&self.db, |p| sqlx::query_as(sql::RUNNING)
            .fetch_all(p)
            .await?))
    }

    async fn running_for_server(
        &self,
        server_id: &str,
    ) -> Result<Vec<ServerScheduleRunRow>, DbError> {
        Ok(read!(&self.db, |p| sqlx::query_as(sql::RUNNING_FOR_SERVER)
            .bind(server_id)
            .fetch_all(p)
            .await?))
    }

    async fn prune_runs(&self, schedule_id: &str, keep: i64) -> Result<u64, DbError> {
        Ok(on_writer!(&self.db, |p| sqlx::query(sql::PRUNE_RUNS)
            .bind(schedule_id)
            .bind(keep)
            .execute(p)
            .await?
            .rows_affected()))
    }
}
