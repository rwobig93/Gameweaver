//! Runs registered jobs on their schedules and on demand.
//!
//! One task per job waits for the next due time and runs the job. Two runs of one job never
//! overlap: a process-local guard rejects a second start, and a database lease rejects a start
//! while another server instance runs the job. Every run is recorded.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use gw_db::repo::job_runs::{JobRunRow, JobSettingRow, SqlJobRunRepo, outcome, trigger};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde::Serialize;
use tokio::sync::{Notify, OwnedMutexGuard};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use super::clock::{Clock, SystemClock, stamp, until};
use super::registry::{self, JobDeps};
use super::schedule::{JITTER_FRACTION, Schedule};
use super::store::JobStore;
use super::{Job, JobContext, JobError};

/// Margin added to a job's time limit when taking its lease.
const LEASE_MARGIN: Duration = Duration::from_secs(30);
/// Longest single sleep, so a changed system clock is noticed.
const MAX_SLEEP: Duration = Duration::from_secs(60);
/// Longest stored run message.
const MAX_MESSAGE: usize = 500;

/// Tuning of a [`JobScheduler`].
#[derive(Debug, Clone, Copy)]
pub struct SchedulerOptions {
    /// Share of an interval added as random delay; capped at 10 %.
    pub jitter_fraction: f64,
    /// How often a disabled job checks whether it was enabled by another instance.
    pub settings_poll: Duration,
}

impl Default for SchedulerOptions {
    fn default() -> Self {
        Self {
            jitter_fraction: JITTER_FRACTION,
            settings_poll: Duration::from_secs(30),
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

/// The last run of a job, as shown to operators.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct RunView {
    /// Run id.
    pub id: String,
    /// Start time.
    pub started_at: String,
    /// End time; null while running.
    #[schema(required = true)]
    pub finished_at: Option<String>,
    /// `running`, `success`, `failed`, `timeout`, `cancelled` or `interrupted`.
    pub outcome: String,
    /// Result or error summary.
    pub message: String,
    /// `schedule` or `manual`.
    pub trigger: String,
}

impl From<JobRunRow> for RunView {
    fn from(row: JobRunRow) -> Self {
        Self {
            id: row.id,
            started_at: row.started_at,
            finished_at: row.finished_at,
            outcome: row.outcome,
            message: row.message,
            trigger: row.trigger_kind,
        }
    }
}

/// A job's state for the admin API.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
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

#[derive(Debug, Default)]
struct Live {
    next_run: Option<Timestamp>,
    running: bool,
}

struct Entry {
    job: Arc<dyn Job>,
    guard: Arc<tokio::sync::Mutex<()>>,
    wake: Notify,
    live: Mutex<Live>,
}

impl Entry {
    fn live(&self) -> std::sync::MutexGuard<'_, Live> {
        self.live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

struct Effective {
    enabled: bool,
    schedule: Schedule,
    overridden: bool,
}

/// A run that has been recorded and holds the job's guard and lease.
struct Active {
    run_id: String,
    _guard: OwnedMutexGuard<()>,
}

enum Wait {
    Reached,
    Woken,
    Cancelled,
}

struct Shared {
    entries: Vec<Arc<Entry>>,
    store: Arc<dyn JobStore>,
    clock: Arc<dyn Clock>,
    tz: TimeZone,
    shutdown: CancellationToken,
    options: SchedulerOptions,
    holder: String,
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
    /// A scheduler for `jobs` that stops when `shutdown` is cancelled. Override and daily
    /// schedules typed by operators use `tz`.
    pub fn new(
        jobs: Vec<Arc<dyn Job>>,
        store: Arc<dyn JobStore>,
        clock: Arc<dyn Clock>,
        tz: TimeZone,
        shutdown: CancellationToken,
        options: SchedulerOptions,
    ) -> Self {
        let entries = jobs
            .into_iter()
            .map(|job| {
                Arc::new(Entry {
                    job,
                    guard: Arc::new(tokio::sync::Mutex::new(())),
                    wake: Notify::new(),
                    live: Mutex::new(Live::default()),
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
                options,
                holder: gw_db::new_id(),
                tracker: TaskTracker::new(),
                paused: std::sync::atomic::AtomicBool::new(false),
            }),
        }
    }

    /// The scheduler of the server's registered jobs over the database in `deps`.
    pub fn production(deps: &JobDeps, shutdown: CancellationToken) -> Result<Self, JobError> {
        let jobs = registry::build(deps)?;
        Ok(Self::new(
            jobs,
            Arc::new(SqlJobRunRepo::new(deps.db.clone())),
            Arc::new(SystemClock),
            deps.tz.clone(),
            shutdown,
            SchedulerOptions::default(),
        ))
    }

    /// Mark runs a stopped process left behind and start one task per job.
    pub async fn start(&self) {
        let shared = &self.shared;
        match shared
            .store
            .interrupt_orphans(&stamp(shared.clock.now()))
            .await
        {
            Ok(0) => {}
            Ok(count) => tracing::warn!(
                count,
                "job runs left running by a stopped server marked interrupted"
            ),
            Err(error) => tracing::warn!(%error, "cannot mark interrupted job runs"),
        }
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
        let shared = &self.shared;
        let entry = shared.entry(name)?;
        if shared.shutdown.is_cancelled() {
            return Err(JobError::Invalid("the server is shutting down".into()));
        }
        let active = shared.begin(&entry, trigger::MANUAL).await?;
        let run_id = active.run_id.clone();
        shared.tracker.spawn({
            let shared = Arc::clone(shared);
            async move { shared.run_active(&entry, active).await }
        });
        Ok(run_id)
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
            let live = entry.live();
            (live.next_run, live.running)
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
            last_run: last_run.map(RunView::from),
        })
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
                () = self.shutdown.cancelled() => return Wait::Cancelled,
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
                    if matches!(self.pause(&entry).await, Wait::Cancelled) {
                        break;
                    }
                    continue;
                }
            };
            if !effective.enabled {
                entry.live().next_run = None;
                if matches!(self.pause(&entry).await, Wait::Cancelled) {
                    break;
                }
                continue;
            }
            let now = self.clock.now();
            let Some(base) = effective.schedule.next_after(now) else {
                tracing::warn!(job = name, "the schedule has no next run");
                entry.live().next_run = None;
                if matches!(self.pause(&entry).await, Wait::Cancelled) {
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
            entry.live().next_run = Some(due);
            match self.wait_until(&entry, due).await {
                Wait::Cancelled => break,
                Wait::Woken => continue,
                Wait::Reached => {}
            }
            self.run_scheduled(&entry).await;
        }
        entry.live().next_run = None;
    }

    async fn run_scheduled(self: &Arc<Self>, entry: &Arc<Entry>) {
        let name = entry.job.name();
        entry.live().next_run = None;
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
        match self.begin(entry, trigger::SCHEDULE).await {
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

    /// Take the guard and lease and record the start of a run.
    async fn begin(&self, entry: &Arc<Entry>, trigger_kind: &str) -> Result<Active, JobError> {
        let name = entry.job.name();
        let guard = Arc::clone(&entry.guard)
            .try_lock_owned()
            .map_err(|_| JobError::AlreadyRunning)?;
        let now = self.clock.now();
        let lease_end = jiff::SignedDuration::try_from(entry.job.timeout() + LEASE_MARGIN)
            .ok()
            .and_then(|d| now.checked_add(d).ok())
            .unwrap_or(now);
        if !self
            .store
            .acquire_lease(name, &self.holder, &stamp(now), &stamp(lease_end))
            .await?
        {
            return Err(JobError::AlreadyRunning);
        }
        let run = JobRunRow {
            id: gw_db::new_id(),
            job: name.to_owned(),
            started_at: stamp(now),
            finished_at: None,
            outcome: outcome::RUNNING.to_owned(),
            message: String::new(),
            trigger_kind: trigger_kind.to_owned(),
        };
        if let Err(error) = self.store.insert_run(&run).await {
            if let Err(release) = self.store.release_lease(name, &self.holder).await {
                tracing::warn!(job = name, error = %release, "cannot release the job lease");
            }
            return Err(error.into());
        }
        entry.live().running = true;
        Ok(Active {
            run_id: run.id,
            _guard: guard,
        })
    }

    /// Run the job to completion, a time limit or shutdown, and record the result.
    async fn run_active(self: &Arc<Self>, entry: &Arc<Entry>, active: Active) {
        let job = Arc::clone(&entry.job);
        let name = job.name();
        let cancel = self.shutdown.child_token();
        let ctx = JobContext {
            run_id: active.run_id.clone(),
            cancel: cancel.clone(),
            clock: Arc::clone(&self.clock),
        };
        // The job runs in its own task so a panic is a failed run, not a dead scheduler.
        let mut handle = self.tracker.spawn(async move { job.run(&ctx).await });
        let (result, message) = tokio::select! {
            () = self.shutdown.cancelled() => {
                handle.abort();
                (outcome::CANCELLED, "stopped by server shutdown".to_owned())
            }
            finished = tokio::time::timeout(entry.job.timeout(), &mut handle) => match finished {
                Ok(Ok(Ok(report))) => (outcome::SUCCESS, report.message),
                Ok(Ok(Err(error))) => (outcome::FAILED, format!("{error:#}")),
                Ok(Err(join)) if join.is_panic() => (outcome::FAILED, "the job panicked".to_owned()),
                Ok(Err(_)) => (outcome::CANCELLED, "the job was cancelled".to_owned()),
                Err(_) => {
                    handle.abort();
                    (outcome::TIMEOUT, "exceeded the time limit".to_owned())
                }
            },
        };
        cancel.cancel();
        let message = truncate(&message);
        if let Err(error) = self
            .store
            .finish_run(&active.run_id, &stamp(self.clock.now()), result, &message)
            .await
        {
            tracing::warn!(job = name, %error, "cannot record the job result");
        }
        if let Err(error) = self.store.release_lease(name, &self.holder).await {
            tracing::warn!(job = name, %error, "cannot release the job lease");
        }
        entry.live().running = false;
        tracing::debug!(job = name, outcome = result, "job run finished");
    }
}

fn truncate(text: &str) -> String {
    let flat: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    flat.chars().take(MAX_MESSAGE).collect()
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
            settings_poll: Duration::from_secs(30),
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
    async fn another_instance_holding_the_lease_blocks_the_run() {
        let probe = Arc::new(Probe::new(
            "leased",
            Schedule::Interval(Duration::from_secs(60)),
        ));
        let store = Arc::new(MemoryStore::default());
        store.leases.lock().unwrap().insert(
            "leased".into(),
            ("other".into(), "2027-03-13T01:00:00.000Z".into()),
        );
        let shutdown = CancellationToken::new();
        let sched = scheduler(&[Arc::clone(&probe)], Arc::clone(&store), shutdown.clone());
        sched.start().await;
        settle().await;
        assert!(matches!(
            sched.trigger("leased").await,
            Err(JobError::AlreadyRunning)
        ));
        advance(Duration::from_secs(300)).await;
        assert_eq!(probe.runs.load(Ordering::SeqCst), 0);
        // After the other holder's lease ends the job runs.
        advance_in(Duration::from_hours(1), Duration::from_secs(60)).await;
        assert!(probe.runs.load(Ordering::SeqCst) >= 1);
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
        advance(Duration::from_secs(11)).await;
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
        assert_eq!(store.runs.lock().unwrap()[0].outcome, outcome::CANCELLED);
        assert!(store.leases.lock().unwrap().is_empty());
        assert!(matches!(
            sched.trigger("busy").await,
            Err(JobError::Invalid(_))
        ));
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
