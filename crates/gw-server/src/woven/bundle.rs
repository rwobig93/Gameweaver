//! The signed Woven bundle shipped with every server install: the Woven installers, update
//! artifacts, install scripts and signature checkers of the server's own release.
//!
//! [`BundledWoven`] locates the bundle dir (from the install kind, or the boot config
//! `updates.woven_bundle_dir`), verifies `woven-bundle.json` and its signature with
//! [`gw_update::verify_bundle`] (an embedded, unrevoked key, `woven-bundle` scope and exactly
//! the server's version), then checks every listed file: a plain file name, a regular file
//! that is not a link, and the listed size and SHA-256. Any failure makes the whole bundle
//! `invalid`. Files that are not listed are never served.
//!
//! Verification runs in the background after start-up; readiness never waits for it. The dir
//! chain and the files are opened without following links (the update helper's spool rules).
//! [`BundledWoven::open`] re-hashes a file through the handle it returns, so a file replaced
//! after start-up fails with `bundle_changed` and flips the bundle to `invalid` until the next
//! start. The two install scripts are also kept in memory as they were verified, for the route
//! that serves them without a token. The server's check is defense in depth: Woven, the helper
//! and the install scripts verify the signed bundle manifest and the artifacts themselves.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, PoisonError, RwLock};

use axum::body::{Body, Bytes};
use futures_util::StreamExt;
use gw_common::fs_meta::{self, FileOwner};
use gw_common::hash::{HashAlgorithm, digest_reader};
use gw_db::Db;
use gw_protocol::browser::NotificationLevel;
use gw_update::manifest::{Artifact, ArtifactKey};
use gw_update::verify::{MAX_MANIFEST_BYTES, MAX_SIGNATURE_BYTES};
use gw_update::{KeyId, Version};
use gw_update_helper::spool::{SpoolDir, SpoolError, SpoolPolicy, is_plain_name};
use jiff::Timestamp;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinHandle;
use tokio_util::io::ReaderStream;

use crate::app::AppState;
use crate::events::EventBus;
use crate::notifications::{NewNotification, Notifier};
use crate::rbac::catalog::Verb;
use crate::updates::{Install, UpdatePaths, helper_status};

/// File name of the bundle manifest.
pub const MANIFEST_FILE: &str = "woven-bundle.json";
/// File name of its signature.
pub const SIGNATURE_FILE: &str = "woven-bundle.json.minisig2";
/// Name of the bundle dir inside an install.
pub const DIR_NAME: &str = "woven-bundle";
/// Longest artifact file name accepted.
pub const MAX_NAME_LEN: usize = 128;
/// Largest bundle file accepted.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024 * 1024;
/// Largest install script accepted; both are kept in memory.
pub const MAX_SCRIPT_BYTES: u64 = 1024 * 1024;
/// Installer downloads streamed at once (first installs, signed-in and token-gated together).
pub const MAX_INSTALL_DOWNLOADS: usize = 4;
/// Reason of a bundle whose file changed after it was verified.
pub const BUNDLE_CHANGED: &str = "bundle_changed";

/// Where the bundle is looked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocationSource {
    /// `updates.woven_bundle_dir` in the boot config.
    BootConfig,
    /// The location of the install kind.
    InstallKind,
    /// None: an unmanaged or untrusted install without a boot config dir.
    None,
}

impl LocationSource {
    /// Name shown to admins.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BootConfig => "boot_config",
            Self::InstallKind => "install_kind",
            Self::None => "none",
        }
    }
}

/// The bundle location and how it was chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleLocation {
    /// How it was chosen.
    pub source: LocationSource,
    /// The server's install kind name (`tarball`, `docker`, `unmanaged`, ...).
    pub install: String,
    /// The dir, when there is one.
    pub dir: Option<PathBuf>,
}

impl BundleLocation {
    /// The location for `install`, or `boot` when the boot config sets one.
    pub fn locate(boot: Option<&Path>, install: &Install) -> Self {
        let name = install.name().to_owned();
        if let Some(dir) = boot {
            return Self {
                source: LocationSource::BootConfig,
                install: name,
                dir: Some(dir.to_path_buf()),
            };
        }
        let dir = install_dir(install);
        Self {
            source: if dir.is_some() {
                LocationSource::InstallKind
            } else {
                LocationSource::None
            },
            install: name,
            dir,
        }
    }
}

fn install_dir(install: &Install) -> Option<PathBuf> {
    use gw_update::InstallKind;
    let shared = || PathBuf::from("/usr/share/gameweaver").join(DIR_NAME);
    match install {
        Install::Docker | Install::Managed(InstallKind::Deb | InstallKind::Rpm) => Some(shared()),
        Install::Managed(InstallKind::Tarball) => {
            Some(PathBuf::from("/opt/gameweaver/share").join(DIR_NAME))
        }
        Install::Managed(InstallKind::Zip | InstallKind::Nsis) => windows_dir(),
        Install::Unmanaged | Install::Untrusted(_) => None,
    }
}

#[cfg(windows)]
fn windows_dir() -> Option<PathBuf> {
    let program_files =
        gw_update_helper::layout::windows_install_dir(gw_update_helper::HelperComponent::Server);
    program_files
        .is_absolute()
        .then(|| program_files.join(DIR_NAME))
}

#[cfg(not(windows))]
#[allow(clippy::unnecessary_wraps)]
fn windows_dir() -> Option<PathBuf> {
    None
}

/// One file listed in the verified bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleEntry {
    /// Its key.
    pub key: ArtifactKey,
    /// File name inside the bundle dir.
    pub file_name: String,
    /// Lower-case hex SHA-256.
    pub sha256: String,
    /// Size in bytes.
    pub size: u64,
}

/// An install script of the verified bundle, kept in memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallScript {
    /// Lower-case hex SHA-256 of `bytes`, equal to the one the signed manifest lists.
    pub sha256: String,
    /// The whole script.
    pub bytes: Bytes,
}

/// The install scripts the bundle lists.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstallScripts {
    /// `install.sh`.
    pub sh: Option<InstallScript>,
    /// `install.ps1`.
    pub ps1: Option<InstallScript>,
}

/// A bundle whose manifest and every listed file passed verification.
#[derive(Debug, Clone)]
pub struct VerifiedBundle {
    /// The release version, equal to the server's.
    pub version: Version,
    /// The bundle dir.
    pub dir: PathBuf,
    /// Listed files by key.
    pub entries: BTreeMap<ArtifactKey, BundleEntry>,
    /// The listed install scripts.
    pub scripts: InstallScripts,
    /// The exact verified bytes of `woven-bundle.json`.
    pub manifest: Vec<u8>,
    /// The exact verified bytes of its signature.
    pub signature: Vec<u8>,
    /// Release notes link of the signed manifest, an https URL.
    pub notes_url: Option<String>,
    /// When it was verified.
    pub verified_at: Timestamp,
    /// The key that signed it; `None` only for a bundle loaded without a signature in tests.
    pub signer: Option<KeyId>,
    /// Admin-visible warnings, such as files the service account may be able to change.
    pub warnings: Vec<String>,
}

impl VerifiedBundle {
    /// The entry with key text `name`.
    pub fn entry_named(&self, name: &str) -> Option<&BundleEntry> {
        let key = ArtifactKey::parse(name).ok()?;
        self.entries.get(&key)
    }
}

/// What the server knows about its bundle.
#[derive(Debug, Clone)]
pub enum BundleStatus {
    /// Verification has not finished yet.
    Verifying,
    /// Verified; artifacts can be served.
    Verified(Arc<VerifiedBundle>),
    /// No bundle is installed at the location.
    Missing {
        /// Why, without file contents.
        reason: String,
    },
    /// The bundle failed verification; nothing is served.
    Invalid {
        /// Why, without file contents.
        reason: String,
    },
}

impl BundleStatus {
    /// `verifying`, `verified`, `missing` or `invalid`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Verifying => "verifying",
            Self::Verified(_) => "verified",
            Self::Missing { .. } => "missing",
            Self::Invalid { .. } => "invalid",
        }
    }

    /// The reason of a missing or invalid bundle.
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Missing { reason } | Self::Invalid { reason } => Some(reason),
            Self::Verifying | Self::Verified(_) => None,
        }
    }

    /// The verified bundle, if any.
    pub fn verified(&self) -> Option<&Arc<VerifiedBundle>> {
        match self {
            Self::Verified(bundle) => Some(bundle),
            _ => None,
        }
    }
}

/// Why a bundle file cannot be served.
#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    /// The bundle is not verified.
    #[error("the Woven bundle is not verified")]
    NotVerified,
    /// The bundle is of another version.
    #[error("the Woven bundle is not version {0}")]
    WrongVersion(Version),
    /// The key is not listed.
    #[error("the Woven bundle does not list {0}")]
    NotListed(String),
    /// The file changed after verification; the bundle is now invalid.
    #[error("a Woven bundle file changed after it was verified")]
    Changed,
    /// The file could not be read.
    #[error("cannot read the Woven bundle: {0}")]
    Io(String),
}

/// A verified bundle file, positioned at its start and re-hashed through this handle.
#[derive(Debug)]
pub struct BundleFile {
    file: File,
    /// File name inside the bundle dir.
    pub file_name: String,
    /// Size in bytes.
    pub size: u64,
}

impl BundleFile {
    /// The file as a response body; `slot` is held until the body is dropped.
    pub fn into_body(self, slot: OwnedSemaphorePermit) -> Body {
        let stream = ReaderStream::new(tokio::fs::File::from_std(self.file)).map(move |chunk| {
            let _held = &slot;
            chunk
        });
        Body::from_stream(stream)
    }
}

#[derive(Debug, Clone)]
struct Notices {
    db: Db,
    events: Arc<EventBus>,
}

#[derive(Debug)]
struct Current {
    status: BundleStatus,
    location: Option<BundleLocation>,
}

/// The server's Woven bundle: its status and verified access to its files.
#[derive(Debug)]
pub struct BundledWoven {
    boot_dir: Option<PathBuf>,
    expected: Version,
    current: RwLock<Current>,
    generation: AtomicU64,
    fallback_noticed: AtomicU64,
    downloads: Arc<Semaphore>,
    notices: OnceLock<Notices>,
}

impl BundledWoven {
    /// A bundle expected at version `expected`, in `boot_dir` when the boot config sets one.
    /// Its status is `verifying` until [`BundledWoven::load`] ran.
    pub fn new(boot_dir: Option<PathBuf>, expected: Version) -> Self {
        Self {
            boot_dir,
            expected,
            current: RwLock::new(Current {
                status: BundleStatus::Verifying,
                location: None,
            }),
            generation: AtomicU64::new(1),
            fallback_noticed: AtomicU64::new(0),
            downloads: Arc::new(Semaphore::new(MAX_INSTALL_DOWNLOADS)),
            notices: OnceLock::new(),
        }
    }

    /// The version the bundle must have: the server's own.
    pub fn expected_version(&self) -> &Version {
        &self.expected
    }

    /// The boot config dir, when set.
    pub fn boot_dir(&self) -> Option<&Path> {
        self.boot_dir.as_deref()
    }

    /// The current status.
    pub fn status(&self) -> BundleStatus {
        self.read().status.clone()
    }

    /// Where the bundle was looked for; `None` before the first load.
    pub fn location(&self) -> Option<BundleLocation> {
        self.read().location.clone()
    }

    /// The verified bundle, if any.
    pub fn verified(&self) -> Option<Arc<VerifiedBundle>> {
        self.read().status.verified().cloned()
    }

    /// Counter that changes whenever the status changes.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// The exact verified bytes of `woven-bundle.json` and its signature.
    pub fn manifest(&self) -> Option<(Vec<u8>, Vec<u8>)> {
        self.verified()
            .map(|bundle| (bundle.manifest.clone(), bundle.signature.clone()))
    }

    /// A slot for one installer download, when fewer than [`MAX_INSTALL_DOWNLOADS`] run.
    pub fn try_download_slot(&self) -> Option<OwnedSemaphorePermit> {
        Arc::clone(&self.downloads).try_acquire_owned().ok()
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, Current> {
        self.current.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn set(&self, status: BundleStatus, location: Option<BundleLocation>) {
        let mut current = self.current.write().unwrap_or_else(PoisonError::into_inner);
        current.status = status;
        if location.is_some() {
            current.location = location;
        }
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    /// Locate and verify the bundle for `install`, refusing signatures by `revoked` keys.
    /// Missing and invalid bundles are logged and reported to the holders of
    /// `system.update`.
    pub async fn load(&self, install: &Install, revoked: BTreeSet<KeyId>) -> BundleStatus {
        let location = BundleLocation::locate(self.boot_dir.as_deref(), install);
        let status = match location.dir.clone() {
            None => BundleStatus::Missing {
                reason: format!(
                    "this {} install has no bundle location and updates.woven_bundle_dir is not set",
                    location.install
                ),
            },
            Some(dir) => {
                let expected = self.expected.clone();
                tokio::task::spawn_blocking(move || verify_dir(&dir, &expected, &revoked))
                    .await
                    .unwrap_or_else(|error| BundleStatus::Invalid {
                        reason: format!("verification stopped: {error}"),
                    })
            }
        };
        self.set(status.clone(), Some(location));
        self.report(&status).await;
        status
    }

    /// Index the files of `dir` against `entries` without a signature check; integration tests
    /// use it because no new bundle may be signed for them.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn load_unsigned_for_tests(
        &self,
        dir: PathBuf,
        entries: Vec<(ArtifactKey, Artifact)>,
    ) -> BundleStatus {
        let version = self.expected.clone();
        let location = BundleLocation::locate(Some(&dir), &Install::Unmanaged);
        let status = tokio::task::spawn_blocking(move || {
            let spool = match open_dir(&dir) {
                Ok(spool) => spool,
                Err(status) => return status,
            };
            let manifest =
                read_small(&spool, MANIFEST_FILE, MAX_MANIFEST_BYTES).unwrap_or_default();
            let signature =
                read_small(&spool, SIGNATURE_FILE, MAX_SIGNATURE_BYTES).unwrap_or_default();
            let notes_url = serde_json::from_slice::<serde_json::Value>(&manifest)
                .ok()
                .and_then(|m| m.get("notes_url")?.as_str().map(str::to_owned))
                .filter(|url| url.starts_with("https://"));
            index(
                &spool,
                &dir,
                version,
                entries,
                Signed {
                    manifest,
                    signature,
                    notes_url,
                    signer: None,
                },
            )
        })
        .await
        .unwrap_or_else(|error| BundleStatus::Invalid {
            reason: error.to_string(),
        });
        self.set(status.clone(), Some(location));
        status
    }

    async fn report(&self, status: &BundleStatus) {
        let (title, body) = match status {
            BundleStatus::Verified(bundle) => {
                tracing::info!(version = %bundle.version, files = bundle.entries.len(), "woven bundle verified");
                for warning in &bundle.warnings {
                    tracing::warn!("woven bundle: {warning}");
                }
                return;
            }
            BundleStatus::Verifying => return,
            BundleStatus::Missing { reason } => {
                tracing::warn!(%reason, "no woven bundle");
                ("The Woven bundle is missing", reason.clone())
            }
            BundleStatus::Invalid { reason } => {
                tracing::error!(%reason, "the woven bundle failed verification");
                ("The Woven bundle failed verification", reason.clone())
            }
        };
        self.notify(
            title,
            &format!(
                "Hosts cannot update to the Woven version bundled with this server and the Add host dialog cannot offer it: {body}"
            ),
        )
        .await;
    }

    async fn notify(&self, title: &str, body: &str) {
        let Some(notices) = self.notices.get() else {
            return;
        };
        let notifier = Notifier::new(notices.db.clone(), Arc::clone(&notices.events));
        for user in update_holders(&notices.db).await {
            let note = NewNotification::new(user, NotificationLevel::Warning, title)
                .body(body)
                .link("/admin/updates");
            if let Err(error) = notifier.notify(note).await {
                tracing::warn!(%error, "cannot tell an admin about the woven bundle");
            }
        }
    }

    /// Tell the holders of `system.update` once per bundle status that hosts get the release
    /// fallback because of `reason`. Called from the update-target provider.
    pub fn note_fallback(self: &Arc<Self>, reason: &str) {
        let generation = self.generation();
        if self.fallback_noticed.swap(generation, Ordering::SeqCst) == generation {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (bundle, reason) = (Arc::clone(self), reason.to_owned());
        runtime.spawn(async move {
            bundle
                .notify(
                    "Woven updates use the release fallback",
                    &format!(
                        "The Woven bundled with this server cannot be used ({reason}), so hosts are offered the latest Woven release instead. It can be newer than this server."
                    ),
                )
                .await;
        });
    }

    /// Open the file listed under `key` in the verified bundle of `version`, re-hashed through
    /// the returned handle.
    pub async fn open(
        &self,
        version: &Version,
        key: &ArtifactKey,
    ) -> Result<BundleFile, OpenError> {
        let bundle = self.verified().ok_or(OpenError::NotVerified)?;
        if bundle.version.cmp_precedence(version).is_ne() {
            return Err(OpenError::WrongVersion(version.clone()));
        }
        let entry = bundle
            .entries
            .get(key)
            .cloned()
            .ok_or_else(|| OpenError::NotListed(key.to_string()))?;
        let dir = bundle.dir.clone();
        let opened = tokio::task::spawn_blocking(move || reopen(&dir, &entry))
            .await
            .map_err(|e| OpenError::Io(e.to_string()))?;
        match opened {
            Err(OpenError::Changed) => {
                tracing::error!(%key, "a woven bundle file changed after it was verified");
                self.set(
                    BundleStatus::Invalid {
                        reason: BUNDLE_CHANGED.to_owned(),
                    },
                    None,
                );
                self.report(&self.status()).await;
                Err(OpenError::Changed)
            }
            other => other,
        }
    }
}

/// Enabled accounts holding `system.update`.
pub(crate) async fn update_holders(db: &Db) -> Vec<String> {
    use gw_db::repo::updates::{SqlUpdateRepo, UpdateRepo};
    let ids = match SqlUpdateRepo::new(db.clone()).enabled_user_ids().await {
        Ok(ids) => ids,
        Err(error) => {
            tracing::warn!(%error, "cannot list the accounts to notify about the woven bundle");
            return Vec::new();
        }
    };
    let mut holders = Vec::new();
    for id in ids {
        match crate::rbac::principal::EffectiveGrants::load(db, &id).await {
            Ok(grants) if grants.has(Verb::SystemUpdate, None) => holders.push(id),
            Ok(_) => {}
            Err(error) => tracing::warn!(%error, "cannot load the grants of an account"),
        }
    }
    holders
}

/// Attach the bundle's notifications, install the source-aware update-target provider and
/// verify the bundle in the background. Readiness never waits for it.
pub fn start(state: &AppState) -> Option<JoinHandle<()>> {
    let woven = Arc::clone(state.woven.as_ref()?);
    let db = state.db.clone()?;
    let bundle = Arc::clone(woven.bundle());
    let _ = bundle.notices.set(Notices {
        db,
        events: Arc::clone(&state.events),
    });
    let paths = UpdatePaths::for_config(&state.config);
    let targets = Arc::new(super::update_source::SourceTargets::new(
        Arc::clone(&bundle),
        state.settings.clone(),
        paths.check_cache(),
        paths.status_file.clone(),
    ));
    woven.set_update_targets(Arc::clone(&targets) as Arc<dyn super::update_target::UpdateTargets>);
    // A demo has no signed bundle: show the one of the presented release and verify nothing.
    #[cfg(feature = "demo")]
    if let Some(release) = crate::demo::presented_release() {
        let location = BundleLocation::locate(None, &release.install);
        match release.bundle(location.dir.clone().unwrap_or_default()) {
            Ok(shown) => bundle.set(BundleStatus::Verified(Arc::new(shown)), Some(location)),
            Err(error) => tracing::warn!(%error, "cannot show a demo woven bundle"),
        }
        return None;
    }
    let shutdown = state.shutdown.clone();
    Some(tokio::spawn(async move {
        let (install, revoked) = {
            let paths = paths.clone();
            tokio::task::spawn_blocking(move || {
                let install = paths.detect_install();
                let status = helper_status::read_or_log(&paths.status_file);
                let revoked = helper_status::trust(status.as_ref())
                    .revoked_key_ids()
                    .clone();
                (install, revoked)
            })
            .await
            .unwrap_or((Install::Unmanaged, BTreeSet::new()))
        };
        bundle.load(&install, revoked).await;
        targets.refresh_loop(shutdown).await;
    }))
}

/// The policy for the bundle dir: the chain is opened without following links; files must be
/// owned by a system account or the dir's owner (a dev or boot config dir).
fn policy(dir_owner: FileOwner) -> SpoolPolicy {
    let trusted = crate::updates::trusted_owners();
    let mut files = trusted.clone();
    files.push(dir_owner.clone());
    SpoolPolicy {
        component_owner: dir_owner,
        system_owners: trusted,
        extra_file_owners: files,
        max_file_bytes: MAX_FILE_BYTES,
    }
}

#[cfg(unix)]
fn dir_owner(dir: &Path) -> io::Result<FileOwner> {
    use std::os::unix::fs::MetadataExt;
    Ok(FileOwner::from_uid(std::fs::symlink_metadata(dir)?.uid()))
}

#[cfg(windows)]
fn dir_owner(dir: &Path) -> io::Result<FileOwner> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    let handle = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir)?;
    fs_meta::owner(&handle)
}

#[cfg(not(any(unix, windows)))]
fn dir_owner(_dir: &Path) -> io::Result<FileOwner> {
    Err(io::Error::other("unsupported platform"))
}

/// Whether the service account may be able to change what `file` or `path` holds: not owned
/// by a system account, or writable by group or others.
fn may_be_writable(owner: &FileOwner, mode_bits: Option<u32>) -> bool {
    !crate::updates::trusted_owners().contains(owner) || mode_bits.is_some_and(|m| m & 0o022 != 0)
}

#[cfg(unix)]
#[allow(
    clippy::unnecessary_wraps,
    reason = "shares its signature with the variant for platforms without mode bits"
)]
fn mode_of(meta: &std::fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    Some(meta.permissions().mode())
}

#[cfg(not(unix))]
fn mode_of(_meta: &std::fs::Metadata) -> Option<u32> {
    None
}

fn open_dir(dir: &Path) -> Result<(SpoolDir, bool), BundleStatus> {
    let owner = match dir_owner(dir) {
        Ok(owner) => owner,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(BundleStatus::Missing {
                reason: format!("{} does not exist", dir.display()),
            });
        }
        Err(e) => {
            return Err(BundleStatus::Invalid {
                reason: format!("cannot open {}: {e}", dir.display()),
            });
        }
    };
    let writable = may_be_writable(
        &owner,
        std::fs::symlink_metadata(dir)
            .ok()
            .as_ref()
            .and_then(mode_of),
    );
    match SpoolDir::open(dir, &policy(owner)) {
        Ok(spool) => Ok((spool, writable)),
        Err(SpoolError::Missing(_)) => Err(BundleStatus::Missing {
            reason: format!("{} does not exist", dir.display()),
        }),
        Err(e) => Err(BundleStatus::Invalid {
            reason: e.to_string(),
        }),
    }
}

fn read_small(spool: &(SpoolDir, bool), name: &str, limit: usize) -> Result<Vec<u8>, String> {
    let file = spool
        .0
        .open_untrusted(name)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("{name} is missing"))?;
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read {name}: {e}"))?;
    if bytes.len() > limit {
        return Err(format!("{name} is larger than allowed"));
    }
    Ok(bytes)
}

fn verify_dir(dir: &Path, expected: &Version, revoked: &BTreeSet<KeyId>) -> BundleStatus {
    let spool = match open_dir(dir) {
        Ok(spool) => spool,
        Err(status) => return status,
    };
    let manifest = match spool.0.open_untrusted(MANIFEST_FILE) {
        Ok(None) => {
            return BundleStatus::Missing {
                reason: format!("{} has no {MANIFEST_FILE}", dir.display()),
            };
        }
        Ok(Some(_)) => match read_small(&spool, MANIFEST_FILE, MAX_MANIFEST_BYTES) {
            Ok(bytes) => bytes,
            Err(reason) => return BundleStatus::Invalid { reason },
        },
        Err(e) => {
            return BundleStatus::Invalid {
                reason: e.to_string(),
            };
        }
    };
    let signature = match read_small(&spool, SIGNATURE_FILE, MAX_SIGNATURE_BYTES) {
        Ok(bytes) => bytes,
        Err(reason) => return BundleStatus::Invalid { reason },
    };
    let verified = match gw_update::verify_bundle(&manifest, &signature, expected, revoked) {
        Ok(verified) => verified,
        Err(error) => {
            return BundleStatus::Invalid {
                reason: format!("{MANIFEST_FILE} is refused: {error}"),
            };
        }
    };
    let signer = verified.signer();
    let notes_url = verified.get().notes_url().map(str::to_owned);
    let entries = verified
        .get()
        .entries()
        .map(|(key, artifact)| (*key, artifact.clone()))
        .collect();
    index(
        &spool,
        dir,
        expected.clone(),
        entries,
        Signed {
            manifest,
            signature,
            notes_url,
            signer: Some(signer),
        },
    )
}

/// A file name the bundle may list: a plain name of at most [`MAX_NAME_LEN`] characters of
/// `[A-Za-z0-9._+-]`, without separators, `..` or a drive prefix.
pub fn is_bundle_file_name(name: &str) -> bool {
    name.len() <= MAX_NAME_LEN && is_plain_name(name) && !name.contains("..")
}

/// The manifest bytes of a bundle with what was read from them.
struct Signed {
    manifest: Vec<u8>,
    signature: Vec<u8>,
    notes_url: Option<String>,
    signer: Option<KeyId>,
}

fn index(
    spool: &(SpoolDir, bool),
    dir: &Path,
    version: Version,
    listed: Vec<(ArtifactKey, Artifact)>,
    signed: Signed,
) -> BundleStatus {
    let Signed {
        manifest,
        signature,
        notes_url,
        signer,
    } = signed;
    let invalid = |reason: String| BundleStatus::Invalid { reason };
    let mut warnings = Vec::new();
    let mut flagged = spool.1;
    let mut entries = BTreeMap::new();
    let mut scripts = InstallScripts::default();
    for (key, artifact) in listed {
        if let ArtifactKey::Package { component, .. } = key
            && component == gw_update::Component::Server
        {
            return invalid(format!("{key} is not allowed in the bundle"));
        }
        let name = artifact.url();
        if !is_bundle_file_name(name) || name == MANIFEST_FILE || name == SIGNATURE_FILE {
            return invalid(format!("{key} has an invalid file name"));
        }
        let entry = BundleEntry {
            key,
            file_name: name.to_owned(),
            sha256: artifact.sha256().to_owned(),
            size: artifact.size(),
        };
        let file = match check_file(&spool.0, &entry) {
            Ok((file, writable)) => {
                flagged |= writable;
                file
            }
            Err(reason) => return invalid(format!("{key}: {reason}")),
        };
        let slot = match key {
            ArtifactKey::InstallSh => Some(&mut scripts.sh),
            ArtifactKey::InstallPs1 => Some(&mut scripts.ps1),
            ArtifactKey::Package { .. } | ArtifactKey::Verifier(_) => None,
        };
        if let Some(slot) = slot {
            match read_script(file, &entry) {
                Ok(script) => *slot = Some(script),
                Err(reason) => return invalid(format!("{key}: {reason}")),
            }
        }
        entries.insert(key, entry);
    }
    if flagged {
        warnings.push(format!(
            "{} or a file in it may be writable by the service account; files are still checked against the signed manifest",
            dir.display()
        ));
    }
    BundleStatus::Verified(Arc::new(VerifiedBundle {
        version,
        dir: dir.to_path_buf(),
        entries,
        scripts,
        manifest,
        signature,
        notes_url,
        verified_at: Timestamp::now(),
        signer,
        warnings,
    }))
}

/// Open `entry` without following links and check its size and hash; the handle is returned
/// at offset 0 with whether the file may be writable by the service account.
fn check_file(spool: &SpoolDir, entry: &BundleEntry) -> Result<(File, bool), String> {
    let mut file = spool
        .open_untrusted(&entry.file_name)
        .map_err(|e| match e {
            SpoolError::Untrusted { reason, .. } => format!("the file is {reason}"),
            other => other.to_string(),
        })?
        .ok_or_else(|| "the file is missing".to_owned())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if meta.len() != entry.size {
        return Err("the size does not match the manifest".to_owned());
    }
    let digest = digest_reader(&mut file, HashAlgorithm::Sha256).map_err(|e| e.to_string())?;
    if digest.to_hex() != entry.sha256 {
        return Err("the SHA-256 does not match the manifest".to_owned());
    }
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let owner = fs_meta::owner(&file).map_err(|e| e.to_string())?;
    let writable = may_be_writable(&owner, mode_of(&meta));
    Ok((file, writable))
}

/// Read an install script into memory and check the hash of the bytes that were read, so what
/// is served later does not depend on the file staying as it was.
fn read_script(file: File, entry: &BundleEntry) -> Result<InstallScript, String> {
    if entry.size > MAX_SCRIPT_BYTES {
        return Err("the script is larger than allowed".to_owned());
    }
    let mut bytes = Vec::new();
    file.take(entry.size + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let digest =
        digest_reader(bytes.as_slice(), HashAlgorithm::Sha256).map_err(|e| e.to_string())?;
    if digest.to_hex() != entry.sha256 {
        return Err("the file changed while it was read".to_owned());
    }
    Ok(InstallScript {
        sha256: entry.sha256.clone(),
        bytes: bytes.into(),
    })
}

fn reopen(dir: &Path, entry: &BundleEntry) -> Result<BundleFile, OpenError> {
    let spool = open_dir(dir).map_err(|_| OpenError::Changed)?;
    let (file, _) = check_file(&spool.0, entry).map_err(|_| OpenError::Changed)?;
    Ok(BundleFile {
        file,
        file_name: entry.file_name.clone(),
        size: entry.size,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINUX: &str = "x86_64-unknown-linux-musl";

    fn sha(bytes: &[u8]) -> String {
        digest_reader(bytes, HashAlgorithm::Sha256)
            .unwrap()
            .to_hex()
    }

    fn key(text: &str) -> ArtifactKey {
        ArtifactKey::parse(text).unwrap()
    }

    fn entry(dir: &Path, key_text: &str, name: &str, bytes: &[u8]) -> (ArtifactKey, Artifact) {
        std::fs::write(dir.join(name), bytes).unwrap();
        (
            key(key_text),
            Artifact::new(
                gw_update::Scope::WovenBundle,
                key_text,
                name,
                &sha(bytes),
                bytes.len() as u64,
            )
            .unwrap(),
        )
    }

    fn bundle_dir() -> (tempfile::TempDir, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join(DIR_NAME);
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join(MANIFEST_FILE), b"{}").unwrap();
        std::fs::write(dir.join(SIGNATURE_FILE), b"sig").unwrap();
        (root, dir)
    }

    fn full_set(dir: &Path) -> Vec<(ArtifactKey, Artifact)> {
        let mut set = vec![
            entry(
                dir,
                &format!("woven-tarball-{LINUX}"),
                "gw-woven.tar.gz",
                b"tarball",
            ),
            entry(dir, "install-sh", "install.sh", b"#!/bin/sh\n"),
            entry(dir, "install-ps1", "install.ps1", b"param()\n"),
        ];
        for target in [
            LINUX,
            "aarch64-unknown-linux-musl",
            "x86_64-pc-windows-msvc",
            "aarch64-pc-windows-msvc",
        ] {
            set.push(entry(
                dir,
                &format!("verifier-{target}"),
                &format!("gw-verify-{target}"),
                target.as_bytes(),
            ));
        }
        set
    }

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[tokio::test]
    async fn a_complete_bundle_lists_every_entry_and_serves_the_bytes() {
        let (_root, dir) = bundle_dir();
        let bundle = BundledWoven::new(None, v("1.3.0"));
        let status = bundle
            .load_unsigned_for_tests(dir.clone(), full_set(&dir))
            .await;
        let verified = status.verified().expect("verified").clone();
        assert_eq!(verified.entries.len(), 7);
        for name in [
            "install-sh",
            "install-ps1",
            "verifier-x86_64-unknown-linux-musl",
            "verifier-aarch64-unknown-linux-musl",
            "verifier-x86_64-pc-windows-msvc",
            "verifier-aarch64-pc-windows-msvc",
        ] {
            assert!(verified.entry_named(name).is_some(), "{name}");
        }
        for (script, name, bytes) in [
            (&verified.scripts.sh, "install-sh", &b"#!/bin/sh\n"[..]),
            (&verified.scripts.ps1, "install-ps1", &b"param()\n"[..]),
        ] {
            let script = script.as_ref().unwrap();
            assert_eq!(script.bytes, bytes, "{name}");
            assert_eq!(script.sha256, sha(bytes), "{name}");
            assert_eq!(script.sha256, verified.entry_named(name).unwrap().sha256);
        }
        let mut opened = bundle.open(&v("1.3.0"), &key("install-sh")).await.unwrap();
        let mut bytes = Vec::new();
        opened.file.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"#!/bin/sh\n");
        assert!(matches!(
            bundle.open(&v("1.2.0"), &key("install-sh")).await,
            Err(OpenError::WrongVersion(_))
        ));
        assert!(matches!(
            bundle
                .open(&v("1.3.0"), &key("woven-zip-x86_64-pc-windows-msvc"))
                .await,
            Err(OpenError::NotListed(_))
        ));
    }

    #[tokio::test]
    async fn a_changed_byte_or_size_makes_the_bundle_invalid() {
        let (_root, dir) = bundle_dir();
        let mut set = full_set(&dir);
        std::fs::write(dir.join("install.sh"), b"#!/bin/sh\nX").unwrap();
        let bundle = BundledWoven::new(None, v("1.3.0"));
        let status = bundle
            .load_unsigned_for_tests(dir.clone(), set.clone())
            .await;
        assert!(
            matches!(&status, BundleStatus::Invalid { reason } if reason.contains("size")),
            "{status:?}"
        );
        std::fs::write(dir.join("install.sh"), b"#!/bin/sh\r").unwrap();
        let status = bundle
            .load_unsigned_for_tests(dir.clone(), set.clone())
            .await;
        assert!(
            matches!(&status, BundleStatus::Invalid { reason } if reason.contains("SHA-256")),
            "{status:?}"
        );
        set.retain(|(k, _)| *k != key("install-sh"));
        assert!(
            bundle
                .load_unsigned_for_tests(dir.clone(), set)
                .await
                .verified()
                .is_some()
        );
        assert!(matches!(
            bundle.open(&v("1.3.0"), &key("install-sh")).await,
            Err(OpenError::NotListed(_))
        ));
    }

    #[tokio::test]
    async fn an_oversized_install_script_makes_the_bundle_invalid() {
        let (_root, dir) = bundle_dir();
        let largest = usize::try_from(MAX_SCRIPT_BYTES).unwrap();
        for (size, accepted) in [(largest, true), (largest + 1, false)] {
            let set = vec![entry(&dir, "install-sh", "install.sh", &vec![b'#'; size])];
            let status = BundledWoven::new(None, v("1.3.0"))
                .load_unsigned_for_tests(dir.clone(), set)
                .await;
            assert_eq!(status.verified().is_some(), accepted, "{size}: {status:?}");
        }
    }

    #[tokio::test]
    async fn names_with_separators_or_dots_are_refused() {
        for bad in ["a/b", "a\\b", "..", "../x", "c:x", "x..y", ".hidden"] {
            assert!(!is_bundle_file_name(bad), "{bad}");
            let (_root, dir) = bundle_dir();
            let listed = vec![(
                key("install-sh"),
                // Artifact::new refuses most of these already; build the entry around it.
                match Artifact::new(
                    gw_update::Scope::WovenBundle,
                    "install-sh",
                    bad,
                    &sha(b"x"),
                    1,
                ) {
                    Ok(artifact) => artifact,
                    Err(_) => continue,
                },
            )];
            let status = BundledWoven::new(None, v("1.3.0"))
                .load_unsigned_for_tests(dir, listed)
                .await;
            assert!(matches!(status, BundleStatus::Invalid { .. }), "{bad}");
        }
        assert!(is_bundle_file_name("gameweaver-woven_1.3.0+b1_amd64.deb"));
        assert!(!is_bundle_file_name(&"a".repeat(129)));
    }

    #[tokio::test]
    async fn a_file_replaced_after_start_up_fails_with_bundle_changed() {
        let (_root, dir) = bundle_dir();
        let bundle = BundledWoven::new(None, v("1.3.0"));
        assert!(
            bundle
                .load_unsigned_for_tests(dir.clone(), full_set(&dir))
                .await
                .verified()
                .is_some()
        );
        std::fs::write(dir.join("install.sh"), b"#!/bin/sh\r").unwrap();
        assert!(matches!(
            bundle.open(&v("1.3.0"), &key("install-sh")).await,
            Err(OpenError::Changed)
        ));
        assert!(
            matches!(bundle.status(), BundleStatus::Invalid { reason } if reason == BUNDLE_CHANGED)
        );
        assert!(matches!(
            bundle.open(&v("1.3.0"), &key("install-ps1")).await,
            Err(OpenError::NotVerified)
        ));
    }

    #[tokio::test]
    async fn a_missing_dir_or_manifest_is_missing() {
        let root = tempfile::tempdir().unwrap();
        let none = verify_dir(&root.path().join("absent"), &v("1.3.0"), &BTreeSet::new());
        assert!(matches!(none, BundleStatus::Missing { .. }), "{none:?}");
        let empty = verify_dir(root.path(), &v("1.3.0"), &BTreeSet::new());
        assert!(matches!(empty, BundleStatus::Missing { .. }), "{empty:?}");
        let bundle = BundledWoven::new(None, v("1.3.0"));
        let status = bundle.load(&Install::Unmanaged, BTreeSet::new()).await;
        assert!(matches!(status, BundleStatus::Missing { .. }), "{status:?}");
        assert_eq!(
            bundle.location().map(|l| l.source),
            Some(LocationSource::None)
        );
    }

    #[test]
    fn each_install_kind_has_its_location() {
        use gw_update::InstallKind;
        let tarball = BundleLocation::locate(None, &Install::Managed(InstallKind::Tarball));
        assert_eq!(
            tarball.dir.as_deref(),
            Some(Path::new("/opt/gameweaver/share/woven-bundle"))
        );
        for install in [
            Install::Docker,
            Install::Managed(InstallKind::Deb),
            Install::Managed(InstallKind::Rpm),
        ] {
            assert_eq!(
                BundleLocation::locate(None, &install).dir.as_deref(),
                Some(Path::new("/usr/share/gameweaver/woven-bundle"))
            );
        }
        assert_eq!(
            BundleLocation::locate(None, &Install::Unmanaged).source,
            LocationSource::None
        );
        let boot = BundleLocation::locate(
            Some(Path::new("/srv/bundle")),
            &Install::Managed(InstallKind::Tarball),
        );
        assert_eq!(boot.source, LocationSource::BootConfig);
        assert_eq!(boot.dir.as_deref(), Some(Path::new("/srv/bundle")));
        #[cfg(windows)]
        assert!(
            BundleLocation::locate(None, &Install::Managed(InstallKind::Zip))
                .dir
                .unwrap()
                .ends_with(r"Gameweaver\Server\woven-bundle")
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn links_in_place_of_a_file_or_the_dir_are_refused() {
        let (root, dir) = bundle_dir();
        let set = full_set(&dir);
        std::fs::rename(dir.join("install.sh"), root.path().join("real.sh")).unwrap();
        std::os::unix::fs::symlink(root.path().join("real.sh"), dir.join("install.sh")).unwrap();
        let status = BundledWoven::new(None, v("1.3.0"))
            .load_unsigned_for_tests(dir.clone(), set.clone())
            .await;
        assert!(matches!(status, BundleStatus::Invalid { .. }), "{status:?}");

        let link = root.path().join("linked-bundle");
        std::fs::remove_file(dir.join("install.sh")).unwrap();
        std::fs::rename(root.path().join("real.sh"), dir.join("install.sh")).unwrap();
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        let status = BundledWoven::new(None, v("1.3.0"))
            .load_unsigned_for_tests(link, set)
            .await;
        assert!(matches!(status, BundleStatus::Invalid { .. }), "{status:?}");
    }

    #[cfg(windows)]
    fn junction(link: &Path, target: &Path) {
        let status = std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(link)
            .arg(target)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "mklink /J failed");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn junctions_in_place_of_a_file_or_the_dir_are_refused() {
        let (root, dir) = bundle_dir();
        let set = full_set(&dir);
        let elsewhere = root.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::remove_file(dir.join("install.sh")).unwrap();
        junction(&dir.join("install.sh"), &elsewhere);
        let status = BundledWoven::new(None, v("1.3.0"))
            .load_unsigned_for_tests(dir.clone(), set.clone())
            .await;
        assert!(matches!(status, BundleStatus::Invalid { .. }), "{status:?}");

        std::fs::remove_dir(dir.join("install.sh")).unwrap();
        std::fs::write(dir.join("install.sh"), b"#!/bin/sh\n").unwrap();
        let link = root.path().join("linked-bundle");
        junction(&link, &dir);
        let status = BundledWoven::new(None, v("1.3.0"))
            .load_unsigned_for_tests(link, set)
            .await;
        assert!(matches!(status, BundleStatus::Invalid { .. }), "{status:?}");
    }
}
