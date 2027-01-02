//! The durable command queue: every command for a Woven host is stored before it is sent,
//! leased while Woven works on it, retried within its kind's limits and shown to users as an
//! activity.
//!
//! - [`policy`] is the kind policy table: whether a kind holds the server's single active
//!   slot (mutating), whether it may be dispatched again after a lost lease or a Woven
//!   restart, how many dispatches it gets, and which verb cancels it.
//! - [`CommandService::enqueue`] (or [`CommandService::prepare`] plus
//!   [`CommandService::insert_in`] inside a caller's transaction, then
//!   [`CommandService::enqueued`] after the commit) stores a command with its secret fields
//!   sealed, and wakes the dispatcher (`dispatcher.rs`).
//! - Woven's `ack`, `progress`, `result` and `heartbeat` frames move commands through their
//!   states with compare-and-set updates, accepted only from the host the command belongs to.
//! - [`LeaseExpiry`] takes back commands whose lease ran out: retryable kinds are queued
//!   again while they have attempts left, the rest expire and their actor is notified.

use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use gw_db::repo::commands::{
    self as states, CommandFilter, CommandRepo, CommandRow, CommandVisibility, Finish,
    SqlCommandRepo,
};
use gw_db::repo::game_servers::{GameServerRepo, SqlGameServerRepo};
use gw_db::repo::secrets::SecretRow;
use gw_db::{Db, DbError, Tx};
use gw_protocol::browser::{ActivityEvent, EventPayload, NotificationLevel};
use gw_protocol::command::{CommandKind, Sensitive};
use gw_protocol::envelope::{Body, Hello, UpdatePhase};
use gw_protocol::event::{Event, Outcome, ResultData};
use gw_protocol::limits::Validate;
use time::OffsetDateTime;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use uuid::Uuid;

use super::hub::{Inbound, WovenHub};
use crate::audit::{AuditActor, AuditEvent, AuditOutcome};
use crate::auth::{AuthState, now, timestamp};
use crate::crypto::{SecretBinding, SecretStore};
use crate::error::ApiError;
use crate::events::{EventBus, Topic};
use crate::jobs::clock::stamp;
use crate::jobs::{Job, JobContext, JobFuture, JobReport, Schedule, registry::JobDeps};
use crate::notifications::{NewNotification, Notifier};
use crate::rbac::manage::audit_actor;
use crate::rbac::{Authz, RbacState, Scope, ScopeKind, Verb};
use crate::settings::{SettingDef, SettingKind, Settings, SettingsRegistry};

/// Seconds Woven may hold a command without a heartbeat or progress naming it.
pub const LEASE_SECS: u32 = 60;
/// Time a Woven update has from its dispatch until the host reports the new version.
pub const WOVEN_UPDATE_TIMEOUT: Duration = Duration::from_mins(15);
/// Time a relayed Steam Guard code stays deliverable.
pub const STEAM_GUARD_TTL: Duration = Duration::from_mins(5);
/// Time console input and RCON commands stay deliverable from when they were queued, so a
/// line typed while the host is offline never reaches the game later. It covers the API's
/// RCON wait plus Woven's own RCON limit.
pub const CONSOLE_TTL: Duration = Duration::from_secs(30);
/// How often the lease job runs.
pub const EXPIRY_INTERVAL: Duration = Duration::from_secs(15);
/// Failure code Woven reports for a command that was running when it restarted.
pub const WOVEN_RESTARTED: &str = "woven_restarted";
/// Table the sealed payload fields are bound to.
const SECRET_TABLE: &str = "commands";
/// Largest stored payload.
const MAX_PAYLOAD_BYTES: usize = 1024 * 1024;
/// Commands the lease job handles per batch.
const LAPSED_BATCH: u32 = 500;
/// Setting: days finished commands are kept.
pub const RETENTION_SETTING: &str = "commands.retention_days";
/// Days finished commands are kept unless the setting says otherwise.
pub const DEFAULT_RETENTION_DAYS: i64 = 30;
/// Finished commands a slow subscriber may fall behind by.
const FINISHED_BUFFER: usize = 256;

/// Which verb cancels a command of a kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelRule {
    /// The kind cannot be canceled (409).
    No,
    /// This verb on the command's server.
    Server(Verb),
    /// `host.manage` on the command's host.
    Host,
}

/// How the queue treats one command kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // independent rules of one kind, read field by field
pub struct KindPolicy {
    /// Holds the server's single active slot; mutating commands of one server run one at a
    /// time in the order they were queued.
    pub mutating: bool,
    /// Never waits for the server's active command.
    pub bypass: bool,
    /// May be dispatched again after a lost lease or a Woven restart.
    pub retryable: bool,
    /// Dispatches allowed.
    pub max_attempts: u32,
    /// Who may cancel it.
    pub cancel: CancelRule,
    /// Survives a Woven restart: Woven never reports `woven_restarted` for it and the server
    /// decides its outcome from what the host reports when it reconnects.
    pub resumable: bool,
    /// Fixed time from dispatch to expiry; heartbeats do not extend it.
    pub dispatch_deadline: Option<Duration>,
    /// Fixed time from enqueue to expiry, even while queued.
    pub enqueue_deadline: Option<Duration>,
}

const fn row(mutating: bool, bypass: bool, retryable: bool, cancel: CancelRule) -> KindPolicy {
    KindPolicy {
        mutating,
        bypass,
        retryable,
        max_attempts: if retryable { 3 } else { 1 },
        cancel,
        resumable: false,
        dispatch_deadline: None,
        enqueue_deadline: None,
    }
}

/// The kind policy table, one row per [`CommandKind`]. A new kind adds its arm here.
pub const fn policy(kind: &CommandKind) -> KindPolicy {
    use CancelRule::{Host, No, Server};
    use CommandKind as K;
    match kind {
        K::ServerStart { .. } | K::ServerStop { .. } => {
            row(true, false, true, Server(Verb::ServerStop))
        }
        K::ServerUninstall { .. } => row(true, false, true, Server(Verb::ServerDelete)),
        K::BackupCreate { .. } | K::BackupDelete { .. } => {
            row(true, false, true, Server(Verb::ServerBackup))
        }
        K::ServerRestart { .. } => row(true, false, false, Server(Verb::ServerStop)),
        K::ServerInstall { .. }
        | K::ServerUpdate { .. }
        | K::ServerRollback { .. }
        | K::ConfigApply { .. } => row(true, false, false, Server(Verb::ServerEdit)),
        K::LaunchValuesSet { .. } => row(true, false, true, Server(Verb::ServerEdit)),
        K::BackupRestore { .. } => row(true, false, false, Server(Verb::ServerBackup)),
        K::FileWrite { .. }
        | K::FileDelete { .. }
        | K::FileRename { .. }
        | K::ModInstall { .. } => row(true, false, false, Server(Verb::ServerFilesWrite)),
        K::FileMkdir { .. } | K::RepairPermissions { .. } | K::ModUninstall { .. } => {
            row(true, false, true, Server(Verb::ServerFilesWrite))
        }
        K::WovenUpdate { .. } => KindPolicy {
            resumable: true,
            dispatch_deadline: Some(WOVEN_UPDATE_TIMEOUT),
            ..row(true, false, false, Host)
        },
        K::ServerKill { .. } | K::Cancel { .. } => row(false, true, true, No),
        K::ConsoleInput { .. } | K::RconCommand { .. } => KindPolicy {
            enqueue_deadline: Some(CONSOLE_TTL),
            ..row(false, true, false, No)
        },
        K::SteamGuardCode { .. } => KindPolicy {
            enqueue_deadline: Some(STEAM_GUARD_TTL),
            ..row(false, true, false, No)
        },
        K::LogFetch { .. } | K::BackupRead { .. } => KindPolicy {
            enqueue_deadline: Some(CONSOLE_TTL),
            ..row(false, false, true, No)
        },
        K::FileList { .. }
        | K::FileRead { .. }
        | K::InventoryRefresh
        | K::DesiredStateSync { .. }
        | K::DiscoveryScan { .. }
        | K::PortStatus { .. } => row(false, false, true, No),
    }
}

/// A refusal from a [`PreDispatchAuthorize`] hook; the command fails with `code`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchRefusal {
    /// Stable machine-readable code, such as `steam_account_forbidden`.
    pub code: String,
    /// Human-readable detail, shown with the failed activity.
    pub message: String,
}

/// Boxed future returned by the command hooks.
pub type HookFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A check on the dispatch path of one kind. It runs after the command is claimed and
/// before its sealed secrets are opened; a refusal fails the command.
pub trait PreDispatchAuthorize: Send + Sync + std::fmt::Debug {
    /// Whether `command` may still be sent.
    fn authorize<'a>(
        &'a self,
        command: &'a CommandRow,
    ) -> HookFuture<'a, Result<(), DispatchRefusal>>;
}

/// Tells whether an account owns the Steam account an install or update uses, so its owner
/// may relay Steam Guard codes for it.
pub trait SteamAccountOwner: Send + Sync + std::fmt::Debug {
    /// Whether `user_id` owns the Steam account `command` logs in with.
    fn is_owner<'a>(
        &'a self,
        command: &'a CommandRow,
        user_id: &'a str,
    ) -> HookFuture<'a, anyhow::Result<bool>>;
}

/// Hooks other features register on the queue.
#[derive(Debug, Default)]
pub struct CommandHooks {
    pre_dispatch: RwLock<HashMap<&'static str, Arc<dyn PreDispatchAuthorize>>>,
    steam_owner: RwLock<Option<Arc<dyn SteamAccountOwner>>>,
}

impl CommandHooks {
    /// Run `hook` before every dispatch of kind `kind` (the wire tag, such as
    /// `server_install`), replacing an earlier one.
    pub fn register_pre_dispatch(&self, kind: &'static str, hook: Arc<dyn PreDispatchAuthorize>) {
        self.pre_dispatch
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(kind, hook);
    }

    /// Use `hook` to find the owner of a command's Steam account.
    pub fn register_steam_owner(&self, hook: Arc<dyn SteamAccountOwner>) {
        *self
            .steam_owner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(hook);
    }

    pub(super) fn pre_dispatch(&self, kind: &str) -> Option<Arc<dyn PreDispatchAuthorize>> {
        self.pre_dispatch
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(kind)
            .cloned()
    }

    fn steam_owner(&self) -> Option<Arc<dyn SteamAccountOwner>> {
        self.steam_owner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

/// Who asked for a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandActor {
    /// An account.
    User(AuditActor),
    /// The server itself, such as the reconciler.
    System(&'static str),
    /// A schedule of a server, acting for the account that created it (if it still exists).
    Schedule {
        /// The schedule's id.
        id: String,
        /// The account that created the schedule.
        owner: Option<String>,
    },
}

impl CommandActor {
    /// The actor of an authorization context.
    pub fn of(authz: &Authz) -> Self {
        Self::User(audit_actor(authz))
    }

    fn account_id(&self) -> Option<&str> {
        match self {
            Self::User(actor) => actor.id(),
            Self::Schedule { owner, .. } => owner.as_deref(),
            Self::System(_) => None,
        }
    }

    /// The actor as the audit trail names it.
    pub fn audit(&self) -> AuditActor {
        match self {
            Self::User(actor) => actor.clone(),
            Self::System(name) => AuditActor::System { name },
            Self::Schedule { .. } => AuditActor::System { name: "schedule" },
        }
    }

    /// What the audit summary says about who acted when the audit actor alone does not.
    fn origin_note(&self) -> Option<String> {
        match self {
            Self::Schedule { id, .. } => Some(format!(" (schedule {id})")),
            Self::User(_) | Self::System(_) => None,
        }
    }
}

/// A command to queue.
#[derive(Debug, Clone)]
pub struct NewCommand {
    host_id: String,
    kind: CommandKind,
    actor: CommandActor,
    server_id: Option<String>,
    target_id: Option<String>,
    expect_version: Option<String>,
}

impl NewCommand {
    /// `kind` for host `host_id`, asked for by `actor`.
    pub fn new(host_id: impl Into<String>, kind: CommandKind, actor: CommandActor) -> Self {
        let server_id = kind.server_id().map(|id| id.to_string());
        let target_id = kind.target_command().map(|id| id.to_string());
        Self {
            host_id: host_id.into(),
            kind,
            actor,
            server_id,
            target_id,
            expect_version: None,
        }
    }

    /// For a Woven update: the version whose report in `hello` proves it succeeded.
    #[must_use]
    pub fn expect_version(mut self, version: impl Into<String>) -> Self {
        self.expect_version = Some(version.into());
        self
    }

    /// Attribute the command to server `server_id`, for kinds that do not name one.
    #[must_use]
    fn for_server(mut self, server_id: Option<String>) -> Self {
        if self.server_id.is_none() {
            self.server_id = server_id;
        }
        self
    }
}

/// A command sealed and ready to insert with [`CommandService::insert_in`].
#[derive(Debug, Clone)]
pub struct PreparedCommand {
    row: CommandRow,
    secrets: Vec<SecretRow>,
    actor: CommandActor,
}

impl PreparedCommand {
    /// The row that will be stored.
    pub fn row(&self) -> &CommandRow {
        &self.row
    }

    /// The command showing `phase` while it is queued.
    #[must_use]
    pub(crate) fn in_phase(mut self, phase: &str) -> Self {
        self.row.phase = Some(phase.to_owned());
        self
    }
}

/// Failure to queue a command.
#[derive(Debug, thiserror::Error)]
pub enum CommandError {
    /// The command breaks a protocol limit or is malformed.
    #[error("{0}")]
    Invalid(String),
    /// The host, the actor or the target command does not exist, or the command repeats a
    /// cancellation.
    #[error("the command conflicts with the stored state")]
    Conflict,
    /// The database failed.
    #[error(transparent)]
    Db(DbError),
    /// Sealing a secret field failed.
    #[error("cannot seal a secret field of the command")]
    Seal,
}

impl From<DbError> for CommandError {
    fn from(error: DbError) -> Self {
        match error {
            DbError::Conflict => Self::Conflict,
            other => Self::Db(other),
        }
    }
}

impl From<CommandError> for ApiError {
    fn from(error: CommandError) -> Self {
        match error {
            CommandError::Invalid(message) => Self::Validation(message),
            CommandError::Conflict => Self::Conflict(error.to_string()),
            CommandError::Db(error) => Self::internal(error),
            CommandError::Seal => Self::internal(anyhow::anyhow!("cannot seal a command secret")),
        }
    }
}

/// A command reached a final state; the data it returned is only here for kinds whose data
/// is not stored (file content and log lines).
#[derive(Debug, Clone)]
pub struct Finished {
    /// The command.
    pub command_id: String,
    /// Its final state.
    pub state: &'static str,
    /// Data Woven returned with the result.
    pub data: Option<ResultData>,
}

/// What the lease job did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExpiryReport {
    /// Commands queued again.
    pub requeued: u64,
    /// Commands that expired.
    pub expired: u64,
    /// Commands canceled because a cancellation was waiting.
    pub canceled: u64,
    /// The job skipped its work because Woven ingest is closed.
    pub paused: bool,
}

/// Per-host dispatch bookkeeping: one task per host at a time, re-run when woken while busy.
#[derive(Debug, Default)]
pub(super) struct Wakeups {
    pub(super) pending: std::sync::Mutex<HashMap<String, bool>>,
}

/// The queue, its dispatcher and the handlers of Woven's answers.
pub struct CommandService {
    pub(super) db: Db,
    pub(super) repo: SqlCommandRepo,
    pub(super) secrets: Arc<SecretStore>,
    pub(super) hub: Arc<WovenHub>,
    pub(super) events: Arc<EventBus>,
    pub(super) auth: Arc<AuthState>,
    pub(super) rbac: Arc<RbacState>,
    pub(super) hooks: CommandHooks,
    pub(super) wakeups: Wakeups,
    pub(super) tasks: TaskTracker,
    pub(super) shutdown: CancellationToken,
    ingest_open: AtomicBool,
    finished: broadcast::Sender<Arc<Finished>>,
}

impl std::fmt::Debug for CommandService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CommandService").finish_non_exhaustive()
    }
}

pub(super) fn at_text(at: OffsetDateTime) -> String {
    timestamp(at)
}

pub(super) fn after(at: OffsetDateTime, span: Duration) -> OffsetDateTime {
    at + time::Duration::try_from(span).unwrap_or(time::Duration::ZERO)
}

/// The stored kind of a row, with secret fields still sealed.
pub fn stored_kind(row: &CommandRow) -> Option<CommandKind> {
    serde_json::from_str(&row.payload_json).ok()
}

/// The scope a command is authorized against: its server on its host, or its host.
pub fn scope_of(row: &CommandRow) -> Scope {
    match &row.server_id {
        Some(server) => Scope::server(server.clone()).on_host(row.host_id.clone()),
        None => Scope::host(row.host_id.clone()),
    }
}

/// Whether `authz` may see `row`: `server.view` for server commands, `host.manage` on the
/// host for host commands.
pub fn can_view(authz: &Authz, row: &CommandRow) -> bool {
    match &row.server_id {
        Some(_) => authz.can_view(&scope_of(row)),
        None => authz
            .authorize(Verb::HostManage, Some(&scope_of(row)))
            .is_ok(),
    }
}

/// The commands `authz` may see, as a filter for the repository.
pub fn visibility(authz: &Authz) -> CommandVisibility {
    let mut vis = CommandVisibility::default();
    if authz.disabled || matches!(authz.principal, crate::rbac::Principal::Woven { .. }) {
        return vis;
    }
    let grants = &authz.grants;
    vis.all_server_commands = grants.global().contains(&Verb::ServerView);
    // As in the server list: a global grant alone does not show a private server.
    vis.hide_private_servers = !authz.is_admin();
    vis.all_host_commands = grants.global().contains(&Verb::HostManage);
    for (key, verbs) in grants.scoped() {
        match key.kind {
            ScopeKind::Server if verbs.contains(&Verb::ServerView) => {
                vis.servers.push(key.id.clone());
            }
            ScopeKind::Host => {
                if verbs.contains(&Verb::ServerView) {
                    vis.server_hosts.push(key.id.clone());
                }
                if verbs.contains(&Verb::HostManage) {
                    vis.hosts.push(key.id.clone());
                }
            }
            _ => {}
        }
    }
    vis
}

fn coded(status: axum::http::StatusCode, code: &'static str, message: &str) -> ApiError {
    ApiError::Coded {
        status,
        code,
        message: message.to_owned(),
    }
}

impl CommandService {
    /// The queue over `db`, sending through `hub` and publishing on `events`.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        db: Db,
        secrets: Arc<SecretStore>,
        hub: Arc<WovenHub>,
        events: Arc<EventBus>,
        auth: Arc<AuthState>,
        rbac: Arc<RbacState>,
        shutdown: CancellationToken,
    ) -> Self {
        Self {
            repo: SqlCommandRepo::new(db.clone()),
            db,
            secrets,
            hub,
            events,
            auth,
            rbac,
            hooks: CommandHooks::default(),
            wakeups: Wakeups::default(),
            tasks: TaskTracker::new(),
            shutdown,
            ingest_open: AtomicBool::new(true),
            finished: broadcast::channel(FINISHED_BUFFER).0,
        }
    }

    /// Hooks other features register.
    pub fn hooks(&self) -> &CommandHooks {
        &self.hooks
    }

    /// The repository.
    pub fn repo(&self) -> &SqlCommandRepo {
        &self.repo
    }

    /// Commands reaching a final state, with the data Woven returned. Consumers that wait
    /// for file content or log lines take them from here; that data is never stored.
    pub fn subscribe_finished(&self) -> broadcast::Receiver<Arc<Finished>> {
        self.finished.subscribe()
    }

    /// Open or close Woven ingest. While it is closed (maintenance, a restored database)
    /// Woven holds its results, so no lease expires; reopening extends every active lease.
    pub async fn set_ingest_open(&self, open: bool) -> Result<(), DbError> {
        let was = self.ingest_open.swap(open, Ordering::SeqCst);
        if open && !was {
            let at = now();
            self.repo
                .extend_all_active(&at_text(after(at, lease())), &at_text(at))
                .await?;
        }
        Ok(())
    }

    /// Run `work` in a task the server waits for when it stops.
    pub(crate) fn spawn(&self, work: impl Future<Output = ()> + Send + 'static) {
        self.tasks.spawn(work);
    }

    /// Whether Woven ingest is open.
    pub fn ingest_open(&self) -> bool {
        self.ingest_open.load(Ordering::SeqCst)
    }

    /// Seal the secret fields of `new` and build its row, without touching the database.
    pub fn prepare(&self, new: NewCommand) -> Result<PreparedCommand, CommandError> {
        new.kind
            .validate()
            .map_err(|e| CommandError::Invalid(e.to_string()))?;
        if new
            .expect_version
            .as_deref()
            .is_some_and(|v| !gw_protocol::version::is_semver(v) || v.len() > 64)
        {
            return Err(CommandError::Invalid(
                "expect_version: not a semantic version".into(),
            ));
        }
        let rules = policy(&new.kind);
        let id = gw_db::new_id();
        let mut stored = new.kind.clone();
        let mut secrets = Vec::new();
        for (position, field) in stored.sensitive_fields_mut().into_iter().enumerate() {
            let column = format!("payload.{position}");
            let sealed = self
                .secrets
                .seal_row(
                    &SecretBinding::new(SECRET_TABLE, &id, &column),
                    field.expose(),
                )
                .map_err(|_| CommandError::Seal)?;
            *field = Sensitive::new(sealed.id.clone());
            secrets.push(sealed);
        }
        let payload_json =
            serde_json::to_string(&stored).map_err(|e| CommandError::Invalid(e.to_string()))?;
        if payload_json.len() > MAX_PAYLOAD_BYTES {
            return Err(CommandError::Invalid("the command is too large".into()));
        }
        let at = now();
        let row = CommandRow {
            id,
            host_id: new.host_id,
            server_id: new.server_id,
            kind: new.kind.name().to_owned(),
            mutating: rules.mutating,
            payload_json,
            actor_id: new.actor.account_id().map(str::to_owned),
            target_id: new.target_id,
            state: states::QUEUED.to_owned(),
            attempt: 0,
            max_attempts: i64::from(rules.max_attempts),
            lease_until: None,
            expires_at: rules.enqueue_deadline.map(|d| at_text(after(at, d))),
            expect_version: new.expect_version,
            phase: None,
            percent: None,
            message: None,
            error_code: None,
            result_json: None,
            completed_after_expiry: false,
            created_at: at_text(at),
            started_at: None,
            finished_at: None,
            updated_at: at_text(at),
        };
        Ok(PreparedCommand {
            row,
            secrets,
            actor: new.actor,
        })
    }

    /// Store `prepared` inside `tx`. The dispatcher sees it only after the commit; call
    /// [`CommandService::enqueued`] then.
    pub async fn insert_in(&self, tx: &mut Tx, prepared: &PreparedCommand) -> Result<(), DbError> {
        for secret in &prepared.secrets {
            self.secrets.insert_in(tx, secret).await?;
        }
        self.repo.insert_in(tx, &prepared.row).await?;
        for (position, secret) in prepared.secrets.iter().enumerate() {
            let position = i64::try_from(position).unwrap_or(i64::MAX);
            self.repo
                .insert_secret_in(tx, &prepared.row.id, position, &secret.id)
                .await?;
        }
        Ok(())
    }

    /// Announce a committed command: audit it, publish it and wake the dispatcher.
    pub fn enqueued(self: &Arc<Self>, prepared: &PreparedCommand) {
        let row = &prepared.row;
        if row.mutating || row.kind == "cancel" {
            let summary = row.server_id.as_ref().map_or_else(
                || format!("queued {}", row.kind),
                |server| format!("queued {} for server {server}", row.kind),
            );
            let summary = match prepared.actor.origin_note() {
                Some(note) => format!("{summary}{note}"),
                None => summary,
            };
            self.auth.audit(
                AuditEvent::new("command.enqueue", prepared.actor.audit())
                    .target("command", row.id.clone())
                    .summary(summary),
            );
        }
        self.publish(row);
        self.wake(&row.host_id);
    }

    /// Store `new` in its own transaction and wake the dispatcher.
    pub async fn enqueue(self: &Arc<Self>, new: NewCommand) -> Result<CommandRow, CommandError> {
        let prepared = self.prepare(new)?;
        let (service, insert) = (Arc::clone(self), prepared.clone());
        self.db
            .tx(move |tx| Box::pin(async move { service.insert_in(tx, &insert).await }))
            .await?;
        self.enqueued(&prepared);
        Ok(prepared.row)
    }

    /// The command `id`.
    pub async fn get(&self, id: &str) -> Result<Option<CommandRow>, DbError> {
        self.repo.get(id).await
    }

    /// One page of the commands `filter` selects and their total.
    pub async fn list(&self, filter: &CommandFilter) -> Result<(Vec<CommandRow>, u64), DbError> {
        self.repo.list(filter).await
    }

    /// Whether the lists of `authz` have the command `id`.
    pub async fn listed(&self, authz: &Authz, id: &str) -> Result<bool, DbError> {
        Ok(authz.is_admin() || self.repo.shows(&visibility(authz), id).await?)
    }

    /// The command `id` when `authz` may see it; 404 otherwise. Whoever can open a private server
    /// can open its commands although lists leave them out, but only while the server exists.
    pub async fn visible(&self, authz: &Authz, id: &str) -> Result<CommandRow, ApiError> {
        let hidden = || ApiError::not_found("not found");
        let row = self.repo.get(id).await.map_err(ApiError::internal)?;
        let row = row.filter(|row| can_view(authz, row)).ok_or_else(hidden)?;
        if let Some(server) = &row.server_id
            && !self.listed(authz, id).await.map_err(ApiError::internal)?
        {
            match SqlGameServerRepo::new(self.db.clone()).get(server).await {
                Ok(_) => {}
                Err(DbError::NotFound) => return Err(hidden()),
                Err(error) => return Err(ApiError::internal(error)),
            }
        }
        Ok(row)
    }

    /// Cancel the command `id` for `authz`: a queued command is canceled at once, an active
    /// one gets a `cancel` command for Woven. Asking again is a no-op.
    pub async fn cancel(
        self: &Arc<Self>,
        authz: &Authz,
        id: &str,
        ip: IpAddr,
    ) -> Result<CommandRow, ApiError> {
        let row = self.visible(authz, id).await?;
        let rules = stored_kind(&row).map(|k| policy(&k));
        let cancel = rules.map_or(CancelRule::No, |r| r.cancel);
        match cancel {
            CancelRule::No => {
                return Err(coded(
                    axum::http::StatusCode::CONFLICT,
                    "not_cancelable",
                    "this activity cannot be canceled",
                ));
            }
            CancelRule::Server(verb) => authz.authorize(verb, Some(&scope_of(&row)))?,
            CancelRule::Host => authz.authorize(Verb::HostManage, Some(&scope_of(&row)))?,
        }
        let finished = || {
            coded(
                axum::http::StatusCode::CONFLICT,
                "already_finished",
                "the activity has already finished",
            )
        };
        if !states::OPEN.contains(&row.state.as_str()) {
            return Err(finished());
        }
        let audit = |summary: &str| {
            self.auth.audit(
                AuditEvent::new("command.cancel", audit_actor(authz))
                    .target("command", row.id.clone())
                    .ip(ip)
                    .summary(summary.to_owned()),
            );
        };
        if row.state == states::QUEUED {
            let done = self
                .finish(
                    &row,
                    &[states::QUEUED],
                    Finish {
                        state: states::CANCELED,
                        at: at_text(now()),
                        error_code: None,
                        message: None,
                        result_json: None,
                        completed_after_expiry: false,
                    },
                    None,
                )
                .await
                .map_err(ApiError::internal)?;
            if done {
                audit(&format!("canceled queued {}", row.kind));
                return self.reload(&row.id).await;
            }
        }
        if self
            .repo
            .cancel_of(&row.id)
            .await
            .map_err(ApiError::internal)?
            .is_none()
        {
            let target = Uuid::parse_str(&row.id).map_err(ApiError::internal)?;
            let new = NewCommand::new(
                row.host_id.clone(),
                CommandKind::Cancel { command_id: target },
                CommandActor::of(authz),
            )
            .for_server(row.server_id.clone());
            match self.enqueue(new).await {
                Ok(_) | Err(CommandError::Conflict) => {}
                Err(error) => return Err(error.into()),
            }
            audit(&format!("asked Woven to cancel {}", row.kind));
        }
        let current = self.reload(&row.id).await?;
        if states::OPEN.contains(&current.state.as_str()) || current.state == states::CANCELED {
            Ok(current)
        } else {
            Err(finished())
        }
    }

    /// Cancel the open command `id` on the server's own behalf, for work whose purpose is
    /// gone (its server was deleted): a queued command is canceled at once, an active one
    /// gets a `cancel` command for Woven. A command that finished is left alone.
    pub async fn cancel_unneeded(
        self: &Arc<Self>,
        id: &str,
        by: &'static str,
    ) -> Result<(), ApiError> {
        let Some(row) = self.repo.get(id).await.map_err(ApiError::internal)? else {
            return Ok(());
        };
        if !states::OPEN.contains(&row.state.as_str()) {
            return Ok(());
        }
        let actor = CommandActor::System(by);
        if row.state == states::QUEUED {
            let done = self
                .finish(
                    &row,
                    &[states::QUEUED],
                    Finish {
                        state: states::CANCELED,
                        at: at_text(now()),
                        error_code: None,
                        message: None,
                        result_json: None,
                        completed_after_expiry: false,
                    },
                    None,
                )
                .await
                .map_err(ApiError::internal)?;
            if done {
                self.auth.audit(
                    AuditEvent::new("command.cancel", actor.audit())
                        .target("command", row.id.clone())
                        .summary(format!("canceled queued {}", row.kind)),
                );
                return Ok(());
            }
        }
        if self
            .repo
            .cancel_of(&row.id)
            .await
            .map_err(ApiError::internal)?
            .is_none()
        {
            let target = Uuid::parse_str(&row.id).map_err(ApiError::internal)?;
            let new = NewCommand::new(
                row.host_id.clone(),
                CommandKind::Cancel { command_id: target },
                actor.clone(),
            )
            .for_server(row.server_id.clone());
            match self.enqueue(new).await {
                Ok(_) | Err(CommandError::Conflict) => {}
                Err(error) => return Err(error.into()),
            }
            self.auth.audit(
                AuditEvent::new("command.cancel", actor.audit())
                    .target("command", row.id.clone())
                    .summary(format!("asked Woven to cancel {}", row.kind)),
            );
        }
        Ok(())
    }

    /// End the queued command `row` with `code` and `message`, because what it waited for failed.
    /// `false` when it is not queued any more.
    pub(crate) async fn fail_queued(
        self: &Arc<Self>,
        row: &CommandRow,
        code: &str,
        message: &str,
    ) -> Result<bool, DbError> {
        let failed = Finish {
            state: states::FAILED,
            at: at_text(now()),
            error_code: Some(code.to_owned()),
            message: Some(message.to_owned()),
            result_json: None,
            completed_after_expiry: false,
        };
        self.finish(row, &[states::QUEUED], failed, None).await
    }

    /// Cancel the queued command `id` inside `tx`. Call [`CommandService::canceled`] after the
    /// commit when it answers `true`.
    pub(crate) async fn cancel_queued_in(&self, tx: &mut Tx, id: &str) -> Result<bool, DbError> {
        let canceled = Finish {
            state: states::CANCELED,
            at: at_text(now()),
            error_code: None,
            message: None,
            result_json: None,
            completed_after_expiry: false,
        };
        let done = self
            .repo
            .finish_in(tx, id, &[states::QUEUED], &canceled)
            .await?;
        if done {
            self.repo.drop_secrets_in(tx, id).await?;
        }
        Ok(done)
    }

    /// Announce the command `id` that [`CommandService::cancel_queued_in`] canceled.
    pub(crate) async fn canceled(self: &Arc<Self>, id: &str, by: &CommandActor) {
        match self.repo.get(id).await {
            Ok(Some(row)) => {
                self.auth.audit(
                    AuditEvent::new("command.cancel", by.audit())
                        .target("command", row.id.clone())
                        .summary(format!("canceled queued {}", row.kind)),
                );
                self.announce_end(&row, states::CANCELED, None);
            }
            Ok(None) => {}
            Err(error) => tracing::warn!(%error, command = %id, "cannot read a canceled command"),
        }
    }

    /// Relay a Steam Guard `code` from `authz` to the install or update `target_id` waiting
    /// for it. Only the command's actor or the owner of its Steam account may do this.
    pub async fn relay_steam_guard(
        self: &Arc<Self>,
        authz: &Authz,
        target_id: &str,
        code: String,
        ip: IpAddr,
    ) -> Result<CommandRow, ApiError> {
        let row = self.visible(authz, target_id).await?;
        let waiting = matches!(row.kind.as_str(), "server_install" | "server_update")
            && states::ACTIVE.contains(&row.state.as_str());
        if !waiting {
            return Err(coded(
                axum::http::StatusCode::CONFLICT,
                "not_waiting_for_code",
                "this activity is not waiting for a Steam Guard code",
            ));
        }
        let caller = authz.account_id().unwrap_or_default();
        let mut allowed = !caller.is_empty() && row.actor_id.as_deref() == Some(caller);
        if !allowed
            && !caller.is_empty()
            && let Some(owner) = self.hooks.steam_owner()
        {
            allowed = owner
                .is_owner(&row, caller)
                .await
                .map_err(ApiError::internal)?;
        }
        let event = AuditEvent::new("command.steam_guard", audit_actor(authz))
            .target("command", row.id.clone())
            .ip(ip)
            .summary("sent a Steam Guard code");
        if !allowed {
            self.auth.audit(
                event
                    .outcome(AuditOutcome::Denied)
                    .summary("not the activity's actor or the Steam account's owner"),
            );
            return Err(coded(
                axum::http::StatusCode::FORBIDDEN,
                "steam_guard_forbidden",
                "only the person who started this activity or the Steam account's owner can send its code",
            ));
        }
        let target = Uuid::parse_str(&row.id).map_err(ApiError::internal)?;
        let new = NewCommand::new(
            row.host_id.clone(),
            CommandKind::SteamGuardCode {
                command_id: target,
                code: Sensitive::new(code),
            },
            CommandActor::of(authz),
        )
        .for_server(row.server_id.clone());
        let created = self.enqueue(new).await?;
        self.auth
            .audit(event.summary(format!("relayed a code as {}", created.id)));
        Ok(created)
    }

    async fn reload(&self, id: &str) -> Result<CommandRow, ApiError> {
        self.repo
            .get(id)
            .await
            .map_err(ApiError::internal)?
            .ok_or_else(|| ApiError::not_found("not found"))
    }

    /// Move `row` from one of `from` to a final state, removing its sealed secrets in the
    /// same transaction; then publish, wake its host and tell result subscribers.
    pub(super) async fn finish(
        self: &Arc<Self>,
        row: &CommandRow,
        from: &'static [&'static str],
        finish: Finish,
        data: Option<ResultData>,
    ) -> Result<bool, DbError> {
        let (repo, id, outcome) = (self.repo.clone(), row.id.clone(), finish.clone());
        let done = self
            .db
            .tx(move |tx| {
                Box::pin(async move {
                    let done = repo.finish_in(tx, &id, from, &outcome).await?;
                    if done {
                        repo.drop_secrets_in(tx, &id).await?;
                    }
                    Ok(done)
                })
            })
            .await?;
        if done {
            let mut after = row.clone();
            after.state = finish.state.to_owned();
            after.error_code.clone_from(&finish.error_code);
            if finish.message.is_some() {
                after.message.clone_from(&finish.message);
            }
            after.updated_at.clone_from(&finish.at);
            self.announce_end(&after, finish.state, data);
            if finish.state == states::EXPIRED {
                self.notify_expired(row).await;
            }
        }
        Ok(done)
    }

    /// Publish `row`, which reached the final `state`, tell result subscribers and wake its host.
    fn announce_end(
        self: &Arc<Self>,
        row: &CommandRow,
        state: &'static str,
        data: Option<ResultData>,
    ) {
        self.publish(row);
        let _ = self.finished.send(Arc::new(Finished {
            command_id: row.id.clone(),
            state,
            data,
        }));
        self.wake(&row.host_id);
    }

    /// Queue `row` again from one of `from` when it has attempts left.
    async fn requeue(
        self: &Arc<Self>,
        row: &CommandRow,
        from: &'static [&'static str],
    ) -> Result<bool, DbError> {
        let (repo, id, at) = (self.repo.clone(), row.id.clone(), at_text(now()));
        let done = self
            .db
            .tx(move |tx| Box::pin(async move { repo.requeue_in(tx, &id, from, &at).await }))
            .await?;
        if done {
            let mut after = row.clone();
            states::QUEUED.clone_into(&mut after.state);
            after.phase = None;
            after.percent = None;
            self.publish(&after);
            self.wake(&row.host_id);
        }
        Ok(done)
    }

    async fn notify_expired(&self, row: &CommandRow) {
        let Some(user) = &row.actor_id else {
            return;
        };
        let note = NewNotification::new(
            user.clone(),
            NotificationLevel::Warning,
            format!("Activity {} expired", row.kind),
        )
        .body("The host did not finish it in time. Check the host and run it again if needed")
        .link(format!("/activity/{}", row.id));
        if let Err(error) = Notifier::new(self.db.clone(), Arc::clone(&self.events))
            .notify(note)
            .await
        {
            tracing::warn!(%error, command = %row.id, "cannot notify about an expired activity");
        }
    }

    /// Publish the state of `row` on its server's topic and on `jobs`.
    pub(crate) fn publish(&self, row: &CommandRow) {
        let activity = ActivityEvent {
            id: row.id.clone(),
            kind: row.kind.clone(),
            server_id: row.server_id.clone(),
            state: row.state.clone(),
            phase: row.phase.clone(),
            percent: row.percent.and_then(|p| u8::try_from(p).ok()),
            message: row.message.clone(),
            error_code: row.error_code.clone(),
            at: row.updated_at.clone(),
        };
        let mut topics = vec![Topic::jobs()];
        if let Some(server) = &row.server_id {
            topics.push(Topic::server(server));
        }
        for topic in topics {
            let payload = EventPayload::Activity {
                activity: Box::new(activity.clone()),
            };
            if let Err(error) = self.events.publish(&topic, payload) {
                tracing::debug!(%error, command = %row.id, "cannot publish activity");
            }
        }
    }

    fn reject(
        &self,
        inbound: &Inbound,
        action: &'static str,
        what: &str,
        row: Option<&CommandRow>,
    ) {
        let mut event = AuditEvent::new(
            action,
            AuditActor::Woven {
                id: inbound.host_id.clone(),
            },
        )
        .outcome(AuditOutcome::Denied)
        .summary(format!("{what} for a command of another host"));
        if let Some(row) = row {
            event = event.target("command", row.id.clone());
        }
        self.auth.audit(event);
    }

    /// Woven took a command.
    pub async fn on_ack(self: &Arc<Self>, inbound: &Inbound) -> Result<(), DbError> {
        let Body::Ack(ack) = &inbound.envelope.body else {
            return Ok(());
        };
        let id = ack.command_id.to_string();
        let at = now();
        if self
            .repo
            .ack(
                &id,
                &inbound.host_id,
                &at_text(after(at, lease())),
                &at_text(at),
            )
            .await?
        {
            if let Some(row) = self.repo.get(&id).await? {
                self.publish(&row);
            }
            return Ok(());
        }
        self.check_owner(inbound, &id, "ack").await
    }

    async fn check_owner(&self, inbound: &Inbound, id: &str, what: &str) -> Result<(), DbError> {
        match self.repo.get(id).await? {
            Some(row) if row.host_id != inbound.host_id => {
                self.reject(inbound, "woven.command_rejected", what, Some(&row));
            }
            Some(_) => {}
            None => {
                tracing::debug!(host = %inbound.host_id, "dropping an answer for an unknown command");
            }
        }
        Ok(())
    }

    /// Woven reported progress: the command is running and its lease is extended.
    pub async fn on_progress(self: &Arc<Self>, inbound: &Inbound) -> Result<(), DbError> {
        let Body::Progress(progress) = &inbound.envelope.body else {
            return Ok(());
        };
        let id = progress.command_id.to_string();
        let at = now();
        let percent = progress.percent.map(i64::from);
        if self
            .repo
            .progress(
                &id,
                &inbound.host_id,
                &progress.phase,
                percent,
                &progress.message,
                &at_text(after(at, lease())),
                &at_text(at),
            )
            .await?
        {
            if let Some(row) = self.repo.get(&id).await? {
                self.publish(&row);
            }
            return Ok(());
        }
        self.check_owner(inbound, &id, "progress").await
    }

    /// Woven listed the commands it is working on: their leases are extended.
    pub async fn on_heartbeat(&self, inbound: &Inbound) -> Result<(), DbError> {
        let Body::Heartbeat(heartbeat) = &inbound.envelope.body else {
            return Ok(());
        };
        if heartbeat.running.is_empty() {
            return Ok(());
        }
        let ids: Vec<String> = heartbeat.running.iter().map(Uuid::to_string).collect();
        let at = now();
        self.repo
            .extend_leases(
                &inbound.host_id,
                &ids,
                &at_text(after(at, lease())),
                &at_text(at),
            )
            .await?;
        Ok(())
    }

    /// A command ended on Woven.
    pub async fn on_result(self: &Arc<Self>, inbound: &Inbound) -> Result<(), DbError> {
        let Body::Result(result) = &inbound.envelope.body else {
            return Ok(());
        };
        let id = result.command_id.to_string();
        let Some(row) = self.repo.get(&id).await? else {
            tracing::debug!(host = %inbound.host_id, "dropping a result for an unknown command");
            return Ok(());
        };
        if row.host_id != inbound.host_id {
            self.reject(inbound, "woven.command_rejected", "result", Some(&row));
            return Ok(());
        }
        if !states::RESULT_FROM.contains(&row.state.as_str()) {
            return Ok(());
        }
        let rules = stored_kind(&row).map(|k| policy(&k));
        let at = at_text(now());
        let late = row.state == states::EXPIRED;
        let (state, error_code, message) = match &result.outcome {
            Outcome::Failed { code, .. } if code == WOVEN_RESTARTED => {
                if rules.is_some_and(|r| r.resumable) {
                    tracing::debug!(command = %row.id, "ignoring a restart report for a resumable command");
                    return Ok(());
                }
                if states::ACTIVE.contains(&row.state.as_str())
                    && row.attempt < row.max_attempts
                    && self.requeue(&row, states::ACTIVE).await?
                {
                    return Ok(());
                }
                if row.state == states::QUEUED && row.attempt < row.max_attempts {
                    return Ok(());
                }
                (
                    states::FAILED,
                    Some(WOVEN_RESTARTED.to_owned()),
                    Some("Woven restarted while the command was running".to_owned()),
                )
            }
            Outcome::Failed { code, message } => {
                (states::FAILED, Some(code.clone()), Some(message.clone()))
            }
            Outcome::Succeeded => (states::SUCCEEDED, None, None),
            Outcome::Canceled => (states::CANCELED, None, None),
        };
        let stored = result.data.as_ref().filter(|d| {
            matches!(
                d,
                ResultData::FileList { .. }
                    | ResultData::DiscoveryScan { .. }
                    | ResultData::Backup { .. }
                    | ResultData::ModInstalled { .. }
                    | ResultData::ProfileHeld
            )
        });
        let result_json = stored.and_then(|d| serde_json::to_string(d).ok());
        self.finish(
            &row,
            states::RESULT_FROM,
            Finish {
                state,
                at,
                error_code,
                message,
                result_json,
                completed_after_expiry: late,
            },
            result.data.clone(),
        )
        .await?;
        Ok(())
    }

    /// A server's state from Woven is accepted only for servers assigned to that host; any
    /// other is audited. Consumers of these events check [`CommandService::server_on_host`]
    /// themselves.
    pub async fn on_server_state(&self, inbound: &Inbound) -> Result<(), DbError> {
        let Body::Event(Event::ServerState { server_id, .. }) = &inbound.envelope.body else {
            return Ok(());
        };
        if !self
            .server_on_host(&server_id.to_string(), &inbound.host_id)
            .await?
        {
            self.auth.audit(
                AuditEvent::new(
                    "woven.server_state_rejected",
                    AuditActor::Woven {
                        id: inbound.host_id.clone(),
                    },
                )
                .outcome(AuditOutcome::Denied)
                .target("server", server_id.to_string())
                .summary("server state for a server not assigned to this host"),
            );
        }
        Ok(())
    }

    /// Whether server `server_id` is assigned to host `host_id`.
    pub async fn server_on_host(&self, server_id: &str, host_id: &str) -> Result<bool, DbError> {
        let scope = self
            .rbac
            .entities
            .find(ScopeKind::Server, server_id)
            .await?;
        Ok(scope
            .and_then(|s| s.host_key())
            .is_some_and(|host| host.id == host_id))
    }

    /// A host connected: settle Woven updates from what it reports, then dispatch.
    pub async fn on_connect(self: &Arc<Self>, host_id: &str) -> Result<(), DbError> {
        if let Some(presence) = self.hub.presence(host_id) {
            self.settle_updates(host_id, &presence.hello).await?;
        }
        self.wake(host_id);
        Ok(())
    }

    /// Decide open Woven updates of `host_id` from its `hello`: the expected version or a
    /// confirmed helper outcome succeeds it, a rolled back or failed outcome fails it.
    /// Anything else leaves it to its deadline.
    pub async fn settle_updates(
        self: &Arc<Self>,
        host_id: &str,
        hello: &Hello,
    ) -> Result<(), DbError> {
        for row in self.repo.open_of_kind(host_id, "woven_update").await? {
            let Some(target) = row.expect_version.clone() else {
                continue;
            };
            let same =
                |v: &str| super::hub::semver_cmp(v, &target) == Some(std::cmp::Ordering::Equal);
            let outcome = hello
                .update_outcome
                .as_ref()
                .filter(|o| same(&o.to_version));
            let verdict = if same(&hello.woven_version) {
                Some((states::SUCCEEDED, None, None))
            } else {
                match outcome.map(|o| (o.phase, o.reason.clone())) {
                    Some((UpdatePhase::Confirmed, _)) => Some((states::SUCCEEDED, None, None)),
                    Some((UpdatePhase::RolledBack, reason)) => {
                        Some((states::FAILED, Some("update_rolled_back"), reason))
                    }
                    Some((UpdatePhase::Failed, reason)) => {
                        Some((states::FAILED, Some("update_failed"), reason))
                    }
                    None if hello.failed_versions.iter().any(|v| same(v)) => Some((
                        states::FAILED,
                        Some("update_failed"),
                        Some("the host reports this version as failed".to_owned()),
                    )),
                    Some((UpdatePhase::Interrupted, _)) | None => None,
                }
            };
            if let Some((state, code, message)) = verdict {
                self.finish(
                    &row,
                    states::OPEN,
                    Finish {
                        state,
                        at: at_text(now()),
                        error_code: code.map(str::to_owned),
                        message,
                        result_json: None,
                        completed_after_expiry: false,
                    },
                    None,
                )
                .await?;
            }
        }
        Ok(())
    }

    /// Take back commands whose lease or deadline ended before `at`.
    pub async fn expire_leases(
        self: &Arc<Self>,
        at: OffsetDateTime,
    ) -> Result<ExpiryReport, DbError> {
        let mut report = ExpiryReport::default();
        if !self.ingest_open() {
            report.paused = true;
            return Ok(report);
        }
        let stamp = at_text(at);
        let mut seen = BTreeSet::new();
        loop {
            let rows = self.repo.lapsed(&stamp, LAPSED_BATCH).await?;
            let fresh: Vec<_> = rows
                .into_iter()
                .filter(|r| seen.insert(r.id.clone()))
                .collect();
            if fresh.is_empty() {
                break;
            }
            for row in fresh {
                self.expire_one(&row, &stamp, &mut report).await?;
            }
        }
        Ok(report)
    }

    async fn expire_one(
        self: &Arc<Self>,
        row: &CommandRow,
        stamp: &str,
        report: &mut ExpiryReport,
    ) -> Result<(), DbError> {
        let deadline_passed = row.expires_at.as_deref().is_some_and(|e| e < stamp);
        let from: &'static [&'static str] = if row.state == states::QUEUED {
            &[states::QUEUED]
        } else {
            states::ACTIVE
        };
        let expire = Finish {
            state: states::EXPIRED,
            at: stamp.to_owned(),
            error_code: Some("lease_expired".to_owned()),
            message: Some(if deadline_passed {
                "the activity did not finish before its deadline".to_owned()
            } else {
                "the host stopped reporting on the activity".to_owned()
            }),
            result_json: None,
            completed_after_expiry: false,
        };
        if row.state != states::QUEUED && !deadline_passed && row.attempt < row.max_attempts {
            if self.repo.cancel_of(&row.id).await?.is_some() {
                let canceled = Finish {
                    state: states::CANCELED,
                    error_code: None,
                    message: None,
                    ..expire
                };
                if self.finish(row, from, canceled, None).await? {
                    report.canceled += 1;
                }
                return Ok(());
            }
            if self.requeue(row, from).await? {
                report.requeued += 1;
            }
            return Ok(());
        }
        if self.finish(row, from, expire, None).await? {
            report.expired += 1;
        }
        Ok(())
    }
}

/// Lease length for normal commands.
pub(super) fn lease() -> Duration {
    Duration::from_secs(u64::from(LEASE_SECS))
}

/// Register the command queue settings.
pub fn register_settings(registry: &mut SettingsRegistry) {
    registry.add(
        SettingDef::new(
            RETENTION_SETTING,
            SettingKind::Int { min: 1, max: 365 },
            serde_json::json!(DEFAULT_RETENTION_DAYS),
            "Days to keep finished commands, shown as activity history",
        )
        .admin_only(),
    );
}

/// Deletes finished commands older than `commands.retention_days`.
pub struct CommandRetention {
    db: Db,
    settings: Option<Arc<Settings>>,
    schedule: Schedule,
}

impl CommandRetention {
    /// The job, running at the configured daily time.
    pub fn new(deps: &JobDeps) -> Self {
        Self {
            db: deps.db.clone(),
            settings: deps.settings.clone(),
            schedule: deps.daily.clone(),
        }
    }

    fn days(&self) -> i64 {
        self.settings
            .as_ref()
            .and_then(|s| s.get::<i64>(RETENTION_SETTING).ok())
            .unwrap_or(DEFAULT_RETENTION_DAYS)
    }
}

impl Job for CommandRetention {
    fn name(&self) -> &'static str {
        "commands.retention"
    }

    fn description(&self) -> &'static str {
        "Delete finished Woven commands older than commands.retention_days"
    }

    fn schedule(&self) -> Schedule {
        self.schedule.clone()
    }

    fn run<'a>(&'a self, ctx: &'a JobContext) -> JobFuture<'a> {
        Box::pin(async move {
            let keep = jiff::SignedDuration::from_hours(24 * self.days());
            let cutoff = ctx.clock.now().checked_sub(keep)?;
            let removed = SqlCommandRepo::new(self.db.clone())
                .delete_finished_before(&stamp(cutoff))
                .await?;
            Ok(JobReport::new(format!(
                "{removed} finished commands removed"
            )))
        })
    }
}

/// The job that takes back commands whose lease ran out.
pub struct LeaseExpiry {
    commands: Option<Arc<CommandService>>,
}

impl LeaseExpiry {
    /// The job over the command queue of `deps`; it does nothing without Woven state.
    pub fn new(deps: &JobDeps) -> Self {
        Self {
            commands: deps.woven.as_ref().map(|w| Arc::clone(w.commands())),
        }
    }
}

impl Job for LeaseExpiry {
    fn name(&self) -> &'static str {
        "commands.lease_expiry"
    }

    fn description(&self) -> &'static str {
        "Queue Woven commands whose lease ran out again, or expire them when they have no attempts left"
    }

    fn schedule(&self) -> Schedule {
        Schedule::Interval(EXPIRY_INTERVAL)
    }

    fn run<'a>(&'a self, _ctx: &'a JobContext) -> JobFuture<'a> {
        Box::pin(async move {
            let Some(commands) = &self.commands else {
                return Ok(JobReport::new("Woven is not running"));
            };
            let report = commands.expire_leases(now()).await?;
            if report.paused {
                return Ok(JobReport::new("paused while Woven ingest is closed"));
            }
            Ok(JobReport::new(format!(
                "{} requeued, {} expired, {} canceled",
                report.requeued, report.expired, report.canceled
            )))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id() -> Uuid {
        Uuid::nil()
    }

    #[test]
    fn the_policy_table_matches_the_kinds() {
        let s = id();
        let retry_mutating = [
            CommandKind::ServerStart {
                server_id: s,
                profile: None,
                first_start: false,
            },
            CommandKind::ServerStop {
                server_id: s,
                graceful_timeout_secs: 5,
            },
            CommandKind::ServerUninstall {
                server_id: s,
                delete_data: false,
            },
            CommandKind::BackupCreate {
                server_id: s,
                backup_id: s,
                plan: Box::default(),
            },
            CommandKind::BackupDelete {
                server_id: s,
                backup_id: s,
            },
        ];
        for kind in &retry_mutating {
            let p = policy(kind);
            assert!(p.mutating && p.retryable && p.max_attempts == 3, "{kind:?}");
        }
        let once_mutating = [
            CommandKind::ServerRestart {
                server_id: s,
                graceful_timeout_secs: 5,
                profile: None,
                first_start: false,
            },
            CommandKind::ServerInstall {
                server_id: s,
                game_id: "g".into(),
                branch: None,
                manual: None,
            },
            CommandKind::ServerUpdate {
                server_id: s,
                branch: None,
                manual: None,
                validate: false,
            },
            CommandKind::ServerRollback { server_id: s },
            CommandKind::BackupRestore {
                server_id: s,
                backup_id: s,
                source_server_id: None,
                sha256: String::new(),
                include: Vec::new(),
            },
            CommandKind::FileDelete {
                server_id: s,
                path: "a".into(),
                recursive: false,
            },
            CommandKind::WovenUpdate {
                manifest: "m".into(),
                artifact_url: "https://example.invalid/a".into(),
                signature: String::new(),
                artifact_key: String::new(),
            },
        ];
        for kind in &once_mutating {
            let p = policy(kind);
            assert!(
                p.mutating && !p.retryable && p.max_attempts == 1,
                "{kind:?}"
            );
        }
        let kill = policy(&CommandKind::ServerKill { server_id: s });
        assert!(!kill.mutating && kill.bypass && kill.retryable && kill.max_attempts == 3);
        assert_eq!(kill.cancel, CancelRule::No);
        let cancel = policy(&CommandKind::Cancel { command_id: s });
        assert!(cancel.bypass && cancel.retryable && cancel.cancel == CancelRule::No);
        let guard = policy(&CommandKind::SteamGuardCode {
            command_id: s,
            code: Sensitive::new("x".into()),
        });
        assert!(guard.bypass && !guard.retryable && guard.enqueue_deadline.is_some());
        for console in [
            CommandKind::ConsoleInput {
                server_id: s,
                line: Sensitive::new("say hi".into()),
                step: None,
            },
            CommandKind::RconCommand {
                server_id: s,
                command: Sensitive::new("list".into()),
            },
        ] {
            let p = policy(&console);
            assert!(p.bypass && !p.retryable, "{console:?}");
            assert_eq!(p.enqueue_deadline, Some(CONSOLE_TTL), "{console:?}");
        }
        assert_eq!(
            policy(&CommandKind::ServerRollback { server_id: s }).cancel,
            CancelRule::Server(Verb::ServerEdit)
        );
        let list = policy(&CommandKind::FileList {
            server_id: s,
            path: "a".into(),
        });
        assert!(!list.mutating && !list.bypass && list.retryable && list.max_attempts == 3);
        let update = policy(&CommandKind::WovenUpdate {
            manifest: "m".into(),
            artifact_url: "u".into(),
            signature: String::new(),
            artifact_key: String::new(),
        });
        assert!(update.resumable && update.dispatch_deadline == Some(WOVEN_UPDATE_TIMEOUT));
        assert_eq!(update.cancel, CancelRule::Host);
    }

    #[test]
    fn cancel_verbs_follow_the_kind() {
        let s = id();
        let verb = |kind: CommandKind| policy(&kind).cancel;
        assert_eq!(
            verb(CommandKind::ServerRestart {
                server_id: s,
                graceful_timeout_secs: 1,
                profile: None,
                first_start: false,
            }),
            CancelRule::Server(Verb::ServerStop)
        );
        assert_eq!(
            verb(CommandKind::ConfigApply {
                server_id: s,
                scope: gw_protocol::command::ConfigScope::Full,
                revision: 1,
                files: Vec::new()
            }),
            CancelRule::Server(Verb::ServerEdit)
        );
        assert_eq!(
            verb(CommandKind::ServerUninstall {
                server_id: s,
                delete_data: true
            }),
            CancelRule::Server(Verb::ServerDelete)
        );
        assert_eq!(
            verb(CommandKind::BackupRestore {
                server_id: s,
                backup_id: s,
                source_server_id: None,
                sha256: String::new(),
                include: Vec::new(),
            }),
            CancelRule::Server(Verb::ServerBackup)
        );
        assert_eq!(
            verb(CommandKind::FileWrite {
                server_id: s,
                path: "a".into(),
                transfer_id: s,
                size_bytes: 0,
                sha256: "0".repeat(64),
                expected_modified_at: None,
                overwrite: false,
            }),
            CancelRule::Server(Verb::ServerFilesWrite)
        );
        assert_eq!(
            verb(CommandKind::ConsoleInput {
                server_id: s,
                line: "x".into(),
                step: None,
            }),
            CancelRule::No
        );
        assert_eq!(verb(CommandKind::InventoryRefresh), CancelRule::No);
    }
}
