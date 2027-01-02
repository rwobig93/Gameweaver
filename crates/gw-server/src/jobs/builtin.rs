//! Jobs that belong to the scheduler and to authentication housekeeping.

use std::sync::Arc;
use std::time::Duration;

use gw_db::Db;
use gw_db::repo::api_tokens::{ApiTokenRepo, SqlApiTokenRepo};
use gw_db::repo::email_tokens::{EmailTokenRepo, SqlEmailTokenRepo};
use gw_db::repo::job_runs::{JobRunRepo, SqlJobRunRepo};
use gw_db::repo::users::{SqlUserRepo, UserRepo};

use super::{Job, JobContext, JobFuture, JobReport, Schedule, registry::JobDeps};
use crate::auth::registration::PENDING_TTL;
use crate::auth::session::Sessions;
use crate::auth::{AuthState, now, timestamp};

/// How long job runs are kept.
pub const RUN_RETENTION: Duration = Duration::from_hours(720);

const SESSION_CLEANUP_INTERVAL: Duration = Duration::from_mins(15);

/// How long an expired or revoked API token stays listed.
const ENDED_TOKEN_RETENTION: Duration = Duration::from_hours(90 * 24);

/// Removes expired and idle sessions, expired password reset tokens, expired email
/// confirmation tokens, self-registered accounts that stayed unconfirmed for too long and
/// API tokens that ended long ago.
pub struct SessionCleanup {
    db: Db,
    auth: Arc<AuthState>,
}

impl SessionCleanup {
    /// The job over the database and auth state in `deps`.
    pub fn new(deps: &JobDeps) -> Self {
        Self {
            db: deps.db.clone(),
            auth: Arc::clone(&deps.auth),
        }
    }
}

impl Job for SessionCleanup {
    fn name(&self) -> &'static str {
        "sessions.cleanup"
    }

    fn description(&self) -> &'static str {
        "Remove expired sessions, password reset and email confirmation tokens, unconfirmed registrations older than 24 hours, and API tokens that expired or were revoked over 90 days ago"
    }

    fn schedule(&self) -> Schedule {
        Schedule::Interval(SESSION_CLEANUP_INTERVAL)
    }

    fn run<'a>(&'a self, _ctx: &'a JobContext) -> JobFuture<'a> {
        Box::pin(async move {
            let sessions = Sessions::new(&self.db, &self.auth).sweep_expired().await?;
            let at = timestamp(now());
            let tokens = SqlUserRepo::new(self.db.clone())
                .delete_expired_reset_tokens(&at)
                .await?;
            let confirmations = SqlEmailTokenRepo::new(self.db.clone())
                .delete_expired(&at)
                .await?;
            let stale = timestamp(now() - PENDING_TTL);
            let registrations = SqlUserRepo::new(self.db.clone())
                .delete_stale_registrations(&stale)
                .await?;
            let ended = timestamp(now() - ENDED_TOKEN_RETENTION);
            let api_tokens = SqlApiTokenRepo::new(self.db.clone())
                .delete_ended(&ended)
                .await?;
            Ok(JobReport::new(format!(
                "{sessions} sessions, {tokens} reset tokens, {confirmations} confirmation tokens, {registrations} unconfirmed registrations and {api_tokens} old API tokens removed"
            )))
        })
    }
}

/// Deletes job runs older than [`RUN_RETENTION`].
pub struct PruneJobRuns {
    db: Db,
    schedule: Schedule,
}

impl PruneJobRuns {
    /// The job, running at the configured daily time.
    pub fn new(deps: &JobDeps) -> Self {
        Self {
            db: deps.db.clone(),
            schedule: deps.daily.clone(),
        }
    }
}

impl Job for PruneJobRuns {
    fn name(&self) -> &'static str {
        "jobs.prune"
    }

    fn description(&self) -> &'static str {
        "Delete job run history older than 30 days"
    }

    fn schedule(&self) -> Schedule {
        self.schedule.clone()
    }

    fn run<'a>(&'a self, ctx: &'a JobContext) -> JobFuture<'a> {
        Box::pin(async move {
            let cutoff = ctx
                .clock
                .now()
                .checked_sub(jiff::SignedDuration::try_from(RUN_RETENTION)?)?;
            let removed = SqlJobRunRepo::new(self.db.clone())
                .prune_runs(&super::clock::stamp(cutoff))
                .await?;
            Ok(JobReport::new(format!("{removed} runs removed")))
        })
    }
}
