//! The job that deletes audit rows older than the configured number of days.

use std::sync::Arc;

use gw_db::DbError;
use gw_db::repo::audit::{AuditRepo, SqlAuditRepo};
use time::OffsetDateTime;

use super::{AuditActor, AuditEvent, AuditSink};
use crate::auth::timestamp;
use crate::jobs::registry::JobDeps;
use crate::jobs::{Job, JobContext, JobFuture, JobReport, Schedule};

/// Default `audit.retention_days`.
pub const DEFAULT_RETENTION_DAYS: u32 = 365;

/// Deletes audit rows past `audit.retention_days`; `0` keeps every row.
pub struct AuditRetention {
    repo: SqlAuditRepo,
    days: u32,
    sink: Arc<dyn AuditSink>,
    schedule: Schedule,
}

impl AuditRetention {
    /// The job, running at the configured daily time with the configured retention.
    pub fn new(deps: &JobDeps) -> Self {
        Self {
            repo: SqlAuditRepo::new(deps.db.clone()),
            days: deps.config.audit.retention_days,
            sink: Arc::clone(&deps.auth.audit),
            schedule: deps.daily.clone(),
        }
    }

    /// Replace the retention period.
    #[must_use]
    pub fn with_days(mut self, days: u32) -> Self {
        self.days = days;
        self
    }

    /// Delete rows older than the retention period as of `at`; returns how many.
    async fn purge(&self, at: OffsetDateTime) -> Result<u64, DbError> {
        if self.days == 0 {
            return Ok(0);
        }
        let cutoff = timestamp(at - time::Duration::days(i64::from(self.days)));
        let removed = self.repo.purge_before(&cutoff).await?;
        if removed > 0 {
            self.sink.record(
                AuditEvent::new("audit.purge", AuditActor::System { name: "retention" })
                    .summary(format!("{removed} events older than {cutoff} deleted")),
            );
        }
        Ok(removed)
    }
}

impl Job for AuditRetention {
    fn name(&self) -> &'static str {
        "audit.retention"
    }

    fn description(&self) -> &'static str {
        "Delete audit events older than audit.retention_days (0 keeps everything)"
    }

    fn schedule(&self) -> Schedule {
        self.schedule.clone()
    }

    fn run<'a>(&'a self, ctx: &'a JobContext) -> JobFuture<'a> {
        Box::pin(async move {
            let at = OffsetDateTime::from_unix_timestamp_nanos(ctx.clock.now().as_nanosecond())
                .unwrap_or(OffsetDateTime::UNIX_EPOCH);
            let removed = self.purge(at).await?;
            Ok(JobReport::new(format!("{removed} audit events removed")))
        })
    }
}
