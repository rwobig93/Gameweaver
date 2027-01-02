//! Runs registered jobs on their schedules and on demand.
//!
//! One task per job waits for the next due time and runs the job. Two runs of one job never
//! overlap: a process-local guard rejects a second start until the run before is gone, and a
//! database lease rejects a start while another server process works on the job (see
//! [`super::lease`]). Every run is recorded, and a task of its own stores what the job reports.
//!
//! When the server stops, the jobs are asked to end and get a few seconds together, see
//! [`SchedulerOptions::shutdown_grace`].

use std::future::Future;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use futures_util::FutureExt;
use gw_db::repo::job_runs::{
    JobLeaseRow, JobRunQuery, JobRunRow, JobSettingRow, SqlJobRunRepo, outcome, trigger,
};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use tokio::sync::{Notify, OwnedMutexGuard, oneshot};
use tokio::task::{JoinError, JoinHandle};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use super::clock::{Clock, SystemClock, stamp, until};
use super::filter::TextFilter;
use super::lease::{Fenced, Lease, LeaseTimes, Lost, Mark, Watch};
use super::live::{Live, line_of};
use super::progress::{Progress, Reporter};
use super::registry::{self, JobDeps};
use super::schedule::{JITTER_FRACTION, Schedule};
use super::store::JobStore;
use super::view::{JobView, RunLog, RunView};
use super::{Audience, Job, JobContext, JobError, JobReport};
use crate::events::EventBus;

/// Longest single sleep, so a changed system clock is noticed.
const MAX_SLEEP: Duration = Duration::from_secs(60);
/// Longest wait for the database with the last progress of a run.
const LAST_WRITE: Duration = Duration::from_secs(10);
/// How often the end of a run is tried to be recorded, and the pause in between.
const RECORD_TRIES: u32 = 10;
const RECORD_PAUSE: Duration = Duration::from_secs(2);
/// Pause before a requested run is tried again while the job runs.
const REQUEST_PAUSE: Duration = Duration::from_secs(5);
/// Longest wait for the database with the end of a run, after the time the runs got to end at a
/// shutdown.
const SHUTDOWN_WRITES: Duration = Duration::from_secs(2);
/// The message of a run whose process is gone.
const SERVER_STOPPED: &str = "the server stopped during this run";

/// Tuning of a [`JobScheduler`].
#[derive(Debug, Clone, Copy)]
pub struct SchedulerOptions {
    /// Share of an interval added as random delay; capped at 10 %.
    pub jitter_fraction: f64,
    /// How often a disabled job checks whether it was enabled by another instance.
    pub settings_poll: Duration,
    /// The times of the lease a run holds.
    pub lease: LeaseTimes,
    /// How often runs and leases of stopped processes are looked for.
    pub sweep_every: Duration,
    /// Time a job gets to end by itself after it was canceled or ran too long.
    pub cancel_grace: Duration,
    /// Time all jobs together get to end by themselves when the server stops. With the writes after
    /// it, it has to fit in the shortest time something waits for the server: Windows gives a
    /// service 5 seconds when the system shuts down, Docker 10 and the systemd unit 30.
    pub shutdown_grace: Duration,
    /// Shortest time between two writes of the progress of a run.
    pub progress_every: Duration,
}

impl Default for SchedulerOptions {
    fn default() -> Self {
        Self {
            jitter_fraction: JITTER_FRACTION,
            settings_poll: Duration::from_secs(30),
            lease: LeaseTimes::default(),
            sweep_every: Duration::from_secs(15),
            cancel_grace: Duration::from_secs(10),
            shutdown_grace: Duration::from_secs(3),
            progress_every: Duration::from_secs(1),
        }
    }
}

/// A change to a job's operator settings; absent fields stay as they are.
#[derive(Debug, Clone, Default)]
pub struct JobPatch {
    /// Enable or disable the schedule.
    pub enabled: Option<bool>,
    /// What to do with the schedule override.
    pub schedule: ScheduleChange,
}

/// A change to the schedule override of a job.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ScheduleChange {
    /// Leave the override as it is.
    #[default]
    Keep,
    /// Remove the override so the job's own schedule applies.
    Restore,
    /// Replace the override with this schedule text.
    Replace(String),
}

#[derive(Debug, Default)]
struct State {
    next_run: Option<Timestamp>,
    run: Option<Running>,
    /// Somebody waits to start the job when it is free.
    requested: bool,
}

/// The run of a job in this process.
#[derive(Debug, Clone)]
struct Running {
    id: String,
    /// Fires when an operator cancels the run.
    stop: CancellationToken,
    /// The job is done; only the records of the run are left to write.
    ended: bool,
}

struct Entry {
    job: Arc<dyn Job>,
    guard: Arc<tokio::sync::Mutex<()>>,
    wake: Notify,
    state: Mutex<State>,
}

impl Entry {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Ask the run `id` to end; `false` when it does not work any more.
    fn cancel(&self, id: &str) -> bool {
        let state = self.state();
        let run = state.run.as_ref().filter(|run| run.id == id && !run.ended);
        run.inspect(|run| run.stop.cancel()).is_some()
    }

    /// Refuse to cancel the run from here on; whether somebody did before.
    fn end_work(&self) -> bool {
        let mut state = self.state();
        state.run.as_mut().is_some_and(|run| {
            run.ended = true;
            run.stop.is_cancelled()
        })
    }
}

struct Effective {
    enabled: bool,
    schedule: Schedule,
    overridden: bool,
}

/// A run that has been recorded and holds the job's guard and lease.
struct Active {
    run: JobRunRow,
    lease: Arc<Lease>,
    stop: CancellationToken,
    guard: OwnedMutexGuard<()>,
    input: serde_json::Value,
}

/// How the task of a job ended.
type Finished = Result<anyhow::Result<JobReport>, JoinError>;

/// The outcome and the message of a run.
type Ending = (&'static str, String);

enum Wait {
    Reached,
    Woken,
    Canceled,
}

struct Shared {
    entries: Vec<Arc<Entry>>,
    store: Arc<dyn JobStore>,
    clock: Arc<dyn Clock>,
    tz: TimeZone,
    shutdown: CancellationToken,
    /// When the time of the jobs to end is over, once the server stops.
    stop_by: OnceLock<Instant>,
    options: SchedulerOptions,
    holder: String,
    watch: Watch,
    filter: TextFilter,
    live: Live,
    tracker: TaskTracker,
    /// While set (server maintenance), scheduled runs are skipped.
    paused: std::sync::atomic::AtomicBool,
}

/// Runs jobs and serves their state. Cheap to share behind an `Arc`.
pub struct JobScheduler {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for JobScheduler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobScheduler")
            .field("jobs", &self.shared.entries.len())
            .finish_non_exhaustive()
    }
}

impl JobScheduler {
    /// A scheduler for `jobs` that stops when `shutdown` is canceled. Override and daily
    /// schedules typed by operators use `tz`.
    pub fn new(
        jobs: Vec<Arc<dyn Job>>,
        store: Arc<dyn JobStore>,
        clock: Arc<dyn Clock>,
        tz: TimeZone,
        shutdown: CancellationToken,
        options: SchedulerOptions,
    ) -> Self {
        let filter = TextFilter::default();
        Self::with_filter(jobs, store, clock, tz, shutdown, options, filter)
    }

    fn with_filter(
        jobs: Vec<Arc<dyn Job>>,
        store: Arc<dyn JobStore>,
        clock: Arc<dyn Clock>,
        tz: TimeZone,
        shutdown: CancellationToken,
        options: SchedulerOptions,
        filter: TextFilter,
    ) -> Self {
        debug_assert!(options.lease.free_after > options.lease.hold_for);
        let entries = jobs
            .into_iter()
            .map(|job| {
                Arc::new(Entry {
                    job,
                    guard: Arc::new(tokio::sync::Mutex::new(())),
                    wake: Notify::new(),
                    state: Mutex::default(),
                })
            })
            .collect();
        Self {
            shared: Arc::new(Shared {
                entries,
                store,
                clock,
                tz,
                shutdown,
                stop_by: OnceLock::new(),
                options,
                holder: gw_db::new_id(),
                watch: Watch::default(),
                filter,
                live: Live::default(),
                tracker: TaskTracker::new(),
                paused: std::sync::atomic::AtomicBool::new(false),
            }),
        }
    }

    /// The scheduler of the server's registered jobs over the database in `deps`.
    pub fn production(deps: &JobDeps, shutdown: CancellationToken) -> Result<Self, JobError> {
        let jobs = registry::build(deps)?;
        let scheduler = Self::with_filter(
            jobs,
            Arc::new(SqlJobRunRepo::new(deps.db.clone())),
            Arc::new(SystemClock),
            deps.tz.clone(),
            shutdown,
            SchedulerOptions {
                lease: LeaseTimes::of(&deps.db),
                ..SchedulerOptions::default()
            },
            TextFilter::new([deps.config.paths.data_dir.clone()]),
        );
        if let Some(bus) = &deps.events {
            scheduler.publish_to(Arc::clone(bus));
        }
        Ok(scheduler)
    }

    /// Tell the subscribers of `bus` about runs.
    pub fn publish_to(&self, bus: Arc<EventBus>) {
        self.shared.live.attach(bus);
    }

    /// Start one task per job and one that ends the runs of stopped processes.
    pub async fn start(&self) {
        let shared = &self.shared;
        shared.sweep().await;
        shared.tracker.spawn(Shared::sweep_loop(Arc::clone(shared)));
        for entry in &shared.entries {
            shared
                .tracker
                .spawn(Shared::run_loop(Arc::clone(shared), Arc::clone(entry)));
        }
    }

    /// Skip scheduled runs while `paused` (server maintenance); runs already going finish.
    pub fn set_paused(&self, paused: bool) {
        self.shared
            .paused
            .store(paused, std::sync::atomic::Ordering::SeqCst);
    }

    /// Wait for every job task and in-flight run to end. Call after the shutdown token fired.
    pub async fn join(&self) {
        self.shared.tracker.close();
        self.shared.tracker.wait().await;
    }

    /// Every job with its state.
    pub async fn list(&self) -> Result<Vec<JobView>, JobError> {
        let mut views = Vec::with_capacity(self.shared.entries.len());
        for entry in &self.shared.entries {
            views.push(self.shared.view(entry).await?);
        }
        Ok(views)
    }

    /// One job with its state.
    pub async fn get(&self, name: &str) -> Result<JobView, JobError> {
        let entry = self.shared.entry(name)?;
        self.shared.view(&entry).await
    }

    /// Start `name` now, regardless of its schedule or whether it is enabled; returns the run
    /// id. Fails with [`JobError::AlreadyRunning`] while a run is in progress.
    pub async fn trigger(&self, name: &str) -> Result<String, JobError> {
        self.start_manual(name, None, serde_json::Value::Null).await
    }

    /// Like [`Self::trigger`], for the account `account_id`.
    pub async fn trigger_by(
        &self,
        name: &str,
        account_id: Option<&str>,
    ) -> Result<String, JobError> {
        self.trigger_with(name, account_id, serde_json::Value::Null)
            .await
    }

    /// Like [`Self::trigger_by`], with what the run should do in [`JobContext::input`].
    pub async fn trigger_with(
        &self,
        name: &str,
        account_id: Option<&str>,
        input: serde_json::Value,
    ) -> Result<String, JobError> {
        self.start_manual(name, account_id.map(str::to_owned), input)
            .await
    }

    /// Start `name` soon, after the run that is going on if there is one, for the account
    /// `started_by`. Requests that come in before it starts lead to one run. Does nothing when an
    /// operator disabled the job.
    pub fn request(&self, name: &str, started_by: Option<&str>) {
        let Ok(entry) = self.shared.entry(name) else {
            return;
        };
        if std::mem::replace(&mut entry.state().requested, true) {
            return;
        }
        let this = Self {
            shared: Arc::clone(&self.shared),
        };
        let started_by = started_by.map(str::to_owned);
        self.shared.tracker.spawn(async move {
            while this.start_requested(&entry, started_by.clone()).await {
                tokio::select! {
                    biased;
                    () = this.shared.shutdown.cancelled() => return,
                    () = tokio::time::sleep(REQUEST_PAUSE) => {}
                }
            }
        });
    }

    /// Start a requested run; `true` when it has to be tried again because the job still runs.
    async fn start_requested(&self, entry: &Entry, started_by: Option<String>) -> bool {
        // Cleared first: a request from here on may be too late for the run that starts now.
        entry.state().requested = false;
        let name = entry.job.name();
        if !(self.shared.effective(entry).await).is_ok_and(|effective| effective.enabled) {
            return false;
        }
        match self
            .start_manual(name, started_by, serde_json::Value::Null)
            .await
        {
            // Another request that came in meanwhile has its own loop by now.
            Err(JobError::AlreadyRunning) => !std::mem::replace(&mut entry.state().requested, true),
            Err(error) => {
                tracing::debug!(job = name, %error, "cannot start a requested run");
                false
            }
            Ok(_) => false,
        }
    }

    async fn start_manual(
        &self,
        name: &str,
        started_by: Option<String>,
        input: serde_json::Value,
    ) -> Result<String, JobError> {
        let shared = Arc::clone(&self.shared);
        let entry = shared.entry(name)?;
        if shared.shutdown.is_cancelled() {
            return Err(JobError::Invalid("the server is shutting down".into()));
        }
        let (tell, started) = oneshot::channel();
        // A task of its own, so a caller that goes away leaves no run that nobody works on.
        self.shared.tracker.spawn(async move {
            match shared.begin(&entry, trigger::MANUAL, started_by).await {
                Ok(active) => {
                    let active = Active { input, ..active };
                    let _ = tell.send(Ok(active.run.id.clone()));
                    shared.run_active(&entry, active).await;
                }
                Err(error) => {
                    let _ = tell.send(Err(error));
                }
            }
        });
        started
            .await
            .unwrap_or_else(|_| Err(JobError::Invalid("the server is shutting down".into())))
    }

    /// Ask the run `id` to end; it is stopped when it does not within a short time.
    pub async fn cancel(&self, id: &str) -> Result<RunView, JobError> {
        let here = self.shared.entries.iter().find(|entry| {
            let state = entry.state();
            state.run.as_ref().is_some_and(|run| run.id == id)
        });
        let run = self.run(id).await?;
        match here {
            Some(entry) if entry.cancel(id) => Ok(run),
            None if run.outcome == outcome::RUNNING => Err(JobError::Elsewhere),
            _ => Err(JobError::NotRunning),
        }
    }

    /// Who may read the runs of `name`.
    pub fn audience(&self, name: &str) -> Result<Audience, JobError> {
        Ok(self.shared.entry(name)?.job.audience())
    }

    /// Who may read the run `id`; `None` when there is no such run.
    pub async fn audience_of(&self, id: &str) -> Result<Option<Audience>, JobError> {
        Ok(self
            .shared
            .store
            .get_run(id)
            .await?
            // The job of an old run may be gone.
            .map(|run| self.audience(&run.job).unwrap_or(Audience::Operators)))
    }

    /// The run `id`.
    pub async fn run(&self, id: &str) -> Result<RunView, JobError> {
        let run = self.shared.store.get_run(id).await?;
        run.map(|run| self.shared.run_view(run))
            .ok_or(JobError::NotFound)
    }

    /// A page of runs and how many there are in total.
    pub async fn runs(&self, query: &JobRunQuery) -> Result<(Vec<RunView>, u64), JobError> {
        self.shared.entry(&query.job)?;
        let (rows, total) = self.shared.store.find_runs(query).await?;
        let runs = rows.into_iter().map(|run| self.shared.run_view(run));
        Ok((runs.collect(), total))
    }

    /// Up to `limit` log lines of the run `id` after number `after`.
    pub async fn log(&self, id: &str, after: i64, limit: i64) -> Result<RunLog, JobError> {
        let rows = self.shared.store.log_lines(id, after, limit + 1).await?;
        let limit = usize::try_from(limit).unwrap_or_default();
        Ok(RunLog {
            more: rows.len() > limit,
            lines: rows.iter().take(limit).map(line_of).collect(),
        })
    }

    /// Change the operator settings of `name` and wake its task so they apply at once.
    pub async fn patch(&self, name: &str, patch: JobPatch) -> Result<JobView, JobError> {
        let shared = &self.shared;
        let entry = shared.entry(name)?;
        if patch.enabled.is_none() && patch.schedule == ScheduleChange::Keep {
            return Err(JobError::Invalid("set enabled, schedule or both".into()));
        }
        if let ScheduleChange::Replace(text) = &patch.schedule {
            Schedule::parse(text, &shared.tz)?;
        }
        let current = shared.store.get_setting(name).await?;
        let (enabled, schedule_override) =
            current.map_or((true, None), |s| (s.enabled, s.schedule_override));
        let setting = JobSettingRow {
            job: name.to_owned(),
            enabled: patch.enabled.unwrap_or(enabled),
            schedule_override: match patch.schedule {
                ScheduleChange::Keep => schedule_override,
                ScheduleChange::Restore => None,
                ScheduleChange::Replace(text) => Some(text.trim().to_owned()),
            },
            updated_at: stamp(shared.clock.now()),
        };
        shared.store.upsert_setting(&setting).await?;
        entry.wake.notify_one();
        shared.view(&entry).await
    }
}

impl Shared {
    fn entry(&self, name: &str) -> Result<Arc<Entry>, JobError> {
        self.entries
            .iter()
            .find(|e| e.job.name() == name)
            .cloned()
            .ok_or(JobError::NotFound)
    }

    async fn effective(&self, entry: &Entry) -> Result<Effective, JobError> {
        let default = entry.job.schedule();
        let setting = self.store.get_setting(entry.job.name()).await?;
        let Some(setting) = setting else {
            return Ok(Effective {
                enabled: true,
                schedule: default,
                overridden: false,
            });
        };
        let parsed = setting
            .schedule_override
            .as_deref()
            .map(|text| Schedule::parse(text, &self.tz));
        let (schedule, overridden) = match parsed {
            Some(Ok(schedule)) => (schedule, true),
            Some(Err(error)) => {
                tracing::warn!(job = entry.job.name(), %error, "ignoring an invalid schedule override");
                (default, false)
            }
            None => (default, false),
        };
        Ok(Effective {
            enabled: setting.enabled,
            schedule,
            overridden,
        })
    }

    async fn view(&self, entry: &Entry) -> Result<JobView, JobError> {
        let effective = self.effective(entry).await?;
        let last_run = self.store.last_run(entry.job.name()).await?;
        let (next_run, running) = {
            let state = entry.state();
            (state.next_run, state.run.is_some())
        };
        Ok(JobView {
            name: entry.job.name().to_owned(),
            description: entry.job.description().to_owned(),
            enabled: effective.enabled,
            schedule: effective.schedule.to_string(),
            default_schedule: entry.job.schedule().to_string(),
            overridden: effective.overridden,
            next_run: effective.enabled.then_some(next_run).flatten().map(stamp),
            running,
            last_run: last_run.map(|run| self.run_view(run)),
        })
    }

    fn run_view(&self, run: JobRunRow) -> RunView {
        RunView::of(run, &self.filter)
    }

    /// When the runs have to be over. Ask only when the server stops: the time starts with the
    /// first call, for all of them.
    fn stop_by(&self) -> Instant {
        *(self.stop_by).get_or_init(|| Instant::now() + self.options.shutdown_grace)
    }

    /// Wait until `due`, a wake-up or shutdown.
    async fn wait_until(&self, entry: &Entry, due: Timestamp) -> Wait {
        loop {
            let remaining = until(self.clock.now(), due);
            if remaining.is_zero() {
                return Wait::Reached;
            }
            tokio::select! {
                biased;
                () = self.shutdown.cancelled() => return Wait::Canceled,
                () = entry.wake.notified() => return Wait::Woken,
                () = tokio::time::sleep(remaining.min(MAX_SLEEP)) => {}
            }
        }
    }

    async fn pause(&self, entry: &Entry) -> Wait {
        let due = self
            .clock
            .now()
            .checked_add(
                jiff::SignedDuration::try_from(self.options.settings_poll)
                    .unwrap_or(jiff::SignedDuration::from_secs(30)),
            )
            .unwrap_or_else(|_| self.clock.now());
        self.wait_until(entry, due).await
    }

    async fn run_loop(self: Arc<Self>, entry: Arc<Entry>) {
        let name = entry.job.name();
        loop {
            if self.shutdown.is_cancelled() {
                break;
            }
            let effective = match self.effective(&entry).await {
                Ok(effective) => effective,
                Err(error) => {
                    tracing::warn!(job = name, %error, "cannot read job settings");
                    if matches!(self.pause(&entry).await, Wait::Canceled) {
                        break;
                    }
                    continue;
                }
            };
            if !effective.enabled {
                entry.state().next_run = None;
                if matches!(self.pause(&entry).await, Wait::Canceled) {
                    break;
                }
                continue;
            }
            let now = self.clock.now();
            let Some(base) = effective.schedule.next_after(now) else {
                if !matches!(effective.schedule, Schedule::OnDemand) {
                    tracing::warn!(job = name, "the schedule has no next run");
                }
                entry.state().next_run = None;
                if matches!(self.pause(&entry).await, Wait::Canceled) {
                    break;
                }
                continue;
            };
            let jitter = effective
                .schedule
                .jitter(self.options.jitter_fraction, random_unit());
            let due = jiff::SignedDuration::try_from(jitter)
                .ok()
                .and_then(|j| base.checked_add(j).ok())
                .unwrap_or(base);
            entry.state().next_run = Some(due);
            match self.wait_until(&entry, due).await {
                Wait::Canceled => break,
                Wait::Woken => continue,
                Wait::Reached => {}
            }
            self.run_scheduled(&entry).await;
        }
        entry.state().next_run = None;
    }

    async fn run_scheduled(self: &Arc<Self>, entry: &Arc<Entry>) {
        let name = entry.job.name();
        entry.state().next_run = None;
        if self.paused.load(std::sync::atomic::Ordering::SeqCst) {
            tracing::debug!(job = name, "scheduled run skipped during maintenance");
            return;
        }
        match self.effective(entry).await {
            Ok(effective) if !effective.enabled => return,
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(job = name, %error, "cannot read job settings");
                return;
            }
        }
        match self.begin(entry, trigger::SCHEDULE, None).await {
            Ok(active) => self.run_active(entry, active).await,
            Err(JobError::AlreadyRunning) => {
                tracing::debug!(
                    job = name,
                    "scheduled run skipped, the job is already running"
                );
            }
            Err(error) => tracing::warn!(job = name, %error, "cannot start the job"),
        }
    }

    /// Take the guard and the lease and record the start of a run.
    async fn begin(
        &self,
        entry: &Arc<Entry>,
        trigger_kind: &str,
        started_by: Option<String>,
    ) -> Result<Active, JobError> {
        let name = entry.job.name();
        let guard = Arc::clone(&entry.guard)
            .try_lock_owned()
            .map_err(|_| JobError::AlreadyRunning)?;
        let run = JobRunRow {
            id: gw_db::new_id(),
            job: name.to_owned(),
            started_at: stamp(self.clock.now()),
            outcome: outcome::RUNNING.to_owned(),
            trigger_kind: trigger_kind.to_owned(),
            started_by,
            counters: "{}".to_owned(),
            ..JobRunRow::default()
        };
        // The lease first: a run that is recorded as running always has one, and a run without
        // one is over.
        let mut mark = Mark::now(self.clock.as_ref());
        let mut claimed = self.store.claim_lease(name, &self.holder, &run.id).await?;
        if !claimed && self.drop_own_lease(name).await? {
            mark = Mark::now(self.clock.as_ref());
            claimed = self.store.claim_lease(name, &self.holder, &run.id).await?;
        }
        if !claimed {
            return Err(JobError::AlreadyRunning);
        }
        let stop = CancellationToken::new();
        entry.state().run = Some(Running {
            id: run.id.clone(),
            stop: stop.clone(),
            ended: false,
        });
        if let Err(error) = self.store.insert_run(&run).await {
            entry.state().run = None;
            self.release(&run).await;
            return Err(error.into());
        }
        self.live.changed(&run);
        let lease = Lease::new(
            name,
            &run.id,
            Arc::clone(&self.clock),
            self.options.lease,
            mark,
        );
        Ok(Active {
            run,
            lease: Arc::new(lease),
            stop,
            guard,
            input: serde_json::Value::Null,
        })
    }

    /// Remove a lease of this process on `job` that is left from a failed statement. The caller
    /// holds the guard of the job, so no run of this process uses it.
    async fn drop_own_lease(&self, job: &str) -> Result<bool, JobError> {
        let leases = self.store.leases().await?;
        let own = leases
            .iter()
            .find(|lease| lease.job == job && lease.holder == self.holder);
        Ok(match own {
            Some(lease) => self.store.remove_lease(lease).await?,
            None => false,
        })
    }

    async fn release(&self, run: &JobRunRow) {
        if let Err(error) = self.store.release_lease(&run.job, &run.id).await {
            tracing::warn!(job = run.job, %error, "cannot release the job lease");
        }
    }

    /// Run the job until it ends or has to, and record the result.
    async fn run_active(self: &Arc<Self>, entry: &Arc<Entry>, active: Active) {
        let Active {
            run,
            lease,
            stop,
            guard,
            input,
        } = active;
        let job = Arc::clone(&entry.job);
        let name = job.name();
        let cancel = self.shutdown.child_token();
        let progress = Progress::new(self.filter.clone(), Arc::clone(&self.clock));
        let ctx = JobContext {
            run_id: run.id.clone(),
            cancel: cancel.clone(),
            clock: Arc::clone(&self.clock),
            progress: progress.clone(),
            input,
        };
        let reporter = Arc::new(Reporter {
            run_id: run.id.clone(),
            job: run.job.clone(),
            progress: progress.clone(),
            store: Arc::clone(&self.store),
            live: self.live.clone(),
            every: self.options.progress_every,
        });
        let quiet = CancellationToken::new();
        let mut writer = self.tracker.spawn({
            let (reporter, quiet) = (Arc::clone(&reporter), quiet.clone());
            async move { reporter.run(&quiet).await }
        });
        // The job runs in its own task so a panic is a failed run, not a dead scheduler.
        let work = Fenced::new(async move { job.run(&ctx).await }, Arc::clone(&lease));
        let handle = self.tracker.spawn(work);
        let (result, message) = self.supervise(entry, &lease, &stop, &cancel, handle).await;
        let message = progress.clean(&message);

        let records = async {
            quiet.cancel();
            if tokio::time::timeout(LAST_WRITE, &mut writer).await.is_err() {
                writer.abort();
            }
            if progress.is_used() {
                match result {
                    outcome::SUCCESS => progress.info(&message),
                    outcome::CANCELED => progress.warn(&message),
                    _ => progress.error(&message),
                }
                if !matches!(
                    tokio::time::timeout(LAST_WRITE, reporter.flush()).await,
                    Ok(true)
                ) {
                    tracing::warn!(job = name, "cannot store the last progress of a job");
                }
            }
            self.record(&run, result, &message).await;
            self.release(&run).await;
        };
        // What is not written in time, the next start of the server finds and marks interrupted.
        if self.before_exit(records).await.is_none() {
            writer.abort();
            tracing::warn!(
                job = name,
                "the server stops before the end of a run is recorded"
            );
        }
        entry.state().run = None;
        drop(guard);
        match self.before_exit(self.store.get_run(&run.id)).await {
            Some(Ok(Some(run))) => self.live.changed(&run),
            Some(Ok(None)) | None => {}
            Some(Err(error)) => {
                tracing::debug!(job = name, %error, "cannot read a finished run");
            }
        }
        tracing::debug!(job = name, outcome = result, "job run finished");
    }

    /// Do `work`; `None` when the server stops and cannot wait for it any longer.
    async fn before_exit<T>(&self, work: impl Future<Output = T>) -> Option<T> {
        tokio::select! {
            biased;
            done = work => Some(done),
            () = async {
                self.shutdown.cancelled().await;
                tokio::time::sleep_until(self.stop_by() + SHUTDOWN_WRITES).await;
            } => None,
        }
    }

    /// Wait for the end of the job and see to it that there is one. Returns only when the task
    /// of the job is gone, and keeps the lease until then if it can. The run cannot be canceled
    /// any more then, and a cancel before that shows in how it ended.
    async fn supervise(
        &self,
        entry: &Entry,
        lease: &Lease,
        stop: &CancellationToken,
        cancel: &CancellationToken,
        mut handle: JoinHandle<anyhow::Result<JobReport>>,
    ) -> Ending {
        // Fused, because the loss of the lease is looked at again after the job was stopped.
        let lost = lease.keep(self.store.as_ref()).fuse();
        tokio::pin!(lost);
        let limit = tokio::time::sleep(entry.job.timeout());
        tokio::pin!(limit);
        let by_operator = || (outcome::CANCELED, "canceled by an operator".to_owned());
        let mut stopping: Option<(Ending, Instant)> = None;
        let mut exiting = false;
        let ending = loop {
            let asked = stopping.is_some();
            let end_of_grace = stopping.as_ref().map(|(_, end)| *end);
            let reason = tokio::select! {
                biased;
                finished = &mut handle => {
                    let canceled = entry.end_work();
                    let stopped = stopping.map(|(ending, _)| ending);
                    return ending_of(finished, stopped.or_else(|| canceled.then(by_operator)));
                }
                // The job has heard of it already, its token is a child of this one.
                () = self.shutdown.cancelled(), if !exiting => {
                    exiting = true;
                    let (ending, end) = stopping.take().unwrap_or_else(|| {
                        let why = "stopped by server shutdown".to_owned();
                        ((outcome::CANCELED, why), self.stop_by())
                    });
                    stopping = Some((ending, end.min(self.stop_by())));
                    continue;
                }
                why = &mut lost => break (outcome::CANCELED, match why {
                    Lost::Taken => "stopped: another server process took the job over",
                    Lost::Unconfirmed => "stopped: the database did not answer in time",
                }.to_owned()),
                () = stop.cancelled(), if !asked => by_operator(),
                () = &mut limit, if !asked => {
                    (outcome::TIMEOUT, "exceeded the time limit".to_owned())
                }
                () = sleep_until(end_of_grace), if asked => {
                    match stopping.take() {
                        Some((ending, _)) => break ending,
                        None => continue,
                    }
                }
            };
            cancel.cancel();
            stopping = Some((reason, Instant::now() + self.options.cancel_grace));
        };
        cancel.cancel();
        handle.abort();
        let finished = loop {
            tokio::select! {
                biased;
                finished = &mut handle => break finished,
                _ = &mut lost => {}
            }
        };
        entry.end_work();
        ending_of(finished, Some(ending))
    }

    /// Record how a run ended. Tried for a while, because the run counts as running until then.
    async fn record(&self, run: &JobRunRow, result: &str, message: &str) {
        let finished_at = stamp(self.clock.now());
        for attempt in 1..=RECORD_TRIES {
            let recorded = self
                .store
                .finish_run(&run.id, &finished_at, result, message)
                .await;
            match recorded {
                Ok(true) => return,
                Ok(false) => {
                    tracing::debug!(job = run.job, "the run was ended by another process");
                    return;
                }
                Err(error) => {
                    tracing::warn!(job = run.job, %error, "cannot record the job result");
                }
            }
            if attempt == RECORD_TRIES || self.shutdown.is_cancelled() {
                return;
            }
            tokio::time::sleep(RECORD_PAUSE).await;
        }
    }

    async fn sweep_loop(self: Arc<Self>) {
        loop {
            tokio::select! {
                biased;
                () = self.shutdown.cancelled() => return,
                () = tokio::time::sleep(self.options.sweep_every) => self.sweep().await,
            }
        }
    }

    /// Remove the leases of stopped processes and mark their runs interrupted.
    async fn sweep(&self) {
        if let Err(error) = self.try_sweep().await {
            tracing::warn!(%error, "cannot look for interrupted job runs");
        }
    }

    async fn try_sweep(&self) -> Result<(), JobError> {
        let asked = Instant::now();
        let leases = self.store.leases().await?;
        self.watch.retain(&leases);
        for lease in leases {
            self.sweep_lease(&lease, asked).await?;
        }
        for run in self.store.running_without_lease().await? {
            let ours = self.entries.iter().any(|entry| {
                let state = entry.state();
                state.run.as_ref().is_some_and(|active| active.id == run.id)
            });
            let at = stamp(self.clock.now());
            if ours || !self.store.interrupt(&run.id, &at, SERVER_STOPPED).await? {
                continue;
            }
            tracing::warn!(
                job = run.job,
                run = run.id,
                "a run of a stopped server is marked interrupted"
            );
            if let Some(run) = self.store.get_run(&run.id).await? {
                self.live.changed(&run);
            }
        }
        Ok(())
    }

    async fn sweep_lease(&self, lease: &JobLeaseRow, asked: Instant) -> Result<(), JobError> {
        if lease.holder == self.holder {
            // A run that is going on holds the guard.
            if let Ok(entry) = self.entry(&lease.job)
                && let Ok(_guard) = entry.guard.try_lock()
            {
                self.store.remove_lease(lease).await?;
            }
            return Ok(());
        }
        let dead = self
            .watch
            .is_dead(lease, asked, self.options.lease.free_after);
        if dead && self.store.remove_lease(lease).await? {
            tracing::warn!(
                job = lease.job,
                "removed the job lease of a server that stopped"
            );
        }
        Ok(())
    }
}

/// How a run ended whose task is `finished`. `stopped` is the reason it was asked or made to end.
fn ending_of(finished: Finished, stopped: Option<Ending>) -> Ending {
    match (finished, stopped) {
        (Ok(Ok(report)), None) => (outcome::SUCCESS, report.message),
        (Ok(Ok(report)), Some((result, why))) if !report.message.is_empty() => {
            (result, format!("{why}; {}", report.message))
        }
        (Ok(Err(error)), None) => (outcome::FAILED, format!("{error:#}")),
        (Ok(Err(error)), Some((result, why))) => (result, format!("{why}; {error:#}")),
        (Err(join), _) if join.is_panic() => (outcome::FAILED, "the job panicked".to_owned()),
        (Err(_), None) => (outcome::CANCELED, "the job was canceled".to_owned()),
        (_, Some(ending)) => ending,
    }
}

async fn sleep_until(end: Option<Instant>) {
    match end {
        Some(end) => tokio::time::sleep_until(end).await,
        None => std::future::pending().await,
    }
}

/// A random value in `[0, 1]`; the midpoint if the system generator fails, since jitter is
/// only a courtesy to the database.
fn random_unit() -> f64 {
    let mut bytes = [0_u8; 4];
    if getrandom::fill(&mut bytes).is_err() {
        return 0.5;
    }
    f64::from(u32::from_le_bytes(bytes)) / f64::from(u32::MAX)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::super::clock::TokioClock;
    use super::super::store::memory::MemoryStore;
    use super::super::{JobFuture, JobReport};
    use super::*;

    const START: &str = "2027-03-13T00:00:00Z";

    struct Probe {
        name: &'static str,
        schedule: Schedule,
        runs: Arc<AtomicU32>,
        times: Arc<Mutex<Vec<Timestamp>>>,
        work: Duration,
        timeout: Duration,
        fail: bool,
    }

    impl Probe {
        fn new(name: &'static str, schedule: Schedule) -> Self {
            Self {
                name,
                schedule,
                runs: Arc::default(),
                times: Arc::default(),
                work: Duration::ZERO,
                timeout: Duration::from_secs(300),
                fail: false,
            }
        }
    }

    impl Job for Arc<Probe> {
        fn name(&self) -> &'static str {
            self.name
        }
        fn description(&self) -> &'static str {
            "probe"
        }
        fn schedule(&self) -> Schedule {
            self.schedule.clone()
        }
        fn timeout(&self) -> Duration {
            self.timeout
        }
        fn run<'a>(&'a self, ctx: &'a JobContext) -> JobFuture<'a> {
            Box::pin(async move {
                self.runs.fetch_add(1, Ordering::SeqCst);
                self.times.lock().unwrap().push(ctx.clock.now());
                tokio::time::sleep(self.work).await;
                if self.fail {
                    anyhow::bail!("boom");
                }
                Ok(JobReport::new("done"))
            })
        }
    }

    fn scheduler(
        jobs: &[Arc<Probe>],
        store: Arc<MemoryStore>,
        shutdown: CancellationToken,
    ) -> JobScheduler {
        let clock = Arc::new(TokioClock::starting_at(START.parse().unwrap()));
        let options = SchedulerOptions {
            jitter_fraction: 0.0,
            ..SchedulerOptions::default()
        };
        JobScheduler::new(
            jobs.iter()
                .map(|j| Arc::new(Arc::clone(j)) as Arc<dyn Job>)
                .collect(),
            store,
            clock,
            TimeZone::UTC,
            shutdown,
            options,
        )
    }

    async fn settle() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }

    /// Move time forward in small steps so every timer fires at its own instant.
    async fn advance_in(total: Duration, step: Duration) {
        let mut left = total;
        while !left.is_zero() {
            let now = left.min(step);
            tokio::time::advance(now).await;
            settle().await;
            left -= now;
        }
    }

    async fn advance(by: Duration) {
        advance_in(by, Duration::from_secs(5)).await;
    }

    #[tokio::test(start_paused = true)]
    async fn an_interval_job_runs_at_each_tick() {
        let probe = Arc::new(Probe::new(
            "tick",
            Schedule::Interval(Duration::from_secs(60)),
        ));
        let store = Arc::new(MemoryStore::default());
        let shutdown = CancellationToken::new();
        let sched = scheduler(&[Arc::clone(&probe)], Arc::clone(&store), shutdown.clone());
        sched.start().await;
        settle().await;
        assert_eq!(probe.runs.load(Ordering::SeqCst), 0);

        advance(Duration::from_secs(59)).await;
        assert_eq!(probe.runs.load(Ordering::SeqCst), 0);
        advance(Duration::from_secs(1)).await;
        assert_eq!(probe.runs.load(Ordering::SeqCst), 1);
        advance(Duration::from_secs(60)).await;
        assert_eq!(probe.runs.load(Ordering::SeqCst), 2);
        advance(Duration::from_secs(180)).await;
        assert_eq!(probe.runs.load(Ordering::SeqCst), 5);

        let start: Timestamp = START.parse().unwrap();
        let times = probe.times.lock().unwrap().clone();
        let offsets: Vec<i64> = times
            .iter()
            .map(|t| t.as_second() - start.as_second())
            .collect();
        assert_eq!(offsets, vec![60, 120, 180, 240, 300]);

        shutdown.cancel();
        sched.join().await;
        let runs = store.runs.lock().unwrap();
        assert_eq!(runs.len(), 5);
        assert!(
            runs.iter()
                .all(|r| r.outcome == outcome::SUCCESS && r.trigger_kind == trigger::SCHEDULE)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_daily_job_waits_for_its_time_of_day() {
        let schedule = Schedule::DailyAt(
            super::super::schedule::parse_daily_time("04:00").unwrap(),
            TimeZone::UTC,
        );
        let probe = Arc::new(Probe::new("daily", schedule));
        let shutdown = CancellationToken::new();
        let sched = scheduler(
            &[Arc::clone(&probe)],
            Arc::new(MemoryStore::default()),
            shutdown.clone(),
        );
        sched.start().await;
        settle().await;
        advance_in(Duration::from_secs(4 * 3600 - 1), Duration::from_secs(60)).await;
        assert_eq!(probe.runs.load(Ordering::SeqCst), 0);
        advance(Duration::from_secs(1)).await;
        assert_eq!(probe.runs.load(Ordering::SeqCst), 1);
        advance_in(Duration::from_hours(24), Duration::from_secs(60)).await;
        assert_eq!(probe.runs.load(Ordering::SeqCst), 2);
        shutdown.cancel();
        sched.join().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_second_concurrent_run_is_skipped() {
        let mut probe = Probe::new("slow", Schedule::Interval(Duration::from_secs(60)));
        probe.work = Duration::from_secs(200);
        let probe = Arc::new(probe);
        let store = Arc::new(MemoryStore::default());
        let shutdown = CancellationToken::new();
        let sched = scheduler(&[Arc::clone(&probe)], Arc::clone(&store), shutdown.clone());
        sched.start().await;
        settle().await;

        let first = sched.trigger("slow").await.unwrap();
        settle().await;
        assert!(matches!(
            sched.trigger("slow").await,
            Err(JobError::AlreadyRunning)
        ));
        assert!(sched.get("slow").await.unwrap().running);
        // The scheduled tick at +60 s finds the job busy and does not start a second run.
        advance(Duration::from_secs(100)).await;
        assert_eq!(probe.runs.load(Ordering::SeqCst), 1);
        advance(Duration::from_secs(100)).await;
        {
            let runs = store.runs.lock().unwrap();
            assert_eq!(runs.iter().filter(|r| r.id == first).count(), 1);
            assert_eq!(runs[0].outcome, outcome::SUCCESS);
            assert_eq!(runs[0].trigger_kind, trigger::MANUAL);
        }
        assert!(!sched.get("slow").await.unwrap().running);
        shutdown.cancel();
        sched.join().await;
    }

    #[tokio::test(start_paused = true)]
    async fn timeouts_and_failures_are_recorded() {
        let mut slow = Probe::new("slow", Schedule::Interval(Duration::from_secs(3600)));
        slow.work = Duration::from_secs(100);
        slow.timeout = Duration::from_secs(10);
        let mut failing = Probe::new("failing", Schedule::Interval(Duration::from_secs(3600)));
        failing.fail = true;
        let (slow, failing) = (Arc::new(slow), Arc::new(failing));
        let store = Arc::new(MemoryStore::default());
        let shutdown = CancellationToken::new();
        let sched = scheduler(
            &[Arc::clone(&slow), Arc::clone(&failing)],
            Arc::clone(&store),
            shutdown.clone(),
        );
        sched.start().await;
        settle().await;
        sched.trigger("slow").await.unwrap();
        sched.trigger("failing").await.unwrap();
        settle().await;
        // The slow job does not look at the request to end, so it is stopped after a while.
        advance(Duration::from_secs(22)).await;
        let view = sched.get("slow").await.unwrap();
        assert_eq!(view.last_run.unwrap().outcome, outcome::TIMEOUT);
        let view = sched.get("failing").await.unwrap();
        let last = view.last_run.unwrap();
        assert_eq!(
            (last.outcome.as_str(), last.message.as_str()),
            (outcome::FAILED, "boom")
        );
        shutdown.cancel();
        sched.join().await;
    }

    #[tokio::test(start_paused = true)]
    async fn disabling_and_overriding_apply_without_a_restart() {
        let probe = Arc::new(Probe::new(
            "tune",
            Schedule::Interval(Duration::from_secs(3600)),
        ));
        let store = Arc::new(MemoryStore::default());
        let shutdown = CancellationToken::new();
        let sched = scheduler(&[Arc::clone(&probe)], Arc::clone(&store), shutdown.clone());
        sched.start().await;
        settle().await;

        let view = sched
            .patch(
                "tune",
                JobPatch {
                    enabled: None,
                    schedule: ScheduleChange::Replace("every 30s".into()),
                },
            )
            .await
            .unwrap();
        assert!(
            view.overridden && view.schedule == "every 30s" && view.default_schedule == "every 1h"
        );
        settle().await;
        advance(Duration::from_secs(30)).await;
        assert_eq!(probe.runs.load(Ordering::SeqCst), 1);

        sched
            .patch(
                "tune",
                JobPatch {
                    enabled: Some(false),
                    schedule: ScheduleChange::Keep,
                },
            )
            .await
            .unwrap();
        settle().await;
        advance(Duration::from_secs(300)).await;
        assert_eq!(probe.runs.load(Ordering::SeqCst), 1);
        assert!(sched.get("tune").await.unwrap().next_run.is_none());

        let view = sched
            .patch(
                "tune",
                JobPatch {
                    enabled: Some(true),
                    schedule: ScheduleChange::Restore,
                },
            )
            .await
            .unwrap();
        assert!(!view.overridden && view.enabled);
        assert!(matches!(
            sched.patch("tune", JobPatch::default()).await,
            Err(JobError::Invalid(_))
        ));
        assert!(matches!(
            sched
                .patch(
                    "tune",
                    JobPatch {
                        enabled: None,
                        schedule: ScheduleChange::Replace("every 1s".into())
                    }
                )
                .await,
            Err(JobError::Invalid(_))
        ));
        assert!(matches!(
            sched.get("missing").await,
            Err(JobError::NotFound)
        ));
        shutdown.cancel();
        sched.join().await;
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_stops_a_running_job_and_records_it() {
        let mut probe = Probe::new("busy", Schedule::Interval(Duration::from_secs(3600)));
        probe.work = Duration::from_secs(1000);
        let probe = Arc::new(probe);
        let store = Arc::new(MemoryStore::default());
        let shutdown = CancellationToken::new();
        let sched = scheduler(&[Arc::clone(&probe)], Arc::clone(&store), shutdown.clone());
        sched.start().await;
        settle().await;
        sched.trigger("busy").await.unwrap();
        settle().await;
        shutdown.cancel();
        sched.join().await;
        assert_eq!(store.runs.lock().unwrap()[0].outcome, outcome::CANCELED);
        assert!(store.leases.lock().unwrap().is_empty());
        assert!(matches!(
            sched.trigger("busy").await,
            Err(JobError::Invalid(_))
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn jobs_that_ignore_a_shutdown_get_one_time_together() {
        let jobs = ["one", "two", "three"].map(|name| {
            let mut probe = Probe::new(name, Schedule::Interval(Duration::from_secs(3600)));
            probe.work = Duration::from_secs(1000);
            Arc::new(probe)
        });
        let store = Arc::new(MemoryStore::default());
        let shutdown = CancellationToken::new();
        let sched = scheduler(&jobs, Arc::clone(&store), shutdown.clone());
        sched.start().await;
        for job in &jobs {
            sched.trigger(job.name).await.unwrap();
        }
        settle().await;
        let stopped = Instant::now();
        shutdown.cancel();
        sched.join().await;
        assert_eq!(stopped.elapsed(), Duration::from_secs(3));
        let runs = store.runs.lock().unwrap();
        assert!(runs.iter().all(|run| run.outcome == outcome::CANCELED));
        assert_eq!(runs[0].message, "stopped by server shutdown");
    }

    #[test]
    fn registry_rejects_duplicate_and_malformed_names() {
        use super::super::registry::JobRegistry;
        let mut registry = JobRegistry::new();
        registry.add(Arc::new(Probe::new(
            "a.b",
            Schedule::Interval(Duration::from_secs(60)),
        )));
        registry.add(Arc::new(Probe::new(
            "a.b",
            Schedule::Interval(Duration::from_secs(60)),
        )));
        assert!(registry.into_jobs().is_err());
        let mut registry = JobRegistry::new();
        registry.add(Arc::new(Probe::new(
            "Bad Name",
            Schedule::Interval(Duration::from_secs(60)),
        )));
        assert!(registry.into_jobs().is_err());
    }
}
