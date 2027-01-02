//! The lease that gives one run a job to itself, across every server process on the database.
//!
//! # What is guaranteed
//!
//! Two runs of one job never work at the same time. Within a process a lock sees to it. Between
//! processes it is the row of the job in `job_locks`, which names one run and carries a counter:
//!
//! - **The holder** raises the counter every [`LeaseTimes::renew_every`]. It counts the age of
//!   its lease from before the last renewal that was confirmed. Once that age reaches
//!   [`LeaseTimes::hold_for`], [`Fenced`] does not let the job take another step until a new
//!   renewal is confirmed. When the row is gone, or the database does not answer, the run is over.
//! - **Everyone else** may remove the row only after watching for [`LeaseTimes::free_after`] that
//!   the counter stands still, and only if it still does in the statement that removes the row.
//!
//! `free_after` is longer than `hold_for`, so a job has stopped before its lease can go. Each side
//! measures time on its own monotonic clock and no time of day is compared, so clocks that differ
//! or are changed have no effect. A process that was paused finds its lease too old by either of
//! its clocks and has to confirm it first, before the job goes on.
//!
//! What a lease cannot do: a step the job began before a pause (one piece of code between two
//! awaits, one statement the database is working on) still ends after it. And a machine whose
//! clocks all stood still, as in a virtual machine that was suspended, learns of the pause with
//! the next renewal at the latest. Work that a job hands to other tasks is not held back, so jobs
//! await what they start.
//!
//! # One process
//!
//! SQLite supports one server process, so there is nobody to fence off, and a job that writes for
//! long holds the only connection the renewal could use. There ([`LeaseTimes::fenced`] is off) a job
//! goes on however old the last renewal is, and this process never takes the lease of work it
//! still does for a dead one. A lease that a crash left behind goes as above.

use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use futures_util::task::AtomicWaker;
use gw_db::Db;
use gw_db::repo::job_runs::JobLeaseRow;
use jiff::Timestamp;
use tokio::sync::Notify;
use tokio::time::Instant;

use super::clock::{Clock, until};
use super::store::JobStore;

/// Pause after a renewal that failed.
const RETRY_PAUSE: Duration = Duration::from_secs(2);
/// Time a renewal gets beyond the one the lease has left.
const LAST_ATTEMPT: Duration = Duration::from_secs(10);

/// The times of a lease.
#[derive(Debug, Clone, Copy)]
pub struct LeaseTimes {
    /// How often a run renews its lease.
    pub renew_every: Duration,
    /// How old the last confirmed renewal may be while the job works.
    pub hold_for: Duration,
    /// How long the counter of another process has to stand still before its lease is removed.
    /// Must be longer than `hold_for`.
    pub free_after: Duration,
    /// Whether a job stops when its lease gets older than `hold_for`.
    pub fenced: bool,
}

impl LeaseTimes {
    /// The times for the processes that use `db`.
    pub fn of(db: &Db) -> Self {
        Self {
            fenced: matches!(db, Db::Postgres(_)),
            ..Self::default()
        }
    }
}

impl Default for LeaseTimes {
    fn default() -> Self {
        Self {
            renew_every: Duration::from_secs(10),
            hold_for: Duration::from_secs(45),
            free_after: Duration::from_secs(60),
            fenced: true,
        }
    }
}

/// The runs of this process that work without being fenced.
static WORKING: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

fn working() -> MutexGuard<'static, BTreeSet<String>> {
    WORKING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A moment on both clocks of the machine.
#[derive(Debug, Clone, Copy)]
pub(super) struct Mark {
    steady: Instant,
    wall: Timestamp,
}

impl Mark {
    /// Now. Take it before the statement whose success it stands for.
    pub(super) fn now(clock: &dyn Clock) -> Self {
        Self {
            steady: Instant::now(),
            wall: clock.now(),
        }
    }
}

/// Why a run has no lease any more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Lost {
    /// Another process removed it.
    Taken,
    /// It could not be renewed in time.
    Unconfirmed,
}

/// The lease of a run of this process.
#[derive(Debug)]
pub(super) struct Lease {
    job: String,
    run_id: String,
    clock: Arc<dyn Clock>,
    times: LeaseTimes,
    /// The last confirmed renewal; `None` once the lease is lost.
    confirmed: Mutex<Option<Mark>>,
    /// Asks for a renewal now.
    hurry: Notify,
    /// Wakes the job after a renewal it waited for.
    waiting: AtomicWaker,
}

impl Lease {
    /// The lease on `job` that `run_id` took with a statement sent after `taken`.
    pub(super) fn new(
        job: &str,
        run_id: &str,
        clock: Arc<dyn Clock>,
        times: LeaseTimes,
        taken: Mark,
    ) -> Self {
        if !times.fenced {
            working().insert(run_id.to_owned());
        }
        Self {
            job: job.to_owned(),
            run_id: run_id.to_owned(),
            clock,
            times,
            confirmed: Mutex::new(Some(taken)),
            hurry: Notify::new(),
            waiting: AtomicWaker::new(),
        }
    }

    fn confirmed(&self) -> MutexGuard<'_, Option<Mark>> {
        self.confirmed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// How long the job may go on working without a renewal. The older of the two ages counts: the
    /// steady clock stands still while some machines sleep, and the time of day can be set back.
    fn left(&self) -> Duration {
        self.confirmed().map_or(Duration::ZERO, |mark| {
            if !self.times.fenced {
                return self.times.hold_for;
            }
            let age = mark
                .steady
                .elapsed()
                .max(until(mark.wall, self.clock.now()));
            self.times.hold_for.saturating_sub(age)
        })
    }

    fn holds(&self) -> bool {
        !self.left().is_zero()
    }

    /// Renew the lease for as long as it can be done. Ends only when the lease is lost.
    pub(super) async fn keep(&self, store: &dyn JobStore) -> Lost {
        let mut pause = self.times.renew_every;
        loop {
            tokio::select! {
                () = tokio::time::sleep(pause) => {}
                () = self.hurry.notified() => {}
            }
            let mark = Mark::now(self.clock.as_ref());
            let time = self.left() + LAST_ATTEMPT;
            let renewal = store.renew_lease(&self.job, &self.run_id);
            let trouble = match tokio::time::timeout(time, renewal).await {
                Ok(Ok(true)) => {
                    *self.confirmed() = Some(mark);
                    self.waiting.wake();
                    pause = self.times.renew_every;
                    continue;
                }
                Ok(Ok(false)) => return self.lose(Lost::Taken),
                Ok(Err(error)) => error.to_string(),
                Err(_) => "no answer".to_owned(),
            };
            if self.times.fenced {
                tracing::warn!(
                    job = self.job,
                    error = trouble,
                    "cannot renew the job lease"
                );
            } else {
                tracing::debug!(
                    job = self.job,
                    error = trouble,
                    "the job lease is not renewed yet"
                );
            }
            if !self.holds() {
                return self.lose(Lost::Unconfirmed);
            }
            pause = RETRY_PAUSE.min(self.times.renew_every);
        }
    }

    fn lose(&self, why: Lost) -> Lost {
        *self.confirmed() = None;
        why
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if !self.times.fenced {
            working().remove(&self.run_id);
        }
    }
}

/// A job that takes a step only while its lease is confirmed.
pub(super) struct Fenced<T> {
    job: Pin<Box<dyn Future<Output = T> + Send>>,
    lease: Arc<Lease>,
}

impl<T> Fenced<T> {
    pub(super) fn new(job: impl Future<Output = T> + Send + 'static, lease: Arc<Lease>) -> Self {
        Self {
            job: Box::pin(job),
            lease,
        }
    }
}

impl<T> Future for Fenced<T> {
    type Output = T;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
        if !self.lease.holds() {
            self.lease.waiting.register(cx.waker());
            // It may have been renewed before the waker was there.
            if !self.lease.holds() {
                self.lease.hurry.notify_one();
                return Poll::Pending;
            }
        }
        self.job.as_mut().poll(cx)
    }
}

/// What a process has seen of the leases of others.
#[derive(Debug, Default)]
pub(super) struct Watch {
    seen: Mutex<HashMap<String, Seen>>,
}

#[derive(Debug)]
struct Seen {
    run_id: String,
    beat: i64,
    since: Instant,
}

impl Watch {
    /// Whether the counter of `lease` stood still for `free_after`. The row was read by a
    /// statement sent at `asked` and answered by now. Never for work that this process still does
    /// unfenced: a job that holds the writer keeps the counter from moving.
    pub(super) fn is_dead(
        &self,
        lease: &JobLeaseRow,
        asked: Instant,
        free_after: Duration,
    ) -> bool {
        if working().contains(&lease.run_id) {
            return false;
        }
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        match seen.get(&lease.job) {
            Some(last) if last.run_id == lease.run_id && last.beat == lease.beat => {
                asked.saturating_duration_since(last.since) >= free_after
            }
            _ => {
                seen.insert(
                    lease.job.clone(),
                    Seen {
                        run_id: lease.run_id.clone(),
                        beat: lease.beat,
                        since: Instant::now(),
                    },
                );
                false
            }
        }
    }

    /// Forget the leases that are not among `leases`.
    pub(super) fn retain(&self, leases: &[JobLeaseRow]) {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|job, _| leases.iter().any(|lease| lease.job == *job));
    }
}
