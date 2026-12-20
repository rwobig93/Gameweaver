//! Woven update pushes: resolving a host's target, enqueueing `woven_update`, and serving the
//! artifact on the Woven listener.
//!
//! The server only relays. It picks the signed manifest the configured source supplies (the
//! bundle shipped with this server, or the latest release from the update check's cache) and
//! the artifact key of the host's install kind and target, and enqueues them. Woven and its
//! update helper verify everything again with their own keys and state.
//!
//! `GET /woven/v1/updates/{version}/{artifact_key}` serves only a host whose session presented
//! its client certificate and that has an active `woven_update` for that version naming that
//! key (or, on deb and rpm, the helper package derived from it). Anything else is 404. Files
//! come from the bundle when it is verified at that version and lists the same file, else from
//! the release cache, which is filled in the background and verified against the manifest
//! (size and SHA-256) on fetch and again on every open. A few downloads run at a time; more
//! are answered 503 with `Retry-After`, which Woven retries.

use std::collections::HashSet;
use std::io::{Seek, SeekFrom};
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE, RETRY_AFTER};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Router};
use futures_util::StreamExt;
use gw_db::Db;
use gw_db::repo::commands::{ACTIVE, CommandRepo, CommandRow};
use gw_db::repo::hosts::{HostRow, HostTelemetryRepo, HostTelemetryRow, SqlHostRepo};
use gw_protocol::command::CommandKind;
use gw_protocol::inventory::InstallKind;
use gw_update::manifest::{Artifact, ArtifactKey, Manifest};
use gw_update::{Component, Purpose, Scope, Version};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::io::ReaderStream;

use super::WovenState;
use super::commands::{CommandActor, NewCommand, stored_kind};
use super::hosts::WovenPeer;
use super::update_source::{RELEASE, SERVER, woven_key};
use super::update_target::{UpdateQuery, UpdateState, UpdateStatus};
use crate::app::AppState;
use crate::audit::AuditEvent;
use crate::auth::AuthState;
use crate::error::ApiError;
use crate::settings::Settings;
use crate::updates::UpdatePaths;
use crate::updates::check::CheckCache;
use crate::updates::helper_status;
use crate::updates::self_update::{Fetch, NetFetch};

/// Route of update downloads on the Woven listener.
pub const UPDATES_PATH: &str = "/woven/v1/updates/{version}/{artifact_key}";
/// Update downloads served at once; more are answered busy.
pub const MAX_UPDATE_DOWNLOADS: usize = 4;
/// Command kind of a Woven update.
pub const KIND: &str = "woven_update";
/// Release cache directory below the data dir.
pub const RELEASE_CACHE_DIR: &str = "woven-release";
/// Audit action of a push.
pub const AUDIT_ACTION: &str = "host.woven_update";
/// Audit and reason name of an automatic push.
pub const AUTO_UPDATE: &str = "auto_update";
/// Source name of a push that took the release fallback.
pub const RELEASE_FALLBACK: &str = "release_fallback";
/// Seconds a host waits before retrying a busy or preparing download.
const RETRY_SECS: u64 = 5;

/// Stable refusal codes.
pub mod codes {
    /// The host's target is not the requested version.
    pub const UPDATE_TARGET_CHANGED: &str = "update_target_changed";
    /// No update can be offered to the host.
    pub const UPDATE_UNAVAILABLE: &str = "update_unavailable";
    /// The host already failed or rolled back this version; a single push must confirm it.
    pub const UPDATE_PREVIOUSLY_FAILED: &str = "update_previously_failed";
    /// A Woven update for the host is still open.
    pub const UPDATE_IN_PROGRESS: &str = "woven_update_in_progress";
    /// Every update download slot is in use.
    pub const UPDATE_BUSY: &str = "update_busy";
    /// The release artifact is still being fetched.
    pub const UPDATE_PREPARING: &str = "update_preparing";
}

/// Shared state of update pushes: the download slots and the release cache's fetches.
pub struct PushState {
    slots: Arc<Semaphore>,
    fetching: Mutex<HashSet<PathBuf>>,
    fetch: RwLock<Option<Arc<dyn Fetch>>>,
}

impl std::fmt::Debug for PushState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushState")
            .field("free_slots", &self.slots.available_permits())
            .finish_non_exhaustive()
    }
}

impl Default for PushState {
    fn default() -> Self {
        Self {
            slots: Arc::new(Semaphore::new(MAX_UPDATE_DOWNLOADS)),
            fetching: Mutex::new(HashSet::new()),
            fetch: RwLock::new(None),
        }
    }
}

impl PushState {
    /// Fetch release artifacts through `fetch` instead of the network; for tests.
    pub fn set_fetch(&self, fetch: Arc<dyn Fetch>) {
        *self.fetch.write().unwrap_or_else(PoisonError::into_inner) = Some(fetch);
    }

    fn fetcher(&self, settings: Option<&Arc<Settings>>) -> Arc<dyn Fetch> {
        self.fetch
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .unwrap_or_else(|| Arc::new(NetFetch::new(settings.cloned())))
    }

    /// A slot for one update download, when fewer than [`MAX_UPDATE_DOWNLOADS`] run.
    pub fn try_download_slot(&self) -> Option<OwnedSemaphorePermit> {
        Arc::clone(&self.slots).try_acquire_owned().ok()
    }
}

/// Where the pushed artifact comes from, as audited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushSource {
    /// The bundle shipped with this server.
    Server,
    /// The latest release.
    Release,
    /// The latest release, because the bundle cannot be used and the fallback is on.
    ReleaseFallback,
}

impl PushSource {
    /// `server`, `release` or `release_fallback`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Server => SERVER,
            Self::Release => RELEASE,
            Self::ReleaseFallback => RELEASE_FALLBACK,
        }
    }
}

/// Why a host is not pushed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// HTTP status of a single push.
    pub status: StatusCode,
    /// Stable code.
    pub code: &'static str,
    /// Why, for people.
    pub message: String,
    /// The update-target reason or state, when the code is [`codes::UPDATE_UNAVAILABLE`].
    pub reason: Option<String>,
}

impl Refusal {
    fn conflict(code: &'static str, message: impl Into<String>, reason: Option<String>) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code,
            message: message.into(),
            reason,
        }
    }

    /// The refusal as an API error.
    pub fn into_api(self) -> ApiError {
        ApiError::Coded {
            status: self.status,
            code: self.code,
            message: self.message,
        }
    }
}

/// Why a push did not happen.
#[derive(Debug)]
pub enum PushError {
    /// The host is not pushed, for a reason the caller can show.
    Refused(Refusal),
    /// Something failed unexpectedly.
    Internal(anyhow::Error),
}

impl From<PushError> for ApiError {
    fn from(error: PushError) -> Self {
        match error {
            PushError::Refused(refusal) => refusal.into_api(),
            PushError::Internal(error) => ApiError::Internal(error),
        }
    }
}

/// How a push is asked for.
#[derive(Debug, Clone)]
pub struct PushRequest {
    /// The version the caller saw as the host's target.
    pub version: String,
    /// Who asks.
    pub actor: CommandActor,
    /// The caller confirmed pushing a version the host already failed.
    pub confirm_previously_failed: bool,
    /// Never push the release fallback (automatic rollouts).
    pub refuse_fallback: bool,
    /// Pushed by the automatic rollout.
    pub automatic: bool,
}

/// A queued push.
#[derive(Debug, Clone)]
pub struct Pushed {
    /// The `woven_update` command.
    pub command: CommandRow,
    /// Where the artifact comes from.
    pub source: PushSource,
    /// The target version.
    pub version: String,
}

/// The manifest, signature and files of one push.
struct Payload {
    manifest: String,
    signature: String,
    key: ArtifactKey,
    files: Vec<Artifact>,
    source: PushSource,
}

/// Pushes Woven updates to hosts.
#[derive(Clone)]
pub struct Pusher {
    db: Db,
    woven: Arc<WovenState>,
    auth: Arc<AuthState>,
    settings: Option<Arc<Settings>>,
    paths: UpdatePaths,
}

impl std::fmt::Debug for Pusher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pusher").finish_non_exhaustive()
    }
}

impl Pusher {
    /// A pusher for the running server.
    pub fn new(state: &AppState) -> Result<Self, ApiError> {
        Ok(Self::from_parts(
            state.db()?.clone(),
            woven_of(state)?,
            Arc::clone(&state.auth),
            state.settings.clone(),
            UpdatePaths::for_config(&state.config),
        ))
    }

    /// A pusher over explicit parts, for jobs.
    pub fn from_parts(
        db: Db,
        woven: Arc<WovenState>,
        auth: Arc<AuthState>,
        settings: Option<Arc<Settings>>,
        paths: UpdatePaths,
    ) -> Self {
        Self {
            db,
            woven,
            auth,
            settings,
            paths,
        }
    }

    /// The host's update target.
    pub async fn target(&self, host: &HostRow) -> Result<UpdateStatus, PushError> {
        let extra = self.telemetry(&host.id).await?;
        Ok(self.status_of(host, &extra))
    }

    async fn telemetry(&self, host: &str) -> Result<HostTelemetryRow, PushError> {
        SqlHostRepo::new(self.db.clone())
            .telemetry(host)
            .await
            .map_err(|e| PushError::Internal(e.into()))
    }

    fn status_of(&self, host: &HostRow, extra: &HostTelemetryRow) -> UpdateStatus {
        let failed: Vec<String> = serde_json::from_str(&extra.failed_versions).unwrap_or_default();
        self.woven.update_targets().status(&UpdateQuery {
            woven_version: &host.woven_version,
            install_kind: InstallKind::parse(&extra.install_kind),
            target: &extra.target,
            failed_versions: &failed,
        })
    }

    /// Re-check `host`'s target against `request` and enqueue the update.
    pub async fn push(&self, host: &HostRow, request: &PushRequest) -> Result<Pushed, PushError> {
        let extra = self.telemetry(&host.id).await?;
        let status = self.status_of(host, &extra);
        check_target(&status, request)?;
        let open = self
            .woven
            .commands()
            .repo()
            .open_of_kind(&host.id, KIND)
            .await
            .map_err(|e| PushError::Internal(e.into()))?;
        if !open.is_empty() {
            return Err(PushError::Refused(Refusal::conflict(
                codes::UPDATE_IN_PROGRESS,
                "a Woven update for this host is still running",
                None,
            )));
        }
        let failed: Vec<String> = serde_json::from_str(&extra.failed_versions).unwrap_or_default();
        let query = UpdateQuery {
            woven_version: &host.woven_version,
            install_kind: InstallKind::parse(&extra.install_kind),
            target: &extra.target,
            failed_versions: &failed,
        };
        let payload = self.payload(&status, &query, &request.version)?;
        let artifact_url = route(&request.version, &payload.key);
        let kind = CommandKind::WovenUpdate {
            manifest: payload.manifest.clone(),
            artifact_url,
            signature: payload.signature.clone(),
            artifact_key: payload.key.to_string(),
        };
        let command = self
            .woven
            .commands()
            .enqueue(
                NewCommand::new(host.id.clone(), kind, request.actor.clone())
                    .expect_version(request.version.clone()),
            )
            .await
            .map_err(|e| match e {
                super::commands::CommandError::Invalid(message) => {
                    PushError::Refused(Refusal::conflict(
                        codes::UPDATE_UNAVAILABLE,
                        format!("the update cannot be sent to this host: {message}"),
                        Some("invalid_command".into()),
                    ))
                }
                other => PushError::Internal(other.into()),
            })?;
        if matches!(
            payload.source,
            PushSource::Release | PushSource::ReleaseFallback
        ) {
            self.prefetch(&request.version, payload.files.clone());
        }
        let mut summary = format!(
            "queued a Woven update from {} to {} ({}); source {}",
            host.woven_version,
            request.version,
            payload.key,
            payload.source.as_str()
        );
        if request.automatic {
            summary.push_str("; reason auto_update");
        }
        if status.previously_failed {
            summary.push_str("; the host failed this version before");
        }
        self.auth.audit(
            AuditEvent::new(AUDIT_ACTION, request.actor.audit())
                .target("host", host.id.clone())
                .summary(summary)
                .changes(serde_json::json!({
                    "version": request.version,
                    "from_version": host.woven_version,
                    "source": payload.source.as_str(),
                    "artifact_key": payload.key.to_string(),
                    "command_id": command.id,
                    "reason": request.automatic.then_some(AUTO_UPDATE),
                })),
        );
        Ok(Pushed {
            command,
            source: payload.source,
            version: request.version.clone(),
        })
    }

    fn payload(
        &self,
        status: &UpdateStatus,
        query: &UpdateQuery<'_>,
        version: &str,
    ) -> Result<Payload, PushError> {
        let unavailable = |reason: &str| {
            PushError::Refused(Refusal::conflict(
                codes::UPDATE_UNAVAILABLE,
                format!("no Woven update can be offered to this host: {reason}"),
                Some(reason.to_owned()),
            ))
        };
        let key = woven_key(query).ok_or_else(|| unavailable("no_artifact"))?;
        let keys = artifact_keys(&key);
        let target = Version::parse(version).map_err(|_| unavailable("unknown_version"))?;
        match (status.source.as_deref(), status.fallback) {
            (Some(SERVER), false) => {
                let bundle = self
                    .woven
                    .bundle()
                    .verified()
                    .filter(|b| b.version.cmp_precedence(&target).is_eq())
                    .ok_or_else(|| unavailable("bundle_missing"))?;
                let mut files = Vec::new();
                for key in &keys {
                    let entry = bundle
                        .entries
                        .get(key)
                        .ok_or_else(|| unavailable("no_artifact"))?;
                    files.push(
                        Artifact::new(
                            Scope::WovenBundle,
                            &key.to_string(),
                            &entry.file_name,
                            &entry.sha256,
                            entry.size,
                        )
                        .map_err(|e| PushError::Internal(anyhow::anyhow!("{e}")))?,
                    );
                }
                Ok(Payload {
                    manifest: String::from_utf8_lossy(&bundle.manifest).into_owned(),
                    signature: String::from_utf8_lossy(&bundle.signature).into_owned(),
                    key,
                    files,
                    source: PushSource::Server,
                })
            }
            (Some(RELEASE), fallback) => {
                let (manifest, signature, verified) = self
                    .release_manifest(&target)
                    .ok_or_else(|| unavailable("no_manifest"))?;
                let files = keys
                    .iter()
                    .map(|k| verified.entry(k).cloned())
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(|| unavailable("no_artifact"))?;
                Ok(Payload {
                    manifest,
                    signature,
                    key,
                    files,
                    source: if fallback {
                        PushSource::ReleaseFallback
                    } else {
                        PushSource::Release
                    },
                })
            }
            _ => Err(unavailable("unknown_source")),
        }
    }

    /// The update check's cached release manifest when it verifies (embedded key, not
    /// revoked, `release` scope) and is `version`.
    fn release_manifest(&self, version: &Version) -> Option<(String, String, Manifest)> {
        let cache = CheckCache::load(&self.paths.check_cache());
        let (manifest, signature) = (cache.manifest?, cache.signature?);
        let trust =
            helper_status::trust(helper_status::read_or_log(&self.paths.status_file).as_ref());
        let verified = gw_update::verify_for_display(
            manifest.as_bytes(),
            signature.as_bytes(),
            &trust,
            Purpose::WovenUpdate,
        )
        .inspect_err(|error| tracing::warn!(%error, "the cached release manifest is refused for a Woven update"))
        .ok()?
        .into_inner();
        (verified.scope() == Scope::Release && verified.version().cmp_precedence(version).is_eq())
            .then_some((manifest, signature, verified))
    }

    fn release_dir(&self) -> PathBuf {
        self.paths.data_dir.join(RELEASE_CACHE_DIR)
    }

    /// Fetch `files` of release `version` into the cache in the background, once.
    fn prefetch(&self, version: &str, files: Vec<Artifact>) {
        let cache = ReleaseCache::new(self.release_dir());
        let fetch = self.woven.update_push().fetcher(self.settings.as_ref());
        for artifact in files {
            cache.ensure(&self.woven, Arc::clone(&fetch), version, artifact);
        }
    }
}

/// The running Woven state.
fn woven_of(state: &AppState) -> Result<Arc<WovenState>, ApiError> {
    state.woven()?;
    state
        .woven
        .clone()
        .ok_or_else(|| ApiError::internal(anyhow::anyhow!("Woven is not running")))
}

/// Every key a host of `key`'s kind and target downloads: its Woven, plus the helper
/// package on deb and rpm.
pub fn artifact_keys(key: &ArtifactKey) -> Vec<ArtifactKey> {
    let mut keys = vec![*key];
    if let Some(helper) = helper_key(key) {
        keys.push(helper);
    }
    keys
}

/// The `update-helper-<kind>-<target>` package travelling with a deb or rpm Woven.
pub fn helper_key(key: &ArtifactKey) -> Option<ArtifactKey> {
    match *key {
        ArtifactKey::Package {
            component: Component::Woven,
            kind: kind @ (gw_update::InstallKind::Deb | gw_update::InstallKind::Rpm),
            target,
        } => Some(ArtifactKey::Package {
            component: Component::UpdateHelper,
            kind,
            target,
        }),
        _ => None,
    }
}

/// The download path of `key` of `version`.
pub fn route(version: &str, key: &ArtifactKey) -> String {
    format!("/woven/v1/updates/{version}/{key}")
}

fn check_target(status: &UpdateStatus, request: &PushRequest) -> Result<(), PushError> {
    let refuse = |code, message: String, reason| {
        Err(PushError::Refused(Refusal::conflict(code, message, reason)))
    };
    match status.state {
        UpdateState::Available => {}
        UpdateState::Unavailable => {
            let reason = status.reason.clone().unwrap_or_default();
            return refuse(
                codes::UPDATE_UNAVAILABLE,
                format!("no Woven update can be offered to this host: {reason}"),
                Some(reason),
            );
        }
        UpdateState::UpToDate => {
            return refuse(
                codes::UPDATE_UNAVAILABLE,
                "the host already runs the target version".into(),
                Some("up_to_date".into()),
            );
        }
        UpdateState::NewerThanTarget => {
            return refuse(
                codes::UPDATE_UNAVAILABLE,
                "the host runs a newer Woven than the target; it is never downgraded".into(),
                Some("newer_than_target".into()),
            );
        }
    }
    let same = status.version.as_deref().is_some_and(|v| {
        super::hub::semver_cmp(v, &request.version) == Some(std::cmp::Ordering::Equal)
    });
    if !same {
        return refuse(
            codes::UPDATE_TARGET_CHANGED,
            format!(
                "the host's update target is now {}; reload and try again",
                status.version.as_deref().unwrap_or("none")
            ),
            None,
        );
    }
    if status.fallback && request.refuse_fallback {
        return refuse(
            codes::UPDATE_UNAVAILABLE,
            "the target comes from the release fallback, which automatic updates never push".into(),
            Some("fallback".into()),
        );
    }
    if status.previously_failed && !request.confirm_previously_failed {
        return refuse(
            codes::UPDATE_PREVIOUSLY_FAILED,
            "this host already failed or rolled back this version; confirm to push it again".into(),
            Some("previously_failed".into()),
        );
    }
    Ok(())
}

/// Release artifacts cached below the data dir, one version at a time.
#[derive(Debug, Clone)]
pub struct ReleaseCache {
    dir: PathBuf,
}

impl ReleaseCache {
    /// The cache in `dir`.
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn version_dir(&self, version: &str) -> PathBuf {
        self.dir.join(version)
    }

    fn path(&self, version: &str, artifact: &Artifact) -> PathBuf {
        self.version_dir(version).join(artifact.file_name())
    }

    /// Start fetching `artifact` unless it is cached or already being fetched. Other cached
    /// versions are removed first.
    fn ensure(
        &self,
        woven: &Arc<WovenState>,
        fetch: Arc<dyn Fetch>,
        version: &str,
        artifact: Artifact,
    ) {
        let path = self.path(version, &artifact);
        if path.is_file() {
            return;
        }
        {
            let mut fetching = woven
                .update_push()
                .fetching
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if !fetching.insert(path.clone()) {
                return;
            }
        }
        let (cache, version, woven) = (self.clone(), version.to_owned(), Arc::clone(woven));
        tokio::spawn(async move {
            let result = cache.fetch(fetch.as_ref(), &version, &artifact).await;
            if let Err(error) = result {
                tracing::warn!(%error, file = artifact.file_name(), "cannot fetch a Woven release artifact");
            }
            woven
                .update_push()
                .fetching
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&path);
        });
    }

    async fn fetch(
        &self,
        fetch: &dyn Fetch,
        version: &str,
        artifact: &Artifact,
    ) -> Result<(), String> {
        let dir = self.version_dir(version);
        let (root, keep) = (self.dir.clone(), version.to_owned());
        tokio::task::spawn_blocking(move || prune(&root, &keep))
            .await
            .map_err(|e| e.to_string())?;
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|e| e.to_string())?;
        let staged = fetch.artifact(artifact, &dir).await?;
        if staged != self.path(version, artifact) {
            let _ = tokio::fs::remove_file(&staged).await;
            return Err("the fetched file landed under another name".into());
        }
        // `open` removes a file that does not match the manifest, so nothing unverified stays.
        match self.open(version, artifact).await? {
            Some(_) => Ok(()),
            None => Err("the fetched file does not match the signed manifest".into()),
        }
    }

    /// The cached file of `artifact`, re-hashed against the manifest and positioned at its
    /// start; `None` when it is not cached. A file that no longer matches is removed.
    async fn open(
        &self,
        version: &str,
        artifact: &Artifact,
    ) -> Result<Option<std::fs::File>, String> {
        let path = self.path(version, artifact);
        let (expected_sha, expected_size) = (artifact.sha256().to_owned(), artifact.size());
        tokio::task::spawn_blocking(move || {
            let mut file = match std::fs::File::open(&path) {
                Ok(file) => file,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(e.to_string()),
            };
            let size = file.metadata().map_err(|e| e.to_string())?.len();
            let sha = gw_common::hash::digest_reader(&mut file, gw_common::hash::HashAlgorithm::Sha256)
                .map_err(|e| e.to_string())?
                .to_hex();
            if size != expected_size || sha != expected_sha {
                tracing::error!(path = %path.display(), "a cached Woven release artifact does not match its manifest; it was removed");
                drop(file);
                let _ = std::fs::remove_file(&path);
                return Ok(None);
            }
            file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
            Ok(Some(file))
        })
        .await
        .map_err(|e| e.to_string())?
    }
}

/// Removes every cached version but `keep`.
fn prune(root: &FsPath, keep: &str) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name().to_str() != Some(keep)
            && entry
                .file_type()
                .is_ok_and(|t| t.is_dir() && !t.is_symlink())
        {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// The update download route, for the Woven listener.
pub fn routes() -> Router<AppState> {
    Router::new().route(UPDATES_PATH, get(download))
}

fn not_found() -> Response {
    ApiError::not_found("not found").into_response()
}

fn busy(code: &'static str, message: &str) -> Response {
    let mut response = ApiError::Coded {
        status: StatusCode::SERVICE_UNAVAILABLE,
        code,
        message: message.to_owned(),
    }
    .into_response();
    response
        .headers_mut()
        .insert(RETRY_AFTER, HeaderValue::from(RETRY_SECS));
    response
}

/// Where the file of an active update comes from.
enum Pending {
    /// The verified bundle's entry; the update carries the bundle's own manifest.
    Bundle(super::bundle::BundleEntry),
    /// A release manifest's artifact.
    Release(Artifact),
}

/// The file `key` of an active update of `version` on `host`. An update carrying the
/// verified bundle's manifest byte for byte is served from the bundle; any other manifest
/// must verify again as a release manifest of that version.
async fn pending(
    state: &AppState,
    host: &str,
    version: &Version,
    key: &ArtifactKey,
) -> Result<Option<Pending>, ApiError> {
    let woven = state.woven()?;
    let rows = woven
        .commands()
        .repo()
        .open_of_kind(host, KIND)
        .await
        .map_err(ApiError::internal)?;
    let bundle = woven
        .bundle()
        .verified()
        .filter(|b| b.version.cmp_precedence(version).is_eq());
    for row in rows.iter().filter(|r| ACTIVE.contains(&r.state.as_str())) {
        let Some(expected) = row
            .expect_version
            .as_deref()
            .and_then(|v| Version::parse(v).ok())
        else {
            continue;
        };
        if expected.cmp_precedence(version).is_ne() {
            continue;
        }
        let Some(CommandKind::WovenUpdate {
            manifest,
            signature,
            artifact_key,
            ..
        }) = stored_kind(row)
        else {
            continue;
        };
        if !ArtifactKey::parse(&artifact_key).is_ok_and(|k| artifact_keys(&k).contains(key)) {
            continue;
        }
        if let Some(bundle) = &bundle
            && manifest.as_bytes() == bundle.manifest.as_slice()
        {
            if let Some(entry) = bundle.entries.get(key) {
                return Ok(Some(Pending::Bundle(entry.clone())));
            }
            continue;
        }
        let Ok(verified) = gw_update::verify_for_display(
            manifest.as_bytes(),
            signature.as_bytes(),
            &gw_update::TrustState::default(),
            Purpose::WovenUpdate,
        ) else {
            continue;
        };
        let manifest = verified.into_inner();
        if manifest.scope() != Scope::Release || manifest.version().cmp_precedence(version).is_ne()
        {
            continue;
        }
        if let Some(artifact) = manifest.entry(key).cloned() {
            return Ok(Some(Pending::Release(artifact)));
        }
    }
    Ok(None)
}

async fn download(
    State(state): State<AppState>,
    peer: Option<Extension<WovenPeer>>,
    Path((version, artifact_key)): Path<(String, String)>,
) -> Response {
    match serve(&state, peer.map(|p| p.0), &version, &artifact_key).await {
        Ok(response) => response,
        Err(error) => error.into_response(),
    }
}

async fn serve(
    state: &AppState,
    peer: Option<WovenPeer>,
    version: &str,
    artifact_key: &str,
) -> Result<Response, ApiError> {
    let Some(peer) = peer else {
        return Ok(not_found());
    };
    let (Ok(version), Ok(key)) = (Version::parse(version), ArtifactKey::parse(artifact_key)) else {
        return Ok(not_found());
    };
    let Some(found) = pending(state, &peer.host_id, &version, &key).await? else {
        return Ok(not_found());
    };
    let woven = &woven_of(state)?;
    let Some(slot) = woven.update_push().try_download_slot() else {
        return Ok(busy(
            codes::UPDATE_BUSY,
            "too many Woven update downloads are running; retry shortly",
        ));
    };
    let artifact = match found {
        Pending::Bundle(entry) => return serve_bundle(woven, &version, &entry, slot).await,
        Pending::Release(artifact) => artifact,
    };
    // A bundle of the same version listing the very same file serves it without a fetch.
    let same = woven
        .bundle()
        .verified()
        .filter(|b| b.version.cmp_precedence(&version).is_eq())
        .and_then(|b| b.entries.get(&key).cloned())
        .filter(|e| e.sha256 == artifact.sha256() && e.size == artifact.size());
    if let Some(entry) = same {
        return serve_bundle(woven, &version, &entry, slot).await;
    }
    let cache = ReleaseCache::new(Pusher::new(state)?.release_dir());
    let text = version.to_string();
    match cache.open(&text, &artifact).await {
        Ok(Some(file)) => {
            let size = artifact.size();
            let stream = ReaderStream::new(tokio::fs::File::from_std(file)).map(move |chunk| {
                let _held = &slot;
                chunk
            });
            Ok(octets(Body::from_stream(stream), size))
        }
        Ok(None) => {
            drop(slot);
            let fetch = woven.update_push().fetcher(state.settings.as_ref());
            cache.ensure(woven, fetch, &text, artifact);
            Ok(busy(
                codes::UPDATE_PREPARING,
                "the server is still fetching this update; retry shortly",
            ))
        }
        Err(error) => Err(ApiError::internal(anyhow::anyhow!(error))),
    }
}

async fn serve_bundle(
    woven: &Arc<WovenState>,
    version: &Version,
    entry: &super::bundle::BundleEntry,
    slot: OwnedSemaphorePermit,
) -> Result<Response, ApiError> {
    match woven.bundle().open(version, &entry.key).await {
        Ok(file) => {
            let size = file.size;
            Ok(octets(file.into_body(slot), size))
        }
        Err(super::bundle::OpenError::Io(e)) => Err(ApiError::internal(anyhow::anyhow!(e))),
        Err(_) => Ok(not_found()),
    }
}

fn octets(body: Body, size: u64) -> Response {
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert(CONTENT_LENGTH, HeaderValue::from(size));
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(text: &str) -> ArtifactKey {
        ArtifactKey::parse(text).unwrap()
    }

    #[test]
    fn deb_and_rpm_hosts_also_get_the_helper_package() {
        let linux = "x86_64-unknown-linux-musl";
        assert_eq!(
            artifact_keys(&key(&format!("woven-deb-{linux}"))),
            [
                key(&format!("woven-deb-{linux}")),
                key(&format!("update-helper-deb-{linux}"))
            ]
        );
        assert_eq!(
            artifact_keys(&key(&format!("woven-rpm-{linux}"))),
            [
                key(&format!("woven-rpm-{linux}")),
                key(&format!("update-helper-rpm-{linux}"))
            ]
        );
        assert_eq!(
            artifact_keys(&key(&format!("woven-tarball-{linux}"))),
            [key(&format!("woven-tarball-{linux}"))]
        );
        assert!(helper_key(&key("install-sh")).is_none());
    }
}
