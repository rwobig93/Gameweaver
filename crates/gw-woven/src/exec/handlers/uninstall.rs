//! `server_uninstall`: stop a server and forget it on this host.
//!
//! The steps, each safe to repeat, so a command that failed part-way completes on the next
//! attempt and a server this host no longer knows succeeds:
//!
//! 1. Stop every launch step through the runtime and check nothing of the server still runs
//! 2. Remove the launch files named after the server's launch instances (Linux spec
//!    directories and leftover secrets, Windows spec files and shim logs); a failure here is
//!    logged only
//! 3. With `delete_data`, remove `<servers_root>/<server id>` through a [`Confined`] handle of
//!    `servers_root`: links are removed as links and never followed, so nothing outside the
//!    server's directory is touched. A stored install directory anywhere else is left alone
//! 4. Clear the runtime, reconciler and server rows; the server row goes last, so a failure
//!    before it leaves the server known and the command can run again
//!
//! Backups live under `backups_root` and are never touched here; the server deletes them
//! with `backup_delete` when the deletion asked for it.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use gw_common::paths::{Confined, FsError};
use gw_protocol::command::CommandKind;
use uuid::Uuid;

use super::{Handler, HandlerRegistry, HandlerResult};
use crate::exec::{CommandContext, CommandError, codes as exec_codes};
use crate::reconcile::DESIRED_STOPPED;
use crate::runtime::isolation::IsolationConfig;
use crate::runtime::{Runtime, RuntimeError, launch};
use crate::state::{StateStore, unix_now};

/// How often a long uninstall tells the watchdog it is alive.
const TOUCH_INTERVAL: Duration = Duration::from_secs(5);

/// Failure codes of `server_uninstall`, besides the executor's.
pub mod codes {
    /// A process of the server still runs after the stop, or a launch of it is still
    /// recorded; nothing was removed.
    pub const SERVER_RUNNING: &str = "server_running";
    /// The server's directory could not be removed completely; what is left stays until the
    /// command runs again.
    pub const UNINSTALL_FAILED: &str = "uninstall_failed";
}

/// A directory of per-launch files named `<instance><suffix>`, where the instance is
/// `<server id>` or `<server id>-s<n>` ([`gw_shim::spec::instance_name`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchFiles {
    /// The directory.
    pub dir: PathBuf,
    /// What follows the instance name: `""` for a directory, `".json"` for a file.
    pub suffix: &'static str,
}

impl LaunchFiles {
    /// Files `<instance><suffix>` in `dir`.
    pub fn new(dir: impl Into<PathBuf>, suffix: &'static str) -> Self {
        Self {
            dir: dir.into(),
            suffix,
        }
    }

    /// Whether `name` is one of these files of `server_id`.
    fn belongs_to(&self, name: &str, server_id: Uuid) -> bool {
        name.strip_suffix(self.suffix)
            .and_then(gw_shim::spec::parse_instance)
            .is_some_and(|(id, _)| id == server_id)
    }
}

/// Where an uninstall removes files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UninstallPaths {
    /// Parent of every server directory; only `<servers_root>/<server id>` is removed.
    pub servers_root: PathBuf,
    /// Per-launch files of the runtime.
    pub launch_files: Vec<LaunchFiles>,
}

impl UninstallPaths {
    /// The layout of this host's runtime.
    pub fn for_host(config: &IsolationConfig) -> Self {
        let launch_files = if cfg!(windows) {
            vec![
                LaunchFiles::new(config.windows_launch_dir(), ".json"),
                LaunchFiles::new(config.woven_root.join("logs").join("shim"), ".log"),
            ]
        } else {
            vec![
                LaunchFiles::new(&config.runtime_dir, ""),
                LaunchFiles::new(&config.secret_dir, ".secret"),
            ]
        };
        Self {
            servers_root: config.servers_root.clone(),
            launch_files,
        }
    }
}

/// Stops and forgets servers.
#[derive(Debug, Clone)]
pub struct Uninstaller {
    state: StateStore,
    runtime: Arc<dyn Runtime>,
    paths: UninstallPaths,
}

impl Uninstaller {
    /// An uninstaller over `state` and `runtime` that removes files below `paths`.
    pub fn new(state: StateStore, runtime: Arc<dyn Runtime>, paths: UninstallPaths) -> Self {
        Self {
            state,
            runtime,
            paths,
        }
    }

    /// Stop `server_id`, remove its launch files and, with `delete_data`, its directory, then
    /// forget it. A server this host does not know succeeds once its leftovers are gone.
    pub async fn uninstall(&self, server_id: Uuid, delete_data: bool) -> Result<(), CommandError> {
        let id = server_id.to_string();
        let record = self
            .state
            .servers
            .get(&id)
            .await
            .map_err(|e| CommandError::state(&e))?;
        match &record {
            Some(record) => {
                self.state
                    .servers
                    .set_desired(&id, DESIRED_STOPPED, unix_now())
                    .await
                    .map_err(|e| CommandError::state(&e))?;
                self.runtime
                    .stop(record, launch::graceful_timeout(record))
                    .await
                    .map_err(runtime_error)?;
                let actual = self.runtime.status(record).await.map_err(runtime_error)?;
                if actual.is_alive() {
                    return Err(CommandError::new(
                        codes::SERVER_RUNNING,
                        format!("server {id} still runs after the stop"),
                    ));
                }
            }
            None => self.ensure_no_launch(&id).await?,
        }

        let paths = self.paths.clone();
        let install_dir = record
            .as_ref()
            .filter(|r| !r.install_dir.is_empty())
            .map(|r| PathBuf::from(&r.install_dir));
        tokio::task::spawn_blocking(move || {
            remove_launch_files(&paths.launch_files, server_id);
            if delete_data {
                remove_server_dir(&paths.servers_root, server_id, install_dir.as_deref())
            } else {
                Ok(())
            }
        })
        .await
        .map_err(|_| {
            CommandError::new(
                exec_codes::WOVEN_TASK_CRASHED,
                "the file removal ended without an outcome",
            )
        })??;

        self.forget(&id).await.map_err(|e| CommandError::state(&e))
    }

    /// Without a server row nothing can stop a launch, so a recorded one refuses the removal.
    async fn ensure_no_launch(&self, id: &str) -> Result<(), CommandError> {
        let runtime = &self.state.runtime;
        let primary = runtime.get(id).await.map_err(|e| CommandError::state(&e))?;
        let steps = runtime
            .steps_of(id)
            .await
            .map_err(|e| CommandError::state(&e))?;
        if primary.is_some() || !steps.is_empty() {
            return Err(CommandError::new(
                codes::SERVER_RUNNING,
                format!(
                    "a launch of server {id} is still recorded and this host does not manage the server"
                ),
            ));
        }
        Ok(())
    }

    async fn forget(&self, id: &str) -> Result<(), crate::state::StateError> {
        let runtime = &self.state.runtime;
        for step in runtime.steps_of(id).await? {
            runtime.remove_channel(step.channel()).await?;
        }
        runtime.remove(id).await?;
        self.state.reconcile.remove(id).await?;
        // Removes the sealed launch values and, through a trigger, the mod records too.
        self.state.servers.delete(id).await?;
        Ok(())
    }
}

fn runtime_error(error: RuntimeError) -> CommandError {
    match error {
        RuntimeError::State(error) => CommandError::state(&error),
        RuntimeError::Failed(message) => CommandError::new(exec_codes::RUNTIME_FAILED, message),
    }
}

fn not_found(error: &FsError) -> bool {
    matches!(error, FsError::Io { source, .. } if source.kind() == io::ErrorKind::NotFound)
}

/// Remove every launch file of `server_id`; failures are logged, the files are only
/// leftovers of past launches.
fn remove_launch_files(sets: &[LaunchFiles], server_id: Uuid) {
    for set in sets {
        let root = match Confined::open_root(&set.dir) {
            Ok(root) => root,
            Err(error) if not_found(&error) => continue,
            Err(error) => {
                tracing::warn!(%error, dir = %set.dir.display(), "cannot open a launch file directory");
                continue;
            }
        };
        let entries = match root.list_dir("") {
            Ok(entries) => entries,
            Err(error) => {
                tracing::warn!(%error, dir = %set.dir.display(), "cannot list a launch file directory");
                continue;
            }
        };
        for entry in entries
            .iter()
            .filter(|e| set.belongs_to(&e.name, server_id))
        {
            match root.remove(&entry.name) {
                Ok(()) => {}
                Err(error) if not_found(&error) => {}
                Err(error) => {
                    tracing::warn!(%error, dir = %set.dir.display(), file = %entry.name, "cannot remove a launch file of an uninstalled server");
                }
            }
        }
    }
}

/// Remove `<servers_root>/<server id>`. A stored install directory anywhere else is not
/// Woven's to remove and stays, with a warning.
fn remove_server_dir(
    servers_root: &Path,
    server_id: Uuid,
    install_dir: Option<&Path>,
) -> Result<(), CommandError> {
    let name = server_id.as_hyphenated().to_string();
    if let Some(dir) = install_dir
        && dir != servers_root.join(&name)
    {
        tracing::warn!(
            server = %server_id,
            install_dir = %dir.display(),
            servers_root = %servers_root.display(),
            "the server's install directory is not its directory under servers_root; its files stay"
        );
        return Ok(());
    }
    let root = match Confined::open_root(servers_root) {
        Ok(root) => root,
        Err(error) if not_found(&error) => return Ok(()),
        Err(error) => return Err(remove_failed(&error)),
    };
    match root.remove(&name) {
        Ok(()) => Ok(()),
        Err(error) if not_found(&error) => Ok(()),
        Err(error) => Err(remove_failed(&error)),
    }
}

fn remove_failed(error: &FsError) -> CommandError {
    CommandError::new(
        codes::UNINSTALL_FAILED,
        format!("cannot remove the server directory: {error}"),
    )
}

/// The `server_uninstall` handler.
struct Uninstall(Uninstaller);

impl Handler for Uninstall {
    fn run(&self, ctx: CommandContext, kind: CommandKind) -> BoxFuture<'static, HandlerResult> {
        let uninstaller = self.0.clone();
        Box::pin(async move {
            let CommandKind::ServerUninstall {
                server_id,
                delete_data,
            } = kind
            else {
                return Err(CommandError::new(
                    exec_codes::UNSUPPORTED_COMMAND,
                    "not an uninstall command",
                ));
            };
            if ctx.is_cancelled() {
                return Err(CommandError::cancelled());
            }
            // Runs to the end once begun: every step can be repeated, but a stop or a removal
            // cut short helps nobody.
            let task =
                tokio::spawn(async move { uninstaller.uninstall(server_id, delete_data).await });
            let mut task = std::pin::pin!(task);
            let outcome = loop {
                tokio::select! {
                    joined = &mut task => break joined,
                    () = tokio::time::sleep(TOUCH_INTERVAL) => ctx.touch(),
                }
            };
            match outcome {
                Ok(result) => result.map(|()| None),
                Err(_) => Err(CommandError::new(
                    exec_codes::WOVEN_TASK_CRASHED,
                    "the uninstall task ended without an outcome",
                )),
            }
        })
    }
}

/// Registers `server_uninstall` over `uninstaller`.
pub fn register(registry: &mut HandlerRegistry, uninstaller: Uninstaller) {
    registry.register("server_uninstall", Arc::new(Uninstall(uninstaller)));
}

/// Registers `server_uninstall` for this host: server directories under
/// `paths.servers_root`, launch files where the runtime writes them.
pub fn register_for_host(
    registry: &mut HandlerRegistry,
    paths: &crate::paths::WovenPaths,
    config: &crate::config::WovenConfig,
    state: &StateStore,
    runtime: &Arc<dyn Runtime>,
) {
    let isolation = IsolationConfig::from_woven(paths, config);
    register(
        registry,
        Uninstaller::new(
            state.clone(),
            Arc::clone(runtime),
            UninstallPaths::for_host(&isolation),
        ),
    );
}

#[cfg(test)]
mod tests;
