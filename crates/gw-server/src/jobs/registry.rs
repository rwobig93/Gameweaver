//! The jobs this server runs.
//!
//! Append-only: a feature adds one `registry.add(...)` line to [`register`] and leaves its
//! neighbors alone.

use std::sync::Arc;

use gw_db::Db;
use jiff::tz::TimeZone;

use super::builtin::{PruneJobRuns, SessionCleanup};
use super::{Job, JobError, Schedule, schedule};
use crate::audit::retention::AuditRetention;
use crate::auth::AuthState;
use crate::config::ServerConfig;
use crate::email::outbox::EmailRetention;
use crate::notifications::retention::NotificationRetention;
use crate::woven::commands::{CommandRetention, LeaseExpiry};
use crate::woven::hosts::EnrollTokenCleanup;
use crate::woven::telemetry::HostMetricsRetention;

/// What jobs capture when they are built.
#[derive(Clone)]
pub struct JobDeps {
    /// The database.
    pub db: Db,
    /// The loaded configuration.
    pub config: Arc<ServerConfig>,
    /// Sessions and accounts.
    pub auth: Arc<AuthState>,
    /// The configured daily time of day in the configured zone, for jobs that run once a day.
    pub daily: Schedule,
    /// The configured time zone.
    pub tz: TimeZone,
    /// Woven state, when the server runs it; jobs that need it do nothing without it.
    pub woven: Option<Arc<crate::woven::WovenState>>,
    /// Runtime settings, when the server runs them; jobs fall back to defaults without them.
    pub settings: Option<Arc<crate::settings::Settings>>,
    /// The event bus, when the server runs it; jobs that publish events or notifications fall back to a private bus without it.
    pub events: Option<Arc<crate::events::EventBus>>,
    /// The game server service, when the server runs it; jobs that act on servers do nothing without it.
    pub servers: Option<Arc<crate::servers::ServerService>>,
    /// The self-update service, when the server runs it; the update check does nothing without it.
    pub updates: Option<Arc<crate::updates::UpdateService>>,
    /// The game image store, when the server runs it; the image refresh does nothing without it.
    pub images: Option<Arc<crate::catalog::images::GameImages>>,
    /// The copies of the game catalog, shared with the API; jobs open their own without it.
    pub catalog: Option<Arc<crate::catalog::repo_sync::store::CatalogStore>>,
}

impl JobDeps {
    /// Dependencies for `config`; fails when its job settings are invalid.
    pub fn new(db: Db, config: Arc<ServerConfig>, auth: Arc<AuthState>) -> Result<Self, JobError> {
        let time = schedule::parse_daily_time(&config.jobs.daily_time)?;
        let tz = schedule::parse_timezone(&config.jobs.timezone)?;
        Ok(Self {
            db,
            config,
            auth,
            daily: Schedule::DailyAt(time, tz.clone()),
            tz,
            woven: None,
            settings: None,
            events: None,
            servers: None,
            updates: None,
            images: None,
            catalog: None,
        })
    }

    /// The same dependencies with the game image store attached.
    #[must_use]
    pub fn with_images(mut self, images: Option<Arc<crate::catalog::images::GameImages>>) -> Self {
        self.images = images;
        self
    }

    /// The same dependencies with the copies of the game catalog attached.
    #[must_use]
    pub fn with_catalog(
        mut self,
        catalog: Option<Arc<crate::catalog::repo_sync::store::CatalogStore>>,
    ) -> Self {
        self.catalog = catalog;
        self
    }

    /// The same dependencies with the game server service attached.
    #[must_use]
    pub fn with_servers(mut self, servers: Option<Arc<crate::servers::ServerService>>) -> Self {
        self.servers = servers;
        self
    }

    /// The same dependencies with the runtime settings attached.
    #[must_use]
    pub fn with_settings(mut self, settings: Option<Arc<crate::settings::Settings>>) -> Self {
        self.settings = settings;
        self
    }

    /// The same dependencies with the event bus attached.
    #[must_use]
    pub fn with_events(mut self, events: Option<Arc<crate::events::EventBus>>) -> Self {
        self.events = events;
        self
    }

    /// The same dependencies with the self-update service attached.
    #[must_use]
    pub fn with_updates(mut self, updates: Option<Arc<crate::updates::UpdateService>>) -> Self {
        self.updates = updates;
        self
    }

    /// The same dependencies with the Woven state attached.
    #[must_use]
    pub fn with_woven(mut self, woven: Option<Arc<crate::woven::WovenState>>) -> Self {
        self.woven = woven;
        self
    }
}

impl std::fmt::Debug for JobDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobDeps").finish_non_exhaustive()
    }
}

/// Jobs in registration order.
#[derive(Default)]
pub struct JobRegistry {
    jobs: Vec<Arc<dyn Job>>,
}

impl JobRegistry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a job.
    pub fn add(&mut self, job: impl Job + 'static) {
        self.jobs.push(Arc::new(job));
    }

    /// The registered jobs; fails on a malformed or repeated name.
    pub fn into_jobs(self) -> Result<Vec<Arc<dyn Job>>, JobError> {
        let mut seen = std::collections::HashSet::new();
        for job in &self.jobs {
            let name = job.name();
            let valid = name.len() <= 64
                && name.starts_with(|c: char| c.is_ascii_lowercase())
                && name.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
                });
            if !valid {
                return Err(JobError::Registry(format!("malformed job name {name:?}")));
            }
            if !seen.insert(name) {
                return Err(JobError::Registry(format!(
                    "job {name:?} is registered twice"
                )));
            }
        }
        Ok(self.jobs)
    }
}

/// Register every job of the server.
pub fn register(registry: &mut JobRegistry, deps: &JobDeps) {
    registry.add(SessionCleanup::new(deps));
    registry.add(PruneJobRuns::new(deps));
    registry.add(AuditRetention::new(deps));
    registry.add(NotificationRetention::new(deps));
    registry.add(EmailRetention::new(deps));
    registry.add(EnrollTokenCleanup::new(deps));
    registry.add(LeaseExpiry::new(deps));
    registry.add(HostMetricsRetention::new(deps));
    registry.add(CommandRetention::new(deps));
    registry.add(crate::catalog::profiles::ProfileCleanup::new(deps));
    registry.add(crate::catalog::manual::version_check::VersionCheckJob::new(
        deps,
    ));
    registry.add(crate::catalog::steam::sync_job::SteamSync::new(deps));
    registry.add(crate::catalog::steam::version_job::SteamVersionCheck::new(
        deps,
    ));
    registry.add(crate::catalog::upstream_job::UpstreamImport::new(deps));
    registry.add(crate::servers::backups::ScheduledBackups::new(deps));
    registry.add(crate::servers::metrics::ServerMetricsRetention::new(deps));
    registry.add(crate::mods::update_check::ModUpdateCheck::new(deps));
    registry.add(crate::servers::schedules::ScheduleDispatch::new(deps));
    registry.add(crate::updates::check::UpdateCheckJob::new(deps));
    registry.add(crate::woven::auto_rollout::AutoRolloutJob::new(deps));
    registry.add(crate::catalog::images::job::RefreshGameImages::new(deps));
    registry.add(crate::catalog::repo_sync::CatalogSyncJob::new(deps));
    registry.add(crate::catalog::add::AddAllJob::new(deps));
}

/// The registry of the server's jobs.
pub fn build(deps: &JobDeps) -> Result<Vec<Arc<dyn Job>>, JobError> {
    let mut registry = JobRegistry::new();
    register(&mut registry, deps);
    registry.into_jobs()
}
