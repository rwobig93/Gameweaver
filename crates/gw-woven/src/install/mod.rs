//! Installing and updating manual (non-Steam) game servers.
//!
//! The pieces, in the order a manual install uses them:
//!
//! - [`requirements`] checks what the host must provide (an accepted license, a new enough
//!   Java, .NET) before anything is downloaded
//! - [`download`] streams the artifact into a staging directory only Woven can write, with
//!   resume and a size cap, from the server's file store or an allowlisted vendor host
//! - [`manual`] verifies the hash and places the artifact
//! - `merge` replaces the files of the last version one by one and keeps them for a rollback
//! - [`discovery`] starts the server once so the game writes its default files, then stops it
//!
//! Every file operation goes through `gw_common` (`Confined`, `atomic`, `hash`, `archive`).
//! The artifact is never executed from staging.

pub mod discovery;
pub mod download;
pub mod manual;
mod merge;
pub mod requirements;
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use futures_util::future::BoxFuture;
use gw_common::archive::ArchiveError;
use gw_common::hash::{Digest, HashAlgorithm};
use gw_common::paths::{FsError, validate_relative};
use gw_protocol::limits::Validate;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::exec::CommandError;
use crate::runtime::isolation::{IsolationConfig, IsolationError};
use crate::state::StateError;

pub use discovery::Discovery;
pub use download::{ByteSource, Downloader, NetSources, SourceFactory};
pub use manual::{ManualInstalled, ManualInstaller};
pub use requirements::{CommandJavaProbe, JavaProbe};

pub use gw_protocol::install::{
    Acceptance, Artifact, ArtifactSource, DEFAULT_DISCOVERY_SECS, DiscoverySpec, HashKind, Layout,
    MAX_ARTIFACT_BYTES, MAX_DISCOVERY_SECS, RESERVED_DIR,
};

/// The `gw-common` algorithm of a plan's hash kind.
pub const fn hash_algorithm(kind: HashKind) -> HashAlgorithm {
    match kind {
        HashKind::Sha256 => HashAlgorithm::Sha256,
        HashKind::Sha1 => HashAlgorithm::Sha1,
    }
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
    /// The game has a license the user must accept (an EULA) before the install.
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
        if Digest::from_hex(hash_algorithm(self.artifact.hash_kind), &self.artifact.hash).is_err() {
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
        // The wire rules on top: vendor URL and hosts, archive layout bounds.
        self.artifact
            .validate()
            .and_then(|()| self.layout.validate())
            .map_err(|e| InstallError::InvalidPlan(e.to_string()))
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
    /// The game's license terms were not accepted.
    #[error("the game requires its license terms to be accepted before it is installed")]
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
    /// The game runs on .NET and the configured `dotnet` does not exist.
    #[error(
        "the game needs .NET; install its runtime or set `dotnet` under [runtime.interpreters] in woven.toml"
    )]
    DotnetMissing,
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
    /// The artifact is not a zip, tar, tar.gz or tar.xz archive.
    #[error("the file is not a zip, tar, tar.gz or tar.xz archive")]
    NotAnArchive,
    /// An archive entry would land in Woven's reserved directory.
    #[error("the archive writes to the reserved `{RESERVED_DIR}` directory")]
    ReservedPath,
    /// The archive holds nothing.
    #[error("the archive is empty")]
    EmptyArchive,
    /// The archive has no folder where the definition says the server files are.
    #[error("the archive has no folder {0}, where the game definition expects the server files")]
    ArchiveFolder(String),
    /// A file or folder of the server has the name of a folder or file of the other version and
    /// cannot make room without a loss.
    #[error(
        "{0} is in the way of a file or folder with the same name; move or rename it, then try again"
    )]
    PathConflict(String),
    /// The new version takes its files from another folder of the archive, and the saves would
    /// stay where it does not look.
    #[error("`{path}` holds saves, and the new version {wanted}, then update again")]
    SavesInOldFolder {
        /// Where they are.
        path: String,
        /// What the new version does and what to do about it.
        wanted: String,
    },
    /// Files belong into a folder that is a link.
    #[error("{0} is a link; put a folder in its place, then try again")]
    LinkedFolder(String),
    /// The list of files would be larger than Woven keeps.
    #[error("the version has too many files")]
    TooManyFiles,
    /// There are no previous files to restore.
    #[error("there are no previous files to restore")]
    NoPrevious,
    /// The server runs and could not start again on its own.
    #[error("{0}")]
    FirstStartNeeded(String),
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
    /// The command was canceled.
    #[error("the command was canceled")]
    Canceled,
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
            Self::DotnetMissing => "dotnet_missing",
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
            Self::ArchiveFolder(_) => "archive_folder_missing",
            Self::PathConflict(_) => "install_path_conflict",
            Self::SavesInOldFolder { .. } => "saves_in_old_folder",
            Self::LinkedFolder(_) => "install_linked_folder",
            Self::TooManyFiles => "install_too_many_files",
            Self::NoPrevious => "no_previous",
            Self::FirstStartNeeded(_) => crate::exec::codes::FIRST_START_NEEDED,
            Self::Runtime(_) => crate::exec::codes::RUNTIME_FAILED,
            Self::State(_) => crate::exec::codes::STATE_ERROR,
            Self::Isolation(_) => "isolation_failed",
            Self::Io(_) => "io",
            Self::Canceled => crate::exec::codes::CANCELED,
            Self::Task => crate::exec::codes::WOVEN_TASK_CRASHED,
        }
    }
}

impl From<InstallError> for CommandError {
    fn from(error: InstallError) -> Self {
        if matches!(error, InstallError::Canceled) {
            return Self::canceled();
        }
        Self::new(error.code(), error.to_string())
    }
}

/// Where progress goes and whether the command was canceled.
pub trait ProgressSink: Send + Sync {
    /// Report a phase (`downloading`, `verifying`, `extracting`, `discovery`).
    fn report<'a>(
        &'a self,
        phase: &'a str,
        percent: Option<u8>,
        message: &'a str,
    ) -> BoxFuture<'a, ()>;

    /// Whether the command was asked to stop.
    fn is_canceled(&self) -> bool;
}

/// A sink that drops everything.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoProgress;

impl ProgressSink for NoProgress {
    fn report<'a>(&'a self, _: &'a str, _: Option<u8>, _: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(std::future::ready(()))
    }

    fn is_canceled(&self) -> bool {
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
