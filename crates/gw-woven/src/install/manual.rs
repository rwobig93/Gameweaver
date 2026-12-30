//! The manual install and update flow.
//!
//! Order of work, and what each step guarantees:
//!
//! 1. The plan is validated, the license acceptance, the Java requirement and the presence of
//!    .NET are checked. A refusal here happens before the server is stopped or a byte is
//!    downloaded.
//! 2. A running server is stopped through the runtime (or the install is refused).
//! 3. The artifact is downloaded into Woven's own staging directory, which the game account
//!    cannot write, and its hash is verified there. A mismatch deletes the staging copy.
//! 4. The verified artifact is placed into the server directory through `Confined`: a binary
//!    is copied with the hash checked again as it is written, an archive is extracted with
//!    `gw_common::archive` (zip-slip, links, entry and size caps, ratio cap).
//!    On Linux the programs of the definition then get execute bits when the artifact has none.
//! 5. Entries the new files replace move to `.gameweaver/previous` first, with a manifest, so
//!    [`ManualInstaller::rollback`] can put them back. A folder at the top of the artifact (or
//!    of its `archive_folder`) is replaced as a whole, with what the game wrote into it. Every
//!    other entry of the server directory stays.
//! 6. Optionally the server runs once so the game writes its default files.

use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::Arc;

use gw_common::archive::{self, ArchiveKind, ExtractOptions, Limits, LinkPolicy};
use gw_common::atomic::{self, AtomicFile};
use gw_common::fs_meta::EntryKind;
use gw_common::hash::{self, Digest, HashAlgorithm};
use gw_common::paths::{Confined, FsError, validate_relative};
use gw_gamedef::{Definition, Os};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::discovery::Discovery;
use super::download::{Downloader, SourceFactory};
use super::requirements::{self, CommandJavaProbe, JavaProbe};
use super::{
    InstallEnv, InstallError, Layout, ManualPlan, ProgressSink, hash_algorithm, is_reserved,
};
use crate::runtime::{Runtime, launch};
use crate::state::{InstalledRelease, NO_DEFINITION, ServerRecord, StateStore, unix_now};

/// Staging trees of the server directory.
const STAGING_DIR: &str = ".gameweaver/staging";
/// Where replaced files wait for a rollback.
const PREVIOUS_DIR: &str = ".gameweaver/previous";
/// What the previous directory holds.
const MANIFEST: &str = ".gameweaver/previous/manifest.json";
/// Largest manifest read back.
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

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

/// The manifest of the `previous` directory.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PreviousManifest {
    /// Build version the replaced files belonged to.
    version: Option<String>,
    /// Paths that existed and now wait in the previous directory.
    replaced: Vec<String>,
    /// Paths the install created.
    added: Vec<String>,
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
            self.stop_for_install(record, plan.stop_first).await?;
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
        let record = ServerRecord {
            definition_json: serde_json::to_string(definition)
                .map_err(|e| InstallError::InvalidPlan(format!("the game definition: {e}")))?,
            game_id: plan.game_id.clone(),
            ..record
        };

        let outcome = self
            .place_and_discover(command_id, plan, &record, previous_version, sink)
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

    /// Put the files an update replaced back. The server must be stopped.
    pub async fn rollback(&self, server_id: Uuid) -> Result<(), InstallError> {
        let id = server_id.to_string();
        let record = self
            .state
            .servers
            .get(&id)
            .await?
            .ok_or(InstallError::NoPrevious)?;
        self.stop_for_install(&record, false).await?;
        let dir = PathBuf::from(&record.install_dir);
        let manifest = blocking(move || {
            let install = Confined::open_root(&dir)?;
            restore_previous(&install)
        })
        .await?;
        let mut restored = record;
        restored.build_version = manifest.version;
        restored.updated_at = unix_now();
        self.state.servers.upsert(&restored).await?;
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
            if install.kind(PREVIOUS_DIR)?.is_some() {
                install.remove(PREVIOUS_DIR)?;
            }
            Ok(())
        })
        .await
    }

    async fn stop_for_install(
        &self,
        record: &ServerRecord,
        stop_first: bool,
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
            let contents = contents(record)?;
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
                    max_download,
                    &command,
                    &contents,
                    previous_version,
                )
            })
            .await?
        };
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

        Ok(ManualInstalled {
            build_version: plan.version.clone(),
            artifact_sha256: sha256,
            previous_kept: placed.previous_kept,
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

struct Placed {
    previous_kept: bool,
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
    max_download: u64,
    command: &str,
    contents: &Contents,
    previous_version: Option<String>,
) -> Result<Placed, InstallError> {
    install.create_dir_all(STAGING_DIR)?;
    let stage = format!("{STAGING_DIR}/{command}");
    if install.kind(&stage)?.is_some() {
        install.remove(&stage)?;
    }
    let moves = match layout {
        Layout::Binary { path } => {
            install.create_dir_all(&stage)?;
            let staged = format!("{stage}/artifact");
            let mut out = AtomicFile::create_verified(install, &staged, expected.clone())?;
            std::io::copy(&mut file, &mut out).map_err(|e| FsError::Io {
                path: staged.clone(),
                source: e,
            })?;
            out.commit().map_err(|e| match e {
                FsError::HashMismatch { .. } => InstallError::HashMismatch,
                other => other.into(),
            })?;
            let path = validate_relative(path).map_err(FsError::from)?;
            if contents.programs.contains(&path) {
                allow_running(install, &staged)?;
            }
            vec![(staged, path)]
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
            };
            archive::extract(&mut file, kind, install, &stage, &options)?;
            if install.sub(&stage)?.list_dir("")?.is_empty() {
                return Err(InstallError::EmptyArchive);
            }
            let root = match &contents.folder {
                Some(folder) => find_folder(install, &stage, folder)?,
                None => stage,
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
            entries
                .into_iter()
                .map(|e| (format!("{root}/{}", e.name), e.name))
                .collect()
        }
    };
    swap(install, &moves, previous_version)?;
    Ok(Placed {
        previous_kept: true,
    })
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

/// Moves what the new files replace into the previous directory, then moves the new files in.
/// A failure part way puts everything back.
fn swap(
    install: &Confined,
    moves: &[(String, String)],
    previous_version: Option<String>,
) -> Result<(), InstallError> {
    if install.kind(PREVIOUS_DIR)?.is_some() {
        install.remove(PREVIOUS_DIR)?;
    }
    install.create_dir_all(PREVIOUS_DIR)?;
    let mut manifest = PreviousManifest {
        version: previous_version,
        ..PreviousManifest::default()
    };
    for (_, to) in moves {
        if install.kind(to)?.is_some() {
            manifest.replaced.push(to.clone());
        } else {
            manifest.added.push(to.clone());
        }
    }
    let bytes = serde_json::to_vec(&manifest)
        .map_err(|e| InstallError::Io(std::io::Error::other(e.to_string())))?;
    atomic::write(install, MANIFEST, &bytes)?;

    let applied = (|| -> Result<(), InstallError> {
        for path in &manifest.replaced {
            let kept = format!("{PREVIOUS_DIR}/{path}");
            if let Some(parent) = parent_of(&kept) {
                install.create_dir_all(parent)?;
            }
            install.rename(path, &kept)?;
        }
        for (from, to) in moves {
            if let Some(parent) = parent_of(to) {
                install.create_dir_all(parent)?;
            }
            install.rename(from, to)?;
        }
        Ok(())
    })();
    if let Err(error) = applied {
        let _ = restore_previous(install);
        return Err(error);
    }
    Ok(())
}

/// Puts the files listed in the manifest back and removes the previous directory.
fn restore_previous(install: &Confined) -> Result<PreviousManifest, InstallError> {
    if install.kind(MANIFEST)?.is_none() {
        return Err(InstallError::NoPrevious);
    }
    let mut text = Vec::new();
    install
        .open_read(MANIFEST)?
        .take(MAX_MANIFEST_BYTES)
        .read_to_end(&mut text)?;
    let manifest: PreviousManifest = serde_json::from_slice(&text)
        .map_err(|e| InstallError::Io(std::io::Error::other(e.to_string())))?;
    for path in manifest.added.iter().chain(&manifest.replaced) {
        let path = validate_relative(path).map_err(FsError::from)?;
        if is_reserved(&path) {
            return Err(InstallError::ReservedPath);
        }
    }
    for path in &manifest.added {
        if install.kind(path)?.is_some() {
            install.remove(path)?;
        }
    }
    for path in &manifest.replaced {
        let kept = format!("{PREVIOUS_DIR}/{path}");
        if install.kind(&kept)?.is_none() {
            continue;
        }
        if install.kind(path)?.is_some() {
            install.remove(path)?;
        }
        if let Some(parent) = parent_of(path) {
            install.create_dir_all(parent)?;
        }
        install.rename(&kept, path)?;
    }
    install.remove(PREVIOUS_DIR)?;
    Ok(manifest)
}
