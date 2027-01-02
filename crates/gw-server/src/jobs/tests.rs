//! What holds for a run from its start to its end: nobody else works on the job, it can be
//! canceled, its progress is stored in moderation, and it does not outlive its server for long.
//!
//! Several schedulers on one store stand for several server processes. Time is paused, and a
//! jump of it is what a process sees that did not run for a while.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gw_db::repo::job_run_log::{LOG_HEAD, LOG_TAIL};
use gw_db::repo::job_runs::{JobLeaseRow, JobRunQuery, JobRunRow, outcome};
use gw_protocol::browser::{EventPayload, JobRunEvent};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::progress::{MAX_COUNTERS, MAX_LINE};
use super::store::memory::MemoryStore;
use super::*;
use crate::events::{EventBus, Topic};

const JOB: &str = "test.job";

/// A clock that tests can set.
#[derive(Debug)]
struct WallClock {
    steady: TokioClock,
    shift: Mutex<SignedDuration>,
}

impl WallClock {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            steady: TokioClock::starting_at("2027-03-13T00:00:00Z".parse().unwrap()),
            shift: Mutex::default(),
        })
    }

    fn shift(&self, hours: i64) {
        *self.shift.lock().unwrap() = SignedDuration::from_hours(hours);
    }
}

impl Clock for WallClock {
    fn now(&self) -> Timestamp {
        self.steady.now() + *self.shift.lock().unwrap()
    }
}

/// Every step a job took: the run and the time.
type Steps = Arc<Mutex<Vec<(String, Instant)>>>;
type Work = Arc<dyn for<'a> Fn(&'a JobContext) -> JobFuture<'a> + Send + Sync>;

/// A job made of a closure.
struct Made {
    work: Work,
    timeout: Duration,
}

impl Job for Made {
    fn name(&self) -> &'static str {
        JOB
    }
    fn description(&self) -> &'static str {
        "test"
    }
    fn schedule(&self) -> Schedule {
        Schedule::Interval(Duration::from_hours(1000))
    }
    fn timeout(&self) -> Duration {
        self.timeout
    }
    fn run<'a>(&'a self, ctx: &'a JobContext) -> JobFuture<'a> {
        (self.work)(ctx)
    }
}

/// One server process.
struct Server {
    jobs: JobScheduler,
    clock: Arc<WallClock>,
    shutdown: CancellationToken,
}

impl Server {
    async fn start(store: &Arc<MemoryStore>, timeout: Duration, work: Work) -> Self {
        Self::start_with(store, timeout, work, LeaseTimes::default()).await
    }

    async fn start_with(
        store: &Arc<MemoryStore>,
        timeout: Duration,
        work: Work,
        lease: LeaseTimes,
    ) -> Self {
        let (clock, shutdown) = (WallClock::new(), CancellationToken::new());
        let jobs = JobScheduler::new(
            vec![Arc::new(Made { work, timeout })],
            Arc::clone(store) as Arc<dyn JobStore>,
            Arc::clone(&clock) as Arc<dyn Clock>,
            TimeZone::UTC,
            shutdown.clone(),
            SchedulerOptions {
                jitter_fraction: 0.0,
                lease,
                ..SchedulerOptions::default()
            },
        );
        jobs.start().await;
        settle().await;
        Self {
            jobs,
            clock,
            shutdown,
        }
    }

    async fn stop(self) {
        self.shutdown.cancel();
        self.jobs.join().await;
    }
}

const LONG: Duration = Duration::from_hours(100);

fn work<F>(make: F) -> Work
where
    F: for<'a> Fn(&'a JobContext) -> JobFuture<'a> + Send + Sync + 'static,
{
    Arc::new(make)
}

/// Takes a step each second and does not care about being canceled.
fn stepping(steps: &Steps, count: u32) -> Work {
    let steps = Arc::clone(steps);
    work(move |ctx| {
        let steps = Arc::clone(&steps);
        Box::pin(async move {
            for _ in 0..count {
                steps
                    .lock()
                    .unwrap()
                    .push((ctx.run_id.clone(), Instant::now()));
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            Ok(JobReport::new("all steps"))
        })
    })
}

async fn settle() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

/// Let `seconds` pass for processes that run all the time.
async fn pass(seconds: u64) {
    for _ in 0..seconds {
        tokio::time::advance(Duration::from_secs(1)).await;
        settle().await;
    }
}

fn run_of(store: &MemoryStore, id: &str) -> JobRunRow {
    let runs = store.runs.lock().unwrap();
    runs.iter().find(|run| run.id == id).unwrap().clone()
}

/// The runs in the order of their first steps, after checking that none went on once the next one
/// had begun.
fn in_turns(steps: &Steps) -> Vec<String> {
    let mut order: Vec<String> = Vec::new();
    for (run, _) in steps.lock().unwrap().iter() {
        if order.last() != Some(run) {
            assert!(!order.contains(run), "two runs worked at the same time");
            order.push(run.clone());
        }
    }
    order
}

#[tokio::test(start_paused = true)]
async fn the_job_of_a_killed_server_is_free_after_a_minute() {
    let store = Arc::new(MemoryStore::default());
    let dead = JobRunRow {
        id: "dead".to_owned(),
        job: JOB.to_owned(),
        outcome: outcome::RUNNING.to_owned(),
        ..JobRunRow::default()
    };
    store.runs.lock().unwrap().push(dead);
    let lease = JobLeaseRow {
        job: JOB.to_owned(),
        holder: "the killed server".to_owned(),
        run_id: "dead".to_owned(),
        beat: 7,
    };
    store.leases.lock().unwrap().insert(JOB.to_owned(), lease);

    let steps = Steps::default();
    let server = Server::start(&store, LONG, stepping(&steps, 3)).await;
    pass(55).await;
    assert!(matches!(
        server.jobs.trigger(JOB).await,
        Err(JobError::AlreadyRunning)
    ));
    assert!(matches!(
        server.jobs.cancel("dead").await,
        Err(JobError::Elsewhere)
    ));
    assert_eq!(run_of(&store, "dead").outcome, outcome::RUNNING);
    pass(25).await;
    let run = run_of(&store, "dead");
    assert_eq!(
        (run.outcome.as_str(), run.message.as_str()),
        (outcome::INTERRUPTED, "the server stopped during this run")
    );
    let id = server.jobs.trigger(JOB).await.unwrap();
    pass(5).await;
    assert_eq!(run_of(&store, &id).outcome, outcome::SUCCESS);
    server.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_run_without_a_lease_is_over_at_once() {
    let store = Arc::new(MemoryStore::default());
    store.runs.lock().unwrap().push(JobRunRow {
        id: "old".to_owned(),
        job: "a.job.that.is.gone".to_owned(),
        outcome: outcome::RUNNING.to_owned(),
        ..JobRunRow::default()
    });
    let server = Server::start(&store, LONG, stepping(&Steps::default(), 1)).await;
    assert_eq!(run_of(&store, "old").outcome, outcome::INTERRUPTED);
    assert_eq!(
        server.jobs.audience_of("old").await.unwrap(),
        Some(Audience::Operators)
    );
    server.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_server_that_works_keeps_its_job_whatever_the_clocks_say() {
    let (store, steps) = (Arc::new(MemoryStore::default()), Steps::default());
    let one = Server::start(&store, LONG, stepping(&steps, 900)).await;
    let two = Server::start(&store, LONG, stepping(&steps, 900)).await;
    let id = one.jobs.trigger(JOB).await.unwrap();
    for (of_one, of_two) in [(0, 0), (10, 0), (-10, 5), (0, -20), (48, 48)] {
        one.clock.shift(of_one);
        two.clock.shift(of_two);
        for _ in 0..10 {
            pass(15).await;
            assert!(matches!(
                two.jobs.trigger(JOB).await,
                Err(JobError::AlreadyRunning)
            ));
        }
    }
    // No clock change held the job up either.
    assert!(steps.lock().unwrap().len() >= 740);
    pass(200).await;
    let run = run_of(&store, &id);
    assert_eq!(
        (run.outcome.as_str(), run.message.as_str()),
        (outcome::SUCCESS, "all steps")
    );
    assert_eq!(in_turns(&steps), [id]);
    one.stop().await;
    two.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_job_stops_in_time_when_its_lease_cannot_be_renewed() {
    for hang in [false, true] {
        let (store, steps) = (Arc::new(MemoryStore::default()), Steps::default());
        let server = Server::start(&store, LONG, stepping(&steps, 900)).await;
        let id = server.jobs.trigger(JOB).await.unwrap();
        settle().await;
        let taken = Instant::now();
        let broken = if hang {
            &store.renewals_hang
        } else {
            &store.renewals_fail
        };
        broken.store(true, Ordering::SeqCst);
        pass(80).await;
        let last = steps.lock().unwrap().last().unwrap().1;
        let worked = last - taken;
        assert!(
            (Duration::from_secs(40)..Duration::from_secs(46)).contains(&worked),
            "{worked:?}"
        );
        let run = run_of(&store, &id);
        assert_eq!(run.outcome, outcome::CANCELED);
        assert!(
            run.message.contains("database did not answer"),
            "{}",
            run.message
        );
        assert!(store.leases.lock().unwrap().is_empty());
        // A short trouble after which the database answers again does no harm.
        broken.store(false, Ordering::SeqCst);
        let id = server.jobs.trigger(JOB).await.unwrap();
        pass(5).await;
        store.renewals_fail.store(true, Ordering::SeqCst);
        pass(30).await;
        store.renewals_fail.store(false, Ordering::SeqCst);
        pass(900).await;
        assert_eq!(run_of(&store, &id).outcome, outcome::SUCCESS);
        server.stop().await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_job_whose_lease_was_taken_ends_and_leaves_the_new_one_alone() {
    let (store, steps) = (Arc::new(MemoryStore::default()), Steps::default());
    let server = Server::start(&store, LONG, stepping(&steps, 900)).await;
    let id = server.jobs.trigger(JOB).await.unwrap();
    pass(15).await;
    let other = JobLeaseRow {
        job: JOB.to_owned(),
        holder: "another server".to_owned(),
        run_id: "theirs".to_owned(),
        beat: 0,
    };
    store
        .leases
        .lock()
        .unwrap()
        .insert(JOB.to_owned(), other.clone());
    pass(11).await;
    let count = steps.lock().unwrap().len();
    pass(20).await;
    assert_eq!(steps.lock().unwrap().len(), count);
    let run = run_of(&store, &id);
    assert_eq!(run.outcome, outcome::CANCELED);
    assert!(run.message.contains("another server"), "{}", run.message);
    assert_eq!(store.leases.lock().unwrap().get(JOB), Some(&other));
    server.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_paused_process_does_not_go_on_before_it_has_its_lease_again() {
    for pause in [20, 44, 46, 59, 61, 300] {
        let (store, steps) = (Arc::new(MemoryStore::default()), Steps::default());
        let server = Server::start(&store, LONG, stepping(&steps, 900)).await;
        let id = server.jobs.trigger(JOB).await.unwrap();
        pass(5).await;
        let before = steps.lock().unwrap().len();

        // Nobody took the lease: the job goes on.
        tokio::time::advance(Duration::from_secs(pause)).await;
        pass(5).await;
        assert!(steps.lock().unwrap().len() > before, "{pause}");

        // It was taken meanwhile. With a fresh lease the job may go on until the next renewal;
        // after a pause as long as it takes to lose one, not a single step.
        store.leases.lock().unwrap().clear();
        let before = steps.lock().unwrap().len();
        tokio::time::advance(Duration::from_secs(pause)).await;
        settle().await;
        if pause > 45 {
            assert_eq!(steps.lock().unwrap().len(), before, "{pause}");
        }
        pass(11).await;
        assert_eq!(run_of(&store, &id).outcome, outcome::CANCELED, "{pause}");
        server.stop().await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_machine_that_slept_is_noticed_by_the_time_of_day() {
    let (store, steps) = (Arc::new(MemoryStore::default()), Steps::default());
    let server = Server::start(&store, LONG, stepping(&steps, 900)).await;
    server.jobs.trigger(JOB).await.unwrap();
    pass(5).await;
    // The steady clock stood still meanwhile and the lease went to somebody else.
    store.leases.lock().unwrap().clear();
    server.clock.shift(1);
    let before = steps.lock().unwrap().len();
    pass(3).await;
    assert_eq!(steps.lock().unwrap().len(), before);
    server.stop().await;
}

#[tokio::test(start_paused = true)]
async fn no_two_runs_work_at_once_in_any_trouble() {
    // A small generator, so every failure can be repeated.
    for seed in 1..=8_u64 {
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut roll = move |below: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % below
        };
        let (store, steps) = (Arc::new(MemoryStore::default()), Steps::default());
        let mut servers = Vec::new();
        for _ in 0..3 {
            servers.push(Server::start(&store, LONG, stepping(&steps, 400)).await);
        }
        for _ in 0..60 {
            let who = usize::try_from(roll(3)).unwrap();
            match roll(6) {
                0 => tokio::time::advance(Duration::from_secs(roll(150))).await,
                1 => servers[who]
                    .clock
                    .shift(i64::try_from(roll(200)).unwrap() - 100),
                2 => store.renewals_fail.store(true, Ordering::SeqCst),
                3 => store.renewals_hang.store(true, Ordering::SeqCst),
                _ => {
                    store.renewals_fail.store(false, Ordering::SeqCst);
                    store.renewals_hang.store(false, Ordering::SeqCst);
                }
            }
            settle().await;
            let _ = servers[who].jobs.trigger(JOB).await;
            pass(roll(20)).await;
        }
        in_turns(&steps);
        for server in servers {
            server.stop().await;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn an_operator_cancels_a_run() {
    let store = Arc::new(MemoryStore::default());
    let polite = work(|ctx| {
        Box::pin(async move {
            ctx.cancel.cancelled().await;
            tokio::time::sleep(Duration::from_secs(2)).await;
            Ok(JobReport::new("3 of 9 done"))
        })
    });
    let server = Server::start(&store, LONG, polite).await;
    let id = server.jobs.trigger(JOB).await.unwrap();
    pass(5).await;
    assert_eq!(
        server.jobs.cancel(&id).await.unwrap().outcome,
        outcome::RUNNING
    );
    server.jobs.cancel(&id).await.unwrap();
    pass(3).await;
    let run = run_of(&store, &id);
    assert_eq!(
        (run.outcome.as_str(), run.message.as_str()),
        (outcome::CANCELED, "canceled by an operator; 3 of 9 done")
    );
    assert!(matches!(
        server.jobs.cancel(&id).await,
        Err(JobError::NotRunning)
    ));
    assert!(matches!(
        server.jobs.cancel("missing").await,
        Err(JobError::NotFound)
    ));
    server.stop().await;

    // A job that does not listen is stopped.
    let steps = Steps::default();
    let server = Server::start(&store, LONG, stepping(&steps, 900)).await;
    let id = server.jobs.trigger(JOB).await.unwrap();
    pass(5).await;
    server.jobs.cancel(&id).await.unwrap();
    pass(8).await;
    assert_eq!(run_of(&store, &id).outcome, outcome::RUNNING);
    assert!(matches!(
        server.jobs.trigger(JOB).await,
        Err(JobError::AlreadyRunning)
    ));
    pass(3).await;
    assert_eq!(run_of(&store, &id).message, "canceled by an operator");
    let next = server.jobs.trigger(JOB).await.unwrap();
    pass(2).await;
    assert_eq!(in_turns(&steps), [id, next]);
    server.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_run_cannot_be_canceled_once_its_work_has_ended() {
    let store = Arc::new(MemoryStore::default());
    let server = Server::start(&store, LONG, stepping(&Steps::default(), 2)).await;
    store.finishes_hang.store(true, Ordering::SeqCst);
    let id = server.jobs.trigger(JOB).await.unwrap();
    pass(1).await;
    assert_eq!(run_of(&store, &id).outcome, outcome::RUNNING);
    pass(3).await;
    // The work is done, its end is not recorded yet.
    assert_eq!(run_of(&store, &id).outcome, outcome::RUNNING);
    assert!(matches!(
        server.jobs.cancel(&id).await,
        Err(JobError::NotRunning)
    ));
    // The server does not wait for the record for ever.
    let stopped = Instant::now();
    server.stop().await;
    assert!(stopped.elapsed() <= Duration::from_secs(5));
}

#[tokio::test(start_paused = true)]
async fn a_cancel_that_was_accepted_shows_even_when_the_work_ends_at_once() {
    let store = Arc::new(MemoryStore::default());
    let deaf = work(|_| {
        Box::pin(async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            Ok(JobReport::new("all done"))
        })
    });
    let server = Server::start(&store, LONG, deaf).await;
    let id = server.jobs.trigger(JOB).await.unwrap();
    settle().await;
    tokio::time::advance(Duration::from_secs(5)).await;
    server.jobs.cancel(&id).await.unwrap();
    settle().await;
    let run = run_of(&store, &id);
    assert_eq!(
        (run.outcome.as_str(), run.message.as_str()),
        (outcome::CANCELED, "canceled by an operator; all done")
    );
    server.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_shutdown_gives_a_job_time_to_end() {
    let store = Arc::new(MemoryStore::default());
    let polite = work(|ctx| {
        Box::pin(async move {
            ctx.cancel.cancelled().await;
            tokio::time::sleep(Duration::from_secs(2)).await;
            Ok(JobReport::new("3 of 9 done"))
        })
    });
    let server = Server::start(&store, LONG, polite).await;
    let id = server.jobs.trigger(JOB).await.unwrap();
    settle().await;
    server.stop().await;
    let run = run_of(&store, &id);
    assert_eq!(
        (run.outcome.as_str(), run.message.as_str()),
        (outcome::CANCELED, "stopped by server shutdown; 3 of 9 done")
    );

    // One that an operator canceled before has no more time than the others.
    let steps = Steps::default();
    let server = Server::start(&store, LONG, stepping(&steps, 900)).await;
    let id = server.jobs.trigger(JOB).await.unwrap();
    settle().await;
    server.jobs.cancel(&id).await.unwrap();
    settle().await;
    let stopped = Instant::now();
    server.stop().await;
    assert_eq!(stopped.elapsed(), Duration::from_secs(3));
    assert_eq!(run_of(&store, &id).message, "canceled by an operator");
}

#[tokio::test(start_paused = true)]
async fn without_fencing_a_job_goes_on_however_late_its_lease_is() {
    let store = Arc::new(MemoryStore::default());
    let times = LeaseTimes {
        fenced: false,
        ..LeaseTimes::default()
    };
    let steps = Steps::default();
    let server = Server::start_with(&store, LONG, stepping(&steps, 300), times).await;
    // Another holder in the same process, as the exclusive work of the catalog is one.
    let clock = WallClock::new() as Arc<dyn Clock>;
    let other = Exclusive::with(Arc::clone(&store) as Arc<dyn JobStore>, clock, times);
    store.renewals_hang.store(true, Ordering::SeqCst);
    let id = server.jobs.trigger(JOB).await.unwrap();
    for _ in 0..28 {
        pass(10).await;
        assert_eq!(other.run(JOB, async {}).await.unwrap(), None);
    }
    pass(30).await;
    let run = run_of(&store, &id);
    assert_eq!(
        (run.outcome.as_str(), run.message.as_str()),
        (outcome::SUCCESS, "all steps")
    );
    assert_eq!(steps.lock().unwrap().len(), 300);
    assert!(store.leases.lock().unwrap().is_empty());

    // What a crash left behind goes as before.
    store.claim_lease(JOB, "gone", "dead").await.unwrap();
    pass(55).await;
    assert!(server.jobs.trigger(JOB).await.is_err());
    pass(25).await;
    server.jobs.trigger(JOB).await.unwrap();
    server.stop().await;
}

#[tokio::test(start_paused = true)]
async fn messages_of_earlier_versions_are_filtered_when_they_are_read() {
    let store = Arc::new(MemoryStore::default());
    let raw = "cannot read https://example.org/feed?key=abcdef from 203.0.113.7";
    store.runs.lock().unwrap().push(JobRunRow {
        id: "old".to_owned(),
        job: JOB.to_owned(),
        outcome: outcome::FAILED.to_owned(),
        message: raw.to_owned(),
        ..JobRunRow::default()
    });
    let server = Server::start(&store, LONG, stepping(&Steps::default(), 1)).await;
    let last = server.jobs.get(JOB).await.unwrap().last_run.unwrap();
    let query = JobRunQuery {
        job: JOB.to_owned(),
        limit: 5,
        ..JobRunQuery::default()
    };
    let listed = server.jobs.runs(&query).await.unwrap().0.remove(0);
    for run in [last, listed, server.jobs.run("old").await.unwrap()] {
        assert!(run.message.starts_with("cannot read "), "{}", run.message);
        for hidden in ["abcdef", "203.0.113.7"] {
            assert!(!run.message.contains(hidden), "{}", run.message);
        }
    }
    assert_eq!(run_of(&store, "old").message, raw);
    server.stop().await;
}

#[tokio::test(start_paused = true)]
async fn progress_is_stored_at_most_once_a_second() {
    let store = Arc::new(MemoryStore::default());
    let busy = work(|ctx| {
        Box::pin(async move {
            ctx.progress.stage("reading", Some(2000));
            for _ in 0..2000 {
                ctx.progress.advance(1);
                ctx.progress.info("one more");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Ok(JobReport::new("read"))
        })
    });
    let server = Server::start(&store, LONG, busy).await;
    let id = server.jobs.trigger(JOB).await.unwrap();
    for _ in 0..2100 {
        tokio::time::advance(Duration::from_millis(10)).await;
        settle().await;
    }
    let saves = store.saves.load(Ordering::SeqCst);
    assert!((15..=24).contains(&saves), "{saves} writes in 20 seconds");
    let run = run_of(&store, &id);
    assert_eq!(
        (
            run.stage.as_str(),
            run.done,
            run.total,
            run.message.as_str()
        ),
        ("reading", 2000, Some(2000), "read")
    );
    server.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_log_has_limits_whatever_a_job_writes() {
    const KEYS: [&str; 20] = [
        "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o", "p", "q", "r",
        "s", "t",
    ];
    let store = Arc::new(MemoryStore::default());
    let noisy = work(|ctx| {
        Box::pin(async move {
            for n in 0..2000 {
                ctx.progress.info(&format!("{n} {}", "ab ".repeat(170)));
            }
            for key in KEYS {
                ctx.progress.count(key, 1);
                ctx.progress.count("a", 1);
            }
            ctx.progress
                .message(&format!("password={}\nx", ["hunter", "2"].concat()));
            tokio::time::sleep(Duration::from_secs(2)).await;
            anyhow::bail!("cannot open {}", "/srv/secret/file")
        })
    });
    let server = Server::start(&store, LONG, noisy).await;
    let id = server.jobs.trigger(JOB).await.unwrap();
    settle().await;
    assert_eq!(run_of(&store, &id).message, "password=[hidden]");
    pass(3).await;
    let run = run_of(&store, &id);
    assert_eq!((run.log_lines, run.log_dropped), (2001, 1001));
    assert_eq!(
        (run.outcome.as_str(), run.message.as_str()),
        (outcome::FAILED, "cannot open [path]")
    );
    let counters: std::collections::BTreeMap<String, u64> =
        serde_json::from_str(&run.counters).unwrap();
    assert_eq!((counters.len(), counters["a"]), (MAX_COUNTERS, 21));

    let log = server.jobs.log(&id, 0, 1000).await.unwrap();
    assert!(!log.more);
    assert_eq!(i64::try_from(log.lines.len()), Ok(LOG_HEAD + LOG_TAIL));
    assert!(log.lines.iter().all(|line| line.text.len() <= MAX_LINE));
    let last = log.lines.last().unwrap();
    assert_eq!((last.seq, last.text.as_str()), (2001, "cannot open [path]"));
    let part = server.jobs.log(&id, 99, 2).await.unwrap();
    let numbers: Vec<u64> = part.lines.iter().map(|line| line.seq).collect();
    assert_eq!((numbers, part.more), (vec![100, 1102], true));
    server.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_run_that_reports_nothing_writes_nothing_more() {
    let store = Arc::new(MemoryStore::default());
    let quiet = work(|_| Box::pin(async { Ok(JobReport::new("nothing to do")) }));
    let server = Server::start(&store, LONG, quiet).await;
    let id = server.jobs.trigger(JOB).await.unwrap();
    pass(2).await;
    let run = run_of(&store, &id);
    assert_eq!((run.message.as_str(), run.log_lines), ("nothing to do", 0));
    assert_eq!(store.saves.load(Ordering::SeqCst), 0);
    assert!(store.logs.lock().unwrap().is_empty());
    server.stop().await;
}

#[tokio::test(start_paused = true)]
async fn subscribers_hear_of_the_start_the_stages_and_the_end() {
    let store = Arc::new(MemoryStore::default());
    let staged = work(|ctx| {
        Box::pin(async move {
            tokio::time::sleep(Duration::from_secs(1)).await;
            for stage in ["first", "second"] {
                ctx.progress.stage(stage, None);
                for _ in 0..3 {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    ctx.progress.advance(1);
                }
            }
            Ok(JobReport::new("done"))
        })
    });
    let server = Server::start(&store, LONG, staged).await;
    let bus = Arc::new(EventBus::new());
    server.jobs.publish_to(Arc::clone(&bus));
    let mut all = bus.subscribe(&Topic::jobs(), None).unwrap();
    let id = server.jobs.trigger(JOB).await.unwrap();
    let mut one = bus.subscribe(&Topic::job(&id), None).unwrap();
    pass(20).await;

    let states = |payloads: Vec<EventPayload>| -> Vec<JobRunEvent> {
        payloads
            .into_iter()
            .filter_map(|payload| match payload {
                EventPayload::JobRun { run } => Some(*run),
                _ => None,
            })
            .collect()
    };
    let mut seen = Vec::new();
    while let Ok(event) = all.events.try_recv() {
        seen.push(event.payload.clone());
    }
    let seen: Vec<_> = states(seen)
        .into_iter()
        .map(|run| (run.outcome, run.stage))
        .collect();
    let expected = [
        ("running", ""),
        ("running", "first"),
        ("running", "second"),
        ("success", "second"),
    ];
    assert_eq!(
        seen,
        expected.map(|(outcome, stage)| (outcome.to_owned(), stage.to_owned()))
    );

    let (mut lines, mut payloads) = (Vec::new(), Vec::new());
    while let Ok(event) = one.events.try_recv() {
        match event.payload.clone() {
            EventPayload::JobLog { lines: new } => lines.extend(new),
            other => payloads.push(other),
        }
    }
    let numbers: Vec<u64> = lines.iter().map(|line| line.seq).collect();
    assert_eq!(numbers, [1, 2, 3]);
    assert_eq!(lines[2].text, "done");
    let runs = states(payloads);
    assert!(runs.len() >= 8, "{runs:?}");
    let last = runs.last().unwrap();
    assert_eq!(
        (
            last.outcome.as_str(),
            last.message.as_str(),
            last.done,
            last.log_lines
        ),
        ("success", "done", 3, 3)
    );
    server.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_requested_run_waits_for_the_one_that_goes_on_and_is_one_for_all() {
    let (store, steps) = (Arc::new(MemoryStore::default()), Steps::default());
    let server = Server::start(&store, LONG, stepping(&steps, 20)).await;
    let first = server.jobs.trigger(JOB).await.unwrap();
    pass(5).await;
    for _ in 0..3 {
        server.jobs.request(JOB, Some("somebody"));
        pass(2).await;
    }
    pass(60).await;
    let order = in_turns(&steps);
    assert_eq!(order.len(), 2, "{order:?}");
    assert_eq!(order[0], first);
    let run = run_of(&store, &order[1]);
    assert_eq!(run.started_by.as_deref(), Some("somebody"));
    // Nobody hears about a job that does not exist, and one that is off stays off.
    server.jobs.request("no.such.job", None);
    let off = JobPatch {
        enabled: Some(false),
        ..JobPatch::default()
    };
    server.jobs.patch(JOB, off).await.unwrap();
    server.jobs.request(JOB, None);
    pass(60).await;
    assert_eq!(in_turns(&steps).len(), 2);
    server.stop().await;
}

#[tokio::test(start_paused = true)]
async fn only_the_run_that_was_started_with_an_input_has_it() {
    let store = Arc::new(MemoryStore::default());
    let seen: Arc<Mutex<Vec<serde_json::Value>>> = Arc::default();
    let inputs = Arc::clone(&seen);
    let job = work(move |ctx| {
        inputs.lock().unwrap().push(ctx.input.clone());
        Box::pin(async { Ok(JobReport::new("done")) })
    });
    let server = Server::start(&store, LONG, job).await;
    let input = serde_json::json!({ "all": true });
    (server.jobs.trigger_with(JOB, None, input.clone()))
        .await
        .unwrap();
    pass(2).await;
    server.jobs.trigger(JOB).await.unwrap();
    pass(2).await;
    assert_eq!(*seen.lock().unwrap(), [input, serde_json::Value::Null]);
    server.stop().await;
}

#[test]
fn a_job_on_demand_has_no_next_run() {
    let now = "2027-03-13T00:00:00Z".parse().unwrap();
    assert_eq!(Schedule::OnDemand.next_after(now), None);
    assert_eq!(Schedule::OnDemand.to_string(), "on demand");
}
