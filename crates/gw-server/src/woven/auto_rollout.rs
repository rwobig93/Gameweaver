//! Automatic Woven updates after a confirmed server update (`updates.woven_auto_update`, off
//! by default).
//!
//! Once the server runs version V, V is confirmed and the bundle is verified at V, a rollout
//! for V waits for a settle delay of 30 minutes from the server's start on V (so an admin can
//! roll the server back first; a setting turned on later starts at once) and then pushes V
//! through the same path as a manual push, with the actor `system` and reason
//! `auto_update`: a canary of one host until one host succeeded, then batches of up to five.
//! The next batch starts when every pushed host finished. A failed or expired update pauses
//! the rollout and notifies the holders of `system.update`; a `busy` one goes back to the end
//! of the queue, three pushes at most.
//!
//! Eligible hosts are enabled, online and have an `available` target at V from the bundle
//! (`source: server`, no fallback, not failed before); others are recorded as skipped with the
//! reason and looked at again on every run, since a host that just connected may not have
//! reported its install kind yet. Hosts that come online later are queued while the rollout
//! is open. It stays open until the server runs another version (then it completes or is
//! cancelled), the setting is turned off or the source is `release` (cancelled; running
//! updates finish), or an admin cancels it. Nothing happens in maintenance, while a server
//! update is open, or after a server rollback.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use gw_db::Db;
use gw_db::repo::commands::{CANCELLED, EXPIRED, FAILED, SUCCEEDED};
use gw_db::repo::hosts::{HostRepo, HostRow, SqlHostRepo};
use gw_db::repo::woven_auto_rollouts::{
    self as repo, RolloutHostRow, RolloutRow, SqlWovenAutoRolloutRepo, WovenAutoRolloutRepo, host,
};
use gw_protocol::browser::NotificationLevel;
use gw_update::Version;
use gw_update::records::{Phase, UpdateAction};
use serde_json::json;
use time::OffsetDateTime;

use super::WovenState;
use super::commands::CommandActor;
use super::update_source::{SERVER, WOVEN_SOURCE};
use super::update_target::UpdateState;
use super::updates::{AUTO_UPDATE, PushError, PushRequest, Pusher};
use crate::audit::{AuditActor, AuditEvent};
use crate::auth::{AuthState, parse_timestamp, timestamp};
use crate::events::EventBus;
use crate::jobs::{Job, JobContext, JobDeps, JobFuture, JobReport, Schedule};
use crate::notifications::{NewNotification, Notifier};
use crate::rbac::catalog::Verb;
use crate::settings::{SettingDef, Settings, SettingsRegistry};
use crate::updates::{UpdatePaths, UpdateService, helper_status};

/// The setting.
pub const AUTO_UPDATE_SETTING: &str = "updates.woven_auto_update";
/// Wait after the server's start on a new version before the first push.
pub const SETTLE_DELAY: Duration = Duration::from_mins(30);
/// Hosts per batch after the canary.
pub const BATCH_SIZE: usize = 5;
/// Pushes per host when Woven answers `busy`.
pub const MAX_ATTEMPTS: i64 = 3;
/// Ended rollouts kept for the page.
const KEEP_ENDED: i64 = 10;
/// How often the job runs.
const INTERVAL: Duration = Duration::from_secs(60);
/// Failure code of a drain timeout on the host.
const BUSY: &str = "busy";

/// Registers `updates.woven_auto_update`.
pub fn register_settings(registry: &mut SettingsRegistry) {
    registry.add(
        SettingDef::boolean(
            AUTO_UPDATE_SETTING,
            false,
            "After a confirmed server update, push the Woven version bundled with this server to hosts in staged batches",
        )
        .requires(Verb::SystemUpdate),
    );
}

type Clock = Arc<dyn Fn() -> OffsetDateTime + Send + Sync>;

/// Where the server stands for an automatic rollout.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ServerState {
    /// V is confirmed; the settle delay counts from this time.
    Confirmed(OffsetDateTime),
    /// Nothing may move now (maintenance, an open server update).
    Hold(&'static str),
    /// The server was rolled back: nothing is pushed and an open rollout is cancelled.
    RolledBack,
}

/// What one run did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TickReport {
    /// Hosts pushed.
    pub pushed: Vec<String>,
    /// Text for the job history.
    pub note: String,
}

/// The rollout logic; the job calls [`AutoRollout::tick`] every minute.
#[derive(Clone)]
pub struct AutoRollout {
    db: Db,
    woven: Arc<WovenState>,
    auth: Arc<AuthState>,
    settings: Option<Arc<Settings>>,
    events: Arc<EventBus>,
    updates: Option<Arc<UpdateService>>,
    paths: UpdatePaths,
    version: Version,
    booted_at: OffsetDateTime,
    clock: Clock,
}

impl std::fmt::Debug for AutoRollout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AutoRollout")
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

impl AutoRollout {
    /// The rollout over explicit parts; the version is the running server's and the settle
    /// delay counts from now.
    pub fn new(
        db: Db,
        woven: Arc<WovenState>,
        auth: Arc<AuthState>,
        settings: Option<Arc<Settings>>,
        events: Arc<EventBus>,
        paths: UpdatePaths,
    ) -> Self {
        Self {
            db,
            woven,
            auth,
            settings,
            events,
            updates: None,
            paths,
            version: crate::updates::running_version(),
            booted_at: OffsetDateTime::now_utc(),
            clock: Arc::new(OffsetDateTime::now_utc),
        }
    }

    /// The rollout for the running server's state.
    pub fn for_state(state: &crate::app::AppState) -> Option<Self> {
        let woven = Arc::clone(state.woven.as_ref()?);
        Some(
            Self::new(
                state.db.clone()?,
                woven,
                Arc::clone(&state.auth),
                state.settings.clone(),
                Arc::clone(&state.events),
                UpdatePaths::for_config(&state.config),
            )
            .with_updates(state.updates.clone()),
        )
    }

    /// Hold while the self-update service is in maintenance.
    #[must_use]
    pub fn with_updates(mut self, updates: Option<Arc<UpdateService>>) -> Self {
        self.updates = updates;
        self
    }

    /// Use `clock` for the current time.
    #[must_use]
    pub fn with_clock(
        mut self,
        clock: impl Fn() -> OffsetDateTime + Send + Sync + 'static,
    ) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    /// Count the settle delay from `at`.
    #[must_use]
    pub fn with_booted_at(mut self, at: OffsetDateTime) -> Self {
        self.booted_at = at;
        self
    }

    /// Read the server's helper status from `path`.
    #[must_use]
    pub fn with_status_file(mut self, path: std::path::PathBuf) -> Self {
        self.paths.status_file = path;
        self
    }

    fn repo(&self) -> SqlWovenAutoRolloutRepo {
        SqlWovenAutoRolloutRepo::new(self.db.clone())
    }

    fn now(&self) -> OffsetDateTime {
        (self.clock)()
    }

    fn pusher(&self) -> Pusher {
        Pusher::from_parts(
            self.db.clone(),
            Arc::clone(&self.woven),
            Arc::clone(&self.auth),
            self.settings.clone(),
            self.paths.clone(),
        )
    }

    fn enabled(&self) -> bool {
        self.settings
            .as_ref()
            .and_then(|s| s.get::<bool>(AUTO_UPDATE_SETTING).ok())
            .unwrap_or(false)
    }

    fn source(&self) -> String {
        self.settings
            .as_ref()
            .and_then(|s| s.get::<String>(WOVEN_SOURCE).ok())
            .unwrap_or_else(|| SERVER.to_owned())
    }

    fn server_state(&self) -> ServerState {
        if self
            .updates
            .as_ref()
            .is_some_and(|u| u.maintenance().is_on())
        {
            return ServerState::Hold("the server is in maintenance");
        }
        let status = helper_status::read_or_log(&self.paths.status_file);
        let Some(attempt) = status.as_ref().and_then(|s| s.attempt.as_ref()) else {
            return ServerState::Confirmed(self.booted_at);
        };
        if !attempt.phase().is_terminal() {
            return ServerState::Hold("a server update or rollback is in progress");
        }
        if attempt.action == UpdateAction::Rollback || attempt.phase() == Phase::RolledBack {
            // The server runs the version it rolled back to; nothing is pushed for it.
            if attempt
                .rollback_version()
                .cmp_precedence(&self.version)
                .is_eq()
            {
                return ServerState::RolledBack;
            }
        }
        ServerState::Confirmed(self.booted_at)
    }

    /// One run: cancel what no longer applies, start or advance the rollout for this
    /// server's version.
    pub async fn tick(&self) -> anyhow::Result<TickReport> {
        let repo = self.repo();
        let now = self.now();
        let mut open = repo.open().await?;
        if let Some(rollout) = open.take_if(|r| !same_version(&r.version, &self.version)) {
            let all_done = repo
                .hosts(&rollout.id)
                .await?
                .iter()
                .all(|h| h.state != host::QUEUED && h.state != host::PUSHED);
            let (state, reason) = if all_done {
                (repo::COMPLETED, None)
            } else {
                (repo::CANCELLED, Some("the server runs another version"))
            };
            self.end(&rollout, state, reason, now).await?;
        }
        if !self.enabled() {
            if let Some(rollout) = &open {
                self.end(
                    rollout,
                    repo::CANCELLED,
                    Some("automatic Woven updates were turned off"),
                    now,
                )
                .await?;
            }
            return Ok(note("automatic Woven updates are off"));
        }
        if self.source() != SERVER {
            if let Some(rollout) = &open {
                self.end(
                    rollout,
                    repo::CANCELLED,
                    Some("the Woven update source is the latest release"),
                    now,
                )
                .await?;
            }
            return Ok(note(
                "the Woven update source is the latest release; nothing is pushed automatically",
            ));
        }
        let confirmed_at = match self.server_state() {
            ServerState::Confirmed(at) => at,
            ServerState::Hold(why) => return Ok(note(why)),
            ServerState::RolledBack => {
                if let Some(rollout) = &open {
                    self.end(
                        rollout,
                        repo::CANCELLED,
                        Some("the server was rolled back"),
                        now,
                    )
                    .await?;
                }
                return Ok(note("the server was rolled back; nothing is pushed"));
            }
        };
        let bundle_ready = self
            .woven
            .bundle()
            .verified()
            .is_some_and(|b| b.version.cmp_precedence(&self.version).is_eq());
        if !bundle_ready {
            return Ok(note(
                "the Woven bundle is not verified at this server's version",
            ));
        }
        let mut rollout = if let Some(rollout) = open {
            rollout
        } else {
            let settle = confirmed_at + time::Duration::try_from(SETTLE_DELAY)?;
            let row = RolloutRow {
                id: gw_db::new_id(),
                version: self.version.to_string(),
                state: repo::WAITING.to_owned(),
                settle_until: timestamp(settle),
                pause_reason: None,
                created_at: timestamp(now),
                updated_at: timestamp(now),
                ended_at: None,
            };
            repo.create(&row).await?;
            repo.prune(KEEP_ENDED).await?;
            tracing::info!(version = %self.version, "automatic Woven rollout opened");
            row
        };
        if rollout.state == repo::WAITING {
            let settle = parse_timestamp(&rollout.settle_until).unwrap_or(now);
            if now < settle {
                return Ok(note(&format!(
                    "waiting until {} before pushing Woven {}",
                    rollout.settle_until, rollout.version
                )));
            }
            repo.set_state(&rollout.id, repo::RUNNING, None, &timestamp(now))
                .await?;
            repo::RUNNING.clone_into(&mut rollout.state);
        }
        self.enlist(&rollout, now).await?;
        if rollout.state == repo::PAUSED {
            return Ok(note(&format!(
                "paused: {}",
                rollout
                    .pause_reason
                    .as_deref()
                    .unwrap_or("an update failed")
            )));
        }
        if let Some(failure) = self.settle_pushed(&rollout, now).await? {
            repo.set_state(&rollout.id, repo::PAUSED, Some(&failure), &timestamp(now))
                .await?;
            self.notify_paused(&rollout.version, &failure).await;
            return Ok(note(&format!("paused: {failure}")));
        }
        self.next_batch(&rollout, now).await
    }

    async fn end(
        &self,
        rollout: &RolloutRow,
        state: &str,
        reason: Option<&str>,
        now: OffsetDateTime,
    ) -> anyhow::Result<()> {
        let repo = self.repo();
        let at = timestamp(now);
        if let Some(reason) = reason {
            repo.skip_queued(&rollout.id, reason, &at).await?;
        }
        repo.set_state(&rollout.id, state, reason, &at).await?;
        tracing::info!(version = %rollout.version, state, "automatic Woven rollout ended");
        Ok(())
    }

    /// Queue newly eligible hosts and re-check skipped ones.
    async fn enlist(&self, rollout: &RolloutRow, now: OffsetDateTime) -> anyhow::Result<()> {
        let repo = self.repo();
        let rows: HashMap<String, RolloutHostRow> = repo
            .hosts(&rollout.id)
            .await?
            .into_iter()
            .map(|r| (r.host_id.clone(), r))
            .collect();
        let mut next_position = rows.values().map(|r| r.position).max().unwrap_or(0) + 1;
        let pusher = self.pusher();
        for host in SqlHostRepo::new(self.db.clone()).list().await? {
            let existing = rows.get(&host.id);
            if existing.is_some_and(|r| r.state != host::SKIPPED) {
                continue;
            }
            if !host.enabled || !self.woven.hub().is_online(&host.id) {
                continue;
            }
            let verdict = match self.eligibility(&pusher, &host).await {
                Ok(verdict) => verdict,
                Err(error) => {
                    tracing::warn!(%error, host = %host.id, "cannot resolve a host's Woven update target");
                    continue;
                }
            };
            let (state, reason) = match verdict {
                None => (host::QUEUED, None),
                Some(reason) => (host::SKIPPED, Some(reason)),
            };
            if let Some(row) = existing {
                if row.state == state && row.reason == reason {
                    continue;
                }
                let mut row = row.clone();
                if state == host::QUEUED {
                    row.position = next_position;
                    next_position += 1;
                }
                state.clone_into(&mut row.state);
                row.reason = reason;
                row.updated_at = timestamp(now);
                repo.update_host(&row).await?;
            } else {
                repo.add_host(&RolloutHostRow {
                    rollout_id: rollout.id.clone(),
                    host_id: host.id.clone(),
                    position: next_position,
                    batch: None,
                    state: state.to_owned(),
                    reason,
                    command_id: None,
                    attempts: 0,
                    updated_at: timestamp(now),
                })
                .await?;
                next_position += 1;
            }
        }
        Ok(())
    }

    /// `None` when the host can be pushed V, else why not.
    async fn eligibility(&self, pusher: &Pusher, host: &HostRow) -> anyhow::Result<Option<String>> {
        let status = pusher.target(host).await.map_err(|e| match e {
            PushError::Internal(e) => e,
            PushError::Refused(r) => anyhow::anyhow!(r.message),
        })?;
        let reason = match status.state {
            UpdateState::UpToDate => Some("up_to_date".to_owned()),
            UpdateState::NewerThanTarget => Some("newer_than_target".to_owned()),
            UpdateState::Unavailable => Some(
                status
                    .reason
                    .clone()
                    .unwrap_or_else(|| "unavailable".to_owned()),
            ),
            UpdateState::Available => {
                if status.source.as_deref() != Some(SERVER) {
                    Some("release_target".to_owned())
                } else if status.fallback {
                    Some("fallback".to_owned())
                } else if status.previously_failed {
                    Some("previously_failed".to_owned())
                } else if !status
                    .version
                    .as_deref()
                    .is_some_and(|v| same_version(v, &self.version))
                {
                    Some("other_target".to_owned())
                } else {
                    None
                }
            }
        };
        Ok(reason)
    }

    /// Settle pushed hosts from their commands; the failure that pauses the rollout, if any.
    async fn settle_pushed(
        &self,
        rollout: &RolloutRow,
        now: OffsetDateTime,
    ) -> anyhow::Result<Option<String>> {
        let repo = self.repo();
        let rows = repo.hosts(&rollout.id).await?;
        let mut next_position = rows.iter().map(|r| r.position).max().unwrap_or(0) + 1;
        let mut failure = None;
        for mut row in rows.into_iter().filter(|r| r.state == host::PUSHED) {
            let Some(command_id) = row.command_id.clone() else {
                continue;
            };
            let Some(command) = self.woven.commands().get(&command_id).await? else {
                host::SKIPPED.clone_into(&mut row.state);
                row.reason = Some("the update command is gone".into());
                row.updated_at = timestamp(now);
                repo.update_host(&row).await?;
                continue;
            };
            match command.state.as_str() {
                SUCCEEDED => {
                    host::SUCCEEDED.clone_into(&mut row.state);
                    row.reason = None;
                }
                FAILED if command.error_code.as_deref() == Some(BUSY) => {
                    if row.attempts < MAX_ATTEMPTS {
                        host::QUEUED.clone_into(&mut row.state);
                        row.position = next_position;
                        next_position += 1;
                        row.reason = Some("busy; queued again".into());
                    } else {
                        host::SKIPPED.clone_into(&mut row.state);
                        row.reason = Some(format!(
                            "busy {MAX_ATTEMPTS} times: commands kept running on the host"
                        ));
                    }
                }
                FAILED | EXPIRED => {
                    let why = format!(
                        "the update of host {} {}: {}",
                        row.host_id,
                        if command.state == EXPIRED {
                            "expired"
                        } else {
                            "failed"
                        },
                        command
                            .message
                            .as_deref()
                            .or(command.error_code.as_deref())
                            .unwrap_or("no reason given")
                    );
                    host::FAILED.clone_into(&mut row.state);
                    row.reason = Some(why.clone());
                    failure.get_or_insert(why);
                }
                CANCELLED => {
                    host::SKIPPED.clone_into(&mut row.state);
                    row.reason = Some("the update was cancelled".into());
                }
                _ => continue,
            }
            row.updated_at = timestamp(now);
            repo.update_host(&row).await?;
        }
        Ok(failure)
    }

    async fn next_batch(
        &self,
        rollout: &RolloutRow,
        now: OffsetDateTime,
    ) -> anyhow::Result<TickReport> {
        let repo = self.repo();
        let rows = repo.hosts(&rollout.id).await?;
        if rows.iter().any(|r| r.state == host::PUSHED) {
            return Ok(note("waiting for the current batch"));
        }
        let canary_done = rows.iter().any(|r| r.state == host::SUCCEEDED);
        let size = if canary_done { BATCH_SIZE } else { 1 };
        let batch = rows.iter().filter_map(|r| r.batch).max().unwrap_or(0) + 1;
        let hosts: BTreeMap<String, HostRow> = SqlHostRepo::new(self.db.clone())
            .list()
            .await?
            .into_iter()
            .map(|h| (h.id.clone(), h))
            .collect();
        let updates = self.pusher();
        let mut report = TickReport::default();
        for mut row in rows.into_iter().filter(|r| r.state == host::QUEUED) {
            if report.pushed.len() >= size {
                break;
            }
            let Some(host_row) = hosts.get(&row.host_id) else {
                continue;
            };
            if !host_row.enabled || !self.woven.hub().is_online(&row.host_id) {
                continue;
            }
            let request = PushRequest {
                version: rollout.version.clone(),
                actor: CommandActor::System(AUTO_UPDATE),
                confirm_previously_failed: false,
                refuse_fallback: true,
                automatic: true,
            };
            match updates.push(host_row, &request).await {
                Ok(pushed) => {
                    host::PUSHED.clone_into(&mut row.state);
                    row.batch = Some(batch);
                    row.command_id = Some(pushed.command.id);
                    row.attempts += 1;
                    row.reason = None;
                    report.pushed.push(row.host_id.clone());
                }
                Err(PushError::Refused(refusal)) => {
                    host::SKIPPED.clone_into(&mut row.state);
                    row.reason = Some(refusal.reason.unwrap_or_else(|| refusal.code.to_owned()));
                }
                Err(PushError::Internal(error)) => {
                    tracing::warn!(%error, host = %row.host_id, "an automatic Woven push failed");
                    continue;
                }
            }
            row.updated_at = timestamp(now);
            repo.update_host(&row).await?;
        }
        report.note = if report.pushed.is_empty() {
            "no host to push".to_owned()
        } else {
            format!(
                "pushed Woven {} to {} host(s) in batch {batch}",
                rollout.version,
                report.pushed.len()
            )
        };
        Ok(report)
    }

    async fn notify_paused(&self, version: &str, reason: &str) {
        let notifier = Notifier::new(self.db.clone(), Arc::clone(&self.events));
        for user in super::bundle::update_holders(&self.db).await {
            let note = NewNotification::new(
                user,
                NotificationLevel::Warning,
                "The automatic Woven update paused",
            )
            .body(format!(
                "Woven {version} is not pushed to more hosts until you resume or cancel the rollout: {reason}"
            ))
            .link("/admin/updates");
            if let Err(error) = notifier.notify(note).await {
                tracing::warn!(%error, "cannot tell an admin about the paused Woven rollout");
            }
        }
    }

    /// Resume a paused rollout. `false` when no rollout is paused.
    pub async fn resume(&self, actor: AuditActor) -> anyhow::Result<bool> {
        let repo = self.repo();
        let Some(rollout) = repo.open().await?.filter(|r| r.state == repo::PAUSED) else {
            return Ok(false);
        };
        repo.set_state(&rollout.id, repo::RUNNING, None, &timestamp(self.now()))
            .await?;
        self.auth.audit(
            AuditEvent::new("update.woven_auto_rollout_resume", actor)
                .target("woven_auto_rollout", rollout.id.clone())
                .summary(format!(
                    "resumed the automatic Woven {} rollout",
                    rollout.version
                ))
                .changes(json!({ "version": rollout.version })),
        );
        Ok(true)
    }

    /// Cancel the open rollout; queued hosts are skipped and running updates finish.
    /// `false` when no rollout is open.
    pub async fn cancel(&self, actor: AuditActor) -> anyhow::Result<bool> {
        let Some(rollout) = self.repo().open().await? else {
            return Ok(false);
        };
        self.end(
            &rollout,
            repo::CANCELLED,
            Some("cancelled by an admin"),
            self.now(),
        )
        .await?;
        self.auth.audit(
            AuditEvent::new("update.woven_auto_rollout_cancel", actor)
                .target("woven_auto_rollout", rollout.id.clone())
                .summary(format!(
                    "cancelled the automatic Woven {} rollout",
                    rollout.version
                ))
                .changes(json!({ "version": rollout.version })),
        );
        Ok(true)
    }
}

fn same_version(text: &str, version: &Version) -> bool {
    Version::parse(text).is_ok_and(|v| v.cmp_precedence(version).is_eq())
}

fn note(text: &str) -> TickReport {
    TickReport {
        pushed: Vec::new(),
        note: text.to_owned(),
    }
}

/// The registered job.
#[derive(Debug)]
pub struct AutoRolloutJob {
    rollout: Option<AutoRollout>,
}

impl AutoRolloutJob {
    /// The job over `deps`; it does nothing without Woven or settings.
    pub fn new(deps: &JobDeps) -> Self {
        let rollout = deps.woven.as_ref().map(|woven| {
            AutoRollout::new(
                deps.db.clone(),
                Arc::clone(woven),
                Arc::clone(&deps.auth),
                deps.settings.clone(),
                deps.events
                    .clone()
                    .unwrap_or_else(|| Arc::new(EventBus::default())),
                UpdatePaths::for_config(&deps.config),
            )
            .with_updates(deps.updates.clone())
        });
        Self { rollout }
    }
}

impl Job for AutoRolloutJob {
    fn name(&self) -> &'static str {
        "updates.woven_auto_rollout"
    }

    fn description(&self) -> &'static str {
        "Push the bundled Woven version to hosts in staged batches after a confirmed server update; off with updates.woven_auto_update"
    }

    fn schedule(&self) -> Schedule {
        Schedule::Interval(INTERVAL)
    }

    fn run<'a>(&'a self, _ctx: &'a JobContext) -> JobFuture<'a> {
        Box::pin(async move {
            let Some(rollout) = &self.rollout else {
                return Ok(JobReport::new("Woven is not running"));
            };
            let report = rollout.tick().await?;
            Ok(JobReport::new(report.note))
        })
    }
}

/// One host as an automatic rollout would treat it now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preview {
    /// The host.
    pub host_id: String,
    /// Its name.
    pub name: String,
    /// `None` when it would be pushed (offline hosts once they connect), else why not.
    pub skip_reason: Option<String>,
    /// Whether it is connected now.
    pub online: bool,
}

impl AutoRollout {
    /// Every host as a rollout for this server's version would treat it now, for the
    /// confirmation of the setting.
    pub async fn preview(&self) -> anyhow::Result<Vec<Preview>> {
        let pusher = self.pusher();
        let mut previews = Vec::new();
        for host in SqlHostRepo::new(self.db.clone()).list().await? {
            let online = self.woven.hub().is_online(&host.id);
            let skip_reason = if host.enabled {
                self.eligibility(&pusher, &host).await?
            } else {
                Some("disabled".to_owned())
            };
            previews.push(Preview {
                host_id: host.id,
                name: host.name,
                skip_reason,
                online,
            });
        }
        Ok(previews)
    }

    /// The rollout shown on the updates page: the open one, else the newest; with its hosts.
    pub async fn current(&self) -> anyhow::Result<Option<(RolloutRow, Vec<RolloutHostRow>)>> {
        let repo = self.repo();
        let rollout = match repo.open().await? {
            Some(open) => Some(open),
            None => repo.latest().await?,
        };
        let Some(rollout) = rollout else {
            return Ok(None);
        };
        let hosts = repo.hosts(&rollout.id).await?;
        Ok(Some((rollout, hosts)))
    }

    /// Whether the setting is on.
    pub fn is_enabled(&self) -> bool {
        self.enabled()
    }

    /// The configured Woven update source.
    pub fn configured_source(&self) -> String {
        self.source()
    }

    /// The version a rollout pushes: this server's.
    pub fn version(&self) -> &Version {
        &self.version
    }
}
