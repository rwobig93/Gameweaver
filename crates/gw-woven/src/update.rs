//! Woven updates through the privileged update helper (ADR 0004).
//!
//! The server only relays: a `woven_update` command carries the signed manifest, its detached
//! signature and the artifact key the server chose. [`Updater`] trusts none of it:
//!
//! 1. verify the manifest with the embedded release keys against the helper's published trust
//!    state (highest-seen, floor, revoked keys), the installed version and the major-jump
//!    limit; both `release` and `woven-bundle` scopes are accepted;
//! 2. require the artifact key to be `woven-<install kind>-<target>`, with the kind from the
//!    root-owned `install-kind` file and the target compiled in; on deb and rpm the
//!    `update-helper-<kind>-<target>` package is derived the same way, never named by the
//!    command;
//! 3. download each file from the server's update route over the session's mTLS identity and
//!    check its size and SHA-256 against the manifest while staging it in the spool;
//! 4. drain: hold new commands and wait up to 15 minutes for running ones, failing with `busy`
//!    instead of interrupting them; running game servers are not commands and never wait;
//! 5. snapshot `woven.db` with `VACUUM INTO` (never `runtime.db`), write the update request and
//!    start the helper, which repeats every check against its own state.
//!
//! [`boot`] runs before the local state opens: it restarts an interrupted helper in recover
//! mode, restores `woven.db` from the snapshot when a rollback asks for it, and tells the
//! connection what to mirror in `hello`. [`confirm_when_stable`] writes `health.json` after a
//! 60 s stable session.

use std::collections::BTreeSet;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use gw_common::paths::Confined;
use gw_protocol::envelope::{UpdateOutcome, UpdatePhase};
use gw_update::download::{DownloadLimits, Stager};
use gw_update::manifest::{Artifact, ArtifactKey};
use gw_update::records::{
    self, Attempt, DbKind, DbSnapshot, Duty, HealthReport, Phase, PublishedStatus, Record,
    RestoreReport, UpdateAction, UpdateRequest,
};
use gw_update::{Component, InstallKind, Purpose, Target, TrustState, Version};
use gw_update_helper::HelperComponent;
use gw_update_helper::layout::Layout;
use jiff::Timestamp;
use rustls::ClientConfig;
use tokio::sync::watch;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::conn::ServerUrl;
use crate::conn::client::ConnState;
use crate::exec::CommandError;
use crate::install::download::{ByteSource, FetchError, ServerSource};
use crate::keystore::{Keystore, Principal};
use crate::state::WOVEN_DB_FILE;

/// Route prefix of update downloads on the server's Woven listener.
pub const ROUTE_PREFIX: &str = "/woven/v1/updates";
/// Longest wait for running commands before an update gives up with `busy`.
pub const DRAIN_TIMEOUT: Duration = Duration::from_mins(15);
/// Health timeout asked of the helper: a reconnect after backoff plus a 60 s stable session.
pub const HEALTH_TIMEOUT_SECS: u64 = 360;
/// How long a session must stay up before the new version confirms its health.
pub const STABLE_SESSION: Duration = Duration::from_secs(60);
/// Manifest copy in the spool.
pub const MANIFEST_FILE: &str = "woven-update.json";
/// Signature copy in the spool.
pub const SIGNATURE_FILE: &str = "woven-update.json.minisig2";
/// `woven.db` snapshot in the spool.
pub const SNAPSHOT_FILE: &str = "woven-db-snapshot.sqlite";
/// Snapshot hashes this Woven already restored, in the state dir.
const RESTORES_FILE: &str = "update-restores.json";
/// Restored hashes remembered.
const MAX_RESTORES: usize = 16;
/// Failed versions mirrored in `hello`, newest first.
const MAX_MIRRORED_FAILED: usize = 64;
/// Longest reason mirrored in `hello`.
const MAX_REASON_BYTES: usize = 1024;

/// Stable failure codes of `woven_update`.
pub mod codes {
    /// The manifest, its signature or its version was refused.
    pub const UPDATE_REFUSED: &str = "update_refused";
    /// The command named an artifact for another install kind or target.
    pub const ARTIFACT_KEY_MISMATCH: &str = "artifact_key_mismatch";
    /// This Woven was not installed by an installer, so it cannot update itself.
    pub const UNMANAGED_INSTALL: &str = "unmanaged_install";
    /// A download failed or a file did not match the manifest.
    pub const DOWNLOAD_FAILED: &str = "download_failed";
    /// Running commands did not finish within the drain timeout.
    pub const BUSY: &str = "busy";
    /// Another update attempt is still open.
    pub const UPDATE_IN_PROGRESS: &str = "update_in_progress";
    /// The spool, snapshot or request could not be written.
    pub const STAGING_FAILED: &str = "staging_failed";
    /// The update helper could not be started.
    pub const HELPER_UNAVAILABLE: &str = "helper_unavailable";
    /// The helper refused, failed or rolled the update back.
    pub const UPDATE_FAILED: &str = "update_failed";
}

/// The version of this build.
pub fn running_version() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).unwrap_or_else(|_| Version::new(0, 0, 0))
}

/// Where the helper looks: the spool it reads requests from, its published status and the
/// `install-kind` candidates; plus Woven's state dir for the restore record.
#[derive(Debug, Clone)]
pub struct UpdatePaths {
    /// Woven's spool, read by the helper without following links.
    pub spool: PathBuf,
    /// The helper's published status for Woven.
    pub status_file: PathBuf,
    /// Candidate `install-kind` files.
    pub install_kind_files: Vec<PathBuf>,
    /// Woven's state dir, holding `woven.db`.
    pub state_dir: PathBuf,
}

impl UpdatePaths {
    /// The helper's platform layout for Woven, with Woven's state in `state_dir`.
    pub fn platform(state_dir: &Path) -> Self {
        let layout = Layout::platform_default(HelperComponent::Woven);
        Self {
            spool: layout.spool_dir.clone(),
            status_file: layout.status_file(),
            install_kind_files: layout.install_kind_files,
            state_dir: state_dir.to_path_buf(),
        }
    }
}

/// What this Woven is: its version, install kind and release target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// Running version.
    pub version: Version,
    /// From the root-owned `install-kind` file; `None` for an unmanaged install.
    pub kind: Option<InstallKind>,
    /// The release target this binary was built for.
    pub target: Option<Target>,
}

impl Installed {
    /// This binary on this host.
    pub fn detect(paths: &UpdatePaths) -> Self {
        let kind = match gw_update_helper::layout::read_install_kind(
            &paths.install_kind_files,
            &gw_update_helper::layout::trusted_owners(),
        ) {
            Ok(kind) => Some(kind),
            Err(refusal) => {
                tracing::debug!(%refusal, "no usable install-kind file; Woven updates are unavailable");
                None
            }
        };
        Self {
            version: running_version(),
            kind,
            target: gw_update_helper::layout::compiled_target(),
        }
    }

    /// `woven-<kind>-<target>`, when both are known.
    pub fn artifact_key(&self) -> Option<ArtifactKey> {
        Some(ArtifactKey::Package {
            component: Component::Woven,
            kind: self.kind?,
            target: self.target?,
        })
    }
}

/// Starting the helper and asking whether it runs.
pub trait HelperControl: Send + Sync {
    /// Start the helper for Woven without waiting for it.
    fn start(&self) -> Result<(), String>;
    /// Whether the helper for Woven is running.
    fn is_running(&self) -> Result<bool, String>;
}

/// The helper through its systemd unit or Windows service.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemHelper;

impl HelperControl for SystemHelper {
    fn start(&self) -> Result<(), String> {
        gw_update_helper::launch::start(HelperComponent::Woven).map_err(|e| e.to_string())
    }

    fn is_running(&self) -> Result<bool, String> {
        gw_update_helper::launch::is_running(HelperComponent::Woven).map_err(|e| e.to_string())
    }
}

/// The path of artifact `key` of `version` on the server's update route.
pub fn route(version: &Version, key: &ArtifactKey) -> String {
    format!("{ROUTE_PREFIX}/{version}/{key}")
}

/// Where update files come from.
pub trait UpdateSources: Send + Sync {
    /// The file listed under `key` in the manifest of `version`.
    fn open(&self, version: &Version, key: &ArtifactKey) -> Result<Box<dyn ByteSource>, String>;
}

type TlsFactory = Arc<dyn Fn() -> Result<ClientConfig, String> + Send + Sync>;

/// The server's update route over the client identity of the session.
pub struct ServerUpdates {
    server: ServerUrl,
    tls: TlsFactory,
}

impl std::fmt::Debug for ServerUpdates {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerUpdates").finish_non_exhaustive()
    }
}

impl ServerUpdates {
    /// Downloads from `server`; `tls` yields the current client identity per download.
    pub fn new(
        server: ServerUrl,
        tls: impl Fn() -> Result<ClientConfig, String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            server,
            tls: Arc::new(tls),
        }
    }
}

impl UpdateSources for ServerUpdates {
    fn open(&self, version: &Version, key: &ArtifactKey) -> Result<Box<dyn ByteSource>, String> {
        let source = ServerSource::at(&self.server, (self.tls)()?, &route(version, key))
            .map_err(|e| e.to_string())?;
        Ok(Box::new(source))
    }
}

/// What a running update needs from its command: progress, the watchdog, cancellation, the
/// drain and the `woven.db` snapshot.
pub trait UpdateContext: Send + Sync {
    /// Report a phase.
    fn progress<'a>(
        &'a self,
        phase: &'a str,
        percent: Option<u8>,
        message: &'a str,
    ) -> BoxFuture<'a, ()>;
    /// Reset the watchdog.
    fn touch(&self);
    /// Whether the command was asked to stop.
    fn is_cancelled(&self) -> bool;
    /// Hold new commands and wait for running ones; `None` on timeout. The hold lasts while
    /// the returned guard lives.
    fn drain(&self, timeout: Duration) -> BoxFuture<'_, Option<Box<dyn Send + Sync>>>;
    /// Write a consistent copy of `woven.db` to `dest`.
    fn snapshot_woven<'a>(&'a self, dest: &'a Path) -> BoxFuture<'a, Result<(), String>>;
}

/// Timing of an update run.
#[derive(Debug, Clone, Copy)]
pub struct UpdateTiming {
    /// Longest drain.
    pub drain: Duration,
    /// How long downloads keep retrying while the server is busy or preparing the file.
    pub download_window: Duration,
    /// Pause between download attempts.
    pub retry_pause: Duration,
    /// How often the helper's status is read after the hand-over.
    pub status_poll: Duration,
    /// How long the helper has to finish once started, if Woven is still running.
    pub helper_wait: Duration,
}

impl Default for UpdateTiming {
    fn default() -> Self {
        Self {
            drain: DRAIN_TIMEOUT,
            download_window: Duration::from_mins(10),
            retry_pause: Duration::from_secs(5),
            status_poll: Duration::from_secs(2),
            helper_wait: Duration::from_mins(20),
        }
    }
}

/// The fields of a `woven_update` command.
#[derive(Debug, Clone)]
pub struct UpdateCommand {
    /// Signed manifest text.
    pub manifest: String,
    /// Detached signature text.
    pub signature: String,
    /// The key the server chose.
    pub artifact_key: String,
}

/// A verified update: the target version and the files to stage.
#[derive(Debug, Clone)]
pub struct UpdatePlan {
    /// Target version.
    pub version: Version,
    /// The Woven artifact first, then the helper package on deb and rpm.
    pub files: Vec<(ArtifactKey, Artifact)>,
}

fn error(code: &str, message: impl Into<String>) -> CommandError {
    CommandError::new(code, message)
}

fn staging(e: impl std::fmt::Display) -> CommandError {
    error(
        codes::STAGING_FAILED,
        format!("staging the update failed: {e}"),
    )
}

/// Runs `woven_update` commands.
pub struct Updater {
    paths: UpdatePaths,
    installed: Installed,
    helper: Arc<dyn HelperControl>,
    sources: Arc<dyn UpdateSources>,
    timing: UpdateTiming,
}

impl std::fmt::Debug for Updater {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Updater")
            .field("installed", &self.installed)
            .finish_non_exhaustive()
    }
}

enum Fetch {
    Retry(String),
    Fatal(CommandError),
}

impl Updater {
    /// An updater for `installed` that stages in `paths` and downloads from `sources`.
    pub fn new(
        paths: UpdatePaths,
        installed: Installed,
        helper: Arc<dyn HelperControl>,
        sources: Arc<dyn UpdateSources>,
    ) -> Self {
        Self {
            paths,
            installed,
            helper,
            sources,
            timing: UpdateTiming::default(),
        }
    }

    /// Use `timing` instead of the defaults.
    #[must_use]
    pub fn with_timing(mut self, timing: UpdateTiming) -> Self {
        self.timing = timing;
        self
    }

    /// Check the command against the embedded keys, `trust`, the installed version and this
    /// host's own artifact key.
    pub fn verify(
        &self,
        command: &UpdateCommand,
        trust: &TrustState,
    ) -> Result<UpdatePlan, CommandError> {
        let own = self.installed.artifact_key().ok_or_else(|| {
            error(
                codes::UNMANAGED_INSTALL,
                "this Woven was not installed by an installer, so it cannot update itself",
            )
        })?;
        let asked = ArtifactKey::parse(&command.artifact_key).map_err(|e| {
            error(
                codes::ARTIFACT_KEY_MISMATCH,
                format!("the artifact key is not valid: {e}"),
            )
        })?;
        if asked != own {
            return Err(error(
                codes::ARTIFACT_KEY_MISMATCH,
                format!("the server asked for {asked}, but this host runs {own}"),
            ));
        }
        let verified = gw_update::verify(
            command.manifest.as_bytes(),
            command.signature.as_bytes(),
            &self.installed.version,
            trust,
            Purpose::WovenUpdate,
        )
        .map_err(|e| {
            error(
                codes::UPDATE_REFUSED,
                format!("the update was refused: {e}"),
            )
        })?;
        let manifest = verified.into_inner();
        let artifact = manifest.entry(&own).cloned().ok_or_else(|| {
            error(
                codes::ARTIFACT_KEY_MISMATCH,
                format!("the manifest has no {own} artifact"),
            )
        })?;
        let mut files = vec![(own, artifact)];
        if let Some(kind @ (InstallKind::Deb | InstallKind::Rpm)) = self.installed.kind
            && let Some(target) = self.installed.target
        {
            let key = ArtifactKey::Package {
                component: Component::UpdateHelper,
                kind,
                target,
            };
            let helper = manifest.entry(&key).cloned().ok_or_else(|| {
                error(
                    codes::ARTIFACT_KEY_MISMATCH,
                    format!("the manifest has no {key} package"),
                )
            })?;
            if helper.file_name() == files[0].1.file_name() {
                return Err(error(
                    codes::UPDATE_REFUSED,
                    "the helper package and the artifact have the same file name",
                ));
            }
            files.push((key, helper));
        }
        Ok(UpdatePlan {
            version: manifest.version().clone(),
            files,
        })
    }

    /// Run one `woven_update`. It ends only when the helper reports a failure (or, if
    /// Woven is still running, a confirmation); normally the helper stops Woven first and the
    /// server settles the command from the next `hello`.
    pub async fn run(
        &self,
        ctx: &dyn UpdateContext,
        command: &UpdateCommand,
    ) -> Result<(), CommandError> {
        ctx.progress("verifying", None, "checking the signed manifest")
            .await;
        let status = read_status(&self.paths.status_file).map_err(|e| {
            error(
                codes::HELPER_UNAVAILABLE,
                format!("the update helper's status cannot be read: {e}"),
            )
        })?;
        if let Some(attempt) = status.as_ref().and_then(|s| s.attempt.as_ref())
            && !attempt.phase().is_terminal()
        {
            return Err(error(
                codes::UPDATE_IN_PROGRESS,
                format!(
                    "an update attempt to {} is still open on this host",
                    attempt.to
                ),
            ));
        }
        let trust = status.map_or_default(|s| s.trust);
        let plan = self.verify(command, &trust)?;
        self.execute(ctx, command, &plan).await
    }

    /// Everything after verification: download and check the files of `plan`, drain,
    /// snapshot, write the request and hand over. Only call it with a plan [`Updater::verify`]
    /// returned for `command`.
    pub(crate) async fn execute(
        &self,
        ctx: &dyn UpdateContext,
        command: &UpdateCommand,
        plan: &UpdatePlan,
    ) -> Result<(), CommandError> {
        let spool = self.prepare_spool(plan)?;

        ctx.progress("downloading", Some(0), "downloading the update")
            .await;
        let mut staged = Vec::new();
        for (key, artifact) in &plan.files {
            let path = self
                .download(ctx, &plan.version, key, artifact, &spool)
                .await?;
            staged.push(path);
        }
        if ctx.is_cancelled() {
            return Err(CommandError::cancelled());
        }

        ctx.progress(
            "staging",
            None,
            "waiting for running commands to finish; game servers keep running",
        )
        .await;
        let Some(guard) = ctx.drain(self.timing.drain).await else {
            return Err(error(
                codes::BUSY,
                format!(
                    "commands were still running after {} minutes; the update was not applied",
                    self.timing.drain.as_secs() / 60
                ),
            ));
        };
        let snapshot = self.snapshot(ctx).await?;
        let artifact_name = plan.files[0].1.file_name().to_owned();
        let request = UpdateRequest {
            schema: records::RECORD_SCHEMA,
            component: Component::Woven,
            action: UpdateAction::Apply,
            to: plan.version.clone(),
            artifact: Some(artifact_name),
            manifest: Some(MANIFEST_FILE.to_owned()),
            signature: Some(SIGNATURE_FILE.to_owned()),
            db_snapshot: Some(snapshot),
            ack_no_db_rollback: None,
            health_timeout_secs: Some(HEALTH_TIMEOUT_SECS),
        };
        let dir = Confined::open_root(&self.paths.spool).map_err(staging)?;
        gw_common::atomic::write(&dir, MANIFEST_FILE, command.manifest.as_bytes())
            .map_err(staging)?;
        gw_common::atomic::write(&dir, SIGNATURE_FILE, command.signature.as_bytes())
            .map_err(staging)?;
        // A second earlier than the request, so a coarse clock cannot hide the attempt.
        let handed_at = Timestamp::now()
            .checked_sub(jiff::SignedDuration::from_secs(1))
            .unwrap_or_else(|_| Timestamp::now());
        request.store(&dir).map_err(staging)?;

        ctx.progress("restarting", None, "handing over to the update helper")
            .await;
        if let Err(e) = self.helper.start() {
            let _ = dir.remove(UpdateRequest::FILE_NAME);
            return Err(error(
                codes::HELPER_UNAVAILABLE,
                format!("the update helper could not be started: {e}"),
            ));
        }
        let result = self.wait_for_helper(ctx, &plan.version, handed_at).await;
        drop(guard);
        result
    }

    /// Creates the spool and removes files an earlier attempt left, so none of them is
    /// taken for this one.
    fn prepare_spool(&self, plan: &UpdatePlan) -> Result<PathBuf, CommandError> {
        create_private_dir(&self.paths.spool).map_err(staging)?;
        let dir = Confined::open_root(&self.paths.spool).map_err(staging)?;
        let mut names: Vec<String> = [
            UpdateRequest::FILE_NAME,
            HealthReport::FILE_NAME,
            RestoreReport::FILE_NAME,
            MANIFEST_FILE,
            SIGNATURE_FILE,
            SNAPSHOT_FILE,
        ]
        .iter()
        .map(|n| (*n).to_owned())
        .collect();
        names.extend(plan.files.iter().map(|(_, a)| a.file_name().to_owned()));
        for name in names {
            if dir.kind(&name).map_err(staging)?.is_some() {
                dir.remove(&name).map_err(staging)?;
            }
        }
        Ok(self.paths.spool.clone())
    }

    async fn download(
        &self,
        ctx: &dyn UpdateContext,
        version: &Version,
        key: &ArtifactKey,
        artifact: &Artifact,
        spool: &Path,
    ) -> Result<PathBuf, CommandError> {
        let deadline = Instant::now() + self.timing.download_window;
        loop {
            if ctx.is_cancelled() {
                return Err(CommandError::cancelled());
            }
            match self.fetch_once(ctx, version, key, artifact, spool).await {
                Ok(path) => return Ok(path),
                Err(Fetch::Fatal(e)) => return Err(e),
                Err(Fetch::Retry(why)) if Instant::now() >= deadline => {
                    return Err(error(
                        codes::DOWNLOAD_FAILED,
                        format!("downloading {key} failed: {why}"),
                    ));
                }
                Err(Fetch::Retry(why)) => {
                    tracing::debug!(%key, %why, "update download not ready; retrying");
                    ctx.touch();
                    tokio::time::sleep(self.timing.retry_pause).await;
                }
            }
        }
    }

    async fn fetch_once(
        &self,
        ctx: &dyn UpdateContext,
        version: &Version,
        key: &ArtifactKey,
        artifact: &Artifact,
        spool: &Path,
    ) -> Result<PathBuf, Fetch> {
        let fatal = |message: String| Fetch::Fatal(error(codes::DOWNLOAD_FAILED, message));
        let source = self
            .sources
            .open(version, key)
            .map_err(|e| fatal(format!("cannot reach the server for {key}: {e}")))?;
        let opened = match source.open(0).await {
            Ok(opened) => opened,
            Err(FetchError::Transient(why)) => return Err(Fetch::Retry(why)),
            Err(FetchError::RangeNotSatisfiable) => {
                return Err(Fetch::Retry("unexpected range answer".to_owned()));
            }
            Err(FetchError::Refused(status)) => {
                return Err(fatal(format!("the server answered {status} for {key}")));
            }
            Err(FetchError::Blocked(why)) => return Err(fatal(why)),
        };
        if opened.offset != 0 {
            return Err(Fetch::Retry(
                "the server answered from the wrong offset".to_owned(),
            ));
        }
        if opened.total.is_some_and(|total| total != artifact.size()) {
            return Err(fatal(format!(
                "{key}: the size the server announced does not match the manifest"
            )));
        }
        let mut stager = Stager::new(artifact, spool, DownloadLimits::default())
            .map_err(|e| fatal(format!("{key}: {e}")))?;
        let mut body = opened.body;
        let mut written: u64 = 0;
        let mut reported = 0u64;
        loop {
            match body.next().await {
                Ok(Some(chunk)) => {
                    written += chunk.len() as u64;
                    stager
                        .write(&chunk)
                        .map_err(|e| fatal(format!("{key} was refused: {e}")))?;
                    ctx.touch();
                    let percent = written.saturating_mul(100) / artifact.size().max(1);
                    if percent >= reported + 10 {
                        reported = percent;
                        ctx.progress(
                            "downloading",
                            Some(u8::try_from(percent.min(100)).unwrap_or(100)),
                            "downloading the update",
                        )
                        .await;
                    }
                }
                Ok(None) => break,
                Err(FetchError::Transient(why)) => return Err(Fetch::Retry(why)),
                Err(other) => return Err(fatal(format!("{key}: {other:?}"))),
            }
        }
        stager
            .finish()
            .map(|v| v.path().to_path_buf())
            .map_err(|e| fatal(format!("{key} was refused: {e}")))
    }

    async fn snapshot(&self, ctx: &dyn UpdateContext) -> Result<DbSnapshot, CommandError> {
        let path = self.paths.spool.join(SNAPSHOT_FILE);
        ctx.snapshot_woven(&path).await.map_err(|e| {
            error(
                codes::STAGING_FAILED,
                format!("the woven.db snapshot failed: {e}"),
            )
        })?;
        let hashed = path.clone();
        let sha256 = tokio::task::spawn_blocking(move || file_sha256(&hashed))
            .await
            .map_err(staging)?
            .map_err(staging)?;
        Ok(DbSnapshot {
            kind: DbKind::Sqlite,
            path: path.to_string_lossy().into_owned(),
            sha256,
            taken_at: Timestamp::now(),
            audit_high_water: 0,
        })
    }

    async fn wait_for_helper(
        &self,
        ctx: &dyn UpdateContext,
        to: &Version,
        handed_at: Timestamp,
    ) -> Result<(), CommandError> {
        let deadline = Instant::now() + self.timing.helper_wait;
        loop {
            ctx.touch();
            if let Ok(Some(status)) = read_status(&self.paths.status_file)
                && let Some(attempt) = status.attempt.as_ref()
                && attempt.to.cmp_precedence(to).is_eq()
                && attempt.at >= handed_at
            {
                match attempt.phase() {
                    Phase::Confirmed => return Ok(()),
                    Phase::Failed | Phase::RolledBack | Phase::Interrupted => {
                        return Err(error(
                            codes::UPDATE_FAILED,
                            format!(
                                "the update helper did not apply {to}: {}",
                                attempt.reason().unwrap_or("no reason given")
                            ),
                        ));
                    }
                    Phase::Staged | Phase::Applied | Phase::Restoring => {}
                }
            }
            if Instant::now() >= deadline {
                return Err(error(
                    codes::UPDATE_FAILED,
                    "the update helper did not finish in time",
                ));
            }
            tokio::time::sleep(self.timing.status_poll).await;
        }
    }
}

/// Creates `dir` (and its parents) readable only by Woven's account on Unix.
fn create_private_dir(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn file_sha256(path: &Path) -> io::Result<String> {
    let file = std::fs::File::open(path)?;
    Ok(gw_common::hash::digest_reader(file, gw_common::hash::HashAlgorithm::Sha256)?.to_hex())
}

/// Reads the helper's published status; `None` when it never published one.
pub fn read_status(path: &Path) -> Result<Option<PublishedStatus>, String> {
    match std::fs::File::open(path) {
        Ok(file) => PublishedStatus::from_reader(file.take(records::MAX_RECORD_BYTES + 1))
            .map(Some)
            .map_err(|e| e.to_string()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// What `hello` mirrors from the helper's status: how the last attempt ended (only once it
/// ended) and the versions it failed or rolled back.
pub fn mirror(status: Option<&PublishedStatus>) -> (Option<UpdateOutcome>, Vec<String>) {
    let Some(status) = status else {
        return (None, Vec::new());
    };
    let outcome = status
        .attempt
        .as_ref()
        .filter(|a| a.phase().is_terminal())
        .map(outcome_of);
    let failed = status
        .trust
        .failed_versions()
        .iter()
        .rev()
        .take(MAX_MIRRORED_FAILED)
        .map(ToString::to_string)
        .collect();
    (outcome, failed)
}

fn outcome_of(attempt: &Attempt) -> UpdateOutcome {
    let phase = match attempt.phase() {
        Phase::Confirmed => UpdatePhase::Confirmed,
        Phase::RolledBack => UpdatePhase::RolledBack,
        Phase::Failed => UpdatePhase::Failed,
        Phase::Staged | Phase::Applied | Phase::Restoring | Phase::Interrupted => {
            UpdatePhase::Interrupted
        }
    };
    let reason = attempt.reason().map(|r| {
        let mut end = r.len().min(MAX_REASON_BYTES);
        while !r.is_char_boundary(end) {
            end -= 1;
        }
        r[..end].to_owned()
    });
    UpdateOutcome {
        from_version: attempt.from.to_string(),
        to_version: attempt.to.to_string(),
        phase,
        reason,
    }
}

/// What booting found and did.
#[derive(Debug, Clone)]
pub struct BootReport {
    /// The helper's published status.
    pub status: Option<PublishedStatus>,
    /// This binary's part in the open attempt.
    pub duty: Duty,
    /// The helper was found interrupted and started again in recover mode.
    pub recovered: bool,
    /// The result of a `woven.db` restore, when one was due.
    pub restored: Option<Result<(), String>>,
}

impl BootReport {
    /// Whether this binary must confirm its health once the session is stable.
    pub fn confirms_health(&self) -> bool {
        match self.duty {
            Duty::ConfirmHealth => true,
            Duty::RestoreDatabase => matches!(self.restored, Some(Ok(()))),
            Duty::None | Duty::Wait => false,
        }
    }

    /// The outcome and failed versions to send in `hello`.
    pub fn hello(&self) -> (Option<UpdateOutcome>, Vec<String>) {
        mirror(self.status.as_ref())
    }
}

/// Before the local state opens: read the helper's status, start an interrupted helper again
/// in recover mode, and restore `woven.db` from the update snapshot when a rollback is
/// waiting for it. `runtime.db` is never touched.
pub fn boot(
    paths: &UpdatePaths,
    version: &Version,
    helper: &dyn HelperControl,
    principal: Principal,
) -> BootReport {
    let status = match read_status(&paths.status_file) {
        Ok(status) => status,
        Err(error) => {
            tracing::warn!(%error, "cannot read the update helper's status");
            None
        }
    };
    let attempt = status.as_ref().and_then(|s| s.attempt.as_ref());
    let duty = records::duty(attempt, version);
    let mut recovered = false;
    if let Some(attempt) = attempt
        && !attempt.phase().is_terminal()
    {
        match helper.is_running() {
            Ok(false) => match helper.start() {
                Ok(()) => {
                    tracing::warn!(to = %attempt.to, phase = ?attempt.phase(), "an update attempt was interrupted; the update helper was started in recover mode");
                    recovered = true;
                }
                Err(error) => {
                    tracing::error!(%error, "an update attempt was interrupted and the update helper cannot be started");
                }
            },
            Ok(true) => {}
            Err(error) => tracing::warn!(%error, "cannot tell whether the update helper runs"),
        }
    }
    let restored = match (&duty, attempt.and_then(|a| a.db_snapshot.as_ref())) {
        (Duty::RestoreDatabase, Some(snapshot)) => Some(restore_once(paths, snapshot, principal)),
        (Duty::RestoreDatabase, None) => Some(Err("the rollback has no snapshot".to_owned())),
        _ => None,
    };
    BootReport {
        status,
        duty,
        recovered,
        restored,
    }
}

/// Restores `snapshot` unless this Woven already restored it, then reports to the helper.
fn restore_once(
    paths: &UpdatePaths,
    snapshot: &DbSnapshot,
    principal: Principal,
) -> Result<(), String> {
    let mut done = restored_hashes(&paths.state_dir);
    let result = if done.contains(&snapshot.sha256) {
        tracing::info!("the woven.db snapshot was already restored");
        Ok(())
    } else {
        let result = restore_woven_db(paths, snapshot, principal);
        if result.is_ok() {
            done.insert(snapshot.sha256.clone());
            if let Err(error) = save_restored_hashes(&paths.state_dir, &done) {
                tracing::error!(%error, "cannot record the woven.db restore");
            }
            tracing::warn!("woven.db was restored from the pre-update snapshot");
        }
        result
    };
    let report = RestoreReport {
        snapshot_sha256: snapshot.sha256.clone(),
        restored_at: Timestamp::now(),
        ok: result.is_ok(),
        error: result.as_ref().err().cloned(),
    };
    match Confined::open_root(&paths.spool) {
        Ok(dir) => {
            if let Err(error) = report.store(&dir) {
                tracing::error!(%error, "cannot report the woven.db restore to the update helper");
            }
        }
        Err(error) => {
            tracing::error!(%error, "cannot open the update spool to report the restore");
        }
    }
    result
}

/// Replaces `woven.db` with the snapshot after checking that it is the spool file Woven
/// wrote and that its hash matches. The new version's WAL files are removed first.
fn restore_woven_db(
    paths: &UpdatePaths,
    snapshot: &DbSnapshot,
    principal: Principal,
) -> Result<(), String> {
    let source = Path::new(&snapshot.path);
    if source.parent() != Some(paths.spool.as_path())
        || source.file_name().and_then(|n| n.to_str()) != Some(SNAPSHOT_FILE)
    {
        return Err("the snapshot is not Woven's spool snapshot".to_owned());
    }
    let spool = Confined::open_root(&paths.spool).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    spool
        .open_read(SNAPSHOT_FILE)
        .map_err(|e| e.to_string())?
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let sha =
        gw_common::hash::digest_reader(bytes.as_slice(), gw_common::hash::HashAlgorithm::Sha256)
            .map_err(|e| e.to_string())?
            .to_hex();
    if sha != snapshot.sha256 {
        return Err("the snapshot does not match its recorded SHA-256".to_owned());
    }
    let files = Keystore::new(paths.state_dir.clone(), principal).map_err(|e| e.to_string())?;
    let target = paths.state_dir.join(WOVEN_DB_FILE);
    let temp = paths.state_dir.join(format!("{WOVEN_DB_FILE}.restore"));
    let _ = std::fs::remove_file(&temp);
    files.prepare_file(&temp).map_err(|e| e.to_string())?;
    {
        use std::io::Write;
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&temp)
            .map_err(|e| e.to_string())?;
        out.write_all(&bytes).map_err(|e| e.to_string())?;
        out.sync_all().map_err(|e| e.to_string())?;
    }
    for suffix in ["-wal", "-shm"] {
        let side = paths.state_dir.join(format!("{WOVEN_DB_FILE}{suffix}"));
        match std::fs::remove_file(&side) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("cannot remove {}: {e}", side.display())),
        }
    }
    std::fs::rename(&temp, &target).map_err(|e| e.to_string())
}

fn restored_hashes(state_dir: &Path) -> BTreeSet<String> {
    std::fs::read(state_dir.join(RESTORES_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Vec<String>>(&bytes).ok())
        .map_or_default(|list| list.into_iter().collect())
}

fn save_restored_hashes(state_dir: &Path, hashes: &BTreeSet<String>) -> Result<(), String> {
    let list: Vec<&String> = hashes.iter().rev().take(MAX_RESTORES).collect();
    let dir = Confined::open_root(state_dir).map_err(|e| e.to_string())?;
    let bytes = serde_json::to_vec(&list).map_err(|e| e.to_string())?;
    gw_common::atomic::write(&dir, RESTORES_FILE, &bytes).map_err(|e| e.to_string())
}

/// Writes `health.json` for `version` once a session has stayed up for `stable`. Runs until
/// it confirmed or `stop` fires.
pub async fn confirm_when_stable(
    spool: PathBuf,
    version: Version,
    mut state: watch::Receiver<ConnState>,
    stable: Duration,
    stop: CancellationToken,
) {
    loop {
        let session = match &*state.borrow_and_update() {
            ConnState::Connected { session, .. } => Some(*session),
            _ => None,
        };
        if let Some(session) = session {
            tokio::select! {
                () = stop.cancelled() => return,
                () = tokio::time::sleep(stable) => {
                    let same = matches!(&*state.borrow(), ConnState::Connected { session: s, .. } if *s == session);
                    if same {
                        match Confined::open_root(&spool)
                            .map_err(|e| e.to_string())
                            .and_then(|dir| records::confirm_healthy(&dir, &version).map_err(|e| e.to_string()))
                        {
                            Ok(()) => tracing::info!(%version, "update health confirmed"),
                            Err(error) => tracing::error!(%error, "cannot confirm the update's health"),
                        }
                        return;
                    }
                }
                changed = state.changed() => if changed.is_err() { return; }
            }
        } else {
            tokio::select! {
                () = stop.cancelled() => return,
                changed = state.changed() => if changed.is_err() { return; }
            }
        }
    }
}

#[cfg(test)]
mod tests;
