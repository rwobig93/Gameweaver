//! The self-update service: pre-check, apply and rollback requests, the hand-over to the
//! privileged helper, and what a booting server does for an open attempt.
//!
//! Apply: pre-check (install kind, failed versions, disk space, the PostgreSQL client tools
//! or the admin's acknowledgment) before anything is downloaded, stopped or snapshotted;
//! then download and verify into the spool, enter maintenance, snapshot the database, write
//! `update-request.json` and start the helper. From the hand-over on, the helper's published
//! status decides; the server mirrors it, stays in maintenance until it shows a terminal
//! phase and, after a restart, confirms its own health for the attempt.
//!
//! Boot: [`prepare_boot`] runs before the database is opened. When the published status asks
//! this version to restore the snapshot (`db_restore_required`), it restores it before any
//! migration and writes `restore.json`; a snapshot already restored (recorded in the
//! restored database and in the spool) is never restored again.

use std::future::Future;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::http::StatusCode;
use gw_common::paths::Confined;
use gw_db::Db;
use gw_db::repo::updates::{SOURCE_ROLLBACK, SqlUpdateRepo, UpdateRepo};
use gw_protocol::browser::NotificationLevel;
use gw_update::download::{DownloadLimits, VerifiedArtifact};
use gw_update::records::{
    Attempt, DbKind, NoDbRollbackAck, Outcome, Phase, PublishedStatus, Record, RestoreReport,
    UpdateAction, UpdateRequest,
};
use gw_update::{Artifact, Component, InstallKind, Manifest, Version};
use gw_update_helper::HelperComponent;
use gw_update_helper::apply::{PREVIOUS_PACKAGE, PREVIOUS_SUMS, PREVIOUS_SUMS_SIG};
use jiff::Timestamp;
use serde::Serialize;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::check::{
    Checked, LatestRelease, UpdateCheckResult, UpdateChecker, UpdateSource, UpdateSourceKind,
    host_of,
};
use super::db_restore::{self, RestoreContext, RestoreOutcome, UndoneChange};
use super::db_snapshot::{self, PgAccess};
use super::helper_status::{self, Duty};
use super::maintenance::Maintenance;
use super::pg_tools::{self, PgToolProblem, ToolUse};
use super::progress::{self, Progress, ServicePhase, UpdateAck, UpdateLogLine, UpdateState};
use super::{Install, UpdatePaths, running_target, running_version};
use crate::app::AppState;
use crate::audit::{AuditActor, AuditEvent};
use crate::auth::AuthState;
use crate::config::ServerConfig;
use crate::error::ApiError;
use crate::events::EventBus;
use crate::notifications::event::{EventKind, NotifyEvent};
use crate::notifications::{NewNotification, Notifier};
use crate::rbac::catalog::Verb;
use crate::settings::Settings;

/// How long after a confirmed update a rollback may still restore the database snapshot.
pub const DB_ROLLBACK_WINDOW: Duration = Duration::from_hours(7 * 24);
/// How long the health self-check waits for the listeners and the database.
const HEALTH_WAIT: Duration = Duration::from_secs(60);
/// Poll interval of the published status while an attempt is open.
const POLL_OPEN: Duration = Duration::from_secs(2);
/// Poll interval otherwise.
const POLL_IDLE: Duration = Duration::from_secs(30);
/// Largest artifact downloaded.
const MAX_ARTIFACT_BYTES: u64 = 1024 * 1024 * 1024;
/// Free space kept on top of what an update needs.
const DISK_MARGIN: u64 = 64 * 1024 * 1024;
/// Spool names of the manifest and its signature.
const MANIFEST_FILE: &str = "manifest.json";
const SIGNATURE_FILE: &str = "manifest.json.minisig2";

/// Error codes of refused update requests.
pub mod codes {
    /// The install is a container.
    pub const DOCKER: &str = "docker_install";
    /// The install cannot update itself (no installer, untrusted install-kind file).
    pub const UNAVAILABLE: &str = "self_update_unavailable";
    /// No verified newer release matches the request.
    pub const NO_UPDATE: &str = "no_update_available";
    /// The version failed before; the request must confirm it.
    pub const FAILED_BEFORE: &str = "version_previously_failed";
    /// The PostgreSQL client tools are missing, untrusted or too old.
    pub const PG_TOOLS_MISSING: &str = "pg_tools_missing";
    /// The database role cannot drop and recreate Gameweaver's schema.
    pub const PG_RESTORE_NOT_PERMITTED: &str = "pg_restore_not_permitted";
    /// Not enough free disk space.
    pub const DISK: &str = "insufficient_disk_space";
    /// Another attempt is open.
    pub const BUSY: &str = "update_in_progress";
    /// Nothing can be rolled back.
    pub const NO_ROLLBACK: &str = "rollback_unavailable";
    /// A binary-only rollback needs the acknowledgment.
    pub const ACK_REQUIRED: &str = "ack_no_db_rollback_required";
}

/// Why a rollback that restores the database cannot run, and what to do about it.
fn restore_refusal(code: &str, problem: &PgToolProblem) -> String {
    let fix = if code == codes::PG_TOOLS_MISSING {
        "install pg_dump and pg_restore that fit the database server, or name their folder in updates.pg_bin_dir and restart"
    } else {
        "correct this on the database server"
    };
    format!(
        "{}: {}; the rollback restores the database, so it cannot run: {fix}, then try again",
        problem.tool, problem.reason
    )
}

/// Withdraws a rollback that would restore the database when `pg` says it cannot.
fn require_restore(
    plan: UpdateRollbackView,
    pg: Option<&(&'static str, PgToolProblem)>,
) -> UpdateRollbackView {
    match pg {
        Some((code, problem)) if plan.mode == UpdateRollbackMode::WithDatabase => {
            UpdateRollbackView {
                mode: UpdateRollbackMode::None,
                reason: Some(restore_refusal(code, problem)),
                db_window_ends_at: None,
                ..plan
            }
        }
        _ => plan,
    }
}

fn conflict(code: &'static str, message: impl Into<String>) -> ApiError {
    ApiError::Coded {
        status: StatusCode::CONFLICT,
        code,
        message: message.into(),
    }
}

/// Starts the helper through the narrow grant.
pub trait HelperLauncher: Send + Sync {
    /// Starts the helper without waiting for it.
    fn start(&self) -> Result<(), String>;
    /// Whether it runs.
    fn is_running(&self) -> Result<bool, String>;
}

/// The real launcher: `systemctl start gameweaver-update@server` or `StartService`.
#[derive(Debug, Default)]
pub struct SystemLauncher;

impl HelperLauncher for SystemLauncher {
    fn start(&self) -> Result<(), String> {
        gw_update_helper::launch::start(HelperComponent::Server).map_err(|e| e.0)
    }

    fn is_running(&self) -> Result<bool, String> {
        gw_update_helper::launch::is_running(HelperComponent::Server).map_err(|e| e.0)
    }
}

/// Boxed future of a [`Fetch`].
pub type FetchFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'a>>;

/// Downloads release files into the spool.
pub trait Fetch: Send + Sync {
    /// Downloads `artifact` into `dir` and checks its size and SHA-256.
    fn artifact<'a>(&'a self, artifact: &'a Artifact, dir: &'a Path) -> FetchFuture<'a, PathBuf>;
    /// Fetches a small file.
    fn bytes<'a>(&'a self, url: &'a str, cap: usize) -> FetchFuture<'a, Vec<u8>>;
    /// The `Content-Length` of `url`, for files listed by hash only.
    fn content_length<'a>(&'a self, url: &'a str) -> FetchFuture<'a, u64>;
}

/// Downloads over the SSRF-guarded client; private addresses only as allowed by
/// `net.allowed_private_hosts`.
#[derive(Debug, Default)]
pub struct NetFetch {
    settings: Option<Arc<Settings>>,
}

impl NetFetch {
    /// A fetcher following the allowlist in `settings`.
    pub fn new(settings: Option<Arc<Settings>>) -> Self {
        Self { settings }
    }

    fn builder(&self) -> gw_common::net::NetClientBuilder {
        let entries: Vec<String> = self
            .settings
            .as_ref()
            .and_then(|s| {
                s.get::<Vec<String>>(crate::auth::oidc::ALLOWED_PRIVATE_HOSTS)
                    .ok()
            })
            .unwrap_or_default();
        let (list, _) = gw_common::net::HostAllowlist::parse(&entries);
        gw_common::net::NetClientBuilder::new(gw_common::net::SharedAllowlist::new(list))
    }
}

impl Fetch for NetFetch {
    fn artifact<'a>(&'a self, artifact: &'a Artifact, dir: &'a Path) -> FetchFuture<'a, PathBuf> {
        Box::pin(async move {
            let client = self
                .builder()
                .timeout(Duration::from_hours(1))
                .build()
                .map_err(|e| e.to_string())?;
            let staged: VerifiedArtifact = gw_update::download::download(
                &client,
                artifact,
                dir,
                DownloadLimits {
                    max_size: MAX_ARTIFACT_BYTES,
                },
            )
            .await
            .map_err(|e| format!("{}: {e}", artifact.file_name()))?;
            Ok(staged.path().to_path_buf())
        })
    }

    fn bytes<'a>(&'a self, url: &'a str, cap: usize) -> FetchFuture<'a, Vec<u8>> {
        Box::pin(async move {
            let client = self
                .builder()
                .timeout(Duration::from_secs(120))
                .build()
                .map_err(|e| e.to_string())?;
            let response = client
                .get(url)
                .map_err(|e| e.to_string())?
                .send(cap)
                .await
                .map_err(|e| e.to_string())?;
            if !response.status.is_success() {
                return Err(format!("{url} answered {}", response.status.as_u16()));
            }
            Ok(response.body)
        })
    }

    fn content_length<'a>(&'a self, url: &'a str) -> FetchFuture<'a, u64> {
        Box::pin(async move {
            let client = self
                .builder()
                .timeout(Duration::from_secs(120))
                .build()
                .map_err(|e| e.to_string())?;
            let response = client
                .get(url)
                .map_err(|e| e.to_string())?
                .stream()
                .await
                .map_err(|e| e.to_string())?;
            if !response.status.is_success() {
                return Err(format!("{url} answered {}", response.status.as_u16()));
            }
            response
                .headers
                .get("content-length")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok())
                .ok_or_else(|| format!("{url} sent no length"))
        })
    }
}

/// Where the installed release's copy of a package is, derived from the new release's URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviousPackage {
    base: String,
    file_name: String,
}

impl PreviousPackage {
    /// The `installed` counterpart of `new`, a package of release `to`. The URL must keep the
    /// package directly in a `<version>` directory (generic package registry) or a
    /// `v<version>` one (release tag); only that segment and the file name change.
    pub fn locate(new: &Artifact, to: &Version, installed: &Version) -> Option<Self> {
        let (to, installed) = (to.to_string(), installed.to_string());
        let dir = new.url().strip_suffix(new.file_name())?.strip_suffix('/')?;
        let (parent, segment) = dir.rsplit_once('/')?;
        let prefix = segment.strip_suffix(to.as_str())?;
        if !matches!(prefix, "" | "v") || !parent.starts_with("https://") {
            return None;
        }
        Some(Self {
            base: format!("{parent}/{prefix}{installed}"),
            file_name: new.file_name().replace(&to, &installed),
        })
    }

    /// The package's URL.
    pub fn url(&self) -> String {
        format!("{}/{}", self.base, self.file_name)
    }

    /// Downloads the package and its signed `SHA256SUMS` into `spool` under the names the
    /// helper reads. A failure can leave a partial set behind.
    pub async fn stage(&self, fetch: &dyn Fetch, spool: &Path) -> Result<(), String> {
        let base = &self.base;
        let sums = fetch
            .bytes(&format!("{base}/SHA256SUMS"), 1024 * 1024)
            .await?;
        let sig = fetch
            .bytes(
                &format!("{base}/SHA256SUMS.minisig2"),
                gw_update::verify::MAX_SIGNATURE_BYTES,
            )
            .await?;
        let text = String::from_utf8_lossy(&sums).into_owned();
        let sha = sums_entry(&text, &self.file_name)
            .ok_or_else(|| format!("{} is not listed in SHA256SUMS", self.file_name))?;
        let package_url = self.url();
        let size = fetch.content_length(&package_url).await?;
        let artifact = Artifact::new(
            gw_update::Scope::Release,
            "previous package",
            &package_url,
            &sha,
            size,
        )
        .map_err(|e| e.to_string())?;
        let dir = Confined::open_root(spool).map_err(|e| e.to_string())?;
        gw_common::atomic::write(&dir, PREVIOUS_SUMS, &sums).map_err(|e| e.to_string())?;
        gw_common::atomic::write(&dir, PREVIOUS_SUMS_SIG, &sig).map_err(|e| e.to_string())?;
        let path = fetch.artifact(&artifact, spool).await?;
        let _ = dir.remove(PREVIOUS_PACKAGE);
        std::fs::rename(&path, spool.join(PREVIOUS_PACKAGE)).map_err(|e| e.to_string())
    }
}

/// What the booting server found and did before opening the database.
#[derive(Debug, Clone, Default)]
pub struct BootReport {
    /// The published status at boot.
    pub status: Option<PublishedStatus>,
    /// What this binary has to do for the open attempt.
    pub duty: Option<Duty>,
    /// The restore run at boot, if any.
    pub restored: Option<RestoreOutcome>,
}

/// Before the database is opened: reads the helper's published status and, when it asks this
/// version to restore the database snapshot, restores it and writes `restore.json`.
pub async fn prepare_boot(config: &ServerConfig) -> anyhow::Result<BootReport> {
    let paths = UpdatePaths::for_config(config);
    if paths.detect_install().managed().is_none() {
        return Ok(BootReport::default());
    }
    prepare_boot_with(config, &paths).await
}

/// [`prepare_boot`] with explicit paths.
pub async fn prepare_boot_with(
    config: &ServerConfig,
    paths: &UpdatePaths,
) -> anyhow::Result<BootReport> {
    let status = helper_status::read_or_log(&paths.status_file);
    let attempt = status.as_ref().and_then(|s| s.attempt.as_ref());
    let duty = helper_status::duty(attempt, &running_version());
    let mut report = BootReport {
        duty: Some(duty.clone()),
        status: status.clone(),
        restored: None,
    };
    let (Duty::RestoreDatabase, Some(attempt)) = (&duty, attempt) else {
        return Ok(report);
    };
    let Some(snapshot) = attempt.db_snapshot.clone() else {
        return Ok(report);
    };
    super::ensure_private_dir(&paths.spool)?;
    let spool = Confined::open_root(&paths.spool)?;
    if RestoreReport::load(&spool)
        .ok()
        .flatten()
        .is_some_and(|r| r.ok && r.snapshot_sha256 == snapshot.sha256)
    {
        tracing::info!("the database snapshot was restored already");
        return Ok(report);
    }
    let (from, to) = match attempt.action {
        UpdateAction::Apply => (attempt.to.to_string(), attempt.from.to_string()),
        UpdateAction::Rollback => (attempt.from.to_string(), attempt.to.to_string()),
    };
    tracing::warn!(%from, %to, "restoring the pre-update database snapshot");
    let pg = PgAccess::new(&config.database_url(), config.updates.pg_bin_dir.clone());
    let context = RestoreContext {
        source: SOURCE_ROLLBACK,
        actor: AuditActor::System { name: "update" },
        from_version: Some(from),
        to_version: Some(to),
    };
    let result = db_restore::restore(
        &crate::database::db_config(config),
        &snapshot,
        &pg,
        &context,
    )
    .await;
    let restore_report = RestoreReport {
        snapshot_sha256: snapshot.sha256.clone(),
        restored_at: Timestamp::now(),
        ok: result.is_ok(),
        error: result.as_ref().err().map(ToString::to_string),
    };
    restore_report.store(&spool)?;
    let outcome =
        result.map_err(|e| anyhow::anyhow!("restoring the database snapshot failed: {e}"))?;
    tracing::warn!(
        carried_over = outcome.carried_over,
        sessions_revoked = outcome.sessions_revoked,
        "the database snapshot was restored"
    );
    report.restored = Some(outcome);
    Ok(report)
}

/// Builds the update service, enters maintenance when an attempt is open, and attaches it.
pub async fn start(state: AppState, boot: BootReport) -> anyhow::Result<AppState> {
    let paths = UpdatePaths::for_config(&state.config);
    let service = UpdateService::new(
        &state,
        paths,
        boot,
        Arc::new(SystemLauncher),
        Arc::new(NetFetch::new(state.settings.clone())),
    )?;
    let service = Arc::new(service);
    service.enter_boot_maintenance().await;
    if let Ok(woven) = state.woven() {
        service
            .maintenance
            .attach_commands(Arc::clone(woven.commands()))
            .await;
    }
    Ok(state.with_updates(service))
}

/// The server's self-update.
pub struct UpdateService {
    paths: UpdatePaths,
    install: Install,
    target: Option<gw_update::Target>,
    version: Version,
    db: Db,
    pg: PgAccess,
    sqlite_file: Option<PathBuf>,
    settings: Option<Arc<Settings>>,
    events: Arc<EventBus>,
    auth: Arc<AuthState>,
    email: std::sync::OnceLock<Arc<crate::email::EmailService>>,
    maintenance: Maintenance,
    progress: Progress,
    checker: UpdateChecker,
    launcher: Arc<dyn HelperLauncher>,
    fetch: Arc<dyn Fetch>,
    busy: Arc<tokio::sync::Mutex<()>>,
    awaiting: Mutex<Option<Timestamp>>,
    boot: BootReport,
    shutdown: CancellationToken,
}

impl std::fmt::Debug for UpdateService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpdateService")
            .field("install", &self.install)
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

impl UpdateService {
    /// A service for `state` with `paths`; tests pass fakes for the launcher and fetcher.
    pub fn new(
        state: &AppState,
        paths: UpdatePaths,
        boot: BootReport,
        launcher: Arc<dyn HelperLauncher>,
        fetch: Arc<dyn Fetch>,
    ) -> anyhow::Result<Self> {
        let db = state.db().map_err(|e| anyhow::anyhow!("{e}"))?.clone();
        let install = paths.detect_install();
        let checker = UpdateChecker::new(state.settings.clone(), paths.check_cache());
        Ok(Self {
            progress: Progress::load(&paths.state_file(), Arc::clone(&state.events)),
            pg: PgAccess::new(
                &state.config.database_url(),
                state.config.updates.pg_bin_dir.clone(),
            ),
            sqlite_file: db_restore::sqlite_file(&state.config.database_url()),
            install,
            target: running_target(),
            version: running_version(),
            db,
            settings: state.settings.clone(),
            events: Arc::clone(&state.events),
            auth: Arc::clone(&state.auth),
            email: state
                .email
                .clone()
                .map_or_else(std::sync::OnceLock::new, std::sync::OnceLock::from),
            maintenance: Maintenance::default(),
            checker,
            launcher,
            fetch,
            busy: Arc::new(tokio::sync::Mutex::new(())),
            awaiting: Mutex::new(None),
            boot,
            shutdown: state.shutdown.clone(),
            paths,
        })
    }

    /// Replace the checker; tests point it at a local server.
    #[must_use]
    pub fn with_checker(mut self, checker: UpdateChecker) -> Self {
        self.checker = checker;
        self
    }

    /// Use `version` as the running version; tests use it to match the signed fixtures.
    #[must_use]
    pub fn with_version(mut self, version: Version) -> Self {
        self.version = version;
        self
    }

    /// Attach the email service, which starts after the job scheduler.
    pub fn attach_email(&self, email: Arc<crate::email::EmailService>) {
        let _ = self.email.set(email);
    }

    /// Use `install` and `target` instead of the detected ones; tests use it because the
    /// install-kind file must be owned by root or the administrators.
    #[must_use]
    pub fn with_install(mut self, install: Install, target: Option<gw_update::Target>) -> Self {
        self.install = install;
        self.target = target;
        self
    }

    /// Maintenance mode.
    pub fn maintenance(&self) -> &Maintenance {
        &self.maintenance
    }

    /// How this server was installed.
    pub fn install(&self) -> &Install {
        &self.install
    }

    /// The paths in use.
    pub fn paths(&self) -> &UpdatePaths {
        &self.paths
    }

    /// The checker.
    pub fn checker(&self) -> &UpdateChecker {
        &self.checker
    }

    fn setting_i64(&self, key: &str, default: i64) -> i64 {
        self.settings
            .as_ref()
            .and_then(|s| s.get::<i64>(key).ok())
            .unwrap_or(default)
    }

    fn published(&self) -> Option<PublishedStatus> {
        helper_status::read_or_log(&self.paths.status_file)
    }

    fn set_awaiting(&self, since: Option<Timestamp>) {
        *self.awaiting.lock().unwrap_or_else(PoisonError::into_inner) = since;
    }

    fn awaiting(&self) -> Option<Timestamp> {
        *self.awaiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Enters maintenance when the attempt in the boot report is still open.
    pub async fn enter_boot_maintenance(&self) {
        let attempt = self
            .boot
            .status
            .as_ref()
            .and_then(|s| s.attempt.as_ref())
            .filter(|a| !a.phase().is_terminal());
        if let Some(attempt) = attempt {
            self.set_awaiting(Some(attempt.at));
            self.maintenance
                .enter(format!("update to {} in progress", attempt.to))
                .await;
        }
    }

    /// After the listeners are bound: confirm this version's health for an open attempt,
    /// start the helper again (recover mode) when it is not running, and watch the published
    /// status until the attempt ends.
    pub fn after_listen(self: &Arc<Self>, http: SocketAddr) {
        let service = Arc::clone(self);
        tokio::spawn(async move {
            service.boot_duties(http).await;
            service.watch().await;
        });
    }

    async fn boot_duties(&self, http: SocketAddr) {
        let attempt = self
            .published()
            .and_then(|s| s.attempt)
            .filter(|a| !a.phase().is_terminal());
        let Some(attempt) = attempt else {
            return;
        };
        let duty = helper_status::duty(Some(&attempt), &self.version);
        if matches!(duty, Duty::ConfirmHealth | Duty::RestoreDatabase) {
            match self.health_self_check(http).await {
                Ok(()) => self.confirm_healthy(),
                Err(error) => {
                    self.progress
                        .log(&format!("health self-check failed: {error}"));
                    tracing::error!(%error, "the health self-check failed; the update helper will roll back");
                }
            }
        }
        match self.launcher.is_running() {
            Ok(true) => {}
            Ok(false) => {
                self.progress
                    .log("the update helper is not running; starting it to recover the attempt");
                if let Err(error) = self.launcher.start() {
                    tracing::error!(%error, "cannot start the update helper in recover mode");
                    self.progress
                        .log(&format!("cannot start the update helper: {error}"));
                }
            }
            Err(error) => tracing::warn!(%error, "cannot tell whether the update helper runs"),
        }
    }

    /// Writes `health.json` for the running version.
    pub fn confirm_healthy(&self) {
        let result = Confined::open_root(&self.paths.spool)
            .map_err(|e| e.to_string())
            .and_then(|spool| {
                gw_update::records::confirm_healthy(&spool, &self.version)
                    .map_err(|e| e.to_string())
            });
        match result {
            Ok(()) => self
                .progress
                .log(&format!("{} started and reported healthy", self.version)),
            Err(error) => tracing::error!(%error, "cannot write health.json"),
        }
    }

    async fn health_self_check(&self, http: SocketAddr) -> Result<(), String> {
        let target = match http {
            SocketAddr::V4(a) if a.ip().is_unspecified() => {
                SocketAddr::from(([127, 0, 0, 1], a.port()))
            }
            SocketAddr::V6(a) if a.ip().is_unspecified() => {
                SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, a.port()))
            }
            other => other,
        };
        let deadline = tokio::time::Instant::now() + HEALTH_WAIT;
        loop {
            let listening = tokio::net::TcpStream::connect(target).await.is_ok();
            let db = self.db.ping().await.is_ok();
            if listening && db {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(format!("listener up: {listening}, database answers: {db}"));
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    /// Mirrors the published status until shutdown, leaving maintenance when the awaited
    /// attempt ends.
    pub async fn watch(&self) {
        let mut last: Option<(Phase, Timestamp)> = None;
        loop {
            self.poll_once(&mut last).await;
            let wait = if self.maintenance.is_on() || self.awaiting().is_some() {
                POLL_OPEN
            } else {
                POLL_IDLE
            };
            tokio::select! {
                () = self.shutdown.cancelled() => return,
                () = tokio::time::sleep(wait) => {}
            }
        }
    }

    /// One look at the published status.
    pub async fn poll_once(&self, last: &mut Option<(Phase, Timestamp)>) {
        let Some(attempt) = self.published().and_then(|s| s.attempt) else {
            return;
        };
        let key = (attempt.phase(), attempt.at);
        if *last != Some(key) {
            *last = Some(key);
            let phase = progress::helper_phase_name(&attempt);
            let owned = self.progress.get().is_some_and(|s| s.owns(&attempt));
            if owned {
                self.progress.update(|s| {
                    s.helper_phase = Some(attempt.phase());
                    s.push_log(&format!("update helper: {phase}"));
                });
            }
            self.progress.announce(&phase);
        }
        let Some(since) = self.awaiting() else {
            return;
        };
        if attempt.phase().is_terminal() && attempt.at.as_second() + 5 >= since.as_second() {
            self.set_awaiting(None);
            self.on_terminal(&attempt).await;
        }
    }

    async fn on_terminal(&self, attempt: &Attempt) {
        let outcome = attempt.outcome().map_or("ended", progress::outcome_name);
        let level = SqlUpdateRepo::new(self.db.clone())
            .migration_level()
            .await
            .ok()
            .flatten();
        let confirmed = attempt.phase() == Phase::Confirmed;
        self.progress.update(|s| {
            if s.owns(attempt) {
                if confirmed {
                    s.confirmed_at = Some(Timestamp::now());
                    s.migration_level_after = level;
                }
                s.push_log(&format!("the attempt ended: {outcome}"));
            }
        });
        if confirmed {
            let keep = usize::try_from(self.setting_i64(super::KEEP_SNAPSHOTS, 1)).unwrap_or(1);
            let current = attempt.db_snapshot.as_ref().map(|s| PathBuf::from(&s.path));
            db_snapshot::prune(&self.paths.spool, keep, current.as_deref());
        }
        self.maintenance.leave().await;
        self.progress
            .announce(&progress::helper_phase_name(attempt));
    }

    // ----- check -------------------------------------------------------------------------

    /// Runs one update check, notifies, and starts an automatic install when enabled.
    pub async fn run_check(self: &Arc<Self>) -> String {
        let status = self.published();
        let trust = helper_status::trust(status.as_ref());
        let run = self.checker.check(&self.version, &trust).await;
        let from = match (&run.source, &run.fallback_reason) {
            (Some(source), Some(reason)) => {
                format!(
                    " (answered by the fallback {}, because {reason})",
                    source.url
                )
            }
            _ => String::new(),
        };
        let report = self.act_on(run.checked, run.source.as_ref(), &trust).await;
        format!("{report}{from}")
    }

    async fn act_on(
        self: &Arc<Self>,
        checked: Checked,
        source: Option<&UpdateSource>,
        trust: &gw_update::TrustState,
    ) -> String {
        match checked {
            Checked::Skipped(UpdateCheckResult::Disabled) => "update check is off".into(),
            Checked::Skipped(_) => "no manifest URL is set".into(),
            Checked::UpToDate => format!("{} is up to date", self.version),
            Checked::Failed(error) => format!("the manifest could not be fetched: {error}"),
            Checked::Refused { error, alert } => {
                if alert {
                    self.alert_refused(&error, source).await;
                }
                format!("the manifest was refused: {error}")
            }
            Checked::Available { release, new } => {
                if new {
                    self.notify_available(&release).await;
                }
                let failed = Version::parse(&release.version).is_ok_and(|v| trust.is_failed(&v));
                if self.auto_install() && !failed {
                    let options = ApplyOptions {
                        version: release.version.clone(),
                        ack_no_db_rollback: false,
                        confirm_failed_version: false,
                    };
                    match Arc::clone(self)
                        .apply(
                            AuditActor::System {
                                name: "auto-install",
                            },
                            None,
                            options,
                        )
                        .await
                    {
                        Ok(()) => {
                            return format!(
                                "{} is available; installing automatically",
                                release.version
                            );
                        }
                        Err(error) => {
                            return format!(
                                "{} is available; automatic install refused: {error}",
                                release.version
                            );
                        }
                    }
                }
                format!("{} is available", release.version)
            }
        }
    }

    fn auto_install(&self) -> bool {
        self.settings
            .as_ref()
            .and_then(|s| s.get::<bool>(super::AUTO_INSTALL).ok())
            .unwrap_or(false)
    }

    /// Enabled accounts holding `system.update`.
    pub async fn update_holders(&self) -> Vec<String> {
        let ids = match SqlUpdateRepo::new(self.db.clone()).enabled_user_ids().await {
            Ok(ids) => ids,
            Err(error) => {
                tracing::warn!(%error, "cannot list the accounts to notify about updates");
                return Vec::new();
            }
        };
        let mut holders = Vec::new();
        for id in ids {
            match crate::rbac::principal::EffectiveGrants::load(&self.db, &id).await {
                Ok(grants) if grants.has(Verb::SystemUpdate, None) => holders.push(id),
                Ok(_) => {}
                Err(error) => tracing::warn!(%error, "cannot load the grants of an account"),
            }
        }
        holders
    }

    async fn notify_available(&self, release: &LatestRelease) {
        let recipients = self.update_holders().await;
        if recipients.is_empty() {
            return;
        }
        let event = NotifyEvent {
            kind: EventKind::UpdateAvailable,
            level: NotificationLevel::Info,
            title: format!("Gameweaver {} is available", release.version),
            body: format!(
                "This server runs {}. Review the release notes and update from the Updates page.",
                self.version
            ),
            link: Some("/admin/updates".into()),
        };
        let dispatcher = crate::notifications::dispatch::Dispatcher::new(
            self.db.clone(),
            Notifier::new(self.db.clone(), Arc::clone(&self.events)),
            self.email.get().cloned(),
        );
        dispatcher.dispatch(&event, &recipients).await;
    }

    async fn alert_refused(&self, error: &str, source: Option<&UpdateSource>) {
        let from = match source {
            Some(source) if source.kind == UpdateSourceKind::Fallback => {
                format!("the fallback address {}", source.url)
            }
            Some(source) => source.url.clone(),
            None => "the update address".to_owned(),
        };
        let notifier = Notifier::new(self.db.clone(), Arc::clone(&self.events));
        for user in self.update_holders().await {
            let note = NewNotification::new(
                user,
                super::check::REFUSED_LEVEL,
                "The update manifest failed verification",
            )
            .body(format!(
                "No update is offered. The answer of {from} was refused: {error}"
            ))
            .link("/admin/updates");
            if let Err(error) = notifier.notify(note).await {
                tracing::warn!(%error, "cannot alert an admin about a refused manifest");
            }
        }
    }

    // ----- pre-check ---------------------------------------------------------------------

    /// Whether this install can update itself, as an error when it cannot.
    fn self_update_block(&self, notes: Option<&str>) -> Option<ApiError> {
        match &self.install {
            Install::Managed(_) if self.target.is_some() => None,
            Install::Managed(_) => Some(conflict(
                codes::UNAVAILABLE,
                "this build has no release target; it cannot update itself",
            )),
            Install::Docker => Some(conflict(codes::DOCKER, docker_instructions(notes))),
            Install::Unmanaged => Some(conflict(
                codes::UNAVAILABLE,
                "this server was not installed by an installer (no install-kind file); update it the way it was installed",
            )),
            Install::Untrusted(reason) => Some(conflict(
                codes::UNAVAILABLE,
                format!("the install-kind file was refused: {reason}"),
            )),
        }
    }

    /// Takes the PostgreSQL client tools from `pg`, for tests.
    #[must_use]
    pub fn with_pg(mut self, pg: PgAccess) -> Self {
        self.pg = pg;
        self
    }

    /// The PostgreSQL part of the pre-check: `None` on SQLite or when everything is usable.
    pub async fn pg_precheck(&self) -> Option<(&'static str, PgToolProblem)> {
        let facts = match SqlUpdateRepo::new(self.db.clone()).pg_facts().await {
            Ok(Some(facts)) => facts,
            Ok(None) => return None,
            Err(error) => {
                return Some((
                    codes::PG_RESTORE_NOT_PERMITTED,
                    PgToolProblem {
                        tool: "database".into(),
                        reason: format!("cannot read the database facts: {error}"),
                        found_major: None,
                        required_major: None,
                    },
                ));
            }
        };
        let required = pg_tools::server_major(facts.server_version_num);
        if let Err(problem) = self.pg.find(Some(required), ToolUse::Restore).await {
            return Some((codes::PG_TOOLS_MISSING, problem));
        }
        let privilege = |reason: &str| {
            Some((
                codes::PG_RESTORE_NOT_PERMITTED,
                PgToolProblem {
                    tool: "database role".into(),
                    reason: reason.to_owned(),
                    found_major: None,
                    required_major: None,
                },
            ))
        };
        if let Some(problem) = SqlUpdateRepo::new(self.db.clone())
            .pg_schema()
            .and_then(super::db_restore::schema_problem)
        {
            return privilege(problem);
        }
        if !facts.owns_schema {
            return privilege("the database role does not own Gameweaver's schema");
        }
        if !facts.can_create_schema {
            return privilege("the database role lacks CREATE on the database");
        }
        if facts.outside_dependents > 0 {
            return privilege(&format!(
                "{} objects outside Gameweaver's schema depend on it",
                facts.outside_dependents
            ));
        }
        None
    }

    fn free_bytes(&self) -> Option<u64> {
        free_space(&self.paths.spool).or_else(|| free_space(&self.paths.data_dir))
    }

    /// Size of the SQLite file, which the snapshot copies into the spool.
    fn database_bytes(&self) -> u64 {
        self.sqlite_file
            .as_ref()
            .and_then(|f| std::fs::metadata(f).ok())
            .map_or(0, |m| m.len())
    }

    // ----- apply -------------------------------------------------------------------------

    /// Starts an update to `options.version`. Every refusal comes before anything is
    /// downloaded, stopped or snapshotted; the rest runs in the background.
    pub async fn apply(
        self: Arc<Self>,
        actor: AuditActor,
        ip: Option<std::net::IpAddr>,
        options: ApplyOptions,
    ) -> Result<(), ApiError> {
        let automatic = matches!(actor, AuditActor::System { .. });
        let guard = Arc::clone(&self.busy)
            .try_lock_owned()
            .map_err(|_| conflict(codes::BUSY, "an update is already being prepared"))?;
        let status = self.published();
        if self.maintenance.is_on()
            || status
                .as_ref()
                .and_then(|s| s.attempt.as_ref())
                .is_some_and(|a| !a.phase().is_terminal())
        {
            return Err(conflict(
                codes::BUSY,
                "an update or rollback is in progress",
            ));
        }
        let cache = self.checker.cached();
        let notes = cache.latest.as_ref().and_then(|l| l.notes_url.clone());
        if let Some(block) = self.self_update_block(notes.as_deref()) {
            return Err(block);
        }
        let trust = helper_status::trust(status.as_ref());
        let manifest = match cache.verified(&self.version, &trust) {
            Some(Ok(verified)) => verified.into_inner(),
            Some(Err(error)) => {
                return Err(conflict(
                    codes::NO_UPDATE,
                    format!("the cached manifest no longer verifies: {error}"),
                ));
            }
            None => {
                return Err(conflict(
                    codes::NO_UPDATE,
                    "no newer verified release is known; run the update check first",
                ));
            }
        };
        if manifest.version().to_string() != options.version {
            return Err(conflict(
                codes::NO_UPDATE,
                format!(
                    "the available version is {}, not {}",
                    manifest.version(),
                    options.version
                ),
            ));
        }
        if trust.is_failed(manifest.version()) && (automatic || !options.confirm_failed_version) {
            return Err(conflict(
                codes::FAILED_BEFORE,
                format!(
                    "{} failed on this server before; confirm to try it again",
                    manifest.version()
                ),
            ));
        }
        let kind = self.install.managed().unwrap_or(InstallKind::Tarball);
        let target = self
            .target
            .ok_or_else(|| conflict(codes::UNAVAILABLE, "no release target"))?;
        let artifact = manifest
            .artifact_for(Component::Server, kind, target)
            .ok_or_else(|| {
                conflict(
                    codes::NO_UPDATE,
                    format!(
                        "the release has no server-{}-{} artifact",
                        kind.as_str(),
                        target.triple()
                    ),
                )
            })?
            .clone();
        let helper_package = if matches!(kind, InstallKind::Deb | InstallKind::Rpm) {
            Some(
                manifest
                    .artifact_for(Component::UpdateHelper, kind, target)
                    .ok_or_else(|| {
                        conflict(codes::NO_UPDATE, "the release has no update-helper package")
                    })?
                    .clone(),
            )
        } else {
            None
        };
        let pg_problem = self.pg_precheck().await;
        let ack = match (&pg_problem, options.ack_no_db_rollback && !automatic) {
            (None, _) => false,
            (Some(_), true) => true,
            (Some((code, problem)), false) => {
                return Err(conflict(
                    code,
                    format!(
                        "{}: {}; automatic rollback could not restore the database. Accept the acknowledgment to update anyway.",
                        problem.tool, problem.reason
                    ),
                ));
            }
        };
        let needed = artifact.size()
            + helper_package.as_ref().map_or(0, Artifact::size)
            + if ack { 0 } else { self.database_bytes() }
            + DISK_MARGIN;
        if let Some(free) = self.free_bytes()
            && free < needed
        {
            return Err(conflict(
                codes::DISK,
                format!("{needed} bytes are needed in the update spool, {free} are free"),
            ));
        }

        let actor_name = actor.display();
        let mut state = UpdateState::new(
            UpdateAction::Apply,
            &self.version.to_string(),
            &manifest.version().to_string(),
            &actor_name,
        );
        let at = Timestamp::now();
        if ack {
            state.ack = Some(UpdateAck {
                by: actor_name.clone(),
                at: at.to_string(),
            });
        }
        state.push_log(&format!(
            "update to {} requested by {actor_name}",
            manifest.version()
        ));
        self.progress.begin(state);
        self.auth.audit(
            AuditEvent::new("update.apply", actor.clone())
                .target("update", manifest.version().to_string())
                .ip_opt(ip)
                .changes(json!({ "from": self.version.to_string(), "to": manifest.version().to_string(), "ack_no_db_rollback": ack }))
                .summary(format!(
                    "started the update from {} to {}",
                    self.version,
                    manifest.version()
                )),
        );
        if ack {
            self.auth.audit(
                AuditEvent::new("update.ack_no_db_rollback", actor.clone())
                    .target("update", manifest.version().to_string())
                    .ip_opt(ip)
                    .summary(format!(
                        "acknowledged that rolling back {} will not restore the database",
                        manifest.version()
                    )),
            );
        }
        let ack = ack.then_some(NoDbRollbackAck { by: actor_name, at });
        let job = ApplyJob {
            manifest,
            manifest_text: cache.manifest.unwrap_or_default(),
            signature_text: cache.signature.unwrap_or_default(),
            artifact,
            helper_package,
            kind,
            ack,
        };
        let service = Arc::clone(&self);
        tokio::spawn(async move {
            let _guard = guard;
            if let Err(error) = service.run_apply(&job).await {
                service.abort(&error).await;
            }
        });
        Ok(())
    }

    async fn abort(&self, error: &str) {
        tracing::error!(%error, "the update stopped before the hand-over");
        self.progress.fail(error);
        self.set_awaiting(None);
        self.maintenance.leave().await;
    }

    async fn run_apply(&self, job: &ApplyJob) -> Result<(), String> {
        let to = job.manifest.version().clone();
        super::ensure_private_dir(&self.paths.spool)
            .map_err(|e| format!("cannot create the update spool: {e}"))?;
        self.progress
            .phase(ServicePhase::Download, &format!("downloading {to}"));
        let spool = Confined::open_root(&self.paths.spool).map_err(|e| e.to_string())?;
        // Files of an earlier attempt must not be taken for this one.
        for name in [
            MANIFEST_FILE,
            SIGNATURE_FILE,
            UpdateRequest::FILE_NAME,
            PREVIOUS_PACKAGE,
            PREVIOUS_SUMS,
            PREVIOUS_SUMS_SIG,
        ] {
            let _ = spool.remove(name);
        }
        gw_common::atomic::write(&spool, MANIFEST_FILE, job.manifest_text.as_bytes())
            .map_err(|e| e.to_string())?;
        gw_common::atomic::write(&spool, SIGNATURE_FILE, job.signature_text.as_bytes())
            .map_err(|e| e.to_string())?;
        let artifact_path = self.stage(&job.artifact).await?;
        if let Some(helper) = &job.helper_package {
            self.stage(helper).await?;
        }
        if matches!(
            job.kind,
            InstallKind::Deb | InstallKind::Rpm | InstallKind::Nsis
        ) {
            self.stage_previous(&job.artifact, &to).await;
        }

        self.progress
            .phase(ServicePhase::Maintenance, "entering maintenance mode");
        self.maintenance.enter(format!("updating to {to}")).await;

        let level = SqlUpdateRepo::new(self.db.clone())
            .migration_level()
            .await
            .ok()
            .flatten();
        let snapshot = if job.ack.is_some() {
            self.progress.phase(
                ServicePhase::Snapshot,
                "no database snapshot: automatic rollback will not restore the database (acknowledged)",
            );
            None
        } else {
            self.progress
                .phase(ServicePhase::Snapshot, "taking the database snapshot");
            let name = db_snapshot::snapshot_name(db_snapshot::kind_of(&self.db), &to);
            let path = self.paths.spool.join(name);
            let snapshot = db_snapshot::take_restorable(&self.db, &path, &self.pg)
                .await
                .map_err(|e| format!("the database snapshot failed: {e}"))?;
            self.progress.log(&format!(
                "database snapshot taken ({})",
                &snapshot.sha256[..12]
            ));
            Some(snapshot)
        };
        self.progress.update(|s| {
            s.db_snapshot.clone_from(&snapshot);
            s.migration_level_before = level;
        });

        self.progress
            .phase(ServicePhase::Handover, "handing over to the update helper");
        let artifact_name = artifact_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or("the artifact has no file name")?;
        let request = UpdateRequest {
            schema: gw_update::records::RECORD_SCHEMA,
            component: Component::Server,
            action: UpdateAction::Apply,
            to: to.clone(),
            artifact: Some(artifact_name),
            manifest: Some(MANIFEST_FILE.into()),
            signature: Some(SIGNATURE_FILE.into()),
            db_snapshot: snapshot,
            ack_no_db_rollback: job.ack.clone(),
            health_timeout_secs: Some(self.health_timeout_secs()),
        };
        self.hand_over(&spool, &request)
    }

    fn health_timeout_secs(&self) -> u64 {
        u64::try_from(self.setting_i64(
            super::HEALTH_TIMEOUT_SECS,
            super::DEFAULT_HEALTH_TIMEOUT_SECS,
        ))
        .unwrap_or(120)
    }

    fn hand_over(&self, spool: &Confined, request: &UpdateRequest) -> Result<(), String> {
        request
            .store(spool)
            .map_err(|e| format!("cannot write the update request: {e}"))?;
        let at = Timestamp::now();
        self.progress.update(|s| {
            s.handed_over_at = Some(at);
            s.phase = ServicePhase::Helper;
            s.push_log("starting the update helper");
        });
        self.set_awaiting(Some(at));
        self.launcher
            .start()
            .map_err(|e| format!("cannot start the update helper: {e}"))
    }

    async fn stage(&self, artifact: &Artifact) -> Result<PathBuf, String> {
        self.progress
            .log(&format!("downloading {}", artifact.file_name()));
        let path = self
            .fetch
            .artifact(artifact, &self.paths.spool)
            .await
            .map_err(|error| {
                format!(
                    "the download from {} failed: {error}. Nothing was changed. {}",
                    host_of(artifact.url()),
                    self.checker.download_advice(artifact.url())
                )
            })?;
        self.progress
            .log(&format!("{} verified", artifact.file_name()));
        Ok(path)
    }

    /// Package installs: the installed release's package and its signed `SHA256SUMS`, so the
    /// helper can cache the version it replaces. Best effort: the helper refuses the update
    /// before stopping anything when it has neither this nor a cached copy.
    async fn stage_previous(&self, new_artifact: &Artifact, to: &Version) {
        let installed = &self.version;
        let Some(previous) = PreviousPackage::locate(new_artifact, to, installed) else {
            self.progress.log(
                "the previous release location is unknown; relying on the helper's cached package",
            );
            return;
        };
        match previous.stage(&*self.fetch, &self.paths.spool).await {
            Ok(()) => self.progress.log(&format!(
                "the installed {installed} package was staged for rollback"
            )),
            Err(error) => {
                // A partial set would make the helper refuse instead of using its cached copy.
                if let Ok(spool) = Confined::open_root(&self.paths.spool) {
                    for name in [PREVIOUS_PACKAGE, PREVIOUS_SUMS, PREVIOUS_SUMS_SIG] {
                        let _ = spool.remove(name);
                    }
                }
                self.progress.log(&format!(
                    "the installed {installed} package could not be staged ({error}); relying on the helper's cached package"
                ));
            }
        }
    }

    // ----- rollback ----------------------------------------------------------------------

    /// What a rollback would do now.
    pub async fn rollback_plan(&self, status: Option<&PublishedStatus>) -> UpdateRollbackView {
        let plan = self.offered_rollback(status);
        if plan.mode != UpdateRollbackMode::WithDatabase {
            return plan;
        }
        require_restore(plan, self.pg_precheck().await.as_ref())
    }

    /// The rollback the update record allows, before the PostgreSQL pre-check.
    fn offered_rollback(&self, status: Option<&PublishedStatus>) -> UpdateRollbackView {
        let none = |reason: &str| UpdateRollbackView {
            mode: UpdateRollbackMode::None,
            reason: Some(reason.to_owned()),
            to_version: None,
            db_window_ends_at: None,
        };
        let Some(attempt) = status.and_then(|s| s.attempt.as_ref()) else {
            return none("no update has run through the update helper");
        };
        if attempt.action != UpdateAction::Apply || attempt.outcome() != Some(Outcome::Succeeded) {
            return none("the last attempt was not a confirmed update");
        }
        if self.install.managed().is_none() {
            return none("this install cannot update itself");
        }
        let to = attempt.from.to_string();
        let state = self.progress.get().filter(|s| s.owns(attempt));
        let confirmed_at = state
            .as_ref()
            .and_then(|s| s.confirmed_at)
            .unwrap_or(attempt.at);
        let window = jiff::SignedDuration::try_from(DB_ROLLBACK_WINDOW).unwrap_or_default();
        let ends = confirmed_at.checked_add(window).ok();
        let snapshot_ok = attempt.db_snapshot.as_ref().is_some_and(|s| {
            Path::new(&s.path).is_file()
                && db_snapshot::sha256_file(Path::new(&s.path)).is_ok_and(|h| h == s.sha256)
        });
        if attempt.db_snapshot.is_some()
            && ends.is_some_and(|e| Timestamp::now() < e)
            && snapshot_ok
        {
            return UpdateRollbackView {
                mode: UpdateRollbackMode::WithDatabase,
                reason: None,
                to_version: Some(to),
                db_window_ends_at: ends.map(|e| e.to_string()),
            };
        }
        if attempt.ack_no_db_rollback.is_some() {
            return UpdateRollbackView {
                mode: UpdateRollbackMode::BinaryOnly,
                reason: Some("the update ran without a database snapshot (acknowledged); a rollback restores the binary only".into()),
                to_version: Some(to),
                db_window_ends_at: None,
            };
        }
        let migrated = state
            .as_ref()
            .map(|s| (s.migration_level_before, s.migration_level_after));
        match migrated {
            Some((Some(before), Some(after))) if before == after => UpdateRollbackView {
                mode: UpdateRollbackMode::BinaryOnly,
                reason: Some("the database snapshot is no longer offered; the update ran no database migrations, so the binary alone can go back".into()),
                to_version: Some(to),
                db_window_ends_at: None,
            },
            _ => none("the update changed the database schema and its snapshot is no longer offered; restore a database backup instead, because the old version refuses to start on the migrated database"),
        }
    }

    /// Asks the helper to roll back to the cached previous version.
    pub async fn rollback(
        self: Arc<Self>,
        actor: AuditActor,
        ip: Option<std::net::IpAddr>,
        ack_no_db_rollback: bool,
    ) -> Result<(), ApiError> {
        let _guard = Arc::clone(&self.busy)
            .try_lock_owned()
            .map_err(|_| conflict(codes::BUSY, "an update is already being prepared"))?;
        if self.maintenance.is_on() {
            return Err(conflict(
                codes::BUSY,
                "an update or rollback is in progress",
            ));
        }
        let status = self.published();
        let plan = self.offered_rollback(status.as_ref());
        let attempt = status.as_ref().and_then(|s| s.attempt.clone());
        let (Some(attempt), Some(to)) = (attempt, plan.to_version.clone()) else {
            return Err(conflict(
                codes::NO_ROLLBACK,
                plan.reason.unwrap_or_default(),
            ));
        };
        let snapshot = match plan.mode {
            UpdateRollbackMode::None => {
                return Err(conflict(
                    codes::NO_ROLLBACK,
                    plan.reason.unwrap_or_default(),
                ));
            }
            UpdateRollbackMode::BinaryOnly if !ack_no_db_rollback => {
                return Err(conflict(
                    codes::ACK_REQUIRED,
                    "this rollback restores the binary only; accept the acknowledgment that the database is not restored",
                ));
            }
            UpdateRollbackMode::BinaryOnly => None,
            UpdateRollbackMode::WithDatabase => {
                if let Some((code, problem)) = self.pg_precheck().await {
                    return Err(conflict(code, restore_refusal(code, &problem)));
                }
                attempt.db_snapshot.clone()
            }
        };
        let to_version = Version::parse(&to).map_err(ApiError::internal)?;
        let actor_name = actor.display();
        let at = Timestamp::now();
        let mut state = UpdateState::new(
            UpdateAction::Rollback,
            &self.version.to_string(),
            &to,
            &actor_name,
        );
        state.db_snapshot.clone_from(&snapshot);
        let ack = (plan.mode == UpdateRollbackMode::BinaryOnly).then(|| NoDbRollbackAck {
            by: actor_name.clone(),
            at,
        });
        if ack.is_some() {
            state.ack = Some(UpdateAck {
                by: actor_name.clone(),
                at: at.to_string(),
            });
        }
        state.push_log(&format!("rollback to {to} requested by {actor_name}"));
        self.progress.begin(state);
        self.auth.audit(
            AuditEvent::new("update.rollback", actor.clone())
                .target("update", to.clone())
                .ip_opt(ip)
                .changes(json!({ "from": self.version.to_string(), "to": to, "restores_database": snapshot.is_some() }))
                .summary(format!("started the rollback from {} to {to}", self.version)),
        );
        if ack.is_some() {
            self.auth.audit(
                AuditEvent::new("update.ack_no_db_rollback", actor)
                    .target("update", to.clone())
                    .ip_opt(ip)
                    .summary(format!(
                        "acknowledged that rolling back to {to} will not restore the database"
                    )),
            );
        }
        self.progress
            .phase(ServicePhase::Maintenance, "entering maintenance mode");
        self.maintenance
            .enter(format!("rolling back to {to}"))
            .await;
        let request = UpdateRequest {
            schema: gw_update::records::RECORD_SCHEMA,
            component: Component::Server,
            action: UpdateAction::Rollback,
            to: to_version,
            artifact: None,
            manifest: None,
            signature: None,
            db_snapshot: snapshot,
            ack_no_db_rollback: ack,
            health_timeout_secs: Some(self.health_timeout_secs()),
        };
        let result = async {
            super::ensure_private_dir(&self.paths.spool).map_err(|e| e.to_string())?;
            let spool = Confined::open_root(&self.paths.spool).map_err(|e| e.to_string())?;
            self.progress
                .phase(ServicePhase::Handover, "handing over to the update helper");
            self.hand_over(&spool, &request)
        }
        .await;
        if let Err(error) = result {
            self.abort(&error).await;
            return Err(ApiError::internal(anyhow::anyhow!(error)));
        }
        Ok(())
    }

    // ----- status ------------------------------------------------------------------------

    /// Everything the Updates page shows.
    pub async fn status(&self) -> UpdateStatusView {
        let published = self.published();
        let trust = helper_status::trust(published.as_ref());
        let cache = self.checker.cached();
        let latest_version = cache
            .latest
            .as_ref()
            .and_then(|l| Version::parse(&l.version).ok());
        let update_available = cache.result == Some(UpdateCheckResult::Available)
            && latest_version
                .as_ref()
                .is_some_and(|v| v.cmp_precedence(&self.version).is_gt());
        let notes = cache.latest.as_ref().and_then(|l| l.notes_url.clone());
        let block = self.self_update_block(notes.as_deref());
        let pg = self.pg_precheck().await;
        let db_kind = match db_snapshot::kind_of(&self.db) {
            DbKind::Sqlite => "sqlite",
            DbKind::Postgres => "postgres",
        };
        let state = self.progress.get();
        let attempt = published.as_ref().and_then(|s| s.attempt.as_ref());
        let restores = SqlUpdateRepo::new(self.db.clone())
            .open_restores()
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|r| DbRestoreNotice {
                undone: serde_json::from_str(&r.undone).unwrap_or_default(),
                id: r.id,
                restored_at: r.restored_at,
                source: r.source,
                from_version: r.from_version,
                to_version: r.to_version,
                carried_over: r.carried_over,
                sessions_revoked: r.sessions_revoked,
                tokens_revoked: r.tokens_revoked,
            })
            .collect();
        let rollback = require_restore(self.offered_rollback(published.as_ref()), pg.as_ref());
        UpdateStatusView {
            current_version: self.version.to_string(),
            install_kind: self.install.name().to_owned(),
            self_update: SelfUpdateView {
                available: block.is_none(),
                code: block.as_ref().map(|e| e.code().to_owned()),
                message: block.map(|e| e.to_string()),
            },
            check: UpdateCheckView {
                enabled: self.checker.enabled(),
                result: cache.result,
                checked_at: cache.checked_at,
                error: cache.error,
                source: cache.source,
                fallback_reason: cache.fallback_reason,
                previously_failed: latest_version.as_ref().is_some_and(|v| trust.is_failed(v)),
                latest: cache.latest,
                update_available,
            },
            precheck: UpdatePrecheckView {
                db_kind: db_kind.to_owned(),
                ack_required: pg.is_some(),
                code: pg.as_ref().map(|(code, _)| (*code).to_owned()),
                problem: pg.map(|(_, problem)| problem),
            },
            maintenance: self.maintenance.is_on(),
            maintenance_reason: Some(self.maintenance.reason()).filter(|r| !r.is_empty()),
            attempt: attempt_view(state.as_ref(), attempt),
            rollback,
            restores,
            failed_versions: trust
                .failed_versions()
                .iter()
                .map(ToString::to_string)
                .collect(),
        }
    }

    /// Dismisses a restore notice.
    pub async fn dismiss_restore(&self, id: &str) -> Result<bool, ApiError> {
        SqlUpdateRepo::new(self.db.clone())
            .dismiss_restore(id, &crate::auth::timestamp(crate::auth::now()))
            .await
            .map_err(ApiError::internal)
    }
}

struct ApplyJob {
    manifest: Manifest,
    /// The bytes `manifest` was read from. The update keeps them, because a check that runs
    /// meanwhile can replace the cached ones with the manifest of the other address.
    manifest_text: String,
    signature_text: String,
    artifact: Artifact,
    helper_package: Option<Artifact>,
    kind: InstallKind,
    ack: Option<NoDbRollbackAck>,
}

/// What an apply asks for.
#[derive(Debug, Clone, Default)]
pub struct ApplyOptions {
    /// The version offered by the check.
    pub version: String,
    /// The admin accepts that a rollback will not restore the database.
    pub ack_no_db_rollback: bool,
    /// The admin confirms a version that failed before.
    pub confirm_failed_version: bool,
}

fn docker_instructions(notes: Option<&str>) -> String {
    let notes = notes.map_or_else(String::new, |n| format!(" ({n})"));
    format!(
        "This server runs in a container and does not update itself. Pull the image of the new version named in the release notes{notes}, for example `docker pull ghcr.io/rwobig93/gameweaver:<version>`, then recreate the container with the same volumes."
    )
}

/// The `sha256` of `name` in `SHA256SUMS` text.
fn sums_entry(text: &str, name: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let (hash, file) = line.split_once(char::is_whitespace)?;
        let file = file.trim().trim_start_matches('*');
        (file == name && hash.len() == 64).then(|| hash.to_ascii_lowercase())
    })
}

fn free_space(path: &Path) -> Option<u64> {
    let path = std::fs::canonicalize(path).ok()?;
    let disks = sysinfo::Disks::new_with_refreshed_list().ok()?;
    disks
        .into_iter()
        .filter(|d| path.starts_with(d.mount_point()))
        .max_by_key(|d| d.mount_point().as_os_str().len())
        .map(sysinfo::Disk::available_space)
}

fn attempt_view(
    state: Option<&UpdateState>,
    attempt: Option<&Attempt>,
) -> Option<UpdateAttemptView> {
    let phase = progress::phase_name(state, attempt);
    let owned = match (state, attempt) {
        (Some(s), Some(a)) => s.owns(a),
        _ => false,
    };
    let pre_handover = state.is_some_and(|s| s.phase != ServicePhase::Helper) && !owned;
    let helper = attempt.filter(|_| !pre_handover);
    if state.is_none() && helper.is_none() {
        return None;
    }
    // Service-side detail belongs to the helper's attempt only when that attempt is the one
    // the service handed over.
    let state = if pre_handover || helper.is_none() || owned {
        state
    } else {
        None
    };
    let action = helper.map_or_else(
        || state.map_or(UpdateAction::Apply, |s| s.action),
        |a| a.action,
    );
    Some(UpdateAttemptView {
        action: match action {
            UpdateAction::Apply => "apply",
            UpdateAction::Rollback => "rollback",
        }
        .to_owned(),
        from: helper.map_or_else(
            || state.map_or_else(String::new, |s| s.from.clone()),
            |a| a.from.to_string(),
        ),
        to: helper.map_or_else(
            || state.map_or_else(String::new, |s| s.to.clone()),
            |a| a.to.to_string(),
        ),
        terminal: helper.map_or_else(
            || state.is_some_and(|s| s.phase == ServicePhase::Failed),
            |a| a.phase().is_terminal(),
        ),
        phase,
        outcome: helper
            .and_then(Attempt::outcome)
            .map(|o| progress::outcome_name(o).to_owned())
            .or_else(|| {
                state
                    .filter(|s| s.phase == ServicePhase::Failed)
                    .map(|_| "failed".to_owned())
            }),
        reason: helper
            .and_then(|a| a.reason().map(str::to_owned))
            .or_else(|| state.and_then(|s| s.error.clone())),
        started_at: helper.map_or_else(
            || state.map_or_else(String::new, |s| s.started_at.to_string()),
            |a| a.at.to_string(),
        ),
        actor: state.map(|s| s.actor.clone()),
        db_snapshot: helper.map_or_else(
            || state.is_some_and(|s| s.db_snapshot.is_some()),
            |a| a.db_snapshot.is_some(),
        ),
        db_restored: helper.and_then(Attempt::db_restored),
        ack_no_db_rollback: state.and_then(|s| s.ack.clone()).or_else(|| {
            helper
                .and_then(|a| a.ack_no_db_rollback.as_ref())
                .map(|a| UpdateAck {
                    by: a.by.clone(),
                    at: a.at.to_string(),
                })
        }),
        log: state.map_or_else(Vec::new, |s| s.log.clone()),
        source: if helper.is_some() {
            "helper"
        } else {
            "service"
        }
        .to_owned(),
    })
}

/// How a rollback would run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UpdateRollbackMode {
    /// The previous version and the pre-update database snapshot.
    WithDatabase,
    /// The previous version only; the database stays as the update left it.
    BinaryOnly,
    /// Nothing can be rolled back.
    None,
}

/// The rollback the page offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct UpdateRollbackView {
    /// How a rollback would run.
    pub mode: UpdateRollbackMode,
    /// Why it is limited or unavailable.
    #[schema(required = true)]
    pub reason: Option<String>,
    /// The version a rollback returns to.
    #[schema(required = true)]
    pub to_version: Option<String>,
    /// When the database snapshot stops being offered, RFC 3339.
    #[schema(required = true)]
    pub db_window_ends_at: Option<String>,
}

/// Whether this server can update itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct SelfUpdateView {
    /// Whether the Apply button can work.
    pub available: bool,
    /// Refusal code: `docker_install` or `self_update_unavailable`.
    #[schema(required = true)]
    pub code: Option<String>,
    /// What to do instead, such as the Docker pull instructions.
    #[schema(required = true)]
    pub message: Option<String>,
}

/// The last update check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct UpdateCheckView {
    /// Whether `updates.check_enabled` is on.
    pub enabled: bool,
    /// What the last check found.
    #[schema(required = true)]
    pub result: Option<UpdateCheckResult>,
    /// When it ran, RFC 3339.
    #[schema(required = true)]
    pub checked_at: Option<String>,
    /// Why it failed or was refused.
    #[schema(required = true)]
    pub error: Option<String>,
    /// The address whose answer decided the result; `null` when no address answered.
    #[schema(required = true)]
    pub source: Option<UpdateSource>,
    /// Why the default address gave no answer, when the fallback decided the result.
    #[schema(required = true)]
    pub fallback_reason: Option<String>,
    /// The latest release seen in a verified manifest.
    #[schema(required = true)]
    pub latest: Option<LatestRelease>,
    /// Whether that release is newer than this server.
    pub update_available: bool,
    /// Whether that release failed on this server before.
    pub previously_failed: bool,
}

/// The pre-check shown before Apply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct UpdatePrecheckView {
    /// `sqlite` or `postgres`.
    pub db_kind: String,
    /// Whether Apply needs the no-database-rollback acknowledgment (PostgreSQL only).
    pub ack_required: bool,
    /// `pg_tools_missing` or `pg_restore_not_permitted`.
    #[schema(required = true)]
    pub code: Option<String>,
    /// The tool or privilege that is missing, with found and required versions.
    #[schema(required = true)]
    pub problem: Option<PgToolProblem>,
}

/// The current or last attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct UpdateAttemptView {
    /// `apply` or `rollback`.
    pub action: String,
    /// Version before.
    pub from: String,
    /// Version after.
    pub to: String,
    /// `precheck`, `download`, `maintenance`, `snapshot`, `handover`, then the helper's
    /// `staged`, `applied`, `restoring`, `confirmed`, `rolled_back`, `failed` or
    /// `interrupted`.
    pub phase: String,
    /// Whether it ended.
    pub terminal: bool,
    /// `succeeded`, `rolled_back`, `failed` or `interrupted` once it ended.
    #[schema(required = true)]
    pub outcome: Option<String>,
    /// Why it failed or rolled back.
    #[schema(required = true)]
    pub reason: Option<String>,
    /// When it started, RFC 3339.
    pub started_at: String,
    /// Who started it, when the server knows.
    #[schema(required = true)]
    pub actor: Option<String>,
    /// Whether a database snapshot was taken.
    pub db_snapshot: bool,
    /// Whether a rollback restored the database: false when it went back without one.
    #[schema(required = true)]
    pub db_restored: Option<bool>,
    /// The acknowledgment that the database is not restored, if given.
    #[schema(required = true)]
    pub ack_no_db_rollback: Option<UpdateAck>,
    /// Log lines, oldest first.
    pub log: Vec<UpdateLogLine>,
    /// `service` before the hand-over, `helper` after.
    pub source: String,
}

/// A database restore whose notice is open.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct DbRestoreNotice {
    /// Id, for dismissing.
    pub id: String,
    /// When, RFC 3339.
    pub restored_at: String,
    /// `rollback` or `cli`.
    pub source: String,
    /// Version the database was restored away from.
    #[schema(required = true)]
    pub from_version: Option<String>,
    /// Version the database belongs to again.
    #[schema(required = true)]
    pub to_version: Option<String>,
    /// Audit rows carried over.
    pub carried_over: i64,
    /// Sessions signed out.
    pub sessions_revoked: i64,
    /// API tokens revoked again.
    pub tokens_revoked: i64,
    /// Auth-state changes the restore undid.
    pub undone: Vec<UndoneChange>,
}

/// `GET /api/v1/updates/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct UpdateStatusView {
    /// This server's version.
    pub current_version: String,
    /// `tarball`, `deb`, `rpm`, `zip`, `nsis`, `docker`, `unmanaged` or `untrusted`.
    pub install_kind: String,
    /// Whether this install can update itself.
    pub self_update: SelfUpdateView,
    /// The last update check.
    pub check: UpdateCheckView,
    /// The pre-check.
    pub precheck: UpdatePrecheckView,
    /// Whether maintenance mode is on.
    pub maintenance: bool,
    /// Why.
    #[schema(required = true)]
    pub maintenance_reason: Option<String>,
    /// The current or last attempt.
    #[schema(required = true)]
    pub attempt: Option<UpdateAttemptView>,
    /// The rollback on offer.
    pub rollback: UpdateRollbackView,
    /// Database restores whose notice is open.
    pub restores: Vec<DbRestoreNotice>,
    /// Versions that failed on this server.
    pub failed_versions: Vec<String>,
}

trait IpOpt {
    fn ip_opt(self, ip: Option<std::net::IpAddr>) -> Self;
}

impl IpOpt for AuditEvent {
    fn ip_opt(self, ip: Option<std::net::IpAddr>) -> Self {
        match ip {
            Some(ip) => self.ip(ip),
            None => self,
        }
    }
}
