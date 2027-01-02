//! Background jobs: periodic, daily and cron-style work run inside the server.
//!
//! A feature implements [`Job`] and adds one line to [`registry::register`]. The
//! [`JobScheduler`] runs each job on its schedule, never two runs of one job at once (in this
//! process or, through a database lease, across server instances, see `lease`), records every
//! run and lets operators with `jobs.manage` list, trigger, cancel, enable and reschedule jobs
//! through the API. A job tells how far it is through [`Progress`].

pub mod builtin;
pub mod clock;
pub mod exclusive;
pub mod filter;
mod lease;
mod live;
pub mod progress;
pub mod registry;
pub mod schedule;
pub mod scheduler;
pub mod store;
#[cfg(test)]
mod tests;
pub mod view;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

pub use clock::{Clock, SystemClock, TokioClock};
pub use exclusive::Exclusive;
pub use filter::TextFilter;
pub use lease::LeaseTimes;
pub use progress::Progress;
pub use registry::{JobDeps, JobRegistry};
pub use schedule::{Schedule, ScheduleError};
pub use scheduler::{JobPatch, JobScheduler, ScheduleChange, SchedulerOptions};
pub use store::JobStore;
pub use view::{JobView, RunLog, RunView};

use crate::rbac::{Authz, Verb};

/// Time a job may run unless it overrides [`Job::timeout`].
pub const DEFAULT_JOB_TIMEOUT: Duration = Duration::from_mins(5);

/// Future returned by [`Job::run`].
pub type JobFuture<'a> = Pin<Box<dyn Future<Output = anyhow::Result<JobReport>> + Send + 'a>>;

/// What a finished run reports; stored with the run and shown to operators.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobReport {
    /// Short summary without secrets, for example `3 sessions removed`.
    pub message: String,
}

impl JobReport {
    /// A report with `message`.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

/// What a running job can use besides what it captured when it was built.
#[derive(Debug, Clone)]
pub struct JobContext {
    /// Id of this run.
    pub run_id: String,
    /// Fires when the run should end: on server shutdown, past its time limit or when an operator
    /// cancels it. A job that stops by itself soon after can still report what it did.
    pub cancel: CancellationToken,
    /// The scheduler's clock.
    pub clock: Arc<dyn Clock>,
    /// Where the job tells how far it is.
    pub progress: Progress,
    /// What the caller of [`JobScheduler::trigger_with`] asked for; null for every other run.
    pub input: serde_json::Value,
}

/// Who may read the runs of a job besides holders of `jobs.manage`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Audience {
    /// Nobody else.
    Operators,
    /// Holders of `game.manage`, for the jobs that keep the game catalog.
    GameManagers,
}

impl Audience {
    /// Whether `authz` may read the runs of a job with this audience.
    pub fn includes(self, authz: &Authz) -> bool {
        authz.authorize(Verb::JobsManage, None).is_ok()
            || (self == Self::GameManagers && authz.authorize(Verb::GameManage, None).is_ok())
    }
}

/// A unit of background work.
pub trait Job: Send + Sync {
    /// Stable dotted name such as `sessions.cleanup`: lowercase letters, digits, `.`, `_`, `-`.
    fn name(&self) -> &'static str;
    /// One line for operators.
    fn description(&self) -> &'static str;
    /// The default schedule; an operator override replaces it.
    fn schedule(&self) -> Schedule;
    /// Longest a run may take before it is stopped and recorded as timed out.
    fn timeout(&self) -> Duration {
        DEFAULT_JOB_TIMEOUT
    }
    /// Who may read its runs.
    fn audience(&self) -> Audience {
        Audience::Operators
    }
    /// Do the work. Runs are never concurrent for one job.
    fn run<'a>(&'a self, ctx: &'a JobContext) -> JobFuture<'a>;
}

/// Failure of a scheduler operation.
#[derive(Debug, thiserror::Error)]
pub enum JobError {
    /// No job has that name.
    #[error("no such job")]
    NotFound,
    /// The job is running already, here or on another server instance.
    #[error("the job is already running")]
    AlreadyRunning,
    /// The run has ended.
    #[error("the run has ended already")]
    NotRunning,
    /// The run belongs to another server process.
    #[error(
        "another server process works on this run. If that process stopped, the run ends by itself in about a minute"
    )]
    Elsewhere,
    /// The request is invalid.
    #[error("{0}")]
    Invalid(String),
    /// Two jobs share a name, or a name is malformed.
    #[error("invalid job registry: {0}")]
    Registry(String),
    /// The database failed.
    #[error(transparent)]
    Store(#[from] gw_db::DbError),
}

impl From<ScheduleError> for JobError {
    fn from(error: ScheduleError) -> Self {
        Self::Invalid(error.0)
    }
}

/// Build the scheduler for the server's registered jobs, attach it to `state` and start it.
/// Call [`JobScheduler::join`] after the shutdown token fired and before closing the database.
pub async fn start(
    state: crate::app::AppState,
) -> Result<(crate::app::AppState, Arc<JobScheduler>), JobError> {
    let db = state
        .db
        .clone()
        .ok_or_else(|| JobError::Registry("no database is attached".into()))?;
    let deps = JobDeps::new(db, Arc::clone(&state.config), Arc::clone(&state.auth))?
        .with_woven(state.woven.clone())
        .with_settings(state.settings.clone())
        .with_events(Some(Arc::clone(&state.events)))
        .with_servers(state.servers().ok().cloned())
        .with_updates(state.updates.clone())
        .with_images(Some(Arc::clone(&state.game_images)))
        .with_catalog(Some(Arc::clone(&state.catalog)));
    let scheduler = Arc::new(JobScheduler::production(&deps, state.shutdown.clone())?);
    scheduler.start().await;
    state.game_images.attach_jobs(&scheduler);
    Ok((state.with_jobs(Arc::clone(&scheduler)), scheduler))
}
