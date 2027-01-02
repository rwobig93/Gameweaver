//! Work outside a job run that only one task may do at a time, across every server process.
//!
//! [`Exclusive`] gives the guarantees of [`super::lease`] to a piece of work under a key of its
//! own, with a row of `job_locks` like that of a job:
//!
//! - Work under one key never runs twice at the same time, in this process or another one. It
//!   takes no further step while its lease is not confirmed (where several processes can share the
//!   database) and is dropped when the lease is gone.
//! - The lease is released when the work ends. When the process crashed or the caller dropped the
//!   work, others may take the key once they watched the lease stand still for
//!   [`LeaseTimes::free_after`], which is about a minute.
//! - As with jobs, only awaited work is covered. A step that began before a pause still ends.

use std::future::Future;
use std::sync::Arc;

use gw_db::repo::job_runs::SqlJobRunRepo;
use gw_db::{Db, DbError, new_id};
use tokio::time::Instant;

use super::clock::{Clock, SystemClock};
use super::lease::{Fenced, Lease, LeaseTimes, Mark, Watch};
use super::store::JobStore;

/// Runs work that nobody else may do at the same time.
pub struct Exclusive {
    store: Arc<dyn JobStore>,
    clock: Arc<dyn Clock>,
    times: LeaseTimes,
    holder: String,
    watch: Watch,
}

impl std::fmt::Debug for Exclusive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Exclusive")
            .field("holder", &self.holder)
            .finish_non_exhaustive()
    }
}

impl Exclusive {
    /// Work guarded by leases in `db`.
    pub fn new(db: Db) -> Self {
        let times = LeaseTimes::of(&db);
        Self::with(
            Arc::new(SqlJobRunRepo::new(db)),
            Arc::new(SystemClock),
            times,
        )
    }

    pub(super) fn with(store: Arc<dyn JobStore>, clock: Arc<dyn Clock>, times: LeaseTimes) -> Self {
        Self {
            store,
            clock,
            times,
            holder: new_id(),
            watch: Watch::default(),
        }
    }

    /// Do `work` unless somebody works under `key`. `None` when somebody does, or when the lease
    /// was lost before the work was done.
    pub async fn run<T>(
        &self,
        key: &str,
        work: impl Future<Output = T> + Send + 'static,
    ) -> Result<Option<T>, DbError> {
        let run_id = new_id();
        let Some(taken) = self.claim(key, &run_id).await? else {
            return Ok(None);
        };
        let clock = Arc::clone(&self.clock);
        let lease = Arc::new(Lease::new(key, &run_id, clock, self.times, taken));
        let done = {
            let work = Fenced::new(work, Arc::clone(&lease));
            tokio::select! {
                biased;
                done = work => Some(done),
                why = lease.keep(self.store.as_ref()) => {
                    tracing::warn!(key, ?why, "stopped work whose lease is lost");
                    None
                }
            }
        };
        if let Err(error) = self.store.release_lease(key, &run_id).await {
            tracing::warn!(key, %error, "cannot release a lease; it ends by itself");
        }
        Ok(done)
    }

    async fn take(&self, key: &str, run_id: &str) -> Result<Option<Mark>, DbError> {
        let mark = Mark::now(self.clock.as_ref());
        let taken = self.store.claim_lease(key, &self.holder, run_id).await?;
        Ok(taken.then_some(mark))
    }

    async fn claim(&self, key: &str, run_id: &str) -> Result<Option<Mark>, DbError> {
        if let Some(mark) = self.take(key, run_id).await? {
            return Ok(Some(mark));
        }
        let asked = Instant::now();
        let leases = self.store.leases().await?;
        self.watch.retain(&leases);
        let dead = leases.iter().find(|lease| {
            lease.job == key && self.watch.is_dead(lease, asked, self.times.free_after)
        });
        match dead {
            Some(lease) if self.store.remove_lease(lease).await? => self.take(key, run_id).await,
            _ => Ok(None),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::time::Duration;

    use tokio::sync::oneshot;

    use super::super::clock::TokioClock;
    use super::super::store::memory::MemoryStore;
    use super::*;

    fn process(store: &Arc<MemoryStore>) -> Exclusive {
        let clock = TokioClock::starting_at("2027-03-13T00:00:00Z".parse().unwrap());
        Exclusive::with(
            Arc::clone(store) as Arc<dyn JobStore>,
            Arc::new(clock),
            LeaseTimes::default(),
        )
    }

    #[tokio::test(start_paused = true)]
    async fn a_key_is_free_again_after_the_work() {
        let store = Arc::new(MemoryStore::default());
        let (one, two) = (process(&store), process(&store));
        let (end, ended) = oneshot::channel::<()>();
        let work = one.run("game", async move { ended.await.is_ok() });
        let others = async {
            assert_eq!(two.run("game", async { 1 }).await.unwrap(), None);
            assert_eq!(one.run("game", async { 1 }).await.unwrap(), None);
            assert_eq!(two.run("other", async { 2 }).await.unwrap(), Some(2));
            // However long it takes, as long as the lease is renewed.
            tokio::time::sleep(Duration::from_secs(600)).await;
            assert_eq!(two.run("game", async { 1 }).await.unwrap(), None);
            end.send(()).unwrap();
        };
        let (done, ()) = tokio::join!(work, others);
        assert_eq!(done.unwrap(), Some(true));
        assert_eq!(two.run("game", async { 3 }).await.unwrap(), Some(3));
    }

    #[tokio::test(start_paused = true)]
    async fn the_lease_of_a_dead_process_is_taken_after_it_stood_still() {
        let store = Arc::new(MemoryStore::default());
        store.claim_lease("game", "gone", "run").await.unwrap();
        let next = process(&store);
        let began = Instant::now();
        while next.run("game", async {}).await.unwrap().is_none() {
            assert!(began.elapsed() < Duration::from_secs(90));
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        assert!(began.elapsed() >= LeaseTimes::default().free_after);
    }

    #[tokio::test(start_paused = true)]
    async fn work_ends_when_its_lease_is_taken_away() {
        let store = Arc::new(MemoryStore::default());
        let one = process(&store);
        let work = one.run("game", std::future::pending::<()>());
        let thief = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let lease = store.leases().await.unwrap().remove(0);
            assert!(store.remove_lease(&lease).await.unwrap());
        };
        let (done, ()) = tokio::join!(work, thief);
        assert_eq!(done.unwrap(), None);
    }
}
