//! Backups of game servers: on demand, on a schedule and before updates; restore, download
//! and delete; retention of scheduled backups.
//!
//! Access (one rule for list, download, restore and delete, see [`BackupService::access`]):
//! a backup of an existing server needs `server.backup` on that server; a backup whose server
//! was deleted is reachable only by its recorded owner and by Admins. Everyone else gets 404.
//! A restore also needs `server.backup` on the target server.
//!
//! Rows survive the server (`server_id` becomes NULL); the host keeps the archive under the
//! source server's id until the backup is deleted. Downloads read the archive from the host a
//! chunk at a time with `backup_read` commands.

use std::net::IpAddr;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use axum::body::Bytes;
use axum::http::StatusCode;
use futures_util::StreamExt;
use futures_util::stream::{self, BoxStream};
use gw_db::repo::backups::{
    BackupRepo, BackupResult, BackupRow, BackupScheduleRow, KIND_MANUAL, KIND_PRE_UPDATE,
    KIND_SCHEDULED, STATUS_DELETING, STATUS_FAILED, STATUS_PENDING, STATUS_READY, SqlBackupRepo,
};
use gw_db::repo::commands::{CANCELED, CommandRepo, EXPIRED, FAILED, SUCCEEDED};
use gw_db::repo::game_servers::{GameServerRepo, GameServerRow};
use gw_db::repo::hosts::{HostRepo, SqlHostRepo};
use gw_db::{Db, DbError, Tx};
use gw_gamedef::backup::BackupSpec;
use gw_protocol::backup::{
    BackupPlan, BackupSkipped, BackupUnsent, MAX_BACKUP_CHUNK_BYTES, MAX_BACKUP_INCLUDES, Quiesce,
    QuiesceVia, SKIPPED_DEDUPLICATED,
};
use gw_protocol::browser::NotificationLevel;
use gw_protocol::command::CommandKind;
use gw_protocol::event::ResultData;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::ServerService;
use super::config::host_os;
use super::create::{HookError, HookFuture};
use super::host_profile::{HostState, is_older, woven_too_old};
use super::service::{ServerRemoval, scope_of};
use crate::audit::{AuditActor, AuditEvent};
use crate::auth::{AuthState, now, timestamp};
use crate::catalog::entry::STEP_QUIESCE_WOVEN_VERSION;
use crate::error::ApiError;
use crate::jobs::clock::stamp;
use crate::jobs::registry::JobDeps;
use crate::jobs::{Job, JobContext, JobFuture, JobReport, Schedule};
use crate::notifications::event::{EventKind, NotifyEvent};
use crate::rbac::manage::audit_actor;
use crate::rbac::{Authz, Scope, Verb};
use crate::woven::WovenState;
use crate::woven::commands::{CommandActor, CommandService, Finished, NewCommand};

/// Scheduled backups kept per server when its settings name no number.
pub const DEFAULT_KEEP_LAST: i64 = 7;
/// Largest `keep_last`.
pub const MAX_KEEP_LAST: i64 = 1000;
/// Most rows a list returns.
pub const MAX_LIST: i64 = 500;
/// Longest note on a backup, in characters.
pub const MAX_NOTE: usize = 512;
/// How long a download waits for one chunk from the host.
const CHUNK_WAIT: Duration = Duration::from_mins(1);
/// Actor name of backups the server starts itself.
const SYSTEM_ACTOR: &str = "backups";

fn coded(status: StatusCode, code: &'static str, message: impl Into<String>) -> ApiError {
    ApiError::Coded {
        status,
        code,
        message: message.into(),
    }
}

fn not_found() -> ApiError {
    ApiError::not_found("backup not found")
}

fn db(error: DbError) -> ApiError {
    match error {
        DbError::NotFound => not_found(),
        other => ApiError::internal(other),
    }
}

/// What a scheduled run or the pre-update hook asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupKind {
    /// Taken on the server's schedule; subject to retention.
    Scheduled,
    /// Asked for by a user; never deleted automatically.
    Manual,
    /// Taken before an update; never deleted automatically.
    PreUpdate,
}

impl BackupKind {
    /// The stored name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Scheduled => KIND_SCHEDULED,
            Self::Manual => KIND_MANUAL,
            Self::PreUpdate => KIND_PRE_UPDATE,
        }
    }
}

/// Backup settings to store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduleChange {
    /// Five-field cron expression; `None` turns scheduled backups off.
    pub cron: Option<String>,
    /// Scheduled backups to keep.
    pub keep_last: i64,
    /// Take a backup before every update.
    pub pre_update: bool,
}

/// One run of a backup schedule.
#[derive(Debug, Clone)]
struct DueRun {
    server_id: String,
    /// The time the schedule gave for it.
    due: String,
    at: String,
    next: Option<String>,
}

impl DueRun {
    /// Record the run; `false` when it is not due any more.
    async fn mark_in(&self, tx: &mut Tx, repo: &SqlBackupRepo) -> Result<bool, DbError> {
        let next = self.next.as_deref();
        repo.mark_run_in(tx, &self.server_id, &self.due, &self.at, next)
            .await
    }
}

/// The backups feature, attached to [`ServerService`].
pub struct BackupService {
    db: Db,
    repo: SqlBackupRepo,
    woven: Arc<WovenState>,
    auth: Arc<AuthState>,
    tz: TimeZone,
    servers: std::sync::Weak<ServerService>,
}

impl std::fmt::Debug for BackupService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackupService").finish_non_exhaustive()
    }
}

static SERVICES: RwLock<Vec<(Arc<BackupService>, std::sync::Weak<ServerService>)>> =
    RwLock::new(Vec::new());

/// Attach the backups feature to `service`: removal hook, result listener and the scheduled
/// job's registration.
pub fn register(service: &Arc<ServerService>, tz_name: &str, shutdown: CancellationToken) {
    let tz = crate::jobs::schedule::parse_timezone(tz_name).unwrap_or(TimeZone::UTC);
    let backups = Arc::new(BackupService {
        db: service.db.clone(),
        repo: SqlBackupRepo::new(service.db.clone()),
        woven: Arc::clone(&service.woven),
        auth: Arc::clone(&service.auth),
        tz,
        servers: Arc::downgrade(service),
    });
    if service.backups.set(Arc::clone(&backups)).is_err() {
        return;
    }
    service.register_removal(Arc::new(Removal {
        backups: Arc::clone(&backups),
    }));
    SERVICES
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .push((Arc::clone(&backups), Arc::downgrade(service)));
    drop(backups.listen(shutdown));
}

/// The paths, excludes and quiesce commands a backup of `definition` on `os` uses.
pub fn plan_of(definition: &gw_gamedef::Definition, os: gw_gamedef::Os) -> BackupPlan {
    let spec = definition.backup.as_ref();
    BackupPlan {
        include: BackupSpec::paths(spec, definition, os),
        exclude: spec.map_or_else(Vec::new, |s| s.exclude_globs.clone()),
        quiesce: spec.and_then(|s| s.quiesce.as_ref()).map(|q| Quiesce {
            before: q.before.clone(),
            after: q.after.clone(),
            wait_secs: q.wait_secs,
            via: match q.via {
                gw_gamedef::backup::QuiesceChannel::Console => QuiesceVia::Console,
                gw_gamedef::backup::QuiesceChannel::Rcon => QuiesceVia::Rcon,
            },
            steps: q.steps_on(definition, os),
        }),
    }
}

/// The plan of a backup now, with the paths where the host has the files.
///
/// While an update is needed these are the ones of the definition the host holds: a path the
/// profile names since then has no files yet. A resource the host does not know may have been
/// written with the configuration and counts too. Otherwise the host can only differ by a path
/// the game default changed, and then the files may be at either.
fn plan_for_host(state: &HostState, os: gw_gamedef::Os) -> BackupPlan {
    let definition = state.effective.resolved.to_definition();
    let mut plan = plan_of(&definition, os);
    let named = BackupSpec::resources(definition.backup.as_ref(), &definition);
    let is_named = |key: &str| named.iter().any(|r| r.key == key);
    let held = state.held(os);
    let more: Vec<String> = if state.update_needed() {
        named
            .iter()
            .filter(|r| !held.iter().any(|h| h.key == r.key))
            .filter_map(|r| r.path_for(os))
            .map(str::to_owned)
            .collect()
    } else {
        std::mem::take(&mut plan.include)
    };
    let held = held
        .into_iter()
        .filter(|h| is_named(&h.key) || (h.backup && state.update_needed()))
        .map(|h| h.path);
    let held = BackupSpec::outermost(held);
    plan.include = BackupSpec::outermost(held.iter().cloned().chain(more.iter().cloned()));
    if plan.include.len() > MAX_BACKUP_INCLUDES {
        plan.include = if state.update_needed() {
            held
        } else {
            BackupSpec::outermost(more)
        };
    }
    plan
}

/// The next run of `cron` after `after` in `tz`.
fn next_run(cron: &str, tz: &TimeZone, after: Timestamp) -> Result<Option<String>, ApiError> {
    let schedule = Schedule::parse(&format!("cron {cron}"), tz)
        .map_err(|e| ApiError::Validation(format!("cron: {e}")))?;
    Ok(schedule.next_after(after).map(stamp))
}

fn jiff_now() -> Timestamp {
    Timestamp::from_second(now().unix_timestamp()).unwrap_or(Timestamp::UNIX_EPOCH)
}

impl BackupService {
    /// The repository.
    pub fn repo(&self) -> &SqlBackupRepo {
        &self.repo
    }

    fn commands(&self) -> &Arc<CommandService> {
        self.woven.commands()
    }

    /// Whether `authz` may see and act on `row`; see the module rules.
    pub fn may_access(authz: &Authz, row: &BackupRow) -> bool {
        match &row.server_id {
            Some(server_id) => {
                let scope = Scope::server(server_id.clone()).on_host(row.host_id.clone());
                authz.authorize(Verb::ServerBackup, Some(&scope)).is_ok()
            }
            None => {
                authz.is_admin()
                    || row
                        .owner_id
                        .as_deref()
                        .is_some_and(|owner| authz.account_id() == Some(owner))
            }
        }
    }

    /// The backup `id` when `authz` may access it; 404 otherwise.
    pub async fn access(&self, authz: &Authz, id: &str) -> Result<BackupRow, ApiError> {
        let row = self.repo.get(id).await.map_err(db)?.ok_or_else(not_found)?;
        if Self::may_access(authz, &row) {
            Ok(row)
        } else {
            Err(not_found())
        }
    }

    /// The backups of `server` (the caller checked `server.backup` on it).
    pub async fn for_server(&self, server: &GameServerRow) -> Result<Vec<BackupRow>, ApiError> {
        self.repo.for_server(&server.id).await.map_err(db)
    }

    /// The newest backups `authz` may access, including those of deleted servers.
    pub async fn visible(&self, authz: &Authz) -> Result<Vec<BackupRow>, ApiError> {
        let rows = self.repo.recent(MAX_LIST * 4).await.map_err(db)?;
        Ok(rows
            .into_iter()
            .filter(|row| Self::may_access(authz, row))
            .take(usize::try_from(MAX_LIST).unwrap_or(usize::MAX))
            .collect())
    }

    /// The plan of a backup of `row` now.
    async fn plan(
        &self,
        servers: &ServerService,
        row: &GameServerRow,
    ) -> Result<BackupPlan, ApiError> {
        let host = SqlHostRepo::new(self.db.clone())
            .get(&row.host_id)
            .await
            .map_err(ApiError::internal)?;
        let os = host_os(&host.os).ok_or_else(|| {
            coded(
                StatusCode::CONFLICT,
                "host_os_unknown",
                "the host has not reported its operating system yet",
            )
        })?;
        let plan = plan_for_host(&servers.host_state(row).await?, os);
        if plan.quiesce.as_ref().is_some_and(|q| !q.steps.is_empty()) {
            let wanted = semver::Version::parse(STEP_QUIESCE_WOVEN_VERSION);
            let wanted = wanted.map_err(ApiError::internal)?;
            if is_older(&host, &wanted) {
                return Err(woven_too_old(&host, &wanted, "the backup of this game"));
            }
        }
        if plan.include.is_empty() {
            return Err(coded(
                StatusCode::CONFLICT,
                "backup_nothing_included",
                "the game definition names no save, config or backup paths",
            ));
        }
        Ok(plan)
    }

    /// Queue a backup of `row`. `authz` is `None` for backups the server starts itself; a
    /// user's backup needs `server.backup` on `row`, except a pre-update backup, which the
    /// server's settings asked for and which is only attributed to the user.
    pub async fn create(
        &self,
        servers: &ServerService,
        authz: Option<&Authz>,
        row: &GameServerRow,
        kind: BackupKind,
        note: &str,
        ip: Option<IpAddr>,
    ) -> Result<BackupRow, ApiError> {
        self.create_for(servers, authz, None, row, kind, note, ip)
            .await
    }

    /// [`Self::create`] for a request that `origin` (a schedule) makes without an account.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_for(
        &self,
        servers: &ServerService,
        authz: Option<&Authz>,
        origin: Option<&CommandActor>,
        row: &GameServerRow,
        kind: BackupKind,
        note: &str,
        ip: Option<IpAddr>,
    ) -> Result<BackupRow, ApiError> {
        self.queue(servers, authz, origin, row, kind, note, ip, None)
            .await?
            .ok_or_else(|| ApiError::internal(anyhow::anyhow!("the backup was not queued")))
    }

    /// [`Self::create_for`], together with recording the scheduled run it is for. `None` when that
    /// run is not due any more; nothing is queued then.
    #[allow(clippy::too_many_arguments)]
    async fn queue(
        &self,
        servers: &ServerService,
        authz: Option<&Authz>,
        origin: Option<&CommandActor>,
        row: &GameServerRow,
        kind: BackupKind,
        note: &str,
        ip: Option<IpAddr>,
        due: Option<DueRun>,
    ) -> Result<Option<BackupRow>, ApiError> {
        if let Some(authz) = authz.filter(|_| kind != BackupKind::PreUpdate) {
            authz.authorize(Verb::ServerBackup, Some(&scope_of(row)))?;
        }
        let note = note.trim();
        if note.chars().count() > MAX_NOTE || note.chars().any(char::is_control) {
            return Err(ApiError::Validation(format!(
                "note: at most {MAX_NOTE} characters without control characters"
            )));
        }
        if row.delete_requested_at.is_some() {
            return Err(coded(
                StatusCode::CONFLICT,
                "server_deleting",
                "the server is being deleted",
            ));
        }
        if !ServerService::has_files(row) {
            return Err(coded(
                StatusCode::CONFLICT,
                "server_not_installed",
                "the server is not installed",
            ));
        }
        let plan = self.plan(servers, row).await?;
        let server_id = Uuid::parse_str(&row.id).map_err(ApiError::internal)?;
        let backup_id = Uuid::parse_str(&gw_db::new_id()).map_err(ApiError::internal)?;
        let actor = authz.map_or_else(
            || {
                origin
                    .cloned()
                    .unwrap_or(CommandActor::System(SYSTEM_ACTOR))
            },
            CommandActor::of,
        );
        let audit_by = authz.map_or_else(|| actor.audit(), audit_actor);
        let include_json = serde_json::to_string(&plan.include).map_err(ApiError::internal)?;
        let prepared = self
            .commands()
            .prepare(NewCommand::new(
                row.host_id.clone(),
                CommandKind::BackupCreate {
                    server_id,
                    backup_id,
                    plan: Box::new(plan),
                },
                actor,
            ))
            .map_err(ApiError::from)?;
        let at = timestamp(now());
        let backup = BackupRow {
            id: backup_id.to_string(),
            server_id: Some(row.id.clone()),
            source_server_id: row.id.clone(),
            owner_id: row.owner_id.clone(),
            server_name_snapshot: row.name.clone(),
            host_id: row.host_id.clone(),
            game_id: row.game_id.clone(),
            kind: kind.as_str().to_owned(),
            status: STATUS_PENDING.to_owned(),
            size: 0,
            sha256: String::new(),
            path_on_woven: format!("{}/{backup_id}.tar.zst", row.id),
            include_json,
            files: 0,
            skipped_json: "[]".to_owned(),
            skipped_total: 0,
            unsent_json: "[]".to_owned(),
            note: note.to_owned(),
            error: None,
            command_id: Some(prepared.row().id.clone()),
            created_at: at.clone(),
            updated_at: at,
        };
        let (repo, commands, insert, stored) = (
            self.repo.clone(),
            Arc::clone(self.commands()),
            prepared.clone(),
            backup.clone(),
        );
        let queued = self
            .db
            .tx(move |tx| {
                Box::pin(async move {
                    if let Some(due) = &due
                        && !due.mark_in(tx, &repo).await?
                    {
                        return Ok(false);
                    }
                    repo.insert_in(tx, &stored).await?;
                    commands.insert_in(tx, &insert).await?;
                    Ok(true)
                })
            })
            .await
            .map_err(ApiError::internal)?;
        if !queued {
            return Ok(None);
        }
        self.commands().enqueued(&prepared);
        let mut event = AuditEvent::new("backup.create", audit_by)
            .target("backup", &backup.id)
            .summary(format!(
                "{} backup of server {}",
                kind.as_str(),
                crate::audit::summary::label(&row.name)
            ));
        if let Some(ip) = ip {
            event = event.ip(ip);
        }
        self.auth.audit(event);
        Ok(Some(backup))
    }

    /// Queue a restore of `backup` into `target`; returns the restore activity's id.
    pub async fn restore(
        &self,
        authz: &Authz,
        backup: &BackupRow,
        target: &GameServerRow,
        ip: IpAddr,
    ) -> Result<String, ApiError> {
        authz.authorize(Verb::ServerBackup, Some(&scope_of(target)))?;
        if backup.status != STATUS_READY {
            return Err(coded(
                StatusCode::CONFLICT,
                "backup_not_ready",
                "only a finished backup can be restored",
            ));
        }
        if target.delete_requested_at.is_some() {
            return Err(coded(
                StatusCode::CONFLICT,
                "server_deleting",
                "the server is being deleted",
            ));
        }
        if !ServerService::has_files(target) {
            return Err(coded(
                StatusCode::CONFLICT,
                "server_not_installed",
                "install the server before restoring into it",
            ));
        }
        if target.host_id != backup.host_id {
            return Err(coded(
                StatusCode::CONFLICT,
                "backup_other_host",
                "the backup is on another host than the server",
            ));
        }
        if target.game_id != backup.game_id {
            return Err(coded(
                StatusCode::CONFLICT,
                "backup_other_game",
                "the backup is of another game than the server",
            ));
        }
        // A path the archive has no copy of says nothing about what is there now, and an older
        // host would remove it.
        let mut include: Vec<String> =
            serde_json::from_str(&backup.include_json).map_err(ApiError::internal)?;
        let skipped = Self::skipped(backup);
        include.retain(|path| !skipped.iter().any(|s| s.path == *path));
        if include.is_empty() {
            return Err(coded(
                StatusCode::CONFLICT,
                "backup_empty",
                "the backup holds none of its paths; there is nothing to restore",
            ));
        }
        let server_id = Uuid::parse_str(&target.id).map_err(ApiError::internal)?;
        let source = Uuid::parse_str(&backup.source_server_id).map_err(ApiError::internal)?;
        let backup_id = Uuid::parse_str(&backup.id).map_err(ApiError::internal)?;
        let command = self
            .commands()
            .enqueue(NewCommand::new(
                target.host_id.clone(),
                CommandKind::BackupRestore {
                    server_id,
                    backup_id,
                    source_server_id: (source != server_id).then_some(source),
                    sha256: backup.sha256.clone(),
                    include,
                },
                CommandActor::of(authz),
            ))
            .await
            .map_err(ApiError::from)?;
        self.auth.audit(
            AuditEvent::new("backup.restore", audit_actor(authz))
                .target("backup", &backup.id)
                .ip(ip)
                .summary(format!(
                    "restore of a backup of {} into server {}",
                    crate::audit::summary::label(&backup.server_name_snapshot),
                    crate::audit::summary::label(&target.name)
                )),
        );
        Ok(command.id)
    }

    /// Ask the host to delete the archive of `backup`; the row goes once it did.
    pub async fn delete(
        &self,
        authz: Option<&Authz>,
        backup: &BackupRow,
        ip: Option<IpAddr>,
    ) -> Result<(), ApiError> {
        if backup.status == STATUS_DELETING {
            return Ok(());
        }
        if backup.status == STATUS_PENDING {
            return Err(coded(
                StatusCode::CONFLICT,
                "backup_pending",
                "the backup is still being written",
            ));
        }
        let server_id = Uuid::parse_str(&backup.source_server_id).map_err(ApiError::internal)?;
        let backup_id = Uuid::parse_str(&backup.id).map_err(ApiError::internal)?;
        let actor = authz.map_or(CommandActor::System(SYSTEM_ACTOR), CommandActor::of);
        let command = self
            .commands()
            .enqueue(NewCommand::new(
                backup.host_id.clone(),
                CommandKind::BackupDelete {
                    server_id,
                    backup_id,
                },
                actor,
            ))
            .await
            .map_err(ApiError::from)?;
        self.mark_deleting(&backup.id, &command.id).await?;
        let actor = authz.map_or(AuditActor::System { name: SYSTEM_ACTOR }, audit_actor);
        let mut event = AuditEvent::new("backup.delete", actor)
            .target("backup", &backup.id)
            .summary(format!(
                "deletion of a {} backup of {}",
                backup.kind,
                crate::audit::summary::label(&backup.server_name_snapshot)
            ));
        if let Some(ip) = ip {
            event = event.ip(ip);
        }
        self.auth.audit(event);
        Ok(())
    }

    async fn mark_deleting(&self, id: &str, command_id: &str) -> Result<(), ApiError> {
        self.repo
            .mark_deleting(id, command_id, &timestamp(now()))
            .await
            .map_err(ApiError::internal)
    }

    /// Stream the archive of `backup` from its host. Audited by the caller.
    pub fn download(
        &self,
        authz: &Authz,
        backup: &BackupRow,
    ) -> Result<BoxStream<'static, Result<Bytes, std::io::Error>>, ApiError> {
        if backup.status != STATUS_READY {
            return Err(coded(
                StatusCode::CONFLICT,
                "backup_not_ready",
                "only a finished backup can be downloaded",
            ));
        }
        if !self.woven.hub().is_online(&backup.host_id) {
            return Err(coded(
                StatusCode::CONFLICT,
                "host_offline",
                "the host holding the backup is offline",
            ));
        }
        let pull = Pull {
            commands: Arc::clone(self.commands()),
            host_id: backup.host_id.clone(),
            server_id: Uuid::parse_str(&backup.source_server_id).map_err(ApiError::internal)?,
            backup_id: Uuid::parse_str(&backup.id).map_err(ApiError::internal)?,
            actor: CommandActor::of(authz),
            offset: 0,
            size: u64::try_from(backup.size).unwrap_or(0),
            done: false,
        };
        Ok(stream::unfold(pull, Pull::next).boxed())
    }

    /// The backup settings of `server_id`, with defaults when none were stored.
    pub async fn schedule(&self, server_id: &str) -> Result<BackupScheduleRow, ApiError> {
        Ok(self
            .repo
            .schedule(server_id)
            .await
            .map_err(db)?
            .unwrap_or_else(|| BackupScheduleRow {
                server_id: server_id.to_owned(),
                cron: None,
                keep_last: DEFAULT_KEEP_LAST,
                pre_update: false,
                next_run_at: None,
                last_run_at: None,
                updated_at: String::new(),
            }))
    }

    /// Store the backup settings of `row`.
    pub async fn set_schedule(
        &self,
        authz: &Authz,
        row: &GameServerRow,
        change: ScheduleChange,
        ip: IpAddr,
    ) -> Result<BackupScheduleRow, ApiError> {
        authz.authorize(Verb::ServerBackup, Some(&scope_of(row)))?;
        if !(1..=MAX_KEEP_LAST).contains(&change.keep_last) {
            return Err(ApiError::Validation(format!(
                "keep_last: 1 to {MAX_KEEP_LAST}"
            )));
        }
        let cron = change
            .cron
            .map(|c| c.trim().to_owned())
            .filter(|c| !c.is_empty());
        if cron.as_ref().is_some_and(|c| c.len() > 128) {
            return Err(ApiError::Validation("cron: at most 128 characters".into()));
        }
        let next_run_at = match &cron {
            Some(cron) => next_run(cron, &self.tz, jiff_now())?,
            None => None,
        };
        let previous = self.schedule(&row.id).await?;
        let stored = BackupScheduleRow {
            server_id: row.id.clone(),
            cron,
            keep_last: change.keep_last,
            pre_update: change.pre_update,
            next_run_at,
            last_run_at: previous.last_run_at,
            updated_at: timestamp(now()),
        };
        self.repo.put_schedule(&stored).await.map_err(db)?;
        self.auth.audit(
            AuditEvent::new("backup.schedule", audit_actor(authz))
                .target("server", &row.id)
                .ip(ip)
                .summary(format!(
                    "set backups of server {}: schedule {}, keeping {}, before updates {}",
                    crate::audit::summary::label(&row.name),
                    stored
                        .cron
                        .as_deref()
                        .map_or_else(|| "off".to_owned(), crate::audit::summary::label),
                    stored.keep_last,
                    if stored.pre_update { "on" } else { "off" }
                )),
        );
        Ok(stored)
    }

    /// Take the backups whose schedule is due for the run `job`; returns how many were queued.
    /// The ones that are left when the run is canceled stay due. A run of a schedule is recorded in
    /// the transaction that queues its backup, so a stop at any point neither loses it nor queues
    /// it twice; one that cannot be queued is recorded as well and not tried again.
    pub async fn run_due(&self, servers: &ServerService, job: &JobContext) -> Result<u32, DbError> {
        let at = job.clock.now();
        let due = self.repo.due(&stamp(at)).await?;
        if due.is_empty() {
            return Ok(0);
        }
        let progress = &job.progress;
        progress.stage("queueing backups", Some(due.len()));
        let mut queued = 0;
        for schedule in due {
            if job.cancel.is_cancelled() {
                break;
            }
            progress.advance(1);
            let next = schedule
                .cron
                .as_deref()
                .and_then(|cron| next_run(cron, &self.tz, at).ok().flatten());
            let Some(was_due) = schedule.next_run_at else {
                continue;
            };
            let run = DueRun {
                server_id: schedule.server_id,
                due: was_due,
                at: stamp(at),
                next,
            };
            let Ok(row) = servers.find(&run.server_id).await else {
                self.mark(run).await?;
                continue;
            };
            let (kind, due) = (BackupKind::Scheduled, Some(run.clone()));
            match self
                .queue(servers, None, None, &row, kind, "", None, due)
                .await
            {
                Ok(None) => {}
                Ok(Some(_)) => {
                    queued += 1;
                    progress.info(&format!("queued a backup of {}", row.name));
                }
                Err(error) => {
                    progress.warn(&format!("no backup of {}: {error}", row.name));
                    tracing::warn!(%error, server = %row.id, "a scheduled backup was not queued");
                    self.mark(run).await?;
                }
            }
        }
        Ok(queued)
    }

    async fn mark(&self, run: DueRun) -> Result<(), DbError> {
        let repo = self.repo.clone();
        self.db
            .tx(move |tx| Box::pin(async move { run.mark_in(tx, &repo).await }))
            .await?;
        Ok(())
    }

    /// Take a pre-update backup of `row` when its settings ask for one. A game that names no
    /// backup paths does not block the update.
    pub async fn before_update(
        &self,
        servers: &ServerService,
        authz: Option<&Authz>,
        origin: Option<&CommandActor>,
        row: &GameServerRow,
        ip: Option<IpAddr>,
    ) -> Result<(), ApiError> {
        let schedule = self.schedule(&row.id).await?;
        if !schedule.pre_update || !ServerService::has_files(row) {
            return Ok(());
        }
        match self
            .create_for(servers, authz, origin, row, BackupKind::PreUpdate, "", ip)
            .await
        {
            Ok(_)
            | Err(ApiError::Coded {
                code: "backup_nothing_included",
                ..
            }) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Delete the scheduled backups of `source_server_id` beyond its `keep_last`; manual and
    /// pre-update backups are never deleted here. Returns how many deletions were queued.
    pub async fn apply_retention(&self, source_server_id: &str) -> Result<u32, ApiError> {
        let keep = self.schedule(source_server_id).await?.keep_last.max(1);
        let rows = self.repo.for_source(source_server_id).await.map_err(db)?;
        let mut queued = 0;
        for row in rows
            .iter()
            .filter(|r| r.kind == KIND_SCHEDULED && r.status == STATUS_READY)
            .skip(usize::try_from(keep).unwrap_or(usize::MAX))
        {
            self.delete(None, row, None).await?;
            queued += 1;
        }
        Ok(queued)
    }

    /// Apply what a finished command means for its backup row.
    pub async fn on_finished(&self, done: &Finished) -> Result<(), DbError> {
        let Some(row) = self.repo.by_command(&done.command_id).await? else {
            return Ok(());
        };
        self.settle(&row, done.state, done.data.as_ref(), None)
            .await
    }

    async fn settle(
        &self,
        row: &BackupRow,
        state: &str,
        data: Option<&ResultData>,
        message: Option<String>,
    ) -> Result<(), DbError> {
        let at = timestamp(now());
        match row.status.as_str() {
            STATUS_PENDING => {
                let result = match (state, data) {
                    (
                        SUCCEEDED,
                        Some(ResultData::Backup {
                            size_bytes,
                            sha256,
                            files,
                            skipped,
                            skipped_total,
                            unsent,
                            ..
                        }),
                    ) => BackupResult {
                        status: STATUS_READY.to_owned(),
                        size: i64::try_from(*size_bytes).unwrap_or(i64::MAX),
                        sha256: sha256.to_ascii_lowercase(),
                        files: i64::try_from(*files).unwrap_or(i64::MAX),
                        skipped_json: serde_json::to_string(skipped)
                            .unwrap_or_else(|_| "[]".to_owned()),
                        skipped_total: i64::try_from(*skipped_total).unwrap_or(i64::MAX),
                        unsent_json: serde_json::to_string(unsent)
                            .unwrap_or_else(|_| "[]".to_owned()),
                        error: None,
                    },
                    (SUCCEEDED | FAILED | CANCELED | EXPIRED, _) => BackupResult {
                        status: STATUS_FAILED.to_owned(),
                        size: 0,
                        sha256: String::new(),
                        files: 0,
                        skipped_json: "[]".to_owned(),
                        skipped_total: 0,
                        unsent_json: "[]".to_owned(),
                        error: Some(
                            message
                                .unwrap_or_else(|| format!("the backup ended as {state}"))
                                .chars()
                                .take(1024)
                                .collect(),
                        ),
                    },
                    _ => return Ok(()),
                };
                let retain = result.status == STATUS_READY && row.kind == KIND_SCHEDULED;
                let failed = result.status == STATUS_FAILED;
                let reason = result.error.clone();
                let deduplicated = match data {
                    Some(ResultData::Backup { skipped, .. }) if !failed => {
                        skipped.iter().find(|s| s.reason == SKIPPED_DEDUPLICATED)
                    }
                    _ => None,
                };
                let finished = self.repo.finish(&row.id, &result, &at).await?;
                if finished && failed {
                    self.announce_failure(row, reason.as_deref()).await;
                }
                if finished && let Some(example) = deduplicated {
                    self.announce_deduplicated(row, &example.path).await;
                }
                if finished
                    && retain
                    && let Err(error) = self.apply_retention(&row.source_server_id).await
                {
                    tracing::warn!(%error, server = %row.source_server_id, "backup retention failed");
                }
            }
            STATUS_DELETING => match state {
                SUCCEEDED => self.repo.delete(&row.id).await?,
                FAILED | CANCELED | EXPIRED => {
                    self.repo
                        .swap_status(&row.id, STATUS_DELETING, STATUS_READY, &at)
                        .await?;
                }
                _ => {}
            },
            _ => {}
        }
        Ok(())
    }

    /// Tell the owner and the watchers that backup `row` failed.
    async fn announce_failure(&self, row: &BackupRow, reason: Option<&str>) {
        let body = reason.map_or_else(String::new, |reason| reason.chars().take(200).collect());
        self.announce(row, NotificationLevel::Error, "failed", body)
            .await;
    }

    /// Tell them that backup `row` lacks files that Windows deduplicated, such as `example`.
    async fn announce_deduplicated(&self, row: &BackupRow, example: &str) {
        let example: String = example.chars().take(200).collect();
        let body = format!(
            "Windows deduplicated files of this server, such as `{example}`. They are not in the \
             backup, and restoring it can delete them."
        );
        self.announce(row, NotificationLevel::Warning, "is incomplete", body)
            .await;
    }

    async fn announce(
        &self,
        row: &BackupRow,
        level: NotificationLevel,
        outcome: &str,
        body: String,
    ) {
        let Some(servers) = self.servers.upgrade() else {
            return;
        };
        let server = match servers.repo.get(&row.source_server_id).await {
            Ok(server) => server,
            Err(error) => {
                tracing::debug!(%error, server = %row.source_server_id, "no server to tell about a backup");
                return;
            }
        };
        let event = NotifyEvent {
            kind: EventKind::BackupFailed,
            level,
            title: format!("Backup of {} {outcome}", server.name),
            body,
            link: Some(format!("/servers/{}", server.id)),
        };
        servers.announce(&server, &event).await;
    }

    /// Settle rows whose command finished while no listener ran.
    pub async fn sweep(&self) -> Result<(), DbError> {
        let commands = self.commands().repo().clone();
        for status in [STATUS_PENDING, STATUS_DELETING] {
            for row in self.repo.with_status(status).await? {
                let Some(command_id) = &row.command_id else {
                    continue;
                };
                let Ok(Some(command)) = commands.get(command_id).await else {
                    continue;
                };
                if !matches!(
                    command.state.as_str(),
                    SUCCEEDED | FAILED | CANCELED | EXPIRED
                ) {
                    continue;
                }
                let data = command
                    .result_json
                    .as_deref()
                    .and_then(|json| serde_json::from_str::<ResultData>(json).ok());
                self.settle(&row, &command.state, data.as_ref(), command.message.clone())
                    .await?;
            }
        }
        Ok(())
    }

    fn listen(self: &Arc<Self>, shutdown: CancellationToken) -> tokio::task::JoinHandle<()> {
        let mut finished = self.commands().subscribe_finished();
        let this = Arc::clone(self);
        tokio::spawn(async move {
            if let Err(error) = this.sweep().await {
                tracing::warn!(%error, "cannot settle backups at start");
            }
            loop {
                tokio::select! {
                    () = shutdown.cancelled() => break,
                    done = finished.recv() => match done {
                        Ok(done) if done.command_id.is_empty() => {}
                        Ok(done) => {
                            if let Err(error) = this.on_finished(&done).await {
                                tracing::warn!(%error, "cannot store a backup result");
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            if let Err(error) = this.sweep().await {
                                tracing::warn!(%error, "cannot settle backups");
                            }
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    },
                }
            }
        })
    }

    /// The skipped entries of `row`.
    pub fn skipped(row: &BackupRow) -> Vec<BackupSkipped> {
        serde_json::from_str(&row.skipped_json).unwrap_or_default()
    }

    /// The save commands that did not reach the game before `row` was written.
    pub fn unsent(row: &BackupRow) -> Vec<BackupUnsent> {
        serde_json::from_str(&row.unsent_json).unwrap_or_default()
    }

    /// The included paths of `row`.
    pub fn include(row: &BackupRow) -> Vec<String> {
        serde_json::from_str(&row.include_json).unwrap_or_default()
    }
}

/// A download in progress: one `backup_read` per chunk.
struct Pull {
    commands: Arc<CommandService>,
    host_id: String,
    server_id: Uuid,
    backup_id: Uuid,
    actor: CommandActor,
    offset: u64,
    size: u64,
    done: bool,
}

impl Pull {
    async fn next(mut self) -> Option<(Result<Bytes, std::io::Error>, Self)> {
        if self.done {
            return None;
        }
        match self.chunk().await {
            Ok((bytes, eof)) => {
                self.offset += bytes.len() as u64;
                self.done = eof || bytes.is_empty() || self.offset >= self.size;
                Some((Ok(bytes), self))
            }
            Err(message) => {
                tracing::warn!(backup = %self.backup_id, %message, "a backup download stopped");
                self.done = true;
                Some((Err(std::io::Error::other(message)), self))
            }
        }
    }

    async fn chunk(&self) -> Result<(Bytes, bool), String> {
        let mut finished = self.commands.subscribe_finished();
        let command = self
            .commands
            .enqueue(NewCommand::new(
                self.host_id.clone(),
                CommandKind::BackupRead {
                    server_id: self.server_id,
                    backup_id: self.backup_id,
                    offset: self.offset,
                    max_bytes: MAX_BACKUP_CHUNK_BYTES,
                },
                self.actor.clone(),
            ))
            .await
            .map_err(|e| e.to_string())?;
        let wait = async {
            loop {
                match finished.recv().await {
                    Ok(done) if done.command_id == command.id => return Some(done),
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => return None,
                }
            }
        };
        let done = tokio::time::timeout(CHUNK_WAIT, wait)
            .await
            .ok()
            .flatten()
            .ok_or_else(|| "the host did not answer".to_owned())?;
        match (&done.data, done.state) {
            (Some(ResultData::FileContent { data_base64, eof }), SUCCEEDED) => {
                let bytes = gw_protocol::b64::decode(data_base64)
                    .ok_or_else(|| "the host sent a malformed chunk".to_owned())?;
                Ok((Bytes::from(bytes), *eof))
            }
            _ => Err(format!("reading the archive ended as {}", done.state)),
        }
    }
}

/// Deletes the backups of a deleted server when the deletion asked for it.
#[derive(Debug)]
struct Removal {
    backups: Arc<BackupService>,
}

impl ServerRemoval for Removal {
    fn removed<'a>(
        &'a self,
        server: &'a GameServerRow,
        delete_backups: bool,
    ) -> HookFuture<'a, ()> {
        Box::pin(async move {
            if !delete_backups {
                return Ok(());
            }
            let rows = self
                .backups
                .repo
                .for_source(&server.id)
                .await
                .map_err(HookError::Db)?;
            for row in rows {
                if row.status == STATUS_PENDING || row.status == STATUS_FAILED {
                    // A backup still being written has no server to belong to: stop it and
                    // drop its row, so a result that arrives later finds nothing to settle.
                    if row.status == STATUS_PENDING
                        && let Some(command) = &row.command_id
                    {
                        self.backups
                            .commands()
                            .cancel_unneeded(command, SYSTEM_ACTOR)
                            .await
                            .map_err(HookError::Reject)?;
                    }
                    self.backups
                        .repo
                        .delete(&row.id)
                        .await
                        .map_err(HookError::Db)?;
                    continue;
                }
                self.backups
                    .delete(None, &row, None)
                    .await
                    .map_err(HookError::Reject)?;
            }
            Ok(())
        })
    }
}

/// Takes the scheduled backups that are due, every minute.
pub struct ScheduledBackups {
    woven: Option<Arc<WovenState>>,
}

impl ScheduledBackups {
    /// The job for the server described by `deps`.
    pub fn new(deps: &JobDeps) -> Self {
        Self {
            woven: deps.woven.clone(),
        }
    }

    fn services(&self) -> Vec<(Arc<BackupService>, Arc<ServerService>)> {
        let Some(woven) = &self.woven else {
            return Vec::new();
        };
        let mut list = SERVICES.write().unwrap_or_else(PoisonError::into_inner);
        list.retain(|(_, servers)| servers.strong_count() > 0);
        list.iter()
            .filter(|(backups, _)| Arc::ptr_eq(&backups.woven, woven))
            .filter_map(|(backups, servers)| Some((Arc::clone(backups), servers.upgrade()?)))
            .collect()
    }
}

impl Job for ScheduledBackups {
    fn name(&self) -> &'static str {
        "backups.schedule"
    }

    fn description(&self) -> &'static str {
        "Take the scheduled backups of game servers that are due and apply their retention"
    }

    fn schedule(&self) -> Schedule {
        Schedule::Interval(Duration::from_mins(1))
    }

    fn run<'a>(&'a self, ctx: &'a JobContext) -> JobFuture<'a> {
        Box::pin(async move {
            let mut queued = 0;
            for (backups, servers) in self.services() {
                queued += backups.run_due(&servers, ctx).await?;
            }
            Ok(JobReport::new(format!("{queued} scheduled backups queued")))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_follow_the_definition() {
        let definition = gw_gamedef::Definition::from_json(
            &serde_json::json!({
                "schema_version": gw_gamedef::SCHEMA_VERSION,
                "resources": [
                    { "key": "world", "kind": "save_path_root", "content": "binary",
                      "path_linux": "world", "path_windows": "world" }
                ],
                "backup": {
                    "exclude_globs": ["session.lock"],
                    "quiesce": { "before": ["save-off", "save-all flush"], "after": ["save-on"],
                                 "wait_secs": 5 }
                }
            })
            .to_string(),
        )
        .expect("definition");
        let plan = plan_of(&definition, gw_gamedef::Os::Linux);
        assert_eq!(plan.include, ["world"]);
        assert_eq!(plan.exclude, ["session.lock"]);
        assert_eq!(
            plan.quiesce.map(|q| q.before),
            Some(vec!["save-off".to_owned(), "save-all flush".to_owned()])
        );
    }
}
