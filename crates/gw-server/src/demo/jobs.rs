//! Runs of background jobs: a Steam sync that is in progress for as long as the demo runs,
//! and an upstream catalog import that failed.

use std::time::Duration;

use anyhow::{Context, ensure};
use gw_db::repo::job_run_log::{JobLogRow, JobProgressRow, JobRunLogRepo, level};
use gw_db::repo::job_runs::{JobRunRepo, JobRunRow, SqlJobRunRepo, outcome, trigger};
use gw_db::{Db, new_id};

use super::clock::DemoClock;

const RUNNING_JOB: &str = "steam.sync";
/// Well inside the time the server waits before it takes a lease for abandoned.
const RENEW_EVERY: Duration = Duration::from_secs(10);

/// The lines of a run: minutes before the anchor, level and text.
type Lines = [(i64, &'static str, &'static str)];

const SYNC_LOG: &Lines = &[
    (3, level::INFO, "Reading the server list"),
    (2, level::INFO, "Added 4 games"),
    (
        1,
        level::WARNING,
        "Steam asked to slow down, waiting before the next request",
    ),
];
const IMPORT_LOG: &Lines = &[
    (95, level::INFO, "Fetching the upstream catalog"),
    (
        94,
        level::ERROR,
        "The upstream catalog did not answer in time",
    ),
];

pub(super) struct DemoJobs {
    repo: SqlJobRunRepo,
    clock: DemoClock,
}

/// The run that stays in progress; it counts as running only while its lease is renewed.
pub(super) struct RunningJob {
    repo: SqlJobRunRepo,
    run_id: String,
}

impl DemoJobs {
    pub(super) fn new(db: &Db, clock: DemoClock) -> Self {
        Self {
            repo: SqlJobRunRepo::new(db.clone()),
            clock,
        }
    }

    pub(super) async fn insert(&self, admin: &str) -> anyhow::Result<RunningJob> {
        let failed = self.run("catalog.upstream", 95, trigger::SCHEDULE, None);
        self.store(
            &failed,
            JobProgressRow {
                stage: "Fetching".to_owned(),
                ..JobProgressRow::default()
            },
            IMPORT_LOG,
        )
        .await?;
        self.repo
            .finish_run(
                &failed.id,
                &self.clock.ago(94),
                outcome::FAILED,
                "the upstream catalog did not answer in time",
            )
            .await
            .context("cannot end a job run")?;

        let running = self.run(RUNNING_JOB, 3, trigger::MANUAL, Some(admin));
        // The lease first, as the scheduler does: a running run without one is interrupted
        let claimed = self
            .repo
            .claim_lease(RUNNING_JOB, "demo", &running.id)
            .await
            .context("cannot claim a job")?;
        ensure!(claimed, "the job {RUNNING_JOB} is already running");
        self.store(
            &running,
            JobProgressRow {
                stage: "Reading servers".to_owned(),
                done: 46,
                total: Some(120),
                counters: r#"{"added":4}"#.to_owned(),
                ..JobProgressRow::default()
            },
            SYNC_LOG,
        )
        .await?;
        Ok(RunningJob {
            repo: self.repo.clone(),
            run_id: running.id,
        })
    }

    fn run(&self, job: &str, minutes: i64, how: &str, by: Option<&str>) -> JobRunRow {
        JobRunRow {
            id: new_id(),
            job: job.to_owned(),
            started_at: self.clock.ago(minutes),
            outcome: outcome::RUNNING.to_owned(),
            trigger_kind: how.to_owned(),
            started_by: by.map(str::to_owned),
            ..JobRunRow::default()
        }
    }

    async fn store(
        &self,
        run: &JobRunRow,
        mut progress: JobProgressRow,
        lines: &Lines,
    ) -> anyhow::Result<()> {
        let rows: Vec<JobLogRow> = (1..)
            .zip(lines)
            .map(|(seq, &(minutes, level, text))| JobLogRow {
                seq,
                at: self.clock.ago(minutes),
                level: level.to_owned(),
                text: text.to_owned(),
            })
            .collect();
        progress.log_lines = rows.last().map_or(0, |line| line.seq);
        progress.at = rows.last().map_or_default(|line| line.at.clone());
        if progress.counters.is_empty() {
            "{}".clone_into(&mut progress.counters);
        }
        self.repo
            .insert_run(run)
            .await
            .context("cannot store a job run")?;
        self.repo
            .log()
            .save(&run.id, &progress, &rows)
            .await
            .context("cannot store the log of a job run")?;
        Ok(())
    }
}

impl RunningJob {
    /// Renews the lease until the demo stops.
    pub(super) async fn keep(self) {
        loop {
            tokio::time::sleep(RENEW_EVERY).await;
            if let Err(error) = self.repo.renew_lease(RUNNING_JOB, &self.run_id).await {
                tracing::warn!(%error, "cannot renew the lease of the demo job run");
            }
        }
    }
}
