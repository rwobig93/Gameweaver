//! Installs that wait until the version check of their game has downloaded a file.
//!
//! A game is only checked while it has a server, so its first server usually finds no file, or an
//! old one. Its install is then stored and waits here.
//!
//! - **State**: the command stays `queued` and a row of `install_waits` holds it back from the
//!   dispatcher. A state of its own would have to be known to every filter, count, retention rule
//!   and label, and to the check constraint of the table. This way they all see a queued
//!   activity, and a command without a file cannot be sent, because only [`release`] or the end of
//!   the command removes the row. The phase says what it waits for.
//! - **When**: the check is on and downloads a file for the system of the host, and the game has no
//!   such file ([`FILE_WAIT`]) or has one while the last check is older than [`STALE_AFTER`]
//!   ([`REFRESH_WAIT`]). Without such a check and without a file the install is refused as before,
//!   and so is one whose older file the host could not use. Nothing is stored or charged then.
//! - **Download**: [`GameChecks`] runs one check per game at a time in all server processes
//!   together, for the hourly job too, and every waiting install gets its outcome. Each process
//!   runs at most [`MAX_CHECKS`] of them for waiting installs.
//! - **Going on**: with the file there, the install is planned from what is stored by then: license,
//!   definition, file and the record of the sent profile. What does not fit any more ends it with
//!   the same code an install request answers. A file uploaded by hand counts as well.
//! - **Giving up**: a failed check, a check switched off or the time limit end the install with a
//!   reason, or it takes the older file when there was one. Why a check failed is shown only on
//!   the game's page to people who manage games, since it can name internal addresses.
//! - **Restart**: everything is stored. The next process asks again once the lease of a crashed one
//!   is free; a download starts from the beginning.
//! - **Cancel and delete**: canceling works as for every queued activity. Deleting the server cancels
//!   the install in the same transaction. The charge stays after a failed or canceled install and
//!   the deletion refunds it, as without waiting. With the last server the check stops too.
//! - **Other commands**: a second install or an update answers 409 [`INSTALL_WAITING`]. Start, stop,
//!   restart and configuration changes line up behind the install as behind a queued one; kill
//!   and read commands go at once.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::http::StatusCode;
use gw_db::repo::commands::{self as states, CommandRepo, CommandRow};
use gw_db::repo::game_files::{GameFileRepo, SqlGameFileRepo, VersionCheckRow};
use gw_db::repo::game_servers::{GameServerRepo, GameServerRow};
use gw_db::repo::games::GameRow;
use gw_db::repo::install_waits::{
    DONE, InstallWaitRepo, InstallWaitRow, PHASE_WAITING, SqlInstallWaitRepo,
};
use gw_db::{Db, DbError, Tx};
use gw_gamedef::Os;
use gw_protocol::command::CommandKind;
use gw_protocol::install::ArtifactSource;
use tokio::sync::Notify;
#[cfg(feature = "test-support")]
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::config::host_os;
use super::install_plan::{NO_GAME_FILE, is_manual};
use super::service::{ServerService, coded};
use crate::auth::{now, parse_timestamp, timestamp};
use crate::catalog::discovery::os_name;
use crate::catalog::manual::files::current_for;
use crate::catalog::manual::game_checks::{Checked, GameChecks};
use crate::catalog::manual::version_check::CheckSetup;
use crate::error::ApiError;
use crate::events::EventBus;
use crate::settings::Settings;
use crate::woven::commands::{CommandActor, NewCommand, PreparedCommand};

/// Error code: the server waits for the file of its game already.
pub const INSTALL_WAITING: &str = "install_waiting";
/// Error code: the check of the game or the download failed.
pub const GAME_FILE_FAILED: &str = "game_file_failed";
/// Error code: the file was not there in time.
pub const GAME_FILE_TIMEOUT: &str = "game_file_timeout";
/// Error code: the check was switched off, or does not download any more.
pub const VERSION_CHECK_OFF: &str = "version_check_off";

/// Longest wait for a file of a game that has none.
pub const FILE_WAIT: time::Duration = time::Duration::hours(2);
/// Longest wait for a newer file of a game that has one.
pub const REFRESH_WAIT: time::Duration = time::Duration::minutes(2);
/// Age of the last check after which a file counts as old.
pub const STALE_AFTER: time::Duration = time::Duration::days(1);
/// Most games checked at once for waiting installs.
const MAX_CHECKS: usize = 4;
/// Pause between two looks while installs wait.
const TICK: Duration = Duration::from_secs(2);
/// Pause between two looks for installs that another process left behind.
const IDLE: Duration = Duration::from_secs(15);
/// Pause before a game is asked again after the outcome of a check could not be stored.
const RETRY_AFTER: Duration = Duration::from_secs(10);

/// The phase and percent a waiting command shows.
type Shown = (Option<String>, Option<i64>);

/// What the installs that wait need while the server runs.
#[derive(Debug)]
pub struct InstallWaits {
    checks: Arc<GameChecks>,
    /// Games this process checks for waiting installs.
    running: Mutex<HashSet<String>>,
    /// When a game may be asked again.
    held: Mutex<HashMap<String, Instant>>,
    /// Phase and percent last published for each waiting command.
    shown: Mutex<HashMap<String, Shown>>,
    changed: Notify,
    /// Tells a test that the next install is planned, and waits for the test before it goes on.
    #[cfg(feature = "test-support")]
    pub planned: Mutex<Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl InstallWaits {
    /// For a server whose files lie below `data_dir`.
    pub fn new(
        db: Db,
        settings: Option<Arc<Settings>>,
        events: Arc<EventBus>,
        data_dir: &Path,
    ) -> Self {
        let checks = GameChecks::new(db, settings, Some(events), data_dir);
        Self {
            checks: Arc::new(checks),
            running: Mutex::default(),
            held: Mutex::default(),
            shown: Mutex::default(),
            changed: Notify::new(),
            #[cfg(feature = "test-support")]
            planned: Mutex::default(),
        }
    }

    /// Look at the waiting installs now.
    pub(super) fn wake(&self) {
        self.changed.notify_one();
    }
}

/// An install that has to wait.
#[derive(Debug, Clone, Copy)]
pub(super) struct Wait {
    os: Os,
    /// An older file is there, which the install takes when no newer one comes.
    pub(super) has_file: bool,
}

impl Wait {
    /// The command of `install`, which carries no plan yet, and the row that holds it back.
    pub(super) fn hold(
        self,
        install: PreparedCommand,
        server: &GameServerRow,
    ) -> (PreparedCommand, InstallWaitRow) {
        let at = now();
        let limit = if self.has_file {
            REFRESH_WAIT
        } else {
            FILE_WAIT
        };
        let row = InstallWaitRow {
            command_id: install.row().id.clone(),
            server_id: server.id.clone(),
            game_id: server.game_id.clone(),
            os: os_name(self.os).to_owned(),
            has_file: self.has_file,
            wait_until: timestamp(at.checked_add(limit).unwrap_or(at)),
            outcome: None,
            created_at: timestamp(at),
        };
        (install.in_phase(PHASE_WAITING), row)
    }
}

/// Whether `check` downloads a file for `os`.
fn downloads_for(check: &VersionCheckRow, os: Os) -> bool {
    CheckSetup::from_row(check).is_ok_and(|setup| setup.downloads_for(os))
}

/// Whether an install of `game` on `os` has to wait, and for what.
pub(super) async fn needed(db: &Db, game: &GameRow, os: Os) -> Result<Option<Wait>, ApiError> {
    if !is_manual(game) {
        return Ok(None);
    }
    let files = SqlGameFileRepo::new(db.clone());
    let check = files.check(&game.id).await.map_err(ApiError::internal)?;
    let Some(check) = check.filter(|check| check.enabled && downloads_for(check, os)) else {
        return Ok(None);
    };
    let stored = files.list(&game.id).await.map_err(ApiError::internal)?;
    let has_file = current_for(&stored, os).is_some();
    let last = check.last_checked_at.as_deref().and_then(parse_timestamp);
    let stale = last.is_none_or(|last| now() - last > STALE_AFTER);
    Ok((!has_file || stale).then_some(Wait { os, has_file }))
}

/// Refuse an install or update of a server whose install waits.
pub(super) async fn refuse_second(db: &Db, server_id: &str) -> Result<(), ApiError> {
    let waiting = SqlInstallWaitRepo::new(db.clone())
        .of_server(server_id)
        .await
        .map_err(ApiError::internal)?;
    match waiting {
        Some(_) => Err(coded(
            StatusCode::CONFLICT,
            INSTALL_WAITING,
            "an install of this server already waits for the game file",
        )),
        None => Ok(()),
    }
}

/// Cancel the waiting install of a server that is being deleted, inside `tx`. Returns the
/// command to announce after the commit.
pub(super) async fn cancel_in(
    service: &crate::woven::commands::CommandService,
    db: &Db,
    tx: &mut Tx,
    server_id: &str,
) -> Result<Option<String>, DbError> {
    let waits = SqlInstallWaitRepo::new(db.clone());
    let Some(wait) = waits.of_server_in(tx, server_id).await? else {
        return Ok(None);
    };
    let done = service.cancel_queued_in(tx, &wait.command_id).await?;
    Ok(done.then_some(wait.command_id))
}

/// End the install of `command` with `code`.
async fn fail(
    service: &ServerService,
    command: &CommandRow,
    code: &str,
    message: &str,
) -> Result<(), ApiError> {
    let commands = service.commands();
    commands
        .fail_queued(command, code, message)
        .await
        .map_err(ApiError::internal)?;
    Ok(())
}

/// Plan the install of `server` and let `command` go on. Does nothing when it was canceled
/// meanwhile, or when the file was replaced while it was planned; the next look plans it again.
async fn release(
    service: &ServerService,
    command: &CommandRow,
    server: &GameServerRow,
) -> Result<(), ApiError> {
    let (kind, sent) = service.install_command(server).await?;
    let CommandKind::ServerInstall {
        manual: Some(plan), ..
    } = &kind
    else {
        return Err(ApiError::internal(anyhow::anyhow!(
            "an install that waited for a file has no plan"
        )));
    };
    let ArtifactSource::ServerFile { file_id } = &plan.artifact.source else {
        return Err(ApiError::internal(anyhow::anyhow!(
            "an install that waited for a file names another source"
        )));
    };
    let file_id = file_id.to_string();
    let host = server.host_id.clone();
    let actor = CommandActor::System("install_wait");
    let commands = service.commands();
    let prepared = commands.prepare(NewCommand::new(host, kind, actor))?;
    let payload = prepared.row().payload_json.clone();
    #[cfg(feature = "test-support")]
    {
        let gate = lock(&service.install_waits.planned).take();
        if let Some((reached, go)) = gate {
            let _ = reached.send(());
            let _ = go.await;
        }
    }
    let (files, waits, repo) = (
        SqlGameFileRepo::new(service.db.clone()),
        SqlInstallWaitRepo::new(service.db.clone()),
        service.repo.clone(),
    );
    let (id, game, on) = (
        command.id.clone(),
        server.game_id.clone(),
        server.id.clone(),
    );
    let released = service
        .db
        .tx(move |tx| {
            Box::pin(async move {
                if !files.is_current_in(tx, &game, &file_id).await? {
                    return Ok(false);
                }
                // The server before the command, as a deletion does, so the two cannot block each
                // other.
                if let Some(sent) = &sent {
                    repo.profile_sent_in(tx, &on, &id, sent).await?;
                }
                waits
                    .resume_in(tx, &id, &payload, &timestamp(now()))
                    .await?;
                Ok(true)
            })
        })
        .await;
    match released {
        Ok(true) => {}
        Ok(false) | Err(DbError::NotFound) => return Ok(()),
        Err(error) => return Err(ApiError::internal(error)),
    }
    if let Some(after) = commands
        .repo()
        .get(&command.id)
        .await
        .map_err(ApiError::internal)?
    {
        commands.publish(&after);
    }
    commands.wake(&command.host_id);
    Ok(())
}

/// Look at one waiting install. Returns whether its game has to be checked.
async fn look(service: &ServerService, wait: &InstallWaitRow) -> Result<bool, ApiError> {
    let commands = service.commands();
    let command = commands
        .repo()
        .get(&wait.command_id)
        .await
        .map_err(ApiError::internal)?;
    let Some(command) = command.filter(|command| command.state == states::QUEUED) else {
        return Ok(false);
    };
    let showing = (command.phase.clone(), command.percent);
    let before = lock(&service.install_waits.shown).insert(command.id.clone(), showing.clone());
    if before.is_some_and(|before| before != showing) {
        commands.publish(&command);
    }
    let server = match service.repo.get(&wait.server_id).await {
        Ok(server) if server.delete_requested_at.is_none() => server,
        Ok(_) | Err(DbError::NotFound) => {
            let (queue, id) = (Arc::clone(commands), command.id.clone());
            let canceled = service
                .db
                .tx(move |tx| Box::pin(async move { queue.cancel_queued_in(tx, &id).await }))
                .await
                .map_err(ApiError::internal)?;
            if canceled {
                let actor = CommandActor::System("install_wait");
                commands.canceled(&command.id, &actor).await;
            }
            return Ok(false);
        }
        Err(error) => return Err(ApiError::internal(error)),
    };
    let Some(os) = host_os(&wait.os) else {
        return Err(ApiError::internal(anyhow::anyhow!(
            "a waiting install names an unknown system"
        )));
    };
    let files = SqlGameFileRepo::new(service.db.clone());
    let check = files
        .wanted_check(&wait.game_id)
        .await
        .map_err(ApiError::internal)?;
    let on = check.is_some_and(|check| downloads_for(&check, os));
    let stored = files
        .list(&wait.game_id)
        .await
        .map_err(ApiError::internal)?;
    let has_file = current_for(&stored, os).is_some();
    let late = wait.wait_until <= timestamp(now());
    if has_file && (!wait.has_file || wait.outcome.is_some() || late || !on) {
        return match release(service, &command, &server).await {
            Ok(()) => Ok(false),
            Err(ApiError::Internal(error)) if !late => Err(ApiError::Internal(error)),
            Err(ApiError::Internal(error)) => {
                tracing::error!(%error, command = %command.id, "cannot plan a waiting install");
                let text = "the install could not be prepared; see the server log";
                fail(service, &command, "internal", text).await?;
                Ok(false)
            }
            // The file went away meanwhile; the next look decides again.
            Err(error) if error.code() == NO_GAME_FILE && !late => Ok(false),
            Err(error) => {
                fail(service, &command, error.code(), &error.to_string()).await?;
                Ok(false)
            }
        };
    }
    let (code, message) = match wait.outcome.as_deref() {
        Some(DONE) => (
            NO_GAME_FILE,
            format!(
                "the version check of the game brought no file for {} hosts",
                wait.os
            ),
        ),
        Some(_) => (
            GAME_FILE_FAILED,
            "the version check of the game failed, so there is no file to install; people who \
             manage games find the reason on the game's page"
                .to_owned(),
        ),
        None if !on => (
            VERSION_CHECK_OFF,
            "the version check of the game was switched off or does not download files any more, \
             and the game has no file"
                .to_owned(),
        ),
        None if late => (
            GAME_FILE_TIMEOUT,
            "the game file was not downloaded in time; start the install again".to_owned(),
        ),
        None => return Ok(true),
    };
    fail(service, &command, code, &message).await?;
    Ok(false)
}

/// Removes a game from the running ones, also when its check panicked.
struct Running {
    service: Arc<ServerService>,
    game_id: String,
}

impl Drop for Running {
    fn drop(&mut self) {
        lock(&self.service.install_waits.running).remove(&self.game_id);
    }
}

/// Check `game_id` in a task, unless this process does already or checks enough others.
fn check(service: &Arc<ServerService>, game_id: &str, shutdown: &CancellationToken) {
    let waits = &service.install_waits;
    {
        let mut held = lock(&waits.held);
        held.retain(|_, until| *until > Instant::now());
        if held.contains_key(game_id) {
            return;
        }
        let mut running = lock(&waits.running);
        if running.len() >= MAX_CHECKS || !running.insert(game_id.to_owned()) {
            return;
        }
    }
    let running = Running {
        service: Arc::clone(service),
        game_id: game_id.to_owned(),
    };
    let (checks, shutdown) = (Arc::clone(&waits.checks), shutdown.clone());
    service.commands().spawn(async move {
        let (waits, game_id) = (&running.service.install_waits, &running.game_id);
        let outcome = checks.run_for_waiting(game_id, &shutdown).await;
        match outcome {
            Ok(Checked::Done { .. } | Checked::Failed(_)) => waits.wake(),
            // Somebody else checks the game, or the check was changed. The next look decides.
            Ok(Checked::Busy | Checked::Stopped) => {}
            Err(error) => {
                tracing::warn!(%error, game = %game_id, "cannot check a game for an install");
                let hold = Instant::now().checked_add(RETRY_AFTER);
                lock(&waits.held).extend(hold.map(|until| (game_id.clone(), until)));
            }
        }
    });
}

/// Look at every waiting install once. Returns whether any is left.
async fn look_at_all(
    service: &Arc<ServerService>,
    shutdown: &CancellationToken,
) -> Result<bool, DbError> {
    let waiting = SqlInstallWaitRepo::new(service.db.clone()).list().await?;
    lock(&service.install_waits.shown)
        .retain(|id, _| waiting.iter().any(|wait| wait.command_id == *id));
    for wait in &waiting {
        match look(service, wait).await {
            Ok(true) => check(service, &wait.game_id, shutdown),
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(?error, command = %wait.command_id, "cannot look at a waiting install");
            }
        }
    }
    Ok(!waiting.is_empty())
}

/// Look after the waiting installs until `shutdown` fires.
pub fn start(service: Arc<ServerService>, shutdown: CancellationToken) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let waiting = if service.commands().ingest_open() {
                look_at_all(&service, &shutdown)
                    .await
                    .unwrap_or_else(|error| {
                        tracing::warn!(%error, "cannot list the waiting installs");
                        false
                    })
            } else {
                false
            };
            tokio::select! {
                () = shutdown.cancelled() => break,
                () = service.install_waits.changed.notified() => {}
                () = tokio::time::sleep(if waiting { TICK } else { IDLE }) => {}
            }
        }
    })
}
