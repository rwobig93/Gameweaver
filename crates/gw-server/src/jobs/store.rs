//! Persistence the scheduler needs, behind a trait so scheduling logic runs without a database.

use std::future::Future;
use std::pin::Pin;

use gw_db::DbError;
use gw_db::repo::job_runs::{JobRunRepo, JobRunRow, JobSettingRow, SqlJobRunRepo};

/// Boxed future returned by a [`JobStore`] method.
pub type StoreFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, DbError>> + Send + 'a>>;

/// Runs, settings and leases of jobs.
pub trait JobStore: Send + Sync {
    /// Record a run that has started.
    fn insert_run<'a>(&'a self, run: &'a JobRunRow) -> StoreFuture<'a, ()>;
    /// Record how a run ended.
    fn finish_run<'a>(
        &'a self,
        id: &'a str,
        finished_at: &'a str,
        outcome: &'a str,
        message: &'a str,
    ) -> StoreFuture<'a, ()>;
    /// The most recent run of `job`.
    fn last_run<'a>(&'a self, job: &'a str) -> StoreFuture<'a, Option<JobRunRow>>;
    /// The operator settings of `job`.
    fn get_setting<'a>(&'a self, job: &'a str) -> StoreFuture<'a, Option<JobSettingRow>>;
    /// Store operator settings.
    fn upsert_setting<'a>(&'a self, setting: &'a JobSettingRow) -> StoreFuture<'a, ()>;
    /// Take or renew the lease on `job`; `false` when another holder has it.
    fn acquire_lease<'a>(
        &'a self,
        job: &'a str,
        holder: &'a str,
        now: &'a str,
        until: &'a str,
    ) -> StoreFuture<'a, bool>;
    /// Give up the lease.
    fn release_lease<'a>(&'a self, job: &'a str, holder: &'a str) -> StoreFuture<'a, ()>;
    /// Delete runs that started before `cutoff`.
    fn prune_runs<'a>(&'a self, cutoff: &'a str) -> StoreFuture<'a, u64>;
    /// Mark runs left `running` by a stopped process as interrupted.
    fn interrupt_orphans<'a>(&'a self, now: &'a str) -> StoreFuture<'a, u64>;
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
    ) -> StoreFuture<'a, ()> {
        Box::pin(JobRunRepo::finish_run(
            self,
            id,
            finished_at,
            outcome,
            message,
        ))
    }

    fn last_run<'a>(&'a self, job: &'a str) -> StoreFuture<'a, Option<JobRunRow>> {
        Box::pin(JobRunRepo::last_run(self, job))
    }

    fn get_setting<'a>(&'a self, job: &'a str) -> StoreFuture<'a, Option<JobSettingRow>> {
        Box::pin(JobRunRepo::get_setting(self, job))
    }

    fn upsert_setting<'a>(&'a self, setting: &'a JobSettingRow) -> StoreFuture<'a, ()> {
        Box::pin(JobRunRepo::upsert_setting(self, setting))
    }

    fn acquire_lease<'a>(
        &'a self,
        job: &'a str,
        holder: &'a str,
        now: &'a str,
        until: &'a str,
    ) -> StoreFuture<'a, bool> {
        Box::pin(JobRunRepo::acquire_lease(self, job, holder, now, until))
    }

    fn release_lease<'a>(&'a self, job: &'a str, holder: &'a str) -> StoreFuture<'a, ()> {
        Box::pin(JobRunRepo::release_lease(self, job, holder))
    }

    fn prune_runs<'a>(&'a self, cutoff: &'a str) -> StoreFuture<'a, u64> {
        Box::pin(JobRunRepo::prune_runs(self, cutoff))
    }

    fn interrupt_orphans<'a>(&'a self, now: &'a str) -> StoreFuture<'a, u64> {
        Box::pin(JobRunRepo::interrupt_orphans(self, now))
    }
}

/// In-memory store for scheduler tests.
#[cfg(test)]
pub(crate) mod memory {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use super::*;

    /// Keeps everything in process memory.
    #[derive(Debug, Default)]
    pub struct MemoryStore {
        pub runs: Mutex<Vec<JobRunRow>>,
        pub settings: Mutex<HashMap<String, JobSettingRow>>,
        pub leases: Mutex<HashMap<String, (String, String)>>,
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
        ) -> StoreFuture<'a, ()> {
            Box::pin(async move {
                let mut runs = self.runs.lock().unwrap();
                let run = runs
                    .iter_mut()
                    .find(|r| r.id == id)
                    .ok_or(DbError::NotFound)?;
                run.finished_at = Some(finished_at.to_owned());
                run.outcome = outcome.to_owned();
                run.message = message.to_owned();
                Ok(())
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

        fn acquire_lease<'a>(
            &'a self,
            job: &'a str,
            holder: &'a str,
            now: &'a str,
            until: &'a str,
        ) -> StoreFuture<'a, bool> {
            Box::pin(async move {
                let mut leases = self.leases.lock().unwrap();
                if let Some((current, end)) = leases.get(job)
                    && current != holder
                    && end.as_str() > now
                {
                    return Ok(false);
                }
                leases.insert(job.to_owned(), (holder.to_owned(), until.to_owned()));
                Ok(true)
            })
        }

        fn release_lease<'a>(&'a self, job: &'a str, holder: &'a str) -> StoreFuture<'a, ()> {
            Box::pin(async move {
                let mut leases = self.leases.lock().unwrap();
                if leases.get(job).is_some_and(|(h, _)| h == holder) {
                    leases.remove(job);
                }
                Ok(())
            })
        }

        fn prune_runs<'a>(&'a self, cutoff: &'a str) -> StoreFuture<'a, u64> {
            Box::pin(async move {
                let mut runs = self.runs.lock().unwrap();
                let before = runs.len();
                runs.retain(|r| r.started_at.as_str() >= cutoff);
                Ok((before - runs.len()) as u64)
            })
        }

        fn interrupt_orphans<'a>(&'a self, _now: &'a str) -> StoreFuture<'a, u64> {
            Box::pin(async { Ok(0) })
        }
    }
}
