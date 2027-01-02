//! The `games.images` job.

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::GameImages;
use super::refresh::RefreshRun;
use crate::jobs::registry::JobDeps;
use crate::jobs::{Audience, Job, JobContext, JobFuture, JobReport, Schedule};
use crate::settings::Settings;

/// Name of the job.
pub const NAME: &str = "games.images";
const TIMEOUT: Duration = Duration::from_mins(35);
/// The run ends by itself before [`TIMEOUT`], so a large catalog is no failure.
const WORK_TIME: Duration = Duration::from_mins(30);

/// Keeps the server's copies of the game images, and of what Steam says about the games, up to
/// date.
pub struct RefreshGameImages {
    db: gw_db::Db,
    settings: Option<Arc<Settings>>,
    images: Option<Arc<GameImages>>,
    schedule: Schedule,
}

impl RefreshGameImages {
    /// The job, running at the configured daily time.
    pub fn new(deps: &JobDeps) -> Self {
        Self {
            db: deps.db.clone(),
            settings: deps.settings.clone(),
            images: deps.images.clone(),
            schedule: deps.daily.clone(),
        }
    }
}

impl Job for RefreshGameImages {
    fn name(&self) -> &'static str {
        NAME
    }

    fn description(&self) -> &'static str {
        "Fetch missing and old game images and keep copies on this server; the defaults and the texts of catalog games come from Steam while steam.images_enabled is on"
    }

    fn schedule(&self) -> Schedule {
        self.schedule.clone()
    }

    fn timeout(&self) -> Duration {
        TIMEOUT
    }

    fn audience(&self) -> Audience {
        Audience::GameManagers
    }

    fn run<'a>(&'a self, ctx: &'a JobContext) -> JobFuture<'a> {
        Box::pin(async move {
            let Some(images) = &self.images else {
                return Ok(JobReport::new("no image store is attached"));
            };
            let report = images
                .refresh(&RefreshRun {
                    db: &self.db,
                    settings: self.settings.as_deref(),
                    cancel: &ctx.cancel,
                    progress: &ctx.progress,
                    now: ctx.clock.now(),
                    deadline: Instant::now() + WORK_TIME,
                })
                .await?;
            if report.trouble.is_some() || report.unsettled > 0 {
                tracing::warn!("game images: {report}");
            }
            images.note_answer(!report.unanswered);
            Ok(JobReport::new(report.to_string()))
        })
    }
}
