//! The job that deletes notifications past their retention.

use std::time::Duration;

use gw_db::Db;
use gw_db::repo::notification_channels::SqlNotificationChannelRepo;
use gw_db::repo::notifications::{NotificationRepo, SqlNotificationRepo};

use super::RETENTION_DAYS;
use crate::jobs::clock::stamp;
use crate::jobs::registry::JobDeps;
use crate::jobs::{Job, JobContext, JobFuture, JobReport, Schedule};

/// Deletes notifications older than [`RETENTION_DAYS`] days.
pub struct NotificationRetention {
    db: Db,
    schedule: Schedule,
}

impl NotificationRetention {
    /// The job, running at the configured daily time.
    pub fn new(deps: &JobDeps) -> Self {
        Self {
            db: deps.db.clone(),
            schedule: deps.daily.clone(),
        }
    }
}

impl Job for NotificationRetention {
    fn name(&self) -> &'static str {
        "notifications.retention"
    }

    fn description(&self) -> &'static str {
        "Delete in-app notifications older than 90 days"
    }

    fn schedule(&self) -> Schedule {
        self.schedule.clone()
    }

    fn run<'a>(&'a self, ctx: &'a JobContext) -> JobFuture<'a> {
        Box::pin(async move {
            let keep = Duration::from_secs(u64::from(RETENTION_DAYS) * 24 * 3600);
            let cutoff = ctx
                .clock
                .now()
                .checked_sub(jiff::SignedDuration::try_from(keep)?)?;
            let removed = SqlNotificationRepo::new(self.db.clone())
                .delete_created_before(&stamp(cutoff))
                .await?;
            let now = ctx.clock.now();
            let day = jiff::SignedDuration::from_hours(24);
            let finished = SqlNotificationChannelRepo::new(self.db.clone())
                .delete_finished_before(
                    &stamp(now.checked_sub(day * 7)?),
                    &stamp(now.checked_sub(day * 30)?),
                )
                .await?;
            tracing::debug!(finished, "channel deliveries removed");
            Ok(JobReport::new(format!("{removed} notifications removed")))
        })
    }
}
