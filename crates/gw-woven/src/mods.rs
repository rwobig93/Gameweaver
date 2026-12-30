//! Installing, updating and removing mods of game servers.
//!
//! A mod comes from a Steam Workshop item or from a file verified by its hash, and goes into one
//! directory of the server ([`ModInstallPlan::target_dir`]). The rules:
//!
//! - The new files are staged first: workshop content is downloaded by `SteamCMD` (as its own
//!   account, links removed before and after the run) and moved out of `steamapps/workshop`;
//!   a file is downloaded into Woven's own staging, verified by its hash, then copied (hashed
//!   again) or extracted with `gw_common::archive` (zip-slip, links, entry, size and ratio
//!   caps) into `.gameweaver/mods/<command>` of the server directory.
//! - The staged tree may hold regular files and directories only; a link or a special file
//!   fails the install.
//! - A target path that exists and was not placed by an earlier install of the same mod fails
//!   the install (`mod_path_conflict`): Woven never overwrites or later deletes files it did
//!   not place.
//! - Every placed file and every directory the install created is recorded in `woven.db`
//!   before anything moves, so a crash part way still leaves a record that covers it.
//! - An uninstall removes the recorded files (a file or a link, never a directory in its
//!   place) and then the recorded directories that are empty; anything else stays.
//!
//! Files land as Woven's account and are handed to the game account with the server's
//! ownership rules afterward.

use std::collections::{BTreeSet, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures_util::FutureExt as _;
use futures_util::future::BoxFuture;
use gw_common::archive::{self, ArchiveKind, ExtractOptions, Limits, LinkPolicy};
use gw_common::atomic::AtomicFile;
use gw_common::fs_meta::EntryKind;
use gw_common::hash::{self, Digest};
use gw_common::paths::{Confined, FsError, validate_relative};
use gw_protocol::install::{Artifact, RESERVED_DIR};
use gw_protocol::limits::Validate as _;
use gw_protocol::mods::{ModArchive, ModInstallPlan, ModSource};
use gw_protocol::steam::SteamLogin;
use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::exec::{CommandError, codes};
use crate::install::{
    Downloader, InstallEnv, InstallError, ProgressSink, SourceFactory, hash_algorithm,
};
use crate::runtime::{Runtime, RuntimeError, launch};
use crate::state::{ServerRecord, StateError, StateStore};
use crate::steamcmd::{Bootstrap, RunEvents, Runner, SteamError};

/// Staging trees of a server directory, one per command.
const STAGE_DIR: &str = ".gameweaver/mods";
/// Most files one mod may place.
pub const MAX_MOD_FILES: usize = 100_000;
/// Deepest directory nesting of a mod.
const MAX_DEPTH: usize = 64;
/// Retries after an interrupted workshop download.
const MAX_RETRIES: usize = 2;
/// Waits before each retry.
const RETRY_DELAYS: [Duration; MAX_RETRIES] = [Duration::from_secs(10), Duration::from_secs(30)];
/// Largest workshop manifest read.
const MAX_ACF_BYTES: u64 = 4 * 1024 * 1024;

/// What a finished install reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModInstalled {
    /// The version now installed.
    pub version: String,
    /// Files placed.
    pub files: u32,
}

/// What a finished uninstall reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ModUninstalled {
    /// Files removed.
    pub removed: u32,
    /// Recorded entries left in place.
    pub kept: u32,
}

/// Why a mod install or uninstall failed. Every variant has a stable [`code`](Self::code).
#[derive(Debug, thiserror::Error)]
pub enum ModError {
    /// The plan breaks a rule.
    #[error("invalid mod plan: {0}")]
    InvalidPlan(String),
    /// The server is not installed on this host.
    #[error("the server is not installed on this host")]
    UnknownServer,
    /// The server runs and the command did not ask to stop it.
    #[error("the server is running; stop it before changing its mods")]
    ServerRunning,
    /// This host cannot run `SteamCMD`.
    #[error("workshop mods are unavailable on this host: {0}")]
    WorkshopUnavailable(String),
    /// `SteamCMD` finished without the item's files or update time.
    #[error("the workshop item was not downloaded: {0}")]
    WorkshopMissing(String),
    /// A target path holds something the mod did not place.
    #[error("`{0}` already exists and does not belong to this mod")]
    Conflict(String),
    /// The mod holds a link, a special file or an unusable path.
    #[error("the mod holds an entry that cannot be installed: {0}")]
    UnsafeEntry(String),
    /// The mod holds nothing.
    #[error("the mod holds no files")]
    Empty,
    /// The mod holds too many files or directories nested too deep.
    #[error("the mod holds more than {MAX_MOD_FILES} files or is nested too deep")]
    TooLarge,
    /// The artifact is not a zip, tar, tar.gz or tar.xz archive.
    #[error("the file is not a zip, tar, tar.gz or tar.xz archive")]
    NotAnArchive,
    /// Downloading or verifying the file failed.
    #[error(transparent)]
    Install(#[from] InstallError),
    /// `SteamCMD` failed.
    #[error(transparent)]
    Steam(#[from] SteamError),
    /// Extraction failed.
    #[error(transparent)]
    Archive(#[from] archive::ArchiveError),
    /// A confined file operation failed.
    #[error(transparent)]
    Fs(#[from] FsError),
    /// Woven's state failed.
    #[error(transparent)]
    State(#[from] StateError),
    /// The server runs and could not start again on its own.
    #[error("{0}")]
    FirstStartNeeded(String),
    /// The server runtime refused.
    #[error("{0}")]
    Runtime(String),
    /// Local I/O failed.
    #[error("local I/O failed: {0}")]
    Io(#[from] std::io::Error),
    /// The command was canceled.
    #[error("the command was canceled")]
    Canceled,
    /// A background task ended without an outcome.
    #[error("a mod task ended without an outcome")]
    Task,
}

impl ModError {
    /// Stable machine-readable code for the command result.
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidPlan(_) => "invalid_plan",
            Self::UnknownServer => codes::UNKNOWN_SERVER,
            Self::ServerRunning => "server_running",
            Self::WorkshopUnavailable(_) => "workshop_unavailable",
            Self::WorkshopMissing(_) => "workshop_item_missing",
            Self::Conflict(_) => "mod_path_conflict",
            Self::UnsafeEntry(_) => "mod_unsafe_entry",
            Self::Empty => "mod_empty",
            Self::TooLarge => "mod_too_large",
            Self::NotAnArchive => "archive_format",
            Self::Install(e) => e.code(),
            Self::Steam(e) => e.code(),
            Self::Archive(e) => e.code(),
            Self::Fs(e) => e.code(),
            Self::State(_) => codes::STATE_ERROR,
            Self::FirstStartNeeded(_) => codes::FIRST_START_NEEDED,
            Self::Runtime(_) => codes::RUNTIME_FAILED,
            Self::Io(_) => "io",
            Self::Canceled => codes::CANCELED,
            Self::Task => codes::WOVEN_TASK_CRASHED,
        }
    }
}

impl From<ModError> for CommandError {
    fn from(error: ModError) -> Self {
        match error {
            ModError::Canceled
            | ModError::Steam(SteamError::Canceled)
            | ModError::Install(InstallError::Canceled) => Self::canceled(),
            other => Self::new(other.code(), other.to_string()),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Records

/// What Woven placed for one mod of one server.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ModRecord {
    /// The version installed; empty while the first install has not finished.
    pub version: String,
    /// Files placed, relative to the server directory.
    pub files: BTreeSet<String>,
    /// Directories the installs created, relative to the server directory.
    pub dirs: BTreeSet<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredPaths {
    files: Vec<String>,
    dirs: Vec<String>,
}

/// The `server_mods` rows of `woven.db`.
#[derive(Debug, Clone)]
pub struct ModRecords {
    pool: SqlitePool,
}

impl ModRecords {
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// The record of `mod_id` on `server_id`. Every stored path is checked again: a path that
    /// is not confined or points into Woven's reserved directory makes the record invalid.
    pub async fn get(
        &self,
        server_id: Uuid,
        mod_id: Uuid,
    ) -> Result<Option<ModRecord>, StateError> {
        let row = sqlx::query(
            "SELECT version, files_json FROM server_mods WHERE server_id = ?1 AND mod_id = ?2",
        )
        .bind(server_id.to_string())
        .bind(mod_id.to_string())
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let invalid = |reason: String| StateError::Invalid {
            what: "mod record",
            reason,
        };
        let stored: StoredPaths = serde_json::from_str(row.try_get::<&str, _>("files_json")?)
            .map_err(|e| invalid(e.to_string()))?;
        let check = |paths: Vec<String>| -> Result<BTreeSet<String>, StateError> {
            paths
                .into_iter()
                .map(|p| match validate_relative(&p) {
                    Ok(clean) if clean == p && !is_reserved(&p) => Ok(p),
                    _ => Err(invalid(format!("unusable path `{p}`"))),
                })
                .collect()
        };
        Ok(Some(ModRecord {
            version: row.try_get("version")?,
            files: check(stored.files)?,
            dirs: check(stored.dirs)?,
        }))
    }

    /// Store `record` for `mod_id` on `server_id`, replacing an earlier one.
    pub async fn put(
        &self,
        server_id: Uuid,
        mod_id: Uuid,
        record: &ModRecord,
    ) -> Result<(), StateError> {
        let json = serde_json::to_string(&StoredPaths {
            files: record.files.iter().cloned().collect(),
            dirs: record.dirs.iter().cloned().collect(),
        })
        .map_err(|e| StateError::Invalid {
            what: "mod record",
            reason: e.to_string(),
        })?;
        sqlx::query(
            "INSERT INTO server_mods (server_id, mod_id, version, files_json, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5) \
             ON CONFLICT(server_id, mod_id) DO UPDATE SET version = excluded.version, \
             files_json = excluded.files_json, updated_at = excluded.updated_at",
        )
        .bind(server_id.to_string())
        .bind(mod_id.to_string())
        .bind(&record.version)
        .bind(json)
        .bind(crate::state::unix_now())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Forget `mod_id` on `server_id`; `false` when there was no record.
    pub async fn delete(&self, server_id: Uuid, mod_id: Uuid) -> Result<bool, StateError> {
        let done = sqlx::query("DELETE FROM server_mods WHERE server_id = ?1 AND mod_id = ?2")
            .bind(server_id.to_string())
            .bind(mod_id.to_string())
            .execute(&self.pool)
            .await?
            .rows_affected();
        Ok(done > 0)
    }

    /// The mods recorded for `server_id` with their versions.
    pub async fn list(&self, server_id: Uuid) -> Result<Vec<(Uuid, String)>, StateError> {
        let rows = sqlx::query(
            "SELECT mod_id, version FROM server_mods WHERE server_id = ?1 ORDER BY mod_id",
        )
        .bind(server_id.to_string())
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| {
                let id: String = row.try_get("mod_id")?;
                let id = Uuid::parse_str(&id).map_err(|e| StateError::Invalid {
                    what: "mod record",
                    reason: e.to_string(),
                })?;
                Ok((id, row.try_get("version")?))
            })
            .collect()
    }
}

/// Whether `path` (already validated) is Woven's reserved directory or inside it.
fn is_reserved(path: &str) -> bool {
    path.split('/')
        .next()
        .is_some_and(|first| first.eq_ignore_ascii_case(RESERVED_DIR))
}

// ---------------------------------------------------------------------------------------------
// Installer

/// `SteamCMD` for workshop downloads.
pub struct Workshop {
    bootstrap: Bootstrap,
    runner: Runner,
    retry_delays: [Duration; MAX_RETRIES],
}

impl std::fmt::Debug for Workshop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Workshop")
            .field("runner", &self.runner)
            .finish_non_exhaustive()
    }
}

impl Workshop {
    /// Workshop downloads through `runner`, with `SteamCMD` made available by `bootstrap`.
    pub fn new(bootstrap: Bootstrap, runner: Runner) -> Self {
        Self {
            bootstrap,
            runner,
            retry_delays: RETRY_DELAYS,
        }
    }

    /// Wait `delays` before the retries (tests).
    #[must_use]
    pub const fn with_retry_delays(mut self, delays: [Duration; MAX_RETRIES]) -> Self {
        self.retry_delays = delays;
        self
    }
}

/// Installs, updates and removes mods.
pub struct ModInstaller {
    runtime: Arc<dyn Runtime>,
    state: StateStore,
    env: Arc<dyn InstallEnv>,
    sources: Arc<dyn SourceFactory>,
    downloader: Downloader,
    staging_root: PathBuf,
    workshop: Option<Workshop>,
}

impl std::fmt::Debug for ModInstaller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModInstaller")
            .field("staging_root", &self.staging_root)
            .field("workshop", &self.workshop.is_some())
            .finish_non_exhaustive()
    }
}

/// The progress sink of a download, over the events of the command.
struct EventSink<'a>(&'a dyn RunEvents);

impl ProgressSink for EventSink<'_> {
    fn report<'a>(
        &'a self,
        phase: &'a str,
        percent: Option<u8>,
        message: &'a str,
    ) -> BoxFuture<'a, ()> {
        self.0.progress(phase, percent, message)
    }

    fn is_canceled(&self) -> bool {
        self.0.canceled().now_or_never().is_some()
    }
}

/// Runs blocking file work off the async threads.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, ModError> + Send + 'static,
) -> Result<T, ModError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| ModError::Task)?
}

/// The staged files and where each goes.
struct Staged {
    moves: Vec<(String, String)>,
    created_dirs: BTreeSet<String>,
    needed_dirs: BTreeSet<String>,
}

impl ModInstaller {
    /// An installer over `runtime` and `state`; files come from `sources` through Woven's
    /// own `staging_root`.
    pub fn new(
        runtime: Arc<dyn Runtime>,
        state: StateStore,
        env: Arc<dyn InstallEnv>,
        sources: Arc<dyn SourceFactory>,
        staging_root: PathBuf,
    ) -> Self {
        Self {
            runtime,
            state,
            env,
            sources,
            downloader: Downloader::new(),
            staging_root,
            workshop: None,
        }
    }

    /// Download workshop items with `workshop`; without one they fail with
    /// `workshop_unavailable`.
    #[must_use]
    pub fn with_workshop(mut self, workshop: Workshop) -> Self {
        self.workshop = Some(workshop);
        self
    }

    /// Download with `downloader`.
    #[must_use]
    pub fn with_downloader(mut self, downloader: Downloader) -> Self {
        self.downloader = downloader;
        self
    }

    /// Install or update the mod of `plan` on `server_id`.
    pub async fn install(
        &self,
        command_id: Uuid,
        server_id: Uuid,
        plan: &ModInstallPlan,
        events: &dyn RunEvents,
    ) -> Result<ModInstalled, ModError> {
        plan.validate()
            .map_err(|e| ModError::InvalidPlan(e.to_string()))?;
        let record = self.server(server_id).await?;
        self.stop_first(&record, plan.stop_first).await?;
        let install_dir = PathBuf::from(&record.install_dir);
        let command = command_id.hyphenated().to_string();
        let stage = format!("{STAGE_DIR}/{command}");
        let outcome = self
            .install_steps(&command, &stage, server_id, plan, &install_dir, events)
            .await;
        let (dir, staging_root) = (install_dir.clone(), self.staging_root.clone());
        let cleanup = blocking(move || {
            if let Ok(install) = Confined::open_root(&dir)
                && install.kind(&stage)?.is_some()
            {
                install.remove(&stage)?;
            }
            if let Ok(staging) = Confined::open_root(&staging_root)
                && staging.kind(&command)?.is_some()
            {
                staging.remove(&command)?;
            }
            Ok(())
        })
        .await;
        if let Err(error) = cleanup {
            tracing::warn!(%error, server = %server_id, "cannot remove a mod staging directory");
        }
        if let Err(error) = self.env.hand_back(&install_dir) {
            tracing::warn!(%error, server = %server_id, "cannot hand mod files to the game account");
        }
        outcome
    }

    /// Remove the files the installs of `mod_id` placed on `server_id`. A mod without a
    /// record has nothing to remove and succeeds.
    pub async fn uninstall(
        &self,
        server_id: Uuid,
        mod_id: Uuid,
        stop_first: bool,
    ) -> Result<ModUninstalled, ModError> {
        let record = self.server(server_id).await?;
        let Some(installed) = self.state.mods.get(server_id, mod_id).await? else {
            return Ok(ModUninstalled::default());
        };
        self.stop_first(&record, stop_first).await?;
        let dir = PathBuf::from(&record.install_dir);
        let outcome = blocking(move || {
            let install = Confined::open_root(&dir)?;
            remove_recorded(&install, &installed.files, &installed.dirs)
        })
        .await?;
        self.state.mods.delete(server_id, mod_id).await?;
        Ok(outcome)
    }

    async fn server(&self, server_id: Uuid) -> Result<ServerRecord, ModError> {
        self.state
            .servers
            .get(&server_id.to_string())
            .await?
            .ok_or(ModError::UnknownServer)
    }

    async fn stop_first(&self, record: &ServerRecord, stop_first: bool) -> Result<(), ModError> {
        let runtime = |e: &dyn std::fmt::Display| ModError::Runtime(e.to_string());
        if !self
            .runtime
            .status(record)
            .await
            .map_err(|e| runtime(&e))?
            .is_alive()
        {
            return Ok(());
        }
        if !stop_first {
            return Err(ModError::ServerRunning);
        }
        // It has to start again afterward, without a person who asks for it.
        self.runtime
            .check_first_start(record, None)
            .map_err(|e| match e {
                RuntimeError::FirstStartNeeded(_) => ModError::FirstStartNeeded(e.to_string()),
                other => runtime(&other),
            })?;
        self.runtime
            .stop(record, launch::graceful_timeout(record))
            .await
            .map_err(|e| runtime(&e))?;
        if self
            .runtime
            .status(record)
            .await
            .map_err(|e| runtime(&e))?
            .is_alive()
        {
            return Err(ModError::Runtime(
                "the server did not stop before the mod change".to_owned(),
            ));
        }
        Ok(())
    }

    async fn install_steps(
        &self,
        command: &str,
        stage: &str,
        server_id: Uuid,
        plan: &ModInstallPlan,
        install_dir: &Path,
        events: &dyn RunEvents,
    ) -> Result<ModInstalled, ModError> {
        let version = match &plan.source {
            ModSource::Workshop { app_id, item_id } => {
                self.stage_workshop(server_id, *app_id, *item_id, install_dir, stage, events)
                    .await?
            }
            ModSource::File {
                version,
                artifact,
                archive,
                ..
            } => {
                self.stage_file(command, stage, artifact, *archive, install_dir, events)
                    .await?;
                version.clone()
            }
        };
        if events.canceled().now_or_never().is_some() {
            return Err(ModError::Canceled);
        }
        events
            .progress("placing", None, "placing the mod files")
            .await;
        let previous = self
            .state
            .mods
            .get(server_id, plan.mod_id)
            .await?
            .unwrap_or_default();
        let file_name = match &plan.source {
            ModSource::File { file_name, .. } => Some(file_name.clone()),
            ModSource::Workshop { .. } => None,
        };
        let staged = {
            let (dir, stage, target) = (
                install_dir.to_path_buf(),
                stage.to_owned(),
                plan.target_dir.clone(),
            );
            let previous = previous.files.clone();
            blocking(move || {
                let install = Confined::open_root(&dir)?;
                stage_moves(&install, &stage, &target, file_name.as_deref(), &previous)
            })
            .await?
        };
        // Recorded before anything moves: a crash from here on leaves a record that covers
        // every file that may have been placed.
        let covering = ModRecord {
            version: previous.version.clone(),
            files: previous
                .files
                .iter()
                .cloned()
                .chain(staged.moves.iter().map(|(_, to)| to.clone()))
                .collect(),
            dirs: previous
                .dirs
                .iter()
                .cloned()
                .chain(staged.created_dirs.iter().cloned())
                .collect(),
        };
        self.state
            .mods
            .put(server_id, plan.mod_id, &covering)
            .await?;
        let files = u32::try_from(staged.moves.len()).unwrap_or(u32::MAX);
        let installed = {
            let dir = install_dir.to_path_buf();
            let previous = previous.clone();
            blocking(move || {
                let install = Confined::open_root(&dir)?;
                apply_moves(&install, &previous, &staged)
            })
            .await?
        };
        let record = ModRecord {
            version: version.clone(),
            ..installed
        };
        self.state.mods.put(server_id, plan.mod_id, &record).await?;
        Ok(ModInstalled { version, files })
    }

    /// Downloads the item with `SteamCMD` into the server directory and moves its content to
    /// `<stage>/payload`; returns the item's update time.
    async fn stage_workshop(
        &self,
        server_id: Uuid,
        app_id: u32,
        item_id: u64,
        install_dir: &Path,
        stage: &str,
        events: &dyn RunEvents,
    ) -> Result<String, ModError> {
        let workshop = self.workshop.as_ref().ok_or_else(|| {
            ModError::WorkshopUnavailable("SteamCMD cannot run on this host".to_owned())
        })?;
        let login = SteamLogin::Anonymous;
        events
            .progress("preparing", None, "Preparing SteamCMD")
            .await;
        workshop.bootstrap.ensure(&login.home_name()).await?;
        crate::steamcmd::remove_links(server_id, install_dir).await?;
        let body = workshop_runscript(install_dir, app_id, item_id)?;
        let mut attempt = 0;
        loop {
            match workshop
                .runner
                .run_script(body.clone(), &login, app_id, install_dir, events)
                .await
            {
                Ok(_) => break,
                Err(error) if error.is_transient() && attempt < MAX_RETRIES => {
                    let delay = workshop.retry_delays[attempt];
                    attempt += 1;
                    events
                        .progress(
                            "retrying",
                            None,
                            &format!(
                                "Interrupted ({}); retry {attempt} of {MAX_RETRIES}",
                                error.code()
                            ),
                        )
                        .await;
                    tokio::select! {
                        () = tokio::time::sleep(delay) => {}
                        () = events.canceled() => return Err(ModError::Canceled),
                    }
                }
                Err(error) => return Err(error.into()),
            }
        }
        let planted = crate::steamcmd::remove_links(server_id, install_dir).await?;
        if planted > 0 {
            return Err(SteamError::LinkPlanted(format!(
                "{planted} link(s) removed from {}",
                install_dir.display()
            ))
            .into());
        }
        let (dir, stage) = (install_dir.to_path_buf(), stage.to_owned());
        blocking(move || {
            let install = Confined::open_root(&dir)?;
            let version = workshop_time_updated(&install, app_id, item_id)?;
            let content = workshop_content(app_id, item_id);
            if install.kind(&content)? != Some(EntryKind::Dir) {
                return Err(ModError::WorkshopMissing(format!(
                    "{content} is not a directory"
                )));
            }
            install.create_dir_all(&stage)?;
            install.rename(&content, &format!("{stage}/payload"))?;
            Ok(version)
        })
        .await
    }

    /// Downloads `artifact` into Woven's staging, verifies it and places it (copied or
    /// extracted) at `<stage>/payload` of the server directory.
    async fn stage_file(
        &self,
        command: &str,
        stage: &str,
        artifact: &Artifact,
        archive: Option<ModArchive>,
        install_dir: &Path,
        events: &dyn RunEvents,
    ) -> Result<(), ModError> {
        let expected = Digest::from_hex(hash_algorithm(artifact.hash_kind), &artifact.hash)
            .map_err(|e| ModError::InvalidPlan(e.to_string()))?;
        let source = self.sources.open(&artifact.source)?;
        let staging = Confined::create_root(&self.staging_root)?;
        staging.create_dir_all(command)?;
        let rel = format!("{command}/artifact");
        let sink = EventSink(events);
        sink.report("downloading", Some(0), "downloading the mod")
            .await;
        self.downloader
            .fetch(&*source, &staging, &rel, artifact.max_bytes, &sink)
            .await?;
        if sink.is_canceled() {
            return Err(ModError::Canceled);
        }
        sink.report("verifying", None, "checking the file hash")
            .await;
        let max_download = artifact.max_bytes;
        let (dir, stage) = (install_dir.to_path_buf(), stage.to_owned());
        blocking(move || {
            match hash::verify(staging.open_read(&rel)?, &expected) {
                Ok(()) => {}
                Err(hash::VerifyError::Mismatch(_)) => {
                    let _ = staging.remove(&rel);
                    return Err(InstallError::HashMismatch.into());
                }
                Err(hash::VerifyError::Io(error)) => return Err(error.into()),
            }
            let mut file = staging.open_read(&rel)?;
            let install = Confined::open_root(&dir)?;
            install.create_dir_all(&stage)?;
            let payload = format!("{stage}/payload");
            if let Some(layout) = archive {
                let mut head = [0u8; 512];
                let read = read_up_to(&mut file, &mut head)?;
                let kind = ArchiveKind::detect(&head[..read]).ok_or(ModError::NotAnArchive)?;
                file.seek(SeekFrom::Start(0))?;
                let cap = layout
                    .max_extracted_bytes
                    .unwrap_or_else(|| max_download.saturating_mul(10));
                let options = ExtractOptions {
                    limits: Limits {
                        max_entries: u64::try_from(MAX_MOD_FILES).unwrap_or(u64::MAX),
                        max_total_bytes: cap,
                        max_file_bytes: cap,
                        ..Limits::default()
                    },
                    links: LinkPolicy::Reject,
                    strip_components: usize::try_from(layout.strip_components)
                        .unwrap_or(usize::MAX),
                    keep_times: false,
                };
                archive::extract(&mut file, kind, &install, &payload, &options)?;
            } else {
                let mut out = AtomicFile::create_verified(&install, &payload, expected)?;
                std::io::copy(&mut file, &mut out).map_err(|e| FsError::Io {
                    path: payload.clone(),
                    source: e,
                })?;
                out.commit().map_err(|e| match e {
                    FsError::HashMismatch { .. } => ModError::Install(InstallError::HashMismatch),
                    other => other.into(),
                })?;
            }
            Ok(())
        })
        .await
    }
}

/// The runscript of a workshop download. Every value is checked so it cannot end its line or
/// its quoted argument; the login is always anonymous, so the script holds no secret.
pub fn workshop_runscript(
    install_dir: &Path,
    app_id: u32,
    item_id: u64,
) -> Result<Zeroizing<String>, ModError> {
    let dir = install_dir
        .to_str()
        .filter(|d| !d.chars().any(|c| c.is_control() || c == '"'))
        .ok_or_else(|| ModError::InvalidPlan("unusable install directory".to_owned()))?;
    if app_id == 0 || item_id == 0 {
        return Err(ModError::InvalidPlan(
            "app and item ids must not be zero".to_owned(),
        ));
    }
    Ok(Zeroizing::new(format!(
        "@ShutdownOnFailedCommand 1\n\
         @NoPromptForPassword 1\n\
         force_install_dir \"{dir}\"\n\
         login anonymous\n\
         workshop_download_item {app_id} {item_id} validate\n\
         quit\n"
    )))
}

/// Where `SteamCMD` puts the content of a workshop item, relative to the install directory.
pub fn workshop_content(app_id: u32, item_id: u64) -> String {
    format!("steamapps/workshop/content/{app_id}/{item_id}")
}

/// Where `SteamCMD` records the workshop items of an app, relative to the install directory.
pub fn workshop_manifest(app_id: u32) -> String {
    format!("steamapps/workshop/appworkshop_{app_id}.acf")
}

/// The `timeupdated` of `item_id` in the workshop manifest of `app_id`.
fn workshop_time_updated(
    install: &Confined,
    app_id: u32,
    item_id: u64,
) -> Result<String, ModError> {
    let rel = workshop_manifest(app_id);
    let missing = |detail: &str| ModError::WorkshopMissing(format!("{rel}: {detail}"));
    let file = install
        .open_read(&rel)
        .map_err(|e| missing(&e.to_string()))?;
    let mut text = String::new();
    file.take(MAX_ACF_BYTES)
        .read_to_string(&mut text)
        .map_err(|e| missing(&e.to_string()))?;
    time_updated(&text, item_id).ok_or_else(|| missing("no update time for the item"))
}

/// The `timeupdated` of `item_id` below `WorkshopItemsInstalled` of an `AppWorkshop`
/// manifest; `None` when there is none or it is not a decimal number.
pub fn time_updated(text: &str, item_id: u64) -> Option<String> {
    use crate::steamcmd::manifest::{Token, tokenize};
    let tokens = tokenize(text)?;
    let item = item_id.to_string();
    // Path of block names from the root to the current block.
    let mut path: Vec<&str> = Vec::new();
    let mut pending: Option<&str> = None;
    for token in &tokens {
        match token {
            Token::Open => {
                path.push(pending.take().unwrap_or_default());
            }
            Token::Close => {
                path.pop()?;
                pending = None;
            }
            Token::Text(text) => match pending.take() {
                None => pending = Some(text),
                Some(key) => {
                    let in_item = path.len() == 3
                        && path[1].eq_ignore_ascii_case("WorkshopItemsInstalled")
                        && path[2] == item;
                    if in_item && key.eq_ignore_ascii_case("timeupdated") {
                        let valid = !text.is_empty()
                            && text.len() <= 20
                            && text.bytes().all(|b| b.is_ascii_digit());
                        return valid.then(|| (*text).to_owned());
                    }
                }
            },
        }
    }
    None
}

fn read_up_to(file: &mut std::fs::File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(filled)
}

fn parent_of(path: &str) -> Option<&str> {
    path.rsplit_once('/').map(|(parent, _)| parent)
}

/// Every ancestor directory of `path`, shallowest first.
fn ancestors(path: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = parent_of(path);
    while let Some(dir) = current {
        out.push(dir.to_owned());
        current = parent_of(dir);
    }
    out.reverse();
    out
}

/// Lists the staged payload and decides where each file goes. Refuses links, special files,
/// reserved targets and targets that hold something the mod did not place.
fn stage_moves(
    install: &Confined,
    stage: &str,
    target_dir: &str,
    file_name: Option<&str>,
    previous: &BTreeSet<String>,
) -> Result<Staged, ModError> {
    let payload = format!("{stage}/payload");
    let mut moves = Vec::new();
    match install.kind(&payload)? {
        Some(EntryKind::File) => {
            let name = file_name.ok_or(ModError::Empty)?;
            moves.push((payload, format!("{target_dir}/{name}")));
        }
        Some(EntryKind::Dir) => {
            let mut stack = vec![(String::new(), 0usize)];
            while let Some((rel, depth)) = stack.pop() {
                if depth > MAX_DEPTH {
                    return Err(ModError::TooLarge);
                }
                let dir = if rel.is_empty() {
                    payload.clone()
                } else {
                    format!("{payload}/{rel}")
                };
                for entry in install.list_dir(&dir)? {
                    let child = if rel.is_empty() {
                        entry.name.clone()
                    } else {
                        format!("{rel}/{}", entry.name)
                    };
                    match entry.kind {
                        EntryKind::File => {
                            moves.push((
                                format!("{payload}/{child}"),
                                format!("{target_dir}/{child}"),
                            ));
                            if moves.len() > MAX_MOD_FILES {
                                return Err(ModError::TooLarge);
                            }
                        }
                        EntryKind::Dir => stack.push((child, depth + 1)),
                        EntryKind::Link | EntryKind::Other => {
                            return Err(ModError::UnsafeEntry(child));
                        }
                    }
                }
            }
        }
        Some(EntryKind::Link | EntryKind::Other) => {
            return Err(ModError::UnsafeEntry("payload".to_owned()));
        }
        None => return Err(ModError::Empty),
    }
    if moves.is_empty() {
        return Err(ModError::Empty);
    }
    let mut created_dirs = BTreeSet::new();
    let mut needed_dirs = BTreeSet::new();
    let mut seen = HashSet::new();
    for (_, to) in &moves {
        let clean = validate_relative(to).map_err(|_| ModError::UnsafeEntry(to.clone()))?;
        if clean != *to || is_reserved(to) {
            return Err(ModError::UnsafeEntry(to.clone()));
        }
        match install.kind(to)? {
            None => {}
            Some(EntryKind::File) if previous.contains(to) => {}
            Some(_) => return Err(ModError::Conflict(to.clone())),
        }
        for dir in ancestors(to) {
            if !seen.insert(dir.clone()) {
                continue;
            }
            match install.kind(&dir)? {
                None => {
                    created_dirs.insert(dir.clone());
                }
                Some(EntryKind::Dir) => {}
                // A link here could redirect the mod onto other files of the server.
                Some(_) => return Err(ModError::Conflict(dir)),
            }
            needed_dirs.insert(dir);
        }
    }
    Ok(Staged {
        moves,
        created_dirs,
        needed_dirs,
    })
}

/// Removes what the previous install placed and the new one does not, then moves the staged
/// files into place. Returns the record of the new install (without its version).
fn apply_moves(
    install: &Confined,
    previous: &ModRecord,
    staged: &Staged,
) -> Result<ModRecord, ModError> {
    let targets: BTreeSet<String> = staged.moves.iter().map(|(_, to)| to.clone()).collect();
    let stale_files: BTreeSet<String> = previous.files.difference(&targets).cloned().collect();
    let kept_dirs: BTreeSet<String> = previous
        .dirs
        .intersection(&staged.needed_dirs)
        .cloned()
        .collect();
    let stale_dirs: BTreeSet<String> = previous.dirs.difference(&kept_dirs).cloned().collect();
    remove_recorded(install, &stale_files, &stale_dirs)?;
    for (from, to) in &staged.moves {
        if let Some(parent) = parent_of(to) {
            install.create_dir_all(parent)?;
        }
        install.rename(from, to)?;
    }
    Ok(ModRecord {
        version: String::new(),
        files: targets,
        dirs: kept_dirs.union(&staged.created_dirs).cloned().collect(),
    })
}

/// Whether no ancestor of `path` is a link or a non-directory, so the path names the entry
/// that was recorded and not one a planted link points at. Missing ancestors are fine.
fn under_real_dirs(install: &Confined, path: &str) -> Result<bool, ModError> {
    for dir in ancestors(path) {
        if matches!(
            install.kind(&dir)?,
            Some(EntryKind::Link | EntryKind::File | EntryKind::Other)
        ) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Removes the recorded `files` (only a file or a link at the path, never a directory) and
/// then the recorded `dirs` that are empty, deepest first.
fn remove_recorded(
    install: &Confined,
    files: &BTreeSet<String>,
    dirs: &BTreeSet<String>,
) -> Result<ModUninstalled, ModError> {
    let mut outcome = ModUninstalled::default();
    for file in files {
        if !under_real_dirs(install, file)? {
            outcome.kept = outcome.kept.saturating_add(1);
            continue;
        }
        match install.kind(file)? {
            Some(EntryKind::File | EntryKind::Link) => {
                install.remove(file)?;
                outcome.removed = outcome.removed.saturating_add(1);
            }
            Some(EntryKind::Dir | EntryKind::Other) => {
                outcome.kept = outcome.kept.saturating_add(1);
            }
            None => {}
        }
    }
    let mut ordered: Vec<&String> = dirs.iter().collect();
    ordered.sort_by_key(|d| std::cmp::Reverse(d.matches('/').count()));
    for dir in ordered {
        if !under_real_dirs(install, dir)? {
            outcome.kept = outcome.kept.saturating_add(1);
            continue;
        }
        match install.kind(dir)? {
            Some(EntryKind::Dir) if install.list_dir(dir)?.is_empty() => install.remove(dir)?,
            Some(_) => outcome.kept = outcome.kept.saturating_add(1),
            None => {}
        }
    }
    Ok(outcome)
}

#[cfg(test)]
#[path = "mods/tests.rs"]
mod tests;
