//! Installing, updating and validating Steam game servers with `SteamCMD`.
//!
//! One install ([`SteamInstaller::install`]):
//!
//! 1. A running server is stopped through the runtime; the server goes to `installing` (first
//!    install) or `updating`.
//! 2. Pre-flight: enough free disk space for the game's size estimate, or `[steamcmd]
//!    min_free_gb` when there is none.
//! 3. `SteamCMD` is made available for the login ([`bootstrap`]).
//! 4. Links in the install directory are removed (a game could plant one to make `SteamCMD`
//!    write elsewhere), then [`runner`] runs `SteamCMD` as the `SteamCMD` account with a
//!    one-use runscript. An interrupted update is retried up to twice.
//! 5. Links are checked again: one that appeared during the run fails the command.
//! 6. The build id in `steamapps/appmanifest_<app>.acf` becomes the server's build version and
//!    the files are handed back to the game account.
//!
//! The server goes to `stopped`, or back to `not_installed` when a first install failed.

pub mod bootstrap;
pub mod client;
pub mod errors;
pub mod layout;
pub mod manifest;
#[cfg(unix)]
pub mod relay;
pub mod runner;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gw_common::paths::{Confined, PlantedLink};
use gw_gamedef::Definition;
use gw_protocol::steam::SteamSource;
use uuid::Uuid;

pub use self::bootstrap::Bootstrap;
pub use self::errors::SteamError;
pub use self::layout::SteamLayout;
pub use self::runner::{RunEvents, RunSpec, Runner};
use crate::install::InstallEnv;
use crate::runtime::{Runtime, RuntimeError, launch};
use crate::state::{InstalledRelease, NO_DEFINITION, ServerRecord, StateStore, unix_now};

/// Default `[steamcmd] min_free_gb`.
pub const DEFAULT_MIN_FREE_GB: u64 = 20;
/// Retries after an interrupted update.
const MAX_RETRIES: u32 = 2;
/// Waits before each retry.
const RETRY_DELAYS: [Duration; 2] = [Duration::from_secs(10), Duration::from_secs(30)];
/// Head-room on top of a size estimate.
const ESTIMATE_MARGIN_PERCENT: u64 = 10;

const STATE_INSTALLING: &str = "installing";
const STATE_UPDATING: &str = "updating";
const STATE_NOT_INSTALLED: &str = "not_installed";
const STATE_STOPPED: &str = "stopped";

/// One install, update or validation.
#[derive(Debug, Clone)]
pub struct SteamJob {
    /// The server.
    pub server_id: Uuid,
    /// The game definition id.
    pub game_id: String,
    /// What the server handed out for the command.
    pub source: SteamSource,
    /// The command's branch, which wins over the source's.
    pub branch: Option<String>,
    /// Verify every file (repair).
    pub validate: bool,
}

/// What a finished job reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteamInstalled {
    /// The Steam build id now installed.
    pub build_version: String,
    /// The app.
    pub app_id: u32,
    /// Links removed from the install directory before the run.
    pub removed_links: u32,
}

/// Free space of the file system holding a path.
pub trait DiskSpace: Send + Sync {
    /// Bytes available to unprivileged users, when known.
    fn available(&self, path: &Path) -> Option<u64>;
}

/// [`DiskSpace`] of the host, from the mounted disks.
#[derive(Debug, Clone, Copy, Default)]
pub struct HostDisks;

impl DiskSpace for HostDisks {
    fn available(&self, path: &Path) -> Option<u64> {
        let disks = sysinfo::Disks::new_with_refreshed_list().ok()?;
        disks
            .iter()
            .filter(|d| path.starts_with(d.mount_point()))
            .max_by_key(|d| d.mount_point().as_os_str().len())
            .map(sysinfo::Disk::available_space)
    }
}

/// Installs, updates and validates Steam game servers.
pub struct SteamInstaller {
    runtime: Arc<dyn Runtime>,
    state: StateStore,
    env: Arc<dyn InstallEnv>,
    bootstrap: Bootstrap,
    runner: Runner,
    disks: Arc<dyn DiskSpace>,
    min_free_bytes: u64,
    retry_delays: [Duration; 2],
}

impl std::fmt::Debug for SteamInstaller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SteamInstaller")
            .field("runner", &self.runner)
            .finish_non_exhaustive()
    }
}

impl SteamInstaller {
    /// An installer stopping servers through `runtime` and recording them in `state`.
    pub fn new(
        runtime: Arc<dyn Runtime>,
        state: StateStore,
        env: Arc<dyn InstallEnv>,
        bootstrap: Bootstrap,
        runner: Runner,
    ) -> Self {
        Self {
            runtime,
            state,
            env,
            bootstrap,
            runner,
            disks: Arc::new(HostDisks),
            min_free_bytes: DEFAULT_MIN_FREE_GB * 1024 * 1024 * 1024,
            retry_delays: RETRY_DELAYS,
        }
    }

    /// Require `gb` GiB free when the game has no size estimate.
    #[must_use]
    pub const fn with_min_free_gb(mut self, gb: u64) -> Self {
        self.min_free_bytes = gb.saturating_mul(1024 * 1024 * 1024);
        self
    }

    /// Read free space from `disks`.
    #[must_use]
    pub fn with_disks(mut self, disks: Arc<dyn DiskSpace>) -> Self {
        self.disks = disks;
        self
    }

    /// Wait `delays` before the retries (tests).
    #[must_use]
    pub const fn with_retry_delays(mut self, delays: [Duration; 2]) -> Self {
        self.retry_delays = delays;
        self
    }

    /// Runs `job`. The stored definition changes only when the run succeeded, together with the
    /// build version, so an update that fails or is interrupted leaves the old one.
    pub async fn install(
        &self,
        job: &SteamJob,
        events: &dyn RunEvents,
    ) -> Result<SteamInstalled, SteamError> {
        use gw_protocol::limits::Validate as _;
        job.source
            .validate()
            .map_err(|e| SteamError::SourceUnavailable(e.to_string()))?;
        let id = job.server_id.to_string();
        let existing = self.state.servers.get(&id).await.map_err(|e| io(&e))?;
        if let Some(record) = &existing {
            let next = Self::definition(job)?.and_then(|text| Definition::from_json(&text).ok());
            self.stop_first(record, next.as_ref()).await?;
        }
        let install_dir = match &existing {
            Some(record) => PathBuf::from(&record.install_dir),
            None => self
                .env
                .prepare_server_dir(job.server_id)
                .map_err(|e| SteamError::Io(e.to_string()))?,
        };
        let first = !existing.as_ref().is_some_and(ServerRecord::is_installed);
        let busy = if first {
            STATE_INSTALLING
        } else {
            STATE_UPDATING
        };
        let definition = Self::definition(job)?;
        let record = Self::begin(job, &install_dir, existing, busy);
        self.state
            .servers
            .upsert(&record)
            .await
            .map_err(|e| io(&e))?;

        let mut outcome = self.run(job, &install_dir, first, events).await;
        if let Ok(done) = &outcome {
            let release = InstalledRelease {
                game_id: &job.game_id,
                definition_json: definition.as_deref(),
                build_version: &done.build_version,
            };
            // Without the new definition the server would start as before the update.
            if let Err(error) = self
                .state
                .servers
                .set_installed(&id, release, unix_now())
                .await
            {
                outcome = Err(io(&error));
            }
        }
        let settled = if outcome.is_err() && first {
            STATE_NOT_INSTALLED
        } else {
            STATE_STOPPED
        };
        if let Err(error) = self
            .state
            .servers
            .set_actual_state(&id, settled, unix_now())
            .await
        {
            tracing::warn!(%error, server = %id, "cannot record the state after a Steam install");
        }
        if outcome.is_ok()
            && let Err(error) = self.env.hand_back(&install_dir)
        {
            tracing::warn!(%error, server = %id, "cannot hand the installed files to the game account");
        }
        outcome
    }

    async fn run(
        &self,
        job: &SteamJob,
        install_dir: &Path,
        first: bool,
        events: &dyn RunEvents,
    ) -> Result<SteamInstalled, SteamError> {
        self.check_space(job, install_dir, first)?;
        let home = job.source.login.home_name();
        events
            .progress("preparing", None, "Preparing SteamCMD")
            .await;
        self.bootstrap.ensure(&home).await?;
        let removed = remove_links(job.server_id, install_dir).await?;
        let spec = RunSpec {
            app_id: job.source.app_id,
            login: job.source.login.clone(),
            branch: job.branch.clone().or_else(|| job.source.branch.clone()),
            validate: job.validate,
            install_dir: install_dir.to_path_buf(),
        };
        let mut attempt = 0;
        loop {
            match self.runner.run(&spec, events).await {
                Ok(_) => break,
                Err(error) if error.is_transient() && attempt < MAX_RETRIES => {
                    let delay = self.retry_delays[attempt as usize];
                    attempt += 1;
                    tracing::warn!(
                        server = %job.server_id,
                        code = error.code(),
                        attempt,
                        "SteamCMD was interrupted; retrying"
                    );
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
                        () = events.canceled() => return Err(SteamError::Canceled),
                    }
                }
                Err(error) => return Err(error),
            }
        }
        let planted = remove_links(job.server_id, install_dir).await?;
        if planted > 0 {
            return Err(SteamError::LinkPlanted(format!(
                "{planted} link(s) removed from {}",
                install_dir.display()
            )));
        }
        let dir = install_dir.to_path_buf();
        let app_id = job.source.app_id;
        let build = tokio::task::spawn_blocking(move || {
            let root = Confined::open_root(&dir)
                .map_err(|e| SteamError::ManifestMissing(e.to_string()))?;
            manifest::read_build_id(&root, app_id)
        })
        .await
        .map_err(|e| SteamError::Io(e.to_string()))??;
        Ok(SteamInstalled {
            build_version: build,
            app_id,
            removed_links: u32::try_from(removed).unwrap_or(u32::MAX),
        })
    }

    fn check_space(&self, job: &SteamJob, dir: &Path, first: bool) -> Result<(), SteamError> {
        let estimate = job
            .source
            .size_estimate_bytes
            .map(|b| b.saturating_add(b / 100 * ESTIMATE_MARGIN_PERCENT));
        // An update needs room for the changed files only; the estimate of the whole game
        // bounds it from above.
        let needed = match (estimate, first) {
            (Some(bytes), true) => bytes,
            (Some(bytes), false) => bytes.min(self.min_free_bytes),
            (None, _) => self.min_free_bytes,
        };
        let Some(available) = self.disks.available(dir) else {
            tracing::warn!(path = %dir.display(), "cannot read the free disk space; installing anyway");
            return Ok(());
        };
        if available < needed {
            return Err(SteamError::DiskFull(format!(
                "{} GiB free at {}, {} GiB needed",
                available / (1024 * 1024 * 1024),
                dir.display(),
                needed.div_ceil(1024 * 1024 * 1024)
            )));
        }
        Ok(())
    }

    async fn stop_first(
        &self,
        record: &ServerRecord,
        next: Option<&Definition>,
    ) -> Result<(), SteamError> {
        let runtime = |e: &dyn std::fmt::Display| SteamError::Runtime(e.to_string());
        if !self
            .runtime
            .status(record)
            .await
            .map_err(|e| runtime(&e))?
            .is_alive()
        {
            return Ok(());
        }
        // It has to start again afterward, without a person who asks for it.
        self.runtime
            .check_first_start(record, next)
            .map_err(|e| match e {
                RuntimeError::FirstStartNeeded(_) => SteamError::FirstStartNeeded(e.to_string()),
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
            return Err(SteamError::Runtime(
                "the server did not stop before the Steam update".to_owned(),
            ));
        }
        Ok(())
    }

    /// The definition the job brings; `None` keeps the stored one.
    fn definition(job: &SteamJob) -> Result<Option<String>, SteamError> {
        match &job.source.definition {
            Some(value) if value.is_object() => serde_json::to_string(value)
                .map(Some)
                .map_err(|e| SteamError::SourceUnavailable(e.to_string())),
            Some(_) => Err(SteamError::SourceUnavailable(
                "the game definition is not an object".to_owned(),
            )),
            None => Ok(None),
        }
    }

    /// The record while the install runs: what is there now, in state `busy`.
    fn begin(
        job: &SteamJob,
        install_dir: &Path,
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
                server_id: job.server_id.to_string(),
                game_id: job.game_id.clone(),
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
}

fn io(error: &crate::state::StateError) -> SteamError {
    SteamError::Io(error.to_string())
}

/// Removes every symbolic link, junction and hard-linked file below `dir` and logs each one;
/// returns how many were removed.
pub async fn remove_links(server_id: Uuid, dir: &Path) -> Result<usize, SteamError> {
    let dir = dir.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let root = Confined::open_root(&dir)
            .map_err(|e| SteamError::Io(format!("open {}: {e}", dir.display())))?;
        let log = |links: &[PlantedLink]| {
            for link in links {
                tracing::warn!(
                    server = %server_id,
                    path = %link.path,
                    kind = ?link.kind,
                    "removed a link from the install directory before SteamCMD"
                );
            }
        };
        match root.remove_planted_links("") {
            Ok(links) => {
                log(&links);
                Ok(links.len())
            }
            Err(error) => {
                log(&error.removed);
                Err(SteamError::Io(format!(
                    "check {} for links: {}",
                    dir.display(),
                    error.source
                )))
            }
        }
    })
    .await
    .map_err(|e| SteamError::Io(e.to_string()))?
}

#[cfg(test)]
mod fake;
#[cfg(test)]
mod owner_check;
#[cfg(test)]
mod tests;
