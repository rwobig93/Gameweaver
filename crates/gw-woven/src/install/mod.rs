//! Installing and updating manual (non-Steam) game servers.
//!
//! The pieces, in the order a manual install uses them:
//!
//! - [`requirements`] checks what the host must provide (an accepted licence, a new enough
//!   Java) before anything is downloaded
//! - [`download`] streams the artifact into a staging directory only Woven can write, with
//!   resume and a size cap, from the server's file store or an allowlisted vendor host
//! - [`manual`] verifies the hash, places the artifact and keeps the previous files for a
//!   rollback
//! - [`discovery`] starts the server once so the game writes its default files, then stops it
//!
//! Every file operation goes through `gw_common` (`Confined`, `atomic`, `hash`, `archive`).
//! The artifact is never executed from staging.

pub mod discovery;
pub mod download;
pub mod manual;
pub mod requirements;
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use futures_util::future::BoxFuture;
use gw_common::archive::ArchiveError;
use gw_common::hash::{Digest, HashAlgorithm};
use gw_common::paths::{FsError, validate_relative};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::exec::CommandError;
use crate::runtime::isolation::{IsolationConfig, IsolationError};
use crate::state::StateError;

pub use discovery::Discovery;
pub use download::{ByteSource, Downloader, NetSources, SourceFactory};
pub use manual::{ManualInstalled, ManualInstaller};
pub use requirements::{CommandJavaProbe, JavaProbe};

/// Directory inside a server directory that Woven keeps for itself: staging trees, the
/// previous files of an update, and the shim's console log. Archives cannot write there.
pub const RESERVED_DIR: &str = ".gameweaver";

/// Seconds the first-run discovery waits when the plan does not say.
pub const DEFAULT_DISCOVERY_SECS: u32 = 20;

/// Longest discovery delay a plan may ask for.
pub const MAX_DISCOVERY_SECS: u32 = 600;

/// Largest artifact a plan may allow, in bytes.
pub const MAX_ARTIFACT_BYTES: u64 = 64 * 1024 * 1024 * 1024;

/// Digest algorithm of an artifact hash.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HashKind {
    /// SHA-256; the only algorithm for files from the server.
    #[default]
    Sha256,
    /// SHA-1, for vendors that publish nothing stronger.
    Sha1,
}

impl HashKind {
    /// The `gw-common` algorithm.
    pub const fn algorithm(self) -> HashAlgorithm {
        match self {
            Self::Sha256 => HashAlgorithm::Sha256,
            Self::Sha1 => HashAlgorithm::Sha1,
        }
    }
}

/// Where the artifact comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ArtifactSource {
    /// A file uploaded to the server (`GET /woven/v1/files/{file_id}` over mTLS).
    ServerFile {
        /// The file.
        file_id: Uuid,
    },
    /// A direct vendor download. The URL must be `https` and its host (and the host of every
    /// redirect) must be in `allowed_hosts`.
    Vendor {
        /// The download URL.
        url: String,
        /// Hosts the download may touch, from the game's `allowed_download_hosts`.
        allowed_hosts: Vec<String>,
    },
}

/// The artifact and the hash it must have.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Artifact {
    /// Where to get it.
    pub source: ArtifactSource,
    /// Algorithm of `hash`.
    #[serde(default)]
    pub hash_kind: HashKind,
    /// Expected digest, hex.
    pub hash: String,
    /// Largest download accepted, in bytes.
    pub max_bytes: u64,
}

/// How the verified artifact becomes server files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Layout {
    /// A single file (a server jar), placed at `path` relative to the server directory.
    Binary {
        /// Target path.
        path: String,
    },
    /// A zip, tar or tar.gz archive extracted into the server directory.
    Archive {
        /// Leading path components dropped from every entry.
        #[serde(default)]
        strip_components: usize,
        /// Cap on the extracted size in bytes; defaults to ten times the download cap.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_extracted_bytes: Option<u64>,
    },
}

/// A recorded acceptance of a game's licence terms.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Acceptance {
    /// Who accepted (account name or id).
    pub by: String,
    /// When, as the server recorded it.
    pub at: String,
}

/// First-run discovery settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoverySpec {
    /// Run the discovery.
    #[serde(default)]
    pub enabled: bool,
    /// Seconds to wait for readiness before stopping the server; the profile's value.
    #[serde(default = "default_delay")]
    pub delay_secs: u32,
    /// Stop the server when discovery is done.
    #[serde(default = "default_true")]
    pub stop_after: bool,
}

const fn default_delay() -> u32 {
    DEFAULT_DISCOVERY_SECS
}

const fn default_true() -> bool {
    true
}

/// Everything a manual install or update needs besides the game definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManualPlan {
    /// The server.
    pub server_id: Uuid,
    /// Game id, kept in the local server record.
    pub game_id: String,
    /// The version being installed; reported as the build version.
    pub version: String,
    /// What to download.
    pub artifact: Artifact,
    /// How to place it.
    pub layout: Layout,
    /// The game has a licence the user must accept (an EULA) before the install.
    #[serde(default)]
    pub requires_acceptance: bool,
    /// The recorded acceptance, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptance: Option<Acceptance>,
    /// First-run discovery; usually set for the first install only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovery: Option<DiscoverySpec>,
    /// Stop the server through the runtime when it runs. Without it a running server refuses
    /// the install.
    #[serde(default)]
    pub stop_first: bool,
}

impl ManualPlan {
    /// Checks every field a hostile or broken plan could abuse.
    pub fn validate(&self) -> Result<(), InstallError> {
        let bad = |message: &str| Err(InstallError::InvalidPlan(message.to_owned()));
        let text_ok = |value: &str| {
            !value.is_empty() && value.len() <= 128 && !value.chars().any(char::is_control)
        };
        if !text_ok(&self.game_id) {
            return bad("game_id is empty, too long or has control characters");
        }
        if !text_ok(&self.version) {
            return bad("version is empty, too long or has control characters");
        }
        if self.artifact.max_bytes == 0 || self.artifact.max_bytes > MAX_ARTIFACT_BYTES {
            return bad("artifact.max_bytes is out of range");
        }
        if matches!(self.artifact.source, ArtifactSource::ServerFile { .. })
            && self.artifact.hash_kind != HashKind::Sha256
        {
            return bad("files from the server are verified with SHA-256");
        }
        if Digest::from_hex(self.artifact.hash_kind.algorithm(), &self.artifact.hash).is_err() {
            return bad("artifact.hash is not a hex digest of the stated algorithm");
        }
        match &self.layout {
            Layout::Binary { path } => {
                let path = validate_relative(path)
                    .map_err(|e| InstallError::InvalidPlan(format!("layout.path: {e}")))?;
                if is_reserved(&path) {
                    return bad("layout.path is inside Woven's reserved directory");
                }
            }
            Layout::Archive {
                max_extracted_bytes,
                ..
            } => {
                if max_extracted_bytes.is_some_and(|max| max == 0) {
                    return bad("layout.max_extracted_bytes is zero");
                }
            }
        }
        if let Some(acceptance) = &self.acceptance
            && (!text_ok(&acceptance.by) || !text_ok(&acceptance.at))
        {
            return bad("acceptance has an empty, too long or malformed field");
        }
        if let Some(discovery) = &self.discovery
            && (discovery.delay_secs == 0 || discovery.delay_secs > MAX_DISCOVERY_SECS)
        {
            return bad("discovery.delay_secs is out of range");
        }
        Ok(())
    }
}

/// Whether `path` (already validated) is [`RESERVED_DIR`] or inside it.
pub(crate) fn is_reserved(path: &str) -> bool {
    path.split('/')
        .next()
        .is_some_and(|first| first.eq_ignore_ascii_case(RESERVED_DIR))
}

/// Why an install or update failed. Every variant has a stable [`code`](Self::code).
#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    /// The plan breaks a rule.
    #[error("invalid install plan: {0}")]
    InvalidPlan(String),
    /// The game's licence terms were not accepted.
    #[error("the game requires its licence terms to be accepted before it is installed")]
    AcceptanceRequired,
    /// The game needs Java and none is configured.
    #[error("the game needs Java {required} or newer but no Java is configured ({detail})")]
    JavaMissing {
        /// Lowest major version the game runs on.
        required: u16,
        /// What to fix.
        detail: String,
    },
    /// The configured Java is older than the game needs.
    #[error("the game needs Java {required} or newer but the configured Java is version {found}")]
    JavaTooOld {
        /// Lowest major version the game runs on.
        required: u16,
        /// Major version found.
        found: u16,
    },
    /// The configured Java did not report a version.
    #[error("cannot read the configured Java version: {0}")]
    JavaUnreadable(String),
    /// The server runs and the command did not ask to stop it.
    #[error("the server is running; stop it before installing")]
    ServerRunning,
    /// The URL or a redirect hop is outside what the plan allows.
    #[error("download refused: {0}")]
    HostNotAllowed(String),
    /// The download failed after every attempt.
    #[error("download failed: {0}")]
    Download(String),
    /// The download is larger than the plan allows.
    #[error("the download is larger than {0} bytes")]
    TooLarge(u64),
    /// The artifact does not have the expected hash.
    #[error("the downloaded file does not match its expected hash")]
    HashMismatch,
    /// Extraction failed.
    #[error(transparent)]
    Archive(#[from] ArchiveError),
    /// A confined file operation failed.
    #[error(transparent)]
    Fs(#[from] FsError),
    /// The artifact is not a zip, tar or tar.gz archive.
    #[error("the file is not a zip, tar or tar.gz archive")]
    NotAnArchive,
    /// An archive entry would land in Woven's reserved directory.
    #[error("the archive writes to the reserved `{RESERVED_DIR}` directory")]
    ReservedPath,
    /// The archive holds nothing.
    #[error("the archive is empty")]
    EmptyArchive,
    /// There are no previous files to restore.
    #[error("there are no previous files to restore")]
    NoPrevious,
    /// The server runtime refused.
    #[error("{0}")]
    Runtime(String),
    /// Woven's state failed.
    #[error(transparent)]
    State(#[from] StateError),
    /// The server directory could not be prepared.
    #[error(transparent)]
    Isolation(#[from] IsolationError),
    /// Local I/O outside the confined tree failed.
    #[error("local I/O failed: {0}")]
    Io(#[from] std::io::Error),
    /// The command was cancelled.
    #[error("the command was cancelled")]
    Cancelled,
    /// A background task ended without an outcome.
    #[error("an install task ended without an outcome")]
    Task,
}

impl InstallError {
    /// Stable machine-readable code for the command result.
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidPlan(_) => "invalid_plan",
            Self::AcceptanceRequired => "acceptance_required",
            Self::JavaMissing { .. } => "java_missing",
            Self::JavaTooOld { .. } => "java_too_old",
            Self::JavaUnreadable(_) => "java_unreadable",
            Self::ServerRunning => "server_running",
            Self::HostNotAllowed(_) => "download_not_allowed",
            Self::Download(_) => "download_failed",
            Self::TooLarge(_) => "download_too_large",
            Self::HashMismatch => "hash_mismatch",
            Self::Archive(e) => e.code(),
            Self::Fs(e) => e.code(),
            Self::NotAnArchive => "archive_format",
            Self::ReservedPath => "archive_reserved_path",
            Self::EmptyArchive => "archive_empty",
            Self::NoPrevious => "no_previous",
            Self::Runtime(_) => crate::exec::codes::RUNTIME_FAILED,
            Self::State(_) => crate::exec::codes::STATE_ERROR,
            Self::Isolation(_) => "isolation_failed",
            Self::Io(_) => "io",
            Self::Cancelled => crate::exec::codes::CANCELLED,
            Self::Task => crate::exec::codes::WOVEN_TASK_CRASHED,
        }
    }
}

impl From<InstallError> for CommandError {
    fn from(error: InstallError) -> Self {
        if matches!(error, InstallError::Cancelled) {
            return Self::cancelled();
        }
        Self::new(error.code(), error.to_string())
    }
}

/// Where progress goes and whether the command was cancelled.
pub trait ProgressSink: Send + Sync {
    /// Report a phase (`downloading`, `verifying`, `extracting`, `discovery`).
    fn report<'a>(
        &'a self,
        phase: &'a str,
        percent: Option<u8>,
        message: &'a str,
    ) -> BoxFuture<'a, ()>;

    /// Whether the command was asked to stop.
    fn is_cancelled(&self) -> bool;
}

/// A sink that drops everything.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoProgress;

impl ProgressSink for NoProgress {
    fn report<'a>(&'a self, _: &'a str, _: Option<u8>, _: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(std::future::ready(()))
    }

    fn is_cancelled(&self) -> bool {
        false
    }
}

/// The host side of an install: where server directories come from and who owns the files.
pub trait InstallEnv: Send + Sync + 'static {
    /// Create the directory of a new server and return its path.
    fn prepare_server_dir(&self, server_id: Uuid) -> Result<PathBuf, InstallError>;

    /// Give the account the game runs as access to what was just placed in `server_dir`.
    fn hand_back(&self, server_dir: &Path) -> Result<(), InstallError>;
}

/// The [`InstallEnv`] of a real host: the isolation policy decides ownership.
#[derive(Debug, Clone)]
pub struct IsolatedEnv {
    config: IsolationConfig,
}

impl IsolatedEnv {
    /// An environment over `config`.
    pub fn new(config: IsolationConfig) -> Self {
        Self { config }
    }
}

impl InstallEnv for IsolatedEnv {
    fn prepare_server_dir(&self, server_id: Uuid) -> Result<PathBuf, InstallError> {
        Ok(crate::runtime::isolation::prepare_server_dir(
            &self.config,
            server_id,
        )?)
    }

    fn hand_back(&self, server_dir: &Path) -> Result<(), InstallError> {
        let report = crate::runtime::isolation::repair_permissions(&self.config, server_dir)?;
        for failure in &report.failed {
            tracing::warn!(%failure, "cannot hand an installed file to the game account");
        }
        Ok(())
    }
}
