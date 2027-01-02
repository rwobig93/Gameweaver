//! Jobs and their runs as the API shows them.

use std::collections::BTreeMap;

use gw_db::repo::job_runs::JobRunRow;
use gw_protocol::browser::JobLogLine;
use serde::Serialize;
use utoipa::ToSchema;

use super::filter::TextFilter;
use super::live::{counters_of, unsigned};
use super::progress::MAX_LINE;

/// The account that started a run.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct RunStarter {
    /// Account id.
    pub id: String,
    /// Username; null when the account is gone.
    #[schema(required = true)]
    pub name: Option<String>,
}

/// A run of a job: how it goes, or how it went.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct RunView {
    /// Run id.
    pub id: String,
    /// Job name.
    pub job: String,
    /// Start time.
    pub started_at: String,
    /// End time; null while running.
    #[schema(required = true)]
    pub finished_at: Option<String>,
    /// `running`, `success`, `failed`, `timeout`, `canceled` or `interrupted`.
    pub outcome: String,
    /// Result or error summary; what the job does now while it runs.
    pub message: String,
    /// `schedule` or `manual`.
    pub trigger: String,
    /// Who started a `manual` run; null when the server did it by itself.
    #[schema(required = true)]
    pub started_by: Option<RunStarter>,
    /// What the run is or was last busy with; empty when the job reports no stages.
    pub stage: String,
    /// Items of the stage that are done.
    pub done: u64,
    /// Items of the stage; null when the job does not know.
    #[schema(required = true)]
    pub total: Option<u64>,
    /// Counts the job reports, by name.
    pub counters: BTreeMap<String, u64>,
    /// Number of the last log line; 0 when the run has no log.
    pub log_lines: u64,
    /// Lines that were left out of the middle of the log.
    pub log_dropped: u64,
    /// When the job last reported something.
    #[schema(required = true)]
    pub progress_at: Option<String>,
}

impl RunView {
    /// `row` as it is shown. Its message goes through `filter` here too, because versions before
    /// 0.5.0 stored it as it was. The row keeps it: jobs read what they wrote themselves.
    pub(super) fn of(row: JobRunRow, filter: &TextFilter) -> Self {
        let counters = counters_of(&row);
        Self {
            id: row.id,
            job: row.job,
            started_at: row.started_at,
            finished_at: row.finished_at,
            outcome: row.outcome,
            message: filter.clean(&row.message, MAX_LINE),
            trigger: row.trigger_kind,
            started_by: row.started_by.map(|id| RunStarter {
                id,
                name: row.started_by_name,
            }),
            stage: row.stage,
            done: unsigned(row.done),
            total: row.total.map(unsigned),
            counters,
            log_lines: unsigned(row.log_lines),
            log_dropped: unsigned(row.log_dropped),
            progress_at: row.progress_at,
        }
    }
}

/// A part of the log of a run.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct RunLog {
    /// Lines after the requested number, oldest first. A gap in their numbers means that lines
    /// were left out.
    pub lines: Vec<JobLogLine>,
    /// More lines follow; ask again with the number of the last one.
    pub more: bool,
}

/// A job's state for the admin API.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct JobView {
    /// Job name.
    pub name: String,
    /// What the job does.
    pub description: String,
    /// Whether the schedule runs the job.
    pub enabled: bool,
    /// The schedule in effect.
    pub schedule: String,
    /// The schedule the job ships with.
    pub default_schedule: String,
    /// An operator override is in effect.
    pub overridden: bool,
    /// The next scheduled run on this server instance.
    #[schema(required = true)]
    pub next_run: Option<String>,
    /// A run is in progress on this server instance.
    pub running: bool,
    /// The most recent run.
    #[schema(required = true)]
    pub last_run: Option<RunView>,
}
