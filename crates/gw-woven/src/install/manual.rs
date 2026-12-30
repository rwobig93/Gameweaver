//! The manual install and update flow.
//!
//! Order of work, and what each step guarantees:
//!
//! 1. The plan is validated, the license acceptance, the Java requirement and the presence of
//!    .NET are checked, and that a version with another folder of the archive still finds the
//!    saves. A refusal here happens before the server is stopped or a byte is downloaded.
//! 2. A running server is stopped through the runtime (or the install is refused).
//! 3. The artifact is downloaded into Woven's own staging directory, which the game account
//!    cannot write, and its hash is verified there. A mismatch deletes the staging copy.
//! 4. The verified artifact is placed into the server directory through `Confined`: a binary
//!    is copied with the hash checked again as it is written, an archive is extracted with
//!    `gw_common::archive` (zip-slip, links, entry and size caps, ratio cap).
//!    On Linux the programs of the definition then get execute bits when the artifact has none.
//! 5. The files are merged into the server directory (`merge`): what they replace moves to
//!    `.gameweaver/previous` with a manifest, so [`ManualInstaller::rollback`] can put it back.
//!    Files that no install placed stay.
//! 6. Optionally the server runs once so the game writes its default files.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::Arc;

use gw_common::archive::{self, ArchiveKind, ExtractOptions, Limits, LinkPolicy};
use gw_common::atomic::AtomicFile;
use gw_common::fs_meta::EntryKind;
use gw_common::hash::{self, Digest, HashAlgorithm};
use gw_common::paths::{Confined, FsError, validate_relative};
use gw_gamedef::{Definition, Os};
use uuid::Uuid;

use super::discovery::Discovery;
use super::download::{Downloader, SourceFactory};
use super::merge::{self, Merged, STAGING_DIR, SavePaths, Staged};
use super::requirements::{self, CommandJavaProbe, JavaProbe};
use super::{
    InstallEnv, InstallError, Layout, ManualPlan, ProgressSink, hash_algorithm, is_reserved,
};
use crate::runtime::{Runtime, RuntimeError, launch};
use crate::state::{InstalledRelease, NO_DEFINITION, ServerRecord, StateStore, unix_now};

const STATE_INSTALLING: &str = "installing";
const STATE_UPDATING: &str = "updating";
const STATE_NOT_INSTALLED: &str = "not_installed";
const STATE_STOPPED: &str = "stopped";

/// What a finished install reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManualInstalled {
    /// The version now installed.
    pub build_version: String,
    /// SHA-256 of the artifact, lowercase hex.
    pub artifact_sha256: String,
    /// Previous files wait for a rollback.
    pub previous_kept: bool,
    /// Files the first-run discovery found.
    pub discovered_files: Vec<String>,
}

/// Where Woven stages downloads and which Java and .NET it may use.
#[derive(Debug, Clone)]
pub struct InstallerConfig {
    /// Directory only Woven can write; each command gets a subdirectory.
    pub staging_root: PathBuf,
    /// `[runtime.interpreters]` java.
    pub java: Option<PathBuf>,
    /// `[runtime.interpreters]` dotnet.
    pub dotnet: Option<PathBuf>,
}

/// Installs and updates manual game servers.
pub struct ManualInstaller {
    runtime: Arc<dyn Runtime>,
    state: StateStore,
    env: Arc<dyn InstallEnv>,
    sources: Arc<dyn SourceFactory>,
    java: Arc<dyn JavaProbe>,
    config: InstallerConfig,
    downloader: Downloader,
}

impl std::fmt::Debug for ManualInstaller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ManualInstaller").finish_non_exhaustive()
    }
}

impl ManualInstaller {
    /// An installer over `runtime` and `state`.
    pub fn new(
        runtime: Arc<dyn Runtime>,
        state: StateStore,
        env: Arc<dyn InstallEnv>,
        sources: Arc<dyn SourceFactory>,
        config: InstallerConfig,
    ) -> Self {
        Self {
            runtime,
            state,
            env,
            sources,
            java: Arc::new(CommandJavaProbe),
            config,
            downloader: Downloader::new(),
        }
    }

    /// Read Java versions with `probe`.
    #[must_use]
    pub fn with_java_probe(mut self, probe: Arc<dyn JavaProbe>) -> Self {
        self.java = probe;
        self
    }

    /// Download with `downloader`.
    #[must_use]
    pub fn with_downloader(mut self, downloader: Downloader) -> Self {
        self.downloader = downloader;
        self
    }

    /// Install or update the server of `plan`. The stored definition is the one of the installed
    /// files at every moment: the new one replaces it together with the build version once the
    /// files are in place, so an update that fails or is interrupted before leaves the old one.
    pub async fn install(
        &self,
        command_id: Uuid,
        plan: &ManualPlan,
        definition: &Definition,
        sink: &dyn ProgressSink,
    ) -> Result<ManualInstalled, InstallError> {
        plan.validate()?;
        requirements::check_acceptance(plan)?;
        requirements::check_java(definition, self.config.java.as_ref(), &*self.java).await?;
        requirements::check_dotnet(definition, self.config.dotnet.as_deref())?;
        gw_gamedef::validate_definition(definition)
            .map_err(|e| InstallError::InvalidPlan(format!("the game definition: {e}")))?;

        let id = plan.server_id.to_string();
        let existing = self.state.servers.get(&id).await?;
        if let Some(record) = &existing {
            Self::check_saves(record, definition).await?;
            self.stop_for_install(record, plan.stop_first, Some(definition))
                .await?;
            // A game may write its first save when it stops.
            Self::check_saves(record, definition).await?;
        }
        let install_dir = match &existing {
            Some(record) => PathBuf::from(&record.install_dir),
            None => self.env.prepare_server_dir(plan.server_id)?,
        };
        let previous_version = existing.as_ref().and_then(|r| r.build_version.clone());
        let first = !existing.as_ref().is_some_and(ServerRecord::is_installed);
        let busy = if first {
            STATE_INSTALLING
        } else {
            STATE_UPDATING
        };
        let record = Self::begin(plan, &install_dir, existing, busy);
        self.state.servers.upsert(&record).await?;
        // The saves of both versions count: an entry can move them.
        let installed = Definition::from_json(&record.definition_json).ok();
        let saves = SavePaths::of(installed.iter().chain([definition]));
        let record = ServerRecord {
            definition_json: serde_json::to_string(definition)
                .map_err(|e| InstallError::InvalidPlan(format!("the game definition: {e}")))?,
            game_id: plan.game_id.clone(),
            ..record
        };

        let outcome = self
            .place_and_discover(command_id, plan, &record, previous_version, saves, sink)
            .await;
        let settled = if outcome.is_ok() || !first {
            STATE_STOPPED
        } else {
            STATE_NOT_INSTALLED
        };
        if let Err(error) = self
            .state
            .servers
            .set_actual_state(&id, settled, unix_now())
            .await
        {
            tracing::warn!(%error, server = %id, "cannot record the state after an install");
        }
        outcome
    }

    /// Refuse a `definition` with which the game would not find the saves of `record`.
    async fn check_saves(
        record: &ServerRecord,
        definition: &Definition,
    ) -> Result<(), InstallError> {
        let Ok(installed) = Definition::from_json(&record.definition_json) else {
            return Ok(());
        };
        if !record.is_installed() || installed.archive_folder == definition.archive_folder {
            return Ok(());
        }
        let (dir, definition) = (PathBuf::from(&record.install_dir), definition.clone());
        blocking(move || {
            merge::check_saves_move(&Confined::open_root(&dir)?, &installed, &definition)
        })
        .await
    }

    /// Put the files an update replaced back. The server must be stopped.
    pub async fn rollback(
        &self,
        server_id: Uuid,
        sink: &dyn ProgressSink,
    ) -> Result<(), InstallError> {
        let id = server_id.to_string();
        let record = self
            .state
            .servers
            .get(&id)
            .await?
            .ok_or(InstallError::NoPrevious)?;
        self.stop_for_install(&record, false, None).await?;
        let dir = PathBuf::from(&record.install_dir);
        let back = blocking(move || {
            let install = Confined::open_root(&dir)?;
            merge::restore_previous(&install)
        })
        .await?;
        report_kept(&back.merged, &id, sink).await;
        let mut restored = record;
        restored.build_version = back.version;
        restored.updated_at = unix_now();
        self.state.servers.upsert(&restored).await?;
        // Only now: until the version is recorded the rollback can be repeated.
        self.discard_previous(server_id).await?;
        self.env
            .hand_back(std::path::Path::new(&restored.install_dir))?;
        Ok(())
    }

    /// Delete the files an update kept for a rollback.
    pub async fn discard_previous(&self, server_id: Uuid) -> Result<(), InstallError> {
        let Some(record) = self.state.servers.get(&server_id.to_string()).await? else {
            return Ok(());
        };
        let dir = PathBuf::from(&record.install_dir);
        blocking(move || {
            let install = Confined::open_root(&dir)?;
            merge::discard(&install)
        })
        .await
    }

    async fn stop_for_install(
        &self,
        record: &ServerRecord,
        stop_first: bool,
        next: Option<&Definition>,
    ) -> Result<(), InstallError> {
        let alive = self
            .runtime
            .status(record)
            .await
            .map_err(|e| InstallError::Runtime(e.to_string()))?
            .is_alive();
        if !alive {
            return Ok(());
        }
        if !stop_first {
            return Err(InstallError::ServerRunning);
        }
        // It has to start again afterward, without a person who asks for it.
        self.runtime
            .check_first_start(record, next)
            .map_err(|e| match e {
                RuntimeError::FirstStartNeeded(_) => InstallError::FirstStartNeeded(e.to_string()),
                other => InstallError::Runtime(other.to_string()),
            })?;
        self.runtime
            .stop(record, launch::graceful_timeout(record))
            .await
            .map_err(|e| InstallError::Runtime(e.to_string()))?;
        let still = self
            .runtime
            .status(record)
            .await
            .map_err(|e| InstallError::Runtime(e.to_string()))?
            .is_alive();
        if still {
            return Err(InstallError::Runtime("the server did not stop".to_owned()));
        }
        Ok(())
    }

    /// The record while the install runs: what is there now, in state `busy`.
    fn begin(
        plan: &ManualPlan,
        install_dir: &std::path::Path,
        existing: Option<ServerRecord>,
        busy: &str,
    ) -> ServerRecord {
        let now = unix_now();
        match existing {
            Some(record) => ServerRecord {
                actual_state: busy.to_owned(),
                updated_at: now,
                ..record
            },
            None => ServerRecord {
                server_id: plan.server_id.to_string(),
                game_id: plan.game_id.clone(),
                install_dir: install_dir.to_string_lossy().into_owned(),
                desired_state: crate::reconcile::DESIRED_STOPPED.to_owned(),
                actual_state: busy.to_owned(),
                build_version: None,
                definition_json: NO_DEFINITION.to_owned(),
                config_hash: String::new(),
                updated_at: now,
            },
        }
    }

    async fn place_and_discover(
        &self,
        command_id: Uuid,
        plan: &ManualPlan,
        record: &ServerRecord,
        previous_version: Option<String>,
        saves: SavePaths,
        sink: &dyn ProgressSink,
    ) -> Result<ManualInstalled, InstallError> {
        let command = command_id.hyphenated().to_string();
        let staging = Arc::new(Confined::create_root(&self.config.staging_root)?);
        let install = Arc::new(Confined::open_root(&record.install_dir)?);
        let outcome = self
            .steps(
                &command,
                plan,
                record,
                previous_version,
                saves,
                &staging,
                &install,
                sink,
            )
            .await;
        let _ = staging.remove(&command);
        let _ = install.remove(&format!("{STAGING_DIR}/{command}"));
        outcome
    }

    #[allow(clippy::too_many_arguments)]
    async fn steps(
        &self,
        command: &str,
        plan: &ManualPlan,
        record: &ServerRecord,
        previous_version: Option<String>,
        saves: SavePaths,
        staging: &Arc<Confined>,
        install: &Arc<Confined>,
        sink: &dyn ProgressSink,
    ) -> Result<ManualInstalled, InstallError> {
        let artifact = &plan.artifact;
        let expected = Digest::from_hex(hash_algorithm(artifact.hash_kind), &artifact.hash)
            .map_err(|e| InstallError::InvalidPlan(e.to_string()))?;
        let source = self.sources.open(&artifact.source)?;
        staging.create_dir_all(command)?;
        let artifact_rel = format!("{command}/artifact");

        sink.report("downloading", Some(0), "downloading the file")
            .await;
        self.downloader
            .fetch(&*source, staging, &artifact_rel, artifact.max_bytes, sink)
            .await?;
        if sink.is_canceled() {
            return Err(InstallError::Canceled);
        }

        sink.report("verifying", None, "checking the file hash")
            .await;
        let verified = {
            let (staging, rel, expected) = (Arc::clone(staging), artifact_rel.clone(), expected);
            blocking(move || verify_staged(&staging, &rel, &expected)).await
        };
        let sha256 = match verified {
            Ok(sha256) => sha256,
            Err(error) => {
                if matches!(error, InstallError::HashMismatch) {
                    let _ = staging.remove(command);
                }
                return Err(error);
            }
        };

        sink.report("placing", None, "placing the files").await;
        let placed = {
            let (staging, install) = (Arc::clone(staging), Arc::clone(install));
            let (rel, command, layout) = (artifact_rel, command.to_owned(), plan.layout.clone());
            let artifact_sha256 = sha256.clone();
            let (contents, version) = (contents(record)?, plan.version.clone());
            let expected = Digest::from_hex(hash_algorithm(artifact.hash_kind), &artifact.hash)
                .map_err(|e| InstallError::InvalidPlan(e.to_string()))?;
            let max_download = artifact.max_bytes;
            blocking(move || {
                let file = staging.open_read(&rel)?;
                place(
                    &install,
                    file,
                    &layout,
                    &expected,
                    &artifact_sha256,
                    max_download,
                    &command,
                    &contents,
                    &saves,
                    previous_version,
                    &version,
                )
            })
            .await?
        };
        report_kept(&placed, &record.server_id, sink).await;
        self.env
            .hand_back(std::path::Path::new(&record.install_dir))?;

        self.state
            .servers
            .set_installed(
                &record.server_id,
                InstalledRelease {
                    game_id: &record.game_id,
                    definition_json: Some(&record.definition_json),
                    build_version: &plan.version,
                },
                unix_now(),
            )
            .await?;
        let installed_record = self
            .state
            .servers
            .get(&record.server_id)
            .await?
            .unwrap_or_else(|| record.clone());

        let discovered_files = match plan.discovery.as_ref().filter(|d| d.enabled) {
            Some(spec) => {
                match Discovery::new(&*self.runtime, &installed_record, spec)
                    .run(install, sink)
                    .await
                {
                    Ok(files) => files,
                    Err(InstallError::Canceled) => return Err(InstallError::Canceled),
                    Err(error) => {
                        tracing::warn!(%error, server = %record.server_id, "first-run discovery failed");
                        sink.report(
                            "discovery",
                            None,
                            &format!("first-run discovery failed: {error}"),
                        )
                        .await;
                        Vec::new()
                    }
                }
            }
            None => Vec::new(),
        };
        if !discovered_files.is_empty() {
            self.env
                .hand_back(std::path::Path::new(&record.install_dir))?;
        }
        if plan.discovery.as_ref().is_some_and(|d| d.enabled) {
            // Only the last message of an activity is kept.
            report_kept(&placed, &record.server_id, sink).await;
        }

        Ok(ManualInstalled {
            build_version: plan.version.clone(),
            artifact_sha256: sha256,
            previous_kept: placed.previous,
            discovered_files,
        })
    }
}

/// Runs blocking file work off the async threads.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, InstallError> + Send + 'static,
) -> Result<T, InstallError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| InstallError::Task)?
}

/// Hashes the staged artifact; returns its SHA-256 (hex) when it matches `expected`.
fn verify_staged(staging: &Confined, rel: &str, expected: &Digest) -> Result<String, InstallError> {
    let file = staging.open_read(rel)?;
    match hash::verify(file, expected) {
        Ok(()) => {}
        Err(hash::VerifyError::Mismatch(_)) => return Err(InstallError::HashMismatch),
        Err(hash::VerifyError::Io(error)) => return Err(error.into()),
    }
    if expected.algorithm() == HashAlgorithm::Sha256 {
        return Ok(expected.to_hex());
    }
    let file = staging.open_read(rel)?;
    Ok(hash::digest_reader(file, HashAlgorithm::Sha256)?.to_hex())
}

/// Most files that one message names.
const MAX_NAMED: usize = 3;

/// `files` for a message: how many, and the first of them.
fn named(files: &[String]) -> String {
    let first = files.iter().take(MAX_NAMED).cloned().collect::<Vec<_>>();
    let more = files.len() - first.len();
    let more = if more == 0 {
        String::new()
    } else {
        format!(" and {more} more")
    };
    format!("{}{more}", first.join(", "))
}

/// Says what an install or a rollback did with files that somebody may look for. It is one
/// message, since an activity shows only its last one. Where moved files are comes first, so a
/// message that is cut off still says it.
async fn report_kept(merged: &Merged, server: &str, sink: &dyn ProgressSink) {
    let mut parts = Vec::new();
    if !merged.moved.is_empty() {
        let count = merged.moved.len();
        tracing::info!(%server, count, files = %named(&merged.moved), "moved changed files away");
        parts.push(format!(
            "files changed or added on this host are now in {}",
            named(&merged.moved)
        ));
    }
    if let Some(dir) = &merged.set_aside {
        tracing::warn!(%server, %dir, "kept folders that an older Woven replaced");
        parts.push(format!(
            "files that an earlier update replaced, with any saves in them, are now in {dir}"
        ));
    }
    if !merged.kept.is_empty() {
        let count = merged.kept.len();
        tracing::info!(%server, count, files = %named(&merged.kept), "left changed files in place");
        parts.push(format!(
            "changed files left as they are: {}",
            named(&merged.kept)
        ));
    }
    if !parts.is_empty() {
        sink.report("placing", None, &parts.join("; ")).await;
    }
}

/// What the definition says about the files of an install on this host.
struct Contents {
    /// The files it runs as programs. A script or jar is only read by its interpreter.
    programs: Vec<String>,
    /// The folder of an archive that holds the server files.
    folder: Option<String>,
}

fn contents(record: &ServerRecord) -> Result<Contents, InstallError> {
    let definition =
        launch::definition(record).map_err(|e| InstallError::InvalidPlan(e.to_string()))?;
    let steps = definition.launch.iter();
    let mut programs = steps
        .filter(|step| step.interpreter.is_none())
        .filter(|step| step.os.is_none_or(|os| os == Os::current()))
        .map(|step| validate_relative(&step.executable).map_err(|e| FsError::from(e).into()))
        .collect::<Result<Vec<_>, InstallError>>()?;
    programs.sort_unstable();
    programs.dedup();
    let folder = definition.archive_folder.as_ref();
    Ok(Contents {
        programs,
        folder: folder
            .and_then(|f| f.for_os(Os::current()))
            .map(str::to_owned),
    })
}

/// The staged folder that `folder` names below `stage`; its part `*` is the only folder at its
/// place.
fn find_folder(install: &Confined, stage: &str, folder: &str) -> Result<String, InstallError> {
    let missing = || InstallError::ArchiveFolder(folder.to_owned());
    let mut at = stage.to_owned();
    for part in folder.split('/') {
        let entries = install.sub(&at)?.list_dir("")?;
        let mut folders = entries
            .into_iter()
            .filter(|e| e.kind == EntryKind::Dir && (part == "*" || e.name == part));
        let (Some(found), None) = (folders.next(), folders.next()) else {
            return Err(missing());
        };
        at = format!("{at}/{}", found.name);
    }
    Ok(at)
}

/// Gives the staged `file` execute bits, if it was part of the artifact and has none. Zip files
/// made on Windows and single files carry none.
#[cfg(unix)]
fn allow_running(install: &Confined, file: &str) -> Result<(), InstallError> {
    match install.make_executable(file) {
        Ok(_) => Ok(()),
        Err(FsError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)]
const fn allow_running(_: &Confined, _: &str) -> Result<(), InstallError> {
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn place(
    install: &Confined,
    mut file: std::fs::File,
    layout: &Layout,
    expected: &Digest,
    artifact_sha256: &str,
    max_download: u64,
    command: &str,
    contents: &Contents,
    saves: &SavePaths,
    installed_version: Option<String>,
    version: &str,
) -> Result<Merged, InstallError> {
    let recovered = merge::recover(install, installed_version.as_deref())?;
    let (installed_version, undone) = match recovered {
        Some(recovered) => (recovered.version, recovered.merged),
        None => (installed_version, Merged::default()),
    };
    install.create_dir_all(STAGING_DIR)?;
    let stage = format!("{STAGING_DIR}/{command}");
    if install.kind(&stage)?.is_some() {
        install.remove(&stage)?;
    }
    let (root, hashes) = match layout {
        Layout::Binary { path } => {
            let path = validate_relative(path).map_err(FsError::from)?;
            let staged = format!("{stage}/{path}");
            let (folder, _) = staged.rsplit_once('/').unwrap_or((&stage, ""));
            install.create_dir_all(folder)?;
            let mut out = AtomicFile::create_verified(install, &staged, expected.clone())?;
            std::io::copy(&mut file, &mut out).map_err(|e| FsError::Io {
                path: staged.clone(),
                source: e,
            })?;
            out.commit().map_err(|e| match e {
                FsError::HashMismatch { .. } => InstallError::HashMismatch,
                other => other.into(),
            })?;
            if contents.programs.contains(&path) {
                allow_running(install, &staged)?;
            }
            let hashes = HashMap::from([(path, artifact_sha256.to_owned())]);
            (stage, hashes)
        }
        Layout::Archive {
            strip_components,
            max_extracted_bytes,
        } => {
            let mut head = [0u8; 512];
            let read = read_up_to(&mut file, &mut head)?;
            let kind = ArchiveKind::detect(&head[..read]).ok_or(InstallError::NotAnArchive)?;
            file.seek(SeekFrom::Start(0))?;
            let cap = max_extracted_bytes.unwrap_or_else(|| max_download.saturating_mul(10));
            let options = ExtractOptions {
                limits: Limits {
                    max_total_bytes: cap,
                    max_file_bytes: cap,
                    ..Limits::default()
                },
                links: LinkPolicy::Reject,
                strip_components: usize::try_from(*strip_components).unwrap_or(usize::MAX),
                keep_times: false,
            };
            let (_, hashes) = archive::extract_hashed(&mut file, kind, install, &stage, &options)?;
            if install.sub(&stage)?.list_dir("")?.is_empty() {
                return Err(InstallError::EmptyArchive);
            }
            let root = match &contents.folder {
                Some(folder) => find_folder(install, &stage, folder)?,
                None => stage.clone(),
            };
            let entries = install.sub(&root)?.list_dir("")?;
            if entries.is_empty() {
                return Err(InstallError::EmptyArchive);
            }
            if entries.iter().any(|e| is_reserved(&e.name)) {
                return Err(InstallError::ReservedPath);
            }
            for program in &contents.programs {
                allow_running(install, &format!("{root}/{program}"))?;
            }
            // The hashes have the paths of the whole archive.
            let folder = root.strip_prefix(&stage).unwrap_or_default();
            let folder = folder.trim_start_matches('/').to_owned();
            let below = |path: &str| -> Option<String> {
                if folder.is_empty() {
                    return Some(path.to_owned());
                }
                let rest = path.strip_prefix(&folder)?.strip_prefix('/')?;
                Some(rest.to_owned())
            };
            let hashes = hashes
                .iter()
                .filter_map(|(path, hash)| Some((below(path)?, hash.to_hex())))
                .collect();
            (root, hashes)
        }
    };
    let staged = Staged {
        root: &root,
        hashes,
    };
    let mut merged = merge::merge(install, &staged, saves, installed_version, version)?;
    merged.add(undone);
    Ok(merged)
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
