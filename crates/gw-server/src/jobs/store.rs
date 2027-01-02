//! Persistence the scheduler needs, behind a trait so scheduling logic runs without a database.

use std::future::Future;
use std::pin::Pin;

use gw_db::DbError;
use gw_db::repo::job_run_log::{JobLogRow, JobProgressRow, JobRunLogRepo};
use gw_db::repo::job_runs::{
    JobLeaseRow, JobRunQuery, JobRunRepo, JobRunRow, JobSettingRow, SqlJobRunRepo,
};

/// Boxed future returned by a [`JobStore`] method.
pub type StoreFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, DbError>> + Send + 'a>>;

/// Runs, logs, settings and leases of jobs.
pub trait JobStore: Send + Sync {
    /// Record a run that has started.
    fn insert_run<'a>(&'a self, run: &'a JobRunRow) -> StoreFuture<'a, ()>;
    /// Record how a run ended; `false` when it is not running any more.
    fn finish_run<'a>(
        &'a self,
        id: &'a str,
        finished_at: &'a str,
        outcome: &'a str,
        message: &'a str,
    ) -> StoreFuture<'a, bool>;
    /// The run with `id`.
    fn get_run<'a>(&'a self, id: &'a str) -> StoreFuture<'a, Option<JobRunRow>>;
    /// The most recent run of `job`.
    fn last_run<'a>(&'a self, job: &'a str) -> StoreFuture<'a, Option<JobRunRow>>;
    /// A page of runs, newest first, and how many there are in total.
    fn find_runs<'a>(&'a self, query: &'a JobRunQuery) -> StoreFuture<'a, (Vec<JobRunRow>, u64)>;
    /// Runs recorded as running that no lease names.
    fn running_without_lease(&self) -> StoreFuture<'_, Vec<JobRunRow>>;

    /// Store the progress of a run and its new log lines; `false` when it is not running any more.
    fn save_progress<'a>(
        &'a self,
        id: &'a str,
        progress: &'a JobProgressRow,
        lines: &'a [JobLogRow],
    ) -> StoreFuture<'a, bool>;
    /// Record a run as interrupted, also in its log; `false` when it is not running any more.
    fn interrupt<'a>(&'a self, id: &'a str, at: &'a str, text: &'a str) -> StoreFuture<'a, bool>;
    /// Up to `limit` log lines of a run after number `after`.
    fn log_lines<'a>(
        &'a self,
        id: &'a str,
        after: i64,
        limit: i64,
    ) -> StoreFuture<'a, Vec<JobLogRow>>;

    /// The operator settings of `job`.
    fn get_setting<'a>(&'a self, job: &'a str) -> StoreFuture<'a, Option<JobSettingRow>>;
    /// Store operator settings.
    fn upsert_setting<'a>(&'a self, setting: &'a JobSettingRow) -> StoreFuture<'a, ()>;

    /// Every lease.
    fn leases(&self) -> StoreFuture<'_, Vec<JobLeaseRow>>;
    /// Take the lease on `job` for `run_id`; `false` when there is one already.
    fn claim_lease<'a>(
        &'a self,
        job: &'a str,
        holder: &'a str,
        run_id: &'a str,
    ) -> StoreFuture<'a, bool>;
    /// Raise the counter of a lease; `false` when it is gone.
    fn renew_lease<'a>(&'a self, job: &'a str, run_id: &'a str) -> StoreFuture<'a, bool>;
    /// Remove a lease if it is still exactly as it was read.
    fn remove_lease<'a>(&'a self, lease: &'a JobLeaseRow) -> StoreFuture<'a, bool>;
    /// Give up the lease of a run.
    fn release_lease<'a>(&'a self, job: &'a str, run_id: &'a str) -> StoreFuture<'a, ()>;
}

impl JobStore for SqlJobRunRepo {
    fn insert_run<'a>(&'a self, run: &'a JobRunRow) -> StoreFuture<'a, ()> {
        Box::pin(JobRunRepo::insert_run(self, run))
    }

    fn finish_run<'a>(
        &'a self,
        id: &'a str,
        finished_at: &'a str,
        outcome: &'a str,
        message: &'a str,
    ) -> StoreFuture<'a, bool> {
        Box::pin(JobRunRepo::finish_run(
            self,
            id,
            finished_at,
            outcome,
            message,
        ))
    }

    fn get_run<'a>(&'a self, id: &'a str) -> StoreFuture<'a, Option<JobRunRow>> {
        Box::pin(JobRunRepo::get_run(self, id))
    }

    fn last_run<'a>(&'a self, job: &'a str) -> StoreFuture<'a, Option<JobRunRow>> {
        Box::pin(JobRunRepo::last_run(self, job))
    }

    fn find_runs<'a>(&'a self, query: &'a JobRunQuery) -> StoreFuture<'a, (Vec<JobRunRow>, u64)> {
        Box::pin(JobRunRepo::find_runs(self, query))
    }

    fn running_without_lease(&self) -> StoreFuture<'_, Vec<JobRunRow>> {
        Box::pin(JobRunRepo::running_without_lease(self))
    }

    fn save_progress<'a>(
        &'a self,
        id: &'a str,
        progress: &'a JobProgressRow,
        lines: &'a [JobLogRow],
    ) -> StoreFuture<'a, bool> {
        Box::pin(async move { self.log().save(id, progress, lines).await })
    }

    fn interrupt<'a>(&'a self, id: &'a str, at: &'a str, text: &'a str) -> StoreFuture<'a, bool> {
        Box::pin(async move { self.log().interrupt(id, at, text).await })
    }

    fn log_lines<'a>(
        &'a self,
        id: &'a str,
        after: i64,
        limit: i64,
    ) -> StoreFuture<'a, Vec<JobLogRow>> {
        Box::pin(async move { self.log().lines(id, after, limit).await })
    }

    fn get_setting<'a>(&'a self, job: &'a str) -> StoreFuture<'a, Option<JobSettingRow>> {
        Box::pin(JobRunRepo::get_setting(self, job))
    }

    fn upsert_setting<'a>(&'a self, setting: &'a JobSettingRow) -> StoreFuture<'a, ()> {
        Box::pin(JobRunRepo::upsert_setting(self, setting))
    }

    fn leases(&self) -> StoreFuture<'_, Vec<JobLeaseRow>> {
        Box::pin(JobRunRepo::leases(self))
    }

    fn claim_lease<'a>(
        &'a self,
        job: &'a str,
        holder: &'a str,
        run_id: &'a str,
    ) -> StoreFuture<'a, bool> {
        Box::pin(JobRunRepo::claim_lease(self, job, holder, run_id))
    }

    fn renew_lease<'a>(&'a self, job: &'a str, run_id: &'a str) -> StoreFuture<'a, bool> {
        Box::pin(JobRunRepo::renew_lease(self, job, run_id))
    }

    fn remove_lease<'a>(&'a self, lease: &'a JobLeaseRow) -> StoreFuture<'a, bool> {
        Box::pin(JobRunRepo::remove_lease(self, lease))
    }

    fn release_lease<'a>(&'a self, job: &'a str, run_id: &'a str) -> StoreFuture<'a, ()> {
        Box::pin(JobRunRepo::release_lease(self, job, run_id))
    }
}

/// In-memory store for scheduler tests.
#[cfg(test)]
pub(crate) mod memory {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    use gw_db::repo::job_run_log::{LOG_HEAD, LOG_TAIL, dropped};
    use gw_db::repo::job_runs::outcome;

    use super::*;

    /// Keeps everything in process memory, and can stop answering renewals.
    #[derive(Debug, Default)]
    pub struct MemoryStore {
        pub runs: Mutex<Vec<JobRunRow>>,
        pub logs: Mutex<HashMap<String, Vec<JobLogRow>>>,
        pub settings: Mutex<HashMap<String, JobSettingRow>>,
        pub leases: Mutex<HashMap<String, JobLeaseRow>>,
        /// How often progress was stored.
        pub saves: AtomicU32,
        /// Renewals fail while set.
        pub renewals_fail: AtomicBool,
        /// Renewals never answer while set.
        pub renewals_hang: AtomicBool,
        /// The end of a run is never recorded while set.
        pub finishes_hang: AtomicBool,
    }

    impl MemoryStore {
        fn change_running<T>(
            &self,
            id: &str,
            change: impl FnOnce(&mut JobRunRow) -> T,
        ) -> Option<T> {
            self.runs
                .lock()
                .unwrap()
                .iter_mut()
                .find(|run| run.id == id && run.outcome == outcome::RUNNING)
                .map(change)
        }
    }

    impl JobStore for MemoryStore {
        fn insert_run<'a>(&'a self, run: &'a JobRunRow) -> StoreFuture<'a, ()> {
            Box::pin(async move {
                self.runs.lock().unwrap().push(run.clone());
                Ok(())
            })
        }

        fn finish_run<'a>(
            &'a self,
            id: &'a str,
            finished_at: &'a str,
            outcome: &'a str,
            message: &'a str,
        ) -> StoreFuture<'a, bool> {
            Box::pin(async move {
                if self.finishes_hang.load(Ordering::SeqCst) {
                    std::future::pending::<()>().await;
                }
                let changed = self.change_running(id, |run| {
                    run.finished_at = Some(finished_at.to_owned());
                    run.outcome = outcome.to_owned();
                    run.message = message.to_owned();
                });
                Ok(changed.is_some())
            })
        }

        fn get_run<'a>(&'a self, id: &'a str) -> StoreFuture<'a, Option<JobRunRow>> {
            Box::pin(async move {
                let runs = self.runs.lock().unwrap();
                Ok(runs.iter().find(|run| run.id == id).cloned())
            })
        }

        fn last_run<'a>(&'a self, job: &'a str) -> StoreFuture<'a, Option<JobRunRow>> {
            Box::pin(async move {
                let runs = self.runs.lock().unwrap();
                Ok(runs
                    .iter()
                    .filter(|r| r.job == job)
                    .max_by(|a, b| a.started_at.cmp(&b.started_at))
                    .cloned())
            })
        }

        fn find_runs<'a>(
            &'a self,
            query: &'a JobRunQuery,
        ) -> StoreFuture<'a, (Vec<JobRunRow>, u64)> {
            Box::pin(async move {
                let runs = self.runs.lock().unwrap();
                let found: Vec<_> = runs
                    .iter()
                    .filter(|r| r.job == query.job)
                    .cloned()
                    .collect();
                let total = found.len() as u64;
                Ok((found, total))
            })
        }

        fn running_without_lease(&self) -> StoreFuture<'_, Vec<JobRunRow>> {
            Box::pin(async move {
                let leases = self.leases.lock().unwrap();
                let runs = self.runs.lock().unwrap();
                Ok(runs
                    .iter()
                    .filter(|run| run.outcome == outcome::RUNNING)
                    .filter(|run| !leases.values().any(|lease| lease.run_id == run.id))
                    .cloned()
                    .collect())
            })
        }

        fn save_progress<'a>(
            &'a self,
            id: &'a str,
            progress: &'a JobProgressRow,
            lines: &'a [JobLogRow],
        ) -> StoreFuture<'a, bool> {
            Box::pin(async move {
                self.saves.fetch_add(1, Ordering::SeqCst);
                let saved = self.change_running(id, |run| {
                    run.stage.clone_from(&progress.stage);
                    run.done = progress.done;
                    run.total = progress.total;
                    run.message.clone_from(&progress.message);
                    run.counters.clone_from(&progress.counters);
                    run.log_lines = progress.log_lines;
                    run.log_dropped = dropped(progress.log_lines);
                    run.progress_at = Some(progress.at.clone());
                });
                if saved.is_some() {
                    let mut logs = self.logs.lock().unwrap();
                    let log = logs.entry(id.to_owned()).or_default();
                    log.extend_from_slice(lines);
                    let gone = progress.log_lines - LOG_TAIL;
                    log.retain(|line| line.seq <= LOG_HEAD || line.seq > gone);
                }
                Ok(saved.is_some())
            })
        }

        fn interrupt<'a>(
            &'a self,
            id: &'a str,
            at: &'a str,
            text: &'a str,
        ) -> StoreFuture<'a, bool> {
            self.finish_run(id, at, outcome::INTERRUPTED, text)
        }

        fn log_lines<'a>(
            &'a self,
            id: &'a str,
            after: i64,
            limit: i64,
        ) -> StoreFuture<'a, Vec<JobLogRow>> {
            Box::pin(async move {
                let logs = self.logs.lock().unwrap();
                let lines = logs.get(id).into_iter().flatten();
                Ok(lines
                    .filter(|line| line.seq > after)
                    .take(usize::try_from(limit).unwrap())
                    .cloned()
                    .collect())
            })
        }

        fn get_setting<'a>(&'a self, job: &'a str) -> StoreFuture<'a, Option<JobSettingRow>> {
            Box::pin(async move { Ok(self.settings.lock().unwrap().get(job).cloned()) })
        }

        fn upsert_setting<'a>(&'a self, setting: &'a JobSettingRow) -> StoreFuture<'a, ()> {
            Box::pin(async move {
                self.settings
                    .lock()
                    .unwrap()
                    .insert(setting.job.clone(), setting.clone());
                Ok(())
            })
        }

        fn leases(&self) -> StoreFuture<'_, Vec<JobLeaseRow>> {
            Box::pin(async move { Ok(self.leases.lock().unwrap().values().cloned().collect()) })
        }

        fn claim_lease<'a>(
            &'a self,
            job: &'a str,
            holder: &'a str,
            run_id: &'a str,
        ) -> StoreFuture<'a, bool> {
            Box::pin(async move {
                let mut leases = self.leases.lock().unwrap();
                if leases.contains_key(job) {
                    return Ok(false);
                }
                let lease = JobLeaseRow {
                    job: job.to_owned(),
                    holder: holder.to_owned(),
                    run_id: run_id.to_owned(),
                    beat: 0,
                };
                leases.insert(job.to_owned(), lease);
                Ok(true)
            })
        }

        fn renew_lease<'a>(&'a self, job: &'a str, run_id: &'a str) -> StoreFuture<'a, bool> {
            Box::pin(async move {
                if self.renewals_hang.load(Ordering::SeqCst) {
                    std::future::pending::<()>().await;
                }
                if self.renewals_fail.load(Ordering::SeqCst) {
                    return Err(DbError::NotFound);
                }
                let mut leases = self.leases.lock().unwrap();
                let lease = leases.get_mut(job).filter(|lease| lease.run_id == run_id);
                Ok(lease.map(|lease| lease.beat += 1).is_some())
            })
        }

        fn remove_lease<'a>(&'a self, lease: &'a JobLeaseRow) -> StoreFuture<'a, bool> {
            Box::pin(async move {
                let mut leases = self.leases.lock().unwrap();
                let same = leases.get(&lease.job) == Some(lease);
                if same {
                    leases.remove(&lease.job);
                }
                Ok(same)
            })
        }

        fn release_lease<'a>(&'a self, job: &'a str, run_id: &'a str) -> StoreFuture<'a, ()> {
            Box::pin(async move {
                let mut leases = self.leases.lock().unwrap();
                if leases.get(job).is_some_and(|lease| lease.run_id == run_id) {
                    leases.remove(job);
                }
                Ok(())
            })
        }
    }
}
