//! `backup_create`, `backup_restore`, `backup_delete` and `backup_read`.
//!
//! A create sends the plan's quiesce commands to a running server's console (in order, with
//! the wait after `before`), writes the archive through the [`BackupWorker`] and always sends
//! the `after` commands once `before` went out. A `before` command that did not reach the game
//! is part of the result: the archive may lack what the game had not saved. The plan can name
//! launch steps of a definition this host does not have yet; the steps of the definition it
//! holds count then. A restore verifies and unpacks the archive
//! before anything else, then stops the server, swaps the included paths and hands the files
//! back to the game account; the reconciler starts the server again when it should run.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use gw_common::fs_meta::EntryKind;
use gw_common::paths::Confined;
use gw_gamedef::Os;
use gw_gamedef::launch::primary_step;
use gw_protocol::backup::{BackupPlan, BackupUnsent, Quiesce, QuiesceVia};
use gw_protocol::command::CommandKind;
use gw_protocol::event::ResultData;
use uuid::Uuid;

use super::{Handler, HandlerRegistry, HandlerResult};
use crate::backup::{
    BackupError, BackupLayout, BackupWorker, ChildTask, CreateRequest, ExtractRequest, OwnerId,
    restore,
};
use crate::console::StdinLink;
use crate::exec::{CommandContext, CommandError, codes};
use crate::runtime::first_start::{Marker, within};
use crate::runtime::isolation::{IsolationConfig, IsolationLauncher};
use crate::runtime::native::RconStop;
use crate::runtime::{Runtime, launch};
use crate::state::{ServerRecord, StateStore};
use crate::steamcmd::client;

/// How often long backup work tells the watchdog it is alive.
const TOUCH_INTERVAL: Duration = Duration::from_secs(5);

/// What the backup handlers work with.
pub struct BackupDeps {
    /// Woven's local state, for server directories.
    pub state: StateStore,
    /// The game server runtime; without it servers count as stopped.
    pub runtime: Option<Arc<dyn Runtime>>,
    /// Console input of running servers, for quiesce commands.
    pub stdin: Option<Arc<dyn StdinLink>>,
    /// RCON of running servers, for quiesce commands a game takes over RCON.
    pub rcon: Option<Arc<dyn RconStop>>,
    /// Runs the archive and extract work.
    pub worker: Arc<dyn BackupWorker>,
    /// Where archives live.
    pub layout: BackupLayout,
    /// Accounts whose files a backup reads.
    pub owners: Vec<OwnerId>,
    /// Hands restored files to the game account; `None` leaves ownership as it is.
    pub isolation: Option<IsolationConfig>,
}

impl std::fmt::Debug for BackupDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackupDeps")
            .field("layout", &self.layout)
            .finish_non_exhaustive()
    }
}

/// Registers the four backup kinds over `deps`.
pub fn register(registry: &mut HandlerRegistry, deps: BackupDeps) {
    let deps = Arc::new(deps);
    for (kind, op) in [
        ("backup_create", Op::Create),
        ("backup_restore", Op::Restore),
        ("backup_delete", Op::Delete),
        ("backup_read", Op::Read),
    ] {
        registry.register(
            kind,
            Arc::new(Backups {
                op,
                deps: Arc::clone(&deps),
            }),
        );
    }
}

/// Registers the backup handlers of this host: archives under `paths.backups_root`, work in a
/// `gw-woven backup-task` child as the Woven account, quiesce commands through `stdin`.
pub fn register_for_host(
    registry: &mut HandlerRegistry,
    paths: &crate::paths::WovenPaths,
    config: &crate::config::WovenConfig,
    state: &StateStore,
    runtime: &Arc<dyn Runtime>,
    stdin: Option<Arc<dyn StdinLink>>,
    rcon: Option<Arc<dyn RconStop>>,
) {
    let isolation = IsolationConfig::from_woven(paths, config);
    let launcher = match IsolationLauncher::new(isolation.clone()) {
        Ok(launcher) => Arc::new(launcher),
        Err(error) => {
            tracing::warn!(%error, "backups are unavailable: the isolation launcher cannot start");
            return;
        }
    };
    let program = match std::env::current_exe() {
        Ok(program) => program,
        Err(error) => {
            tracing::warn!(%error, "backups are unavailable: Woven's own program is unknown");
            return;
        }
    };
    let game = match isolation.mode {
        crate::runtime::isolation::IsolationMode::Dedicated => game_owner(),
        crate::runtime::isolation::IsolationMode::None => None,
    };
    let staging_root = paths.state_dir.join("staging").join("backups");
    let worker = ChildTask::new(launcher, program, paths.state_dir.clone());
    register(
        registry,
        BackupDeps {
            state: state.clone(),
            runtime: Some(Arc::clone(runtime)),
            stdin,
            rcon,
            worker: Arc::new(worker),
            layout: BackupLayout {
                backups_root: config.paths.backups_root.clone(),
                staging_root,
            },
            owners: OwnerId::for_host(game.as_ref()),
            isolation: Some(isolation),
        },
    );
}

#[cfg(unix)]
fn game_owner() -> Option<gw_common::fs_meta::FileOwner> {
    crate::runtime::isolation::GameAccount::lookup()
        .map(|a| a.owner())
        .inspect_err(|error| tracing::warn!(%error, "the game account is unknown; backups read Woven's files only"))
        .ok()
}

#[cfg(windows)]
fn game_owner() -> Option<gw_common::fs_meta::FileOwner> {
    crate::runtime::isolation::GameAccount::lookup()
        .and_then(|a| a.owner())
        .inspect_err(|error| tracing::warn!(%error, "the game account is unknown; backups read Woven's files only"))
        .ok()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Create,
    Restore,
    Delete,
    Read,
}

struct Backups {
    op: Op,
    deps: Arc<BackupDeps>,
}

impl Handler for Backups {
    fn run(&self, ctx: CommandContext, kind: CommandKind) -> BoxFuture<'static, HandlerResult> {
        let deps = Arc::clone(&self.deps);
        let op = self.op;
        Box::pin(async move {
            match (op, kind) {
                (
                    Op::Create,
                    CommandKind::BackupCreate {
                        server_id,
                        backup_id,
                        plan,
                    },
                ) => create(&ctx, &deps, server_id, backup_id, &plan).await,
                (
                    Op::Restore,
                    CommandKind::BackupRestore {
                        server_id,
                        backup_id,
                        source_server_id,
                        sha256,
                        include,
                    },
                ) => {
                    let request = RestoreRequest {
                        server_id,
                        backup_id,
                        source: source_server_id.unwrap_or(server_id),
                        sha256,
                        include,
                    };
                    restore_backup(&ctx, &deps, request).await
                }
                (
                    Op::Delete,
                    CommandKind::BackupDelete {
                        server_id,
                        backup_id,
                    },
                ) => {
                    let layout = deps.layout.clone();
                    blocking(move || layout.delete(server_id, backup_id)).await?;
                    Ok(None)
                }
                (
                    Op::Read,
                    CommandKind::BackupRead {
                        server_id,
                        backup_id,
                        offset,
                        max_bytes,
                    },
                ) => {
                    let layout = deps.layout.clone();
                    let (data, eof) = blocking(move || {
                        layout.read_chunk(server_id, backup_id, offset, max_bytes)
                    })
                    .await?;
                    Ok(Some(ResultData::FileContent {
                        data_base64: gw_protocol::b64::encode(&data),
                        eof,
                    }))
                }
                _ => Err(CommandError::new(
                    codes::UNSUPPORTED_COMMAND,
                    "not a backup command",
                )),
            }
        })
    }
}

fn failed(error: BackupError) -> CommandError {
    CommandError::new(error.code, error.message)
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, BackupError> + Send + 'static,
) -> Result<T, CommandError> {
    match tokio::task::spawn_blocking(work).await {
        Ok(result) => result.map_err(failed),
        Err(_) => Err(CommandError::new(
            codes::WOVEN_TASK_CRASHED,
            "the backup work ended without an outcome",
        )),
    }
}

/// Run `work` while touching the watchdog, and stop waiting when the command is canceled
/// (dropping the work kills a backup task child).
async fn supervised<T>(
    ctx: &CommandContext,
    work: impl Future<Output = Result<T, BackupError>>,
) -> Result<T, CommandError> {
    let mut work = std::pin::pin!(work);
    loop {
        tokio::select! {
            result = &mut work => return result.map_err(failed),
            () = ctx.canceled() => return Err(CommandError::canceled()),
            () = tokio::time::sleep(TOUCH_INTERVAL) => ctx.touch(),
        }
    }
}

async fn server(state: &StateStore, server_id: Uuid) -> Result<ServerRecord, CommandError> {
    state
        .servers
        .get(&server_id.to_string())
        .await
        .map_err(|e| CommandError::state(&e))?
        .ok_or_else(|| {
            CommandError::new(
                codes::UNKNOWN_SERVER,
                format!("server {server_id} is not managed by this host"),
            )
        })
}

async fn is_running(deps: &BackupDeps, record: &ServerRecord) -> Result<bool, CommandError> {
    let Some(runtime) = &deps.runtime else {
        return Ok(false);
    };
    runtime
        .status(record)
        .await
        .map(crate::runtime::ActualState::is_alive)
        .map_err(|e| CommandError::new(codes::RUNTIME_FAILED, e.to_string()))
}

/// A launch step whose console gets the quiesce commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuiesceTarget {
    /// Key of the step; empty when the definition names none.
    pub step: String,
    /// Its runtime channel.
    pub channel: Uuid,
}

/// The running steps of `record` that get the commands of `quiesce`: the ones it names, or the
/// primary step without any. When the definition of this host does not know a name, the steps
/// that definition names count: they are the ones that run. A step that does not run has nothing
/// to save and is left out.
async fn quiesce_targets(
    state: &StateStore,
    record: &ServerRecord,
    server_id: Uuid,
    quiesce: &Quiesce,
) -> Result<Vec<QuiesceTarget>, CommandError> {
    let os = Os::current();
    let definition = launch::definition(record).ok();
    let primary = definition
        .as_ref()
        .and_then(|d| primary_step(d, os))
        .map_or_else(String::new, |step| step.key.clone());
    let known = definition.as_ref().map_or_else(Vec::new, |d| {
        gw_gamedef::launch::launch_order(d, os)
            .into_iter()
            .map(|step| step.key.as_str())
            .collect()
    });
    let named = if quiesce
        .steps
        .iter()
        .all(|key| known.contains(&key.as_str()))
    {
        quiesce.steps.clone()
    } else {
        definition
            .as_ref()
            .and_then(|d| Some(d.backup.as_ref()?.quiesce.as_ref()?.steps_on(d, os)))
            .unwrap_or_default()
    };
    if named.is_empty() {
        return Ok(vec![QuiesceTarget {
            step: primary,
            channel: server_id,
        }]);
    }
    let mut targets = Vec::with_capacity(named.len());
    for step in named {
        let channel = if step == primary {
            server_id
        } else {
            match super::console::step_target(state, server_id, &step).await {
                Ok(channel) => channel,
                Err(error) if error.code == super::console::STEP_NOT_RUNNING => continue,
                Err(error) => return Err(error),
            }
        };
        targets.push(QuiesceTarget { step, channel });
    }
    Ok(targets)
}

/// What quiesce commands are sent through; a channel the host lacks sends nothing.
#[derive(Clone, Copy, Default)]
pub struct QuiesceLinks<'a> {
    /// The game's console input.
    pub stdin: Option<&'a dyn StdinLink>,
    /// The game's RCON port.
    pub rcon: Option<&'a dyn RconStop>,
}

/// Send `commands` to every one of `targets` over `via` in order; a failure is logged and the
/// rest are still sent. Returns the ones that did not go out.
async fn send_commands(
    links: QuiesceLinks<'_>,
    via: QuiesceVia,
    targets: &[QuiesceTarget],
    commands: &[String],
) -> Vec<BackupUnsent> {
    let mut unsent = Vec::new();
    for target in targets {
        for line in commands {
            let outcome = match (via, links.stdin, links.rcon) {
                (QuiesceVia::Console, Some(stdin), _) => {
                    super::console::send_input(stdin, target.channel, line)
                        .await
                        .map(|_| ())
                        .map_err(|error| error.code)
                }
                (QuiesceVia::Rcon, _, Some(rcon)) => rcon
                    .send(target.channel, line)
                    .await
                    .map_err(|_| "rcon_failed".to_owned()),
                (QuiesceVia::Console, None, _) => Err("console_unavailable".to_owned()),
                (QuiesceVia::Rcon, _, None) => Err("rcon_unavailable".to_owned()),
            };
            if let Err(reason) = outcome {
                tracing::warn!(channel = %target.channel, code = %reason, "a quiesce command was not sent");
                unsent.push(BackupUnsent {
                    step: target.step.clone(),
                    command: line.clone(),
                    reason,
                });
            }
        }
    }
    unsent
}

/// Run `work` inside `quiesce`: the `before` commands go to the console in order, then the
/// wait, then `work`, then the `after` commands, which are sent whenever a `before` command
/// went out, also when `work` failed or `canceled` fired during the wait. The answer has the
/// `before` commands that did not go out.
pub async fn run_quiesced<T>(
    links: QuiesceLinks<'_>,
    targets: &[QuiesceTarget],
    quiesce: Option<&Quiesce>,
    canceled: impl Future<Output = ()>,
    work: impl Future<Output = Result<T, CommandError>>,
) -> Result<(T, Vec<BackupUnsent>), CommandError> {
    let Some(quiesce) = quiesce else {
        return Ok((work.await?, Vec::new()));
    };
    let via = quiesce.via;
    let unsent = send_commands(links, via, targets, &quiesce.before).await;
    let paused = unsent.len() < targets.len() * quiesce.before.len();
    if quiesce.wait_secs > 0 {
        tokio::select! {
            () = tokio::time::sleep(Duration::from_secs(u64::from(quiesce.wait_secs))) => {}
            () = canceled => {
                if paused {
                    send_commands(links, via, targets, &quiesce.after).await;
                }
                return Err(CommandError::canceled());
            }
        }
    }
    let result = work.await;
    if paused {
        send_commands(links, via, targets, &quiesce.after).await;
    }
    Ok((result?, unsent))
}

async fn create(
    ctx: &CommandContext,
    deps: &BackupDeps,
    server_id: Uuid,
    backup_id: Uuid,
    plan: &BackupPlan,
) -> HandlerResult {
    let record = server(&deps.state, server_id).await?;
    let quiesce = match &plan.quiesce {
        Some(q) if is_running(deps, &record).await? => Some(q.clone()),
        _ => None,
    };
    let targets = match &quiesce {
        Some(quiesce) => quiesce_targets(&deps.state, &record, server_id, quiesce).await?,
        None => Vec::new(),
    };
    let request = CreateRequest {
        layout: deps.layout.clone(),
        server_id,
        backup_id,
        server_dir: PathBuf::from(&record.install_dir),
        include: plan.include.clone(),
        exclude: [plan.exclude.clone(), renewed(&record)].concat(),
        owners: deps.owners.clone(),
    };
    let message = if quiesce.is_some() {
        "pausing the game's saves and writing the backup archive"
    } else {
        "writing the backup archive"
    };
    ctx.progress("archiving", None, message).await?;
    let result = run_quiesced(
        QuiesceLinks {
            stdin: deps.stdin.as_deref(),
            rcon: deps.rcon.as_deref(),
        },
        &targets,
        quiesce.as_ref(),
        ctx.canceled(),
        supervised(ctx, deps.worker.create(request)),
    )
    .await;
    if result.is_err() {
        let layout = deps.layout.clone();
        let _ = blocking(move || {
            let root = layout.root()?;
            let _ = root.remove(&BackupLayout::partial_rel(server_id, backup_id));
            Ok(())
        })
        .await;
    }
    let (report, unsent) = result?;
    Ok(Some(ResultData::Backup {
        backup_id,
        size_bytes: report.size_bytes,
        sha256: report.sha256,
        files: report.files,
        skipped: report.skipped,
        skipped_total: report.skipped_total,
        unsent,
    }))
}

/// Files in the folder of `record` that Woven writes again at every start: they are large, and
/// a backup would only bring old ones back.
fn renewed(record: &ServerRecord) -> Vec<String> {
    match launch::definition(record) {
        Ok(definition) if definition.steam_client => {
            let home = definition.profile_folder.as_ref();
            let home = home.and_then(|folder| folder.for_os(Os::Linux));
            client::copies(home.unwrap_or_default()).collect()
        }
        _ => Vec::new(),
    }
}

struct RestoreRequest {
    server_id: Uuid,
    backup_id: Uuid,
    source: Uuid,
    sha256: String,
    include: Vec<String>,
}

async fn restore_backup(
    ctx: &CommandContext,
    deps: &BackupDeps,
    request: RestoreRequest,
) -> HandlerResult {
    let record = server(&deps.state, request.server_id).await?;
    let server_dir = PathBuf::from(&record.install_dir);
    ctx.progress("verifying", None, "checking and unpacking the archive")
        .await?;
    let extract = ExtractRequest {
        layout: deps.layout.clone(),
        source_server_id: request.source,
        backup_id: request.backup_id,
        sha256: request.sha256.clone(),
        server_dir: server_dir.clone(),
    };
    let unpacked = supervised(ctx, deps.worker.extract(extract)).await;
    let clean = |dir: PathBuf, backup_id: Uuid| async move {
        let _ = blocking(move || {
            if let Ok(server) = Confined::open_root(&dir) {
                restore::clean(&server, backup_id);
            }
            Ok(())
        })
        .await;
    };
    let unpacked = match unpacked {
        Ok(report) => report,
        Err(error) => {
            clean(server_dir, request.backup_id).await;
            return Err(error);
        }
    };
    if let Err(error) = stop(ctx, deps, &record).await {
        clean(server_dir, request.backup_id).await;
        return Err(error);
    }
    ctx.progress("restoring", None, "replacing the server's files")
        .await?;
    let (dir, staging, backup_id, include) = (
        server_dir.clone(),
        unpacked.staging.clone(),
        request.backup_id,
        request.include.clone(),
    );
    let hold = ctx.hold();
    let swapped = blocking(move || {
        let _hold = hold;
        let server = Confined::open_root(&dir)
            .map_err(|e| BackupError::fs("cannot open the server directory", &e))?;
        let whole = archived_unfinished(&server, &staging, &include);
        let result = restore::swap(&server, &staging, backup_id, &include);
        if result.is_err() {
            restore::clean(&server, backup_id);
        } else if whole {
            Marker::clear(&server);
        }
        result
    })
    .await;
    swapped?;
    if let Some(isolation) = &deps.isolation {
        let (isolation, dir, hold) = (isolation.clone(), server_dir.clone(), ctx.hold());
        let report = tokio::task::spawn_blocking(move || {
            let _hold = hold;
            crate::runtime::isolation::repair_permissions(&isolation, &dir)
        })
        .await;
        match report {
            Ok(Ok(report)) => {
                for failure in &report.failed {
                    tracing::warn!(%failure, "cannot hand a restored file to the game account");
                }
            }
            Ok(Err(error)) => {
                tracing::warn!(%error, "cannot hand restored files to the game account");
            }
            Err(_) => tracing::warn!("handing restored files to the game account crashed"),
        }
    }
    Ok(None)
}

/// Whether the archive puts the file in place that a first start left unfinished. A path the
/// archive does not hold stays as it is, and so does the note about it.
fn archived_unfinished(server: &Confined, staging: &str, include: &[String]) -> bool {
    Marker::read(server).is_some_and(|path| {
        include.iter().any(|included| within(&path, included))
            && matches!(
                server.kind(&format!("{staging}/{path}")),
                Ok(Some(EntryKind::File))
            )
    })
}

async fn stop(
    ctx: &CommandContext,
    deps: &BackupDeps,
    record: &ServerRecord,
) -> Result<(), CommandError> {
    if !is_running(deps, record).await? {
        return Ok(());
    }
    let Some(runtime) = deps.runtime.clone() else {
        return Ok(());
    };
    ctx.progress("stopping", None, "stopping the server")
        .await?;
    let (server, graceful) = (record.clone(), launch::graceful_timeout(record));
    let hold = ctx.hold();
    let task = tokio::spawn(async move {
        let _hold = hold;
        runtime.stop(&server, graceful).await
    });
    let mut task = std::pin::pin!(task);
    let outcome = loop {
        tokio::select! {
            joined = &mut task => break joined,
            () = tokio::time::sleep(TOUCH_INTERVAL) => ctx.touch(),
        }
    };
    match outcome {
        Ok(Ok(())) => {}
        Ok(Err(error)) => return Err(CommandError::new(codes::RUNTIME_FAILED, error.to_string())),
        Err(_) => {
            return Err(CommandError::new(
                codes::WOVEN_TASK_CRASHED,
                "the stop ended without an outcome",
            ));
        }
    }
    if is_running(deps, record).await? {
        return Err(CommandError::new(
            codes::RUNTIME_FAILED,
            "the server did not stop; nothing was restored",
        ));
    }
    Ok(())
}
