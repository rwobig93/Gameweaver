//! Game servers on the server: create, actions, settings, passwords, favorites, deletion,
//! and the sources the catalog, the command queue and Woven read server data from.
//!
//! Every action that reaches a host is a command in the durable queue (`woven::commands`)
//! and answers with its activity id. Start, restart, stop and kill also set the desired state
//! and send the host its desired state, so Woven keeps a running server running, also after
//! a host reboot, within its crash restart limit.

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use anyhow::Context;
use axum::http::StatusCode;
use gw_db::repo::commands::{
    self as states, ACTIVE, CommandFilter, CommandRepo, CommandRow, CommandSort, CommandVisibility,
};
use gw_db::repo::favorites::{FavoriteRepo, SqlFavoriteRepo};
use gw_db::repo::game_files::{GameFileRepo, SqlGameFileRepo};
use gw_db::repo::game_servers::{
    DESIRED_RUNNING, DESIRED_STOPPED, GameServerQuery, GameServerRepo, GameServerRow,
    STATE_NOT_INSTALLED, SecretColumn, SentProfile, SqlGameServerRepo,
};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::grants::{GrantRepo, SqlGrantRepo};
use gw_db::repo::hosts::{HostRepo, HostRow, SqlHostRepo};
use gw_db::repo::install_waits::{InstallWaitRepo, SqlInstallWaitRepo};
use gw_db::repo::profiles::{KIND_SERVER, KIND_SHARED, ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_db::repo::secrets::SecretRow;
use gw_db::{Db, DbError, Tx};
use gw_gamedef::{Definition, Os, Placeholder, ProfileOverlay, TextRule};
use gw_protocol::command::{CommandKind, ConfigFile, ConfigScope, DesiredServer};
use gw_protocol::envelope::capability;
use secrecy::{ExposeSecret, SecretString};
use serde_json::Value;
use uuid::Uuid;
use zeroize::Zeroize;

use super::config::{ConfigBuilder, ConfigPlan, host_os};
use super::create::{
    CreateContext, CreateHooks, CreateRequest, GuardOutcome, HookError, Replay, register,
};
use super::desired_state::{DesiredStateSource, SourceFuture};
use super::events;
use super::host_profile::{StartWith, archive_folder_on, definition_hash, paths_on};
use super::install_plan;
use super::install_wait::{self, InstallWaits};
use super::license::License;
use super::limits::{ServerLimits, host_memory_bytes};
use super::required_values::{check_chosen, check_text, needs};
use crate::app::AppState;
use crate::audit::{AuditActor, AuditEvent};
use crate::auth::{AuthState, now, timestamp};
use crate::catalog::games::{GameUsage, GameUsages, UsageFuture as GameUsageFuture};
use crate::catalog::manual::files::current_for;
use crate::catalog::manual::version_check::{Fetcher, ManualUrlSource};
use crate::catalog::profiles::{
    DEFAULT_MAX_FILE_BYTES, EffectiveConfig, ProfileLayers, ProfileRules, ProfileUsage,
    ProfileUsages, UsageFuture as ProfileUsageFuture, authorize_assign, authorize_backup_content,
    authorize_overlay, stored_overlay,
};
use crate::catalog::source::{GameSource, VersionSources};
use crate::catalog::steam::branches::SteamBranches;
use crate::catalog::steam::version_job::{
    OwnersFuture, ServerOwnerSources, ServerOwners, SteamVersionSource,
};
use crate::catalog::systems::Systems;
use crate::crypto::{SecretBinding, SecretStore};
use crate::error::ApiError;
use crate::events::EventBus;
use crate::rbac::manage::audit_actor;
use crate::rbac::scope::{EntityLookup, LookupFuture};
use crate::rbac::{Authz, Invalidation, RbacState, Scope, ScopeKey, ScopeKind, Verb};
use crate::settings::Settings;
use crate::woven::WovenState;
use crate::woven::commands::{
    CommandActor, CommandError, CommandService, NewCommand, PreparedCommand, stored_kind,
};
use crate::woven::downloads::{DownloadGate, DownloadGates, GateFuture};

/// Table the sealed passwords are bound to.
pub const SECRET_TABLE: &str = "game_servers";
/// Longest server name, in characters.
pub const MAX_NAME: usize = 64;
/// Error code of a game without a default profile.
pub(super) const NO_DEFAULT_PROFILE: &str = "no_default_profile";
/// Longest password, in characters.
pub const MAX_PASSWORD: usize = 128;
/// Longest token of the company behind a game, in bytes; the most a launch value may have.
pub const MAX_TOKEN_BYTES: usize = gw_protocol::launch::MAX_LAUNCH_VALUE_BYTES;
/// Length of a generated password.
const GENERATED_PASSWORD_LEN: usize = 24;
/// Seconds a stop waits for a clean exit when the game definition says nothing.
pub const DEFAULT_STOP_SECS: u32 = 60;
/// The first Woven that refuses a rollback without a version before.
const ROLLBACK_WOVEN: semver::Version = semver::Version::new(0, 3, 0);

/// An action on a server that becomes a command for its host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerAction {
    /// Install the game files.
    Install,
    /// Update the game files, optionally verifying them.
    Update {
        /// Verify existing files while updating.
        validate: bool,
    },
    /// Start; the server should run from now on.
    Start,
    /// Stop gracefully; the server should not run.
    Stop,
    /// Stop and start; the server should run.
    Restart,
    /// Put back the files the last manual install or update replaced.
    Rollback,
    /// Kill at once; the server should not run. Cannot be canceled.
    Kill,
}

impl ServerAction {
    /// The route segment and audit name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::Update { .. } => "update",
            Self::Rollback => "rollback",
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Restart => "restart",
            Self::Kill => "kill",
        }
    }

    /// Every verb the caller needs on the server.
    pub const fn verbs(self) -> &'static [Verb] {
        match self {
            Self::Install | Self::Update { .. } | Self::Rollback => &[Verb::ServerEdit],
            Self::Start => &[Verb::ServerStart],
            Self::Stop | Self::Kill => &[Verb::ServerStop],
            Self::Restart => &[Verb::ServerStart, Verb::ServerStop],
        }
    }

    /// The desired state the action sets, if any.
    pub const fn desired(self) -> Option<&'static str> {
        match self {
            Self::Start | Self::Restart => Some(DESIRED_RUNNING),
            Self::Stop | Self::Kill => Some(DESIRED_STOPPED),
            Self::Install | Self::Update { .. } | Self::Rollback => None,
        }
    }

    const fn audit_action(self) -> &'static str {
        match self {
            Self::Install => "server.install",
            Self::Update { .. } => "server.update",
            Self::Rollback => "server.rollback",
            Self::Start => "server.start",
            Self::Stop => "server.stop",
            Self::Restart => "server.restart",
            Self::Kill => "server.kill",
        }
    }
}

/// Which write-only password a request sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasswordKind {
    /// The join password.
    Password,
    /// The in-game admin password.
    AdminPassword,
    /// The RCON password.
    RconPassword,
    /// The token of the company behind the game.
    GameToken,
}

impl PasswordKind {
    /// Parse the route segment.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "password" => Some(Self::Password),
            "admin_password" => Some(Self::AdminPassword),
            "rcon_password" => Some(Self::RconPassword),
            "game_token" => Some(Self::GameToken),
            _ => None,
        }
    }

    /// The route segment.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Password => "password",
            Self::AdminPassword => "admin_password",
            Self::RconPassword => "rcon_password",
            Self::GameToken => "game_token",
        }
    }

    /// The column holding the sealed secret.
    pub const fn column(self) -> SecretColumn {
        match self {
            Self::Password => SecretColumn::Password,
            Self::AdminPassword => SecretColumn::AdminPassword,
            Self::RconPassword => SecretColumn::RconPassword,
            Self::GameToken => SecretColumn::GameToken,
        }
    }

    /// The sealed secret of `row`, when one is set.
    pub(super) fn current(self, row: &GameServerRow) -> Option<&String> {
        match self {
            Self::Password => row.password_secret_id.as_ref(),
            Self::AdminPassword => row.admin_password_secret_id.as_ref(),
            Self::RconPassword => row.rcon_password_secret_id.as_ref(),
            Self::GameToken => row.game_token_secret_id.as_ref(),
        }
    }

    fn current_mut(self, row: &mut GameServerRow) -> &mut Option<String> {
        match self {
            Self::Password => &mut row.password_secret_id,
            Self::AdminPassword => &mut row.admin_password_secret_id,
            Self::RconPassword => &mut row.rcon_password_secret_id,
            Self::GameToken => &mut row.game_token_secret_id,
        }
    }
}

/// Check a password or token of a server.
fn check_secret(kind: PasswordKind, value: &str) -> Result<(), ApiError> {
    if kind != PasswordKind::GameToken {
        return check_password(value);
    }
    if value.is_empty()
        || value.len() > MAX_TOKEN_BYTES
        || value.chars().any(|c| c.is_control() || c.is_whitespace())
        || value.starts_with(['-', '@'])
    {
        return Err(ApiError::Validation(format!(
            "game_token: 1 to {MAX_TOKEN_BYTES} bytes without spaces, line breaks or control \
             characters, not starting with - or @"
        )));
    }
    Ok(())
}

/// Refuses a token for a game that takes none.
fn check_takes_token(definition: &Definition) -> Result<(), ApiError> {
    if definition.uses(Placeholder::GameToken) {
        Ok(())
    } else {
        Err(ApiError::Validation(
            "game_token: the game takes no token".into(),
        ))
    }
}

/// Check a password: 1 to [`MAX_PASSWORD`] characters, no control characters, and no leading
/// `-` or `@`, which launch arguments refuse.
pub fn check_password(value: &str) -> Result<(), ApiError> {
    let count = value.chars().count();
    if count == 0
        || count > MAX_PASSWORD
        || value.chars().any(char::is_control)
        || value.starts_with(['-', '@'])
    {
        return Err(ApiError::Validation(format!(
            "password: 1 to {MAX_PASSWORD} characters without control characters, not starting with - or @"
        )));
    }
    Ok(())
}

/// A trimmed server name of 1 to [`MAX_NAME`] characters without control characters.
pub fn clean_name(raw: &str) -> Result<String, ApiError> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME || name.chars().any(char::is_control) {
        return Err(ApiError::Validation(format!(
            "name: 1 to {MAX_NAME} characters without control characters"
        )));
    }
    Ok(name.to_owned())
}

/// A random password of letters and digits, so it never starts with `-` or `@` and follows every
/// rule of a game. It is shorter only when the game takes less.
fn generate_password(rule: Option<&TextRule>) -> Result<String, ApiError> {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    let limit = rule.and_then(|rule| rule.max_length).map(usize::from);
    let length = limit.map_or(GENERATED_PASSWORD_LEN, |max| {
        max.min(GENERATED_PASSWORD_LEN)
    });
    // Bytes at or above this bound are dropped so every character is equally likely.
    let bound = 256 - 256 % ALPHABET.len();
    let mut out = String::with_capacity(length);
    let mut buffer = [0_u8; 64];
    while out.len() < length {
        getrandom::fill(&mut buffer).map_err(|e| ApiError::internal(anyhow::anyhow!("{e}")))?;
        for byte in buffer {
            if usize::from(byte) < bound && out.len() < length {
                out.push(char::from(ALPHABET[usize::from(byte) % ALPHABET.len()]));
            }
        }
    }
    Ok(out)
}

/// Runs after a server row is removed, for data that lives outside it such as backups.
pub trait ServerRemoval: Send + Sync + fmt::Debug {
    /// `server` is gone; remove what belongs to it. Backups go only when `delete_backups`.
    fn removed<'a>(
        &'a self,
        server: &'a GameServerRow,
        delete_backups: bool,
    ) -> super::create::HookFuture<'a, ()>;
}

/// The answer to a create.
#[derive(Debug, Clone)]
pub struct CreateOutcome {
    /// The server.
    pub server: GameServerRow,
    /// Its install activity.
    pub activity_id: String,
    /// The request repeated an earlier one; nothing new was created.
    pub replayed: bool,
}

/// The answer to a delete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeleteOutcome {
    /// The host uninstalls the server first; the row goes when that succeeds.
    Pending {
        /// The uninstall activity.
        activity_id: String,
    },
    /// The row is gone; its host was disabled, so nothing ran there.
    Removed,
}

/// Settings a PATCH changes; absent fields stay.
#[derive(Debug, Clone, Default)]
pub struct ServerPatch {
    /// New name.
    pub name: Option<String>,
    /// New shared profile; `Some(None)` removes it.
    #[allow(clippy::option_option)]
    pub shared_profile_id: Option<Option<String>>,
    /// New override document.
    pub override_document: Option<Value>,
    /// New private flag.
    pub is_private: Option<bool>,
    /// Accept the game's EULA.
    pub eula_accepted: Option<bool>,
    /// New player limit; `Some(None)` clears it.
    #[allow(clippy::option_option)]
    pub max_players: Option<Option<i64>>,
    /// New minimum memory in megabytes; `Some(None)` clears it.
    #[allow(clippy::option_option)]
    pub memory_min_mb: Option<Option<i64>>,
    /// New maximum memory in megabytes; `Some(None)` clears it.
    #[allow(clippy::option_option)]
    pub memory_max_mb: Option<Option<i64>>,
}

impl ServerPatch {
    /// `limits` with the changes of this patch.
    pub fn limits_of(&self, limits: ServerLimits) -> ServerLimits {
        ServerLimits {
            max_players: self.max_players.unwrap_or(limits.max_players),
            memory_min_mb: self.memory_min_mb.unwrap_or(limits.memory_min_mb),
            memory_max_mb: self.memory_max_mb.unwrap_or(limits.memory_max_mb),
        }
    }
}

/// The result of a PATCH.
#[derive(Debug, Clone)]
pub enum PatchOutcome {
    /// Saved; the server as it is now.
    Saved(GameServerRow),
    /// The version was stale; the server as it is now.
    Stale(GameServerRow),
}

/// Game servers and everything that acts on them.
pub struct ServerService {
    pub(super) db: Db,
    pub(super) repo: SqlGameServerRepo,
    pub(super) secrets: Arc<SecretStore>,
    pub(super) events: Arc<EventBus>,
    pub(super) auth: Arc<AuthState>,
    rbac: Arc<RbacState>,
    pub(super) woven: Arc<WovenState>,
    hooks: RwLock<Arc<CreateHooks>>,
    removals: RwLock<Vec<Arc<dyn ServerRemoval>>>,
    versions: VersionSources,
    pub(super) settings: Option<Arc<Settings>>,
    pub(super) notices: events::NoticeThrottle,
    /// Outbound email for notification subscribers; attached once the email service starts.
    pub email: std::sync::OnceLock<Arc<crate::email::EmailService>>,
    /// Recent console output of every server.
    pub console: super::console::ConsoleStore,
    /// Backups, once `servers::backups::register` attached them.
    pub backups: std::sync::OnceLock<Arc<super::backups::BackupService>>,
    /// Scheduled tasks, once `servers::schedules::register` attached them.
    pub schedules: std::sync::OnceLock<Arc<super::schedules::ScheduleService>>,
    /// File manager transfers and their single-use tokens.
    pub files: Arc<super::files::FileTransfers>,
    /// Live and rolled-up resource use of every server.
    pub metrics: super::metrics::ServerTelemetry,
    /// Installs that wait for the file of their game.
    pub install_waits: InstallWaits,
}

impl fmt::Debug for ServerService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerService").finish_non_exhaustive()
    }
}

fn db_error(error: DbError) -> ApiError {
    match error {
        DbError::NotFound => ApiError::not_found("not found"),
        DbError::Conflict => ApiError::Conflict("the change conflicts with existing data".into()),
        other => ApiError::internal(other),
    }
}

pub(super) fn coded(
    status: StatusCode,
    code: &'static str,
    message: impl Into<String>,
) -> ApiError {
    ApiError::Coded {
        status,
        code,
        message: message.into(),
    }
}

fn server_uuid(id: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(id).map_err(ApiError::internal)
}

/// The authorization scope of `row`: the server on its host.
pub fn scope_of(row: &GameServerRow) -> Scope {
    Scope::server(row.id.clone()).on_host(row.host_id.clone())
}

/// Whether `authz` holds a grant that reaches the server itself (on it or on its host), or
/// is an Admin. Private servers are listed only for such callers.
pub fn has_direct_grant(authz: &Authz, row: &GameServerRow) -> bool {
    if authz.is_admin() {
        return true;
    }
    let scope = scope_of(row);
    if !authz.can_view(&scope) {
        return false;
    }
    let scoped = authz.grants.scoped();
    let views = |key: &ScopeKey| {
        scoped
            .get(key)
            .is_some_and(|verbs| verbs.contains(&Verb::ServerView))
    };
    views(scope.key()) || scope.host_key().is_some_and(|host| views(&host))
}

/// A sealed password row and the column it goes in.
struct SealedPassword {
    column: SecretColumn,
    row: SecretRow,
    generated: bool,
}

/// What a request does to a password.
#[derive(Debug)]
pub enum PasswordChange {
    /// Use this one.
    Set(SecretString),
    /// Make one up.
    Generate,
    /// Remove it.
    Clear,
}

impl ServerService {
    /// The service for a started server: database, secrets and Woven attached.
    pub fn new(state: &AppState) -> anyhow::Result<Self> {
        let db = state.db.clone().context("no database is attached")?;
        let secrets = state
            .secrets
            .clone()
            .context("no secret store is attached")?;
        let woven = state.woven.clone().context("no Woven state is attached")?;
        let mut hooks = CreateHooks::new();
        register(&mut hooks, state)?;
        let mut versions = VersionSources::new();
        if let Ok(client) = crate::catalog::steam::shared_client() {
            versions.register(GameSource::Steam, Arc::new(SteamVersionSource::new(client)));
        }
        versions.register(
            GameSource::Manual,
            Arc::new(ManualUrlSource::new(
                db.clone(),
                Fetcher::new(),
                state.settings.clone(),
            )),
        );
        let settings = state.settings.clone();
        let install_waits = InstallWaits::new(
            db.clone(),
            settings.clone(),
            Arc::clone(&state.events),
            &state.config.paths.data_dir,
        );
        Ok(Self {
            metrics: super::metrics::ServerTelemetry::new(db.clone(), Arc::clone(&state.events)),
            repo: SqlGameServerRepo::new(db.clone()),
            db,
            secrets,
            events: Arc::clone(&state.events),
            auth: Arc::clone(&state.auth),
            rbac: Arc::clone(&state.rbac),
            woven,
            hooks: RwLock::new(Arc::new(hooks)),
            removals: RwLock::new(Vec::new()),
            versions,
            settings,
            notices: events::NoticeThrottle::default(),
            email: std::sync::OnceLock::new(),
            console: super::console::ConsoleStore::default(),
            backups: std::sync::OnceLock::new(),
            schedules: std::sync::OnceLock::new(),
            files: Arc::default(),
            install_waits,
        })
    }

    /// The repository.
    pub fn repo(&self) -> &SqlGameServerRepo {
        &self.repo
    }

    /// The version strategies per game source, for update checks of servers' games.
    pub fn versions(&self) -> &VersionSources {
        &self.versions
    }

    pub(super) fn commands(&self) -> &Arc<CommandService> {
        self.woven.commands()
    }

    /// Change the registered create hooks, for example to add one in a test.
    pub fn update_hooks(&self, edit: impl FnOnce(&mut CreateHooks)) {
        let mut slot = self.hooks.write().unwrap_or_else(PoisonError::into_inner);
        let mut hooks = (**slot).clone();
        edit(&mut hooks);
        *slot = Arc::new(hooks);
    }

    fn hooks(&self) -> Arc<CreateHooks> {
        Arc::clone(&self.hooks.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Run `hook` after every server removal.
    pub fn register_removal(&self, hook: Arc<dyn ServerRemoval>) {
        self.removals
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .push(hook);
    }

    /// The server `id`; 404 when unknown.
    pub async fn find(&self, id: &str) -> Result<GameServerRow, ApiError> {
        self.repo.get(id).await.map_err(db_error)
    }

    /// The server `id` when `authz` holds `verb` on it: 404 when it is unknown or hidden from
    /// the caller, 403 when the caller sees it but lacks the verb.
    pub async fn authorized(
        &self,
        authz: &Authz,
        id: &str,
        verbs: &[Verb],
    ) -> Result<GameServerRow, ApiError> {
        let row = self.find(id).await?;
        let scope = scope_of(&row);
        for verb in verbs {
            authz.authorize(*verb, Some(&scope))?;
        }
        Ok(row)
    }

    /// The servers `authz` may see that match `query`. Private servers appear only for callers
    /// with a grant on the server or its host, and for Admins.
    pub async fn visible(
        &self,
        authz: &Authz,
        query: &GameServerQuery,
    ) -> Result<Vec<GameServerRow>, ApiError> {
        Ok(self
            .repo
            .list(query)
            .await
            .map_err(ApiError::internal)?
            .into_iter()
            .filter(|row| authz.can_view(&scope_of(row)))
            .filter(|row| !row.is_private || has_direct_grant(authz, row))
            .collect())
    }

    /// The favorite server ids of the caller.
    pub async fn favorites_of(&self, authz: &Authz) -> Result<BTreeSet<String>, ApiError> {
        let Some(user) = authz.account_id() else {
            return Ok(BTreeSet::new());
        };
        Ok(SqlFavoriteRepo::new(self.db.clone())
            .server_ids(user)
            .await
            .map_err(ApiError::internal)?
            .into_iter()
            .collect())
    }

    /// Mark or unmark `row` as a favorite of the caller.
    pub async fn set_favorite(
        &self,
        authz: &Authz,
        row: &GameServerRow,
        on: bool,
    ) -> Result<(), ApiError> {
        let Some(user) = authz.account_id() else {
            return Err(ApiError::Forbidden("only accounts have favorites".into()));
        };
        let repo = SqlFavoriteRepo::new(self.db.clone());
        if on {
            repo.add(user, &row.id, &timestamp(now()))
                .await
                .map_err(db_error)?;
        } else {
            repo.remove(user, &row.id).await.map_err(db_error)?;
        }
        Ok(())
    }

    /// Check the caller may create on the request's host: `server.create` granted on the
    /// host, or held globally together with `host.view` on it.
    pub(crate) fn authorize_create(authz: &Authz, host_id: &str) -> Result<(), ApiError> {
        let host = Scope::host(host_id.to_owned());
        let on_host = authz
            .grants
            .scoped()
            .get(host.key())
            .is_some_and(|verbs| verbs.contains(&Verb::ServerCreate));
        if !on_host {
            authz.authorize(Verb::HostView, Some(&host))?;
        }
        authz.authorize(Verb::ServerCreate, Some(&host))
    }

    pub(super) async fn host(&self, id: &str) -> Result<HostRow, ApiError> {
        SqlHostRepo::new(self.db.clone())
            .get(id)
            .await
            .map_err(db_error)
    }

    pub(super) async fn game(&self, id: &str) -> Result<GameRow, ApiError> {
        SqlGameRepo::new(self.db.clone())
            .get(id)
            .await
            .map_err(|e| match e {
                DbError::NotFound => ApiError::Validation("game_id: no such game".into()),
                other => ApiError::internal(other),
            })
    }

    /// Seconds a stop of `row` waits for a clean exit, from its effective configuration. A
    /// profile that cannot be read must not keep a server from being stopped or deleted.
    async fn stop_timeout(&self, row: &GameServerRow) -> u32 {
        match self.effective_config(row).await {
            Ok(effective) => effective.resolved.stop.graceful_timeout_secs,
            Err(error) => {
                tracing::warn!(%error, server = %row.id, "no stop timeout; using the default");
                DEFAULT_STOP_SECS
            }
        }
    }

    /// A shared profile of `game_id` the caller can see.
    pub(crate) async fn shared_profile(
        &self,
        authz: &Authz,
        game_id: &str,
        id: &str,
    ) -> Result<ProfileRow, ApiError> {
        let invalid = || {
            ApiError::Validation("shared_profile_id: must be a shared profile of the game".into())
        };
        let row = match SqlProfileRepo::new(self.db.clone()).get(id).await {
            Ok(row) => row,
            Err(DbError::NotFound) => return Err(invalid()),
            Err(other) => return Err(ApiError::internal(other)),
        };
        if !authz.can_view(&Scope::profile(row.id.clone())) {
            return Err(invalid());
        }
        if row.kind != KIND_SHARED || row.game_id != game_id {
            return Err(invalid());
        }
        Ok(row)
    }

    fn seal(
        &self,
        server_id: &str,
        column: SecretColumn,
        value: &str,
    ) -> Result<SealedPassword, ApiError> {
        let row = self
            .secrets
            .seal_row(
                &SecretBinding::new(SECRET_TABLE, server_id, column.column()),
                value,
            )
            .map_err(|_| ApiError::internal(anyhow::anyhow!("cannot seal a server password")))?;
        Ok(SealedPassword {
            column,
            row,
            generated: false,
        })
    }

    /// Make a password for `column` of `server_id` up and seal it.
    fn seal_generated(
        &self,
        server_id: &str,
        column: SecretColumn,
        definition: Option<&Definition>,
    ) -> Result<SealedPassword, ApiError> {
        let value = PasswordKind::of_column(column).placeholder();
        let mut value = generate_password(definition.and_then(|d| d.rule_of(value)))?;
        let sealed = self.seal(server_id, column, &value);
        value.zeroize();
        Ok(SealedPassword {
            generated: true,
            ..sealed?
        })
    }

    /// Create a server. See [`super::create`] for the order of the steps and hooks.
    #[allow(clippy::too_many_lines)]
    pub async fn create(
        &self,
        authz: &Authz,
        request: CreateRequest,
        passwords: Vec<(PasswordKind, SecretString)>,
        idempotency_key: Option<String>,
        ip: IpAddr,
    ) -> Result<CreateOutcome, ApiError> {
        crate::hosts::availability::authorize_create(&self.db, authz, &request.host_id).await?;
        let host = self.host(&request.host_id).await?;
        authz.authorize(Verb::GameView, None)?;
        let game = self.game(&request.game_id).await?;
        Systems::of(&game).check_host(&game.name, &host.os)?;
        if !host.enabled {
            return Err(coded(
                StatusCode::CONFLICT,
                "host_disabled",
                "the host is disabled",
            ));
        }
        request
            .limits
            .validate(host_memory_bytes(&self.db, &host.id).await)?;
        let profiles = SqlProfileRepo::new(self.db.clone());
        if profiles
            .default_for_game(&game.id)
            .await
            .map_err(ApiError::internal)?
            .is_none()
        {
            return Err(coded(
                StatusCode::CONFLICT,
                NO_DEFAULT_PROFILE,
                "the game has no default profile yet",
            ));
        }
        if let Some(shared) = &request.shared_profile_id {
            let shared = self.shared_profile(authz, &game.id, shared).await?;
            authorize_assign(authz, &shared)?;
            let default = profiles
                .default_for_game(&game.id)
                .await
                .map_err(ApiError::internal)?;
            if let Some(default) = default {
                let own = ProfileOverlay::default();
                let missing = |shared: Option<&ProfileRow>| {
                    ProfileLayers::parse(&default, shared).map(|l| l.missing_in_backup(&own))
                };
                authorize_backup_content(authz, &missing(None)?, &missing(Some(&shared))?)?;
            }
        }
        let Some(owner) = authz.account_id().map(str::to_owned) else {
            return Err(ApiError::Forbidden(
                "only an account can own a server".into(),
            ));
        };

        let server_id = gw_db::new_id();
        let at = timestamp(now());
        let mut sealed = Vec::new();
        for (kind, value) in &passwords {
            check_secret(*kind, value.expose_secret())?;
            sealed.push(self.seal(&server_id, kind.column(), value.expose_secret())?);
        }
        let chosen = ProfileOverlay {
            variables: request.variables.clone(),
            ..ProfileOverlay::default()
        }
        .normalized();
        gw_gamedef::validate_overlay(&chosen).map_err(|e| ApiError::Validation(e.to_string()))?;
        let override_profile = ProfileRow {
            id: gw_db::new_id(),
            game_id: game.id.clone(),
            kind: KIND_SERVER.to_owned(),
            name: format!("{} (server)", request.name),
            owner_id: Some(owner.clone()),
            allow_auto_delete: false,
            origin: gw_db::repo::profiles::ORIGIN_NATIVE.to_owned(),
            review_required: false,
            definition_json: serde_json::to_string(&chosen).map_err(ApiError::internal)?,
            schema_version: i64::from(chosen.schema_version),
            version: 1,
            created_at: at.clone(),
            updated_at: at.clone(),
        };
        let column = |c: SecretColumn| {
            sealed
                .iter()
                .find(|s| s.column == c)
                .map(|s| s.row.id.clone())
        };
        let mut row = GameServerRow {
            id: server_id.clone(),
            name: request.name.clone(),
            owner_id: Some(owner.clone()),
            host_id: host.id.clone(),
            game_id: game.id.clone(),
            override_profile_id: override_profile.id.clone(),
            shared_profile_id: request.shared_profile_id.clone(),
            desired_state: DESIRED_STOPPED.to_owned(),
            actual_state: STATE_NOT_INSTALLED.to_owned(),
            state_reason: None,
            state_changed_at: None,
            build_version: String::new(),
            config_hash: String::new(),
            config_revision: 0,
            game_port: None,
            peer_port: None,
            query_port: None,
            rcon_port: None,
            password_secret_id: column(SecretColumn::Password),
            admin_password_secret_id: column(SecretColumn::AdminPassword),
            rcon_password_secret_id: column(SecretColumn::RconPassword),
            game_token_secret_id: column(SecretColumn::GameToken),
            is_private: request.is_private,
            eula_accepted_by: request.eula_accepted.then(|| owner.clone()),
            eula_accepted_at: request.eula_accepted.then(|| at.clone()),
            max_players: request.limits.max_players,
            memory_min_mb: request.limits.memory_min_mb,
            memory_max_mb: request.limits.memory_max_mb,
            delete_requested_at: None,
            delete_backups: false,
            delete_command_id: None,
            version: 1,
            created_at: at.clone(),
            updated_at: at,
        };
        let (manual, profile, wait) = {
            let layers = self.layers(&row).await?;
            let effective = layers.effective(&chosen);
            check_chosen(&effective.resolved, &chosen)?;
            let definition = effective.resolved.to_definition();
            self.check_woven(&game.id, &definition, &host).await?;
            if let Some(license) = License::of(&self.db, &game.id, Some(&definition)).await? {
                license.check(&row)?;
            } else {
                // Nobody has seen a text, so a license the game gets later is not accepted.
                (row.eula_accepted_by, row.eula_accepted_at) = (None, None);
            }
            request.limits.require(&definition)?;
            if row.game_token_secret_id.is_some() {
                check_takes_token(&definition)?;
            }
            check_text(&definition, Placeholder::ServerName, &row.name)?;
            for (kind, value) in &passwords {
                check_text(&definition, kind.placeholder(), value.expose_secret())?;
            }
            for kind in PasswordKind::ALL {
                let mut generated = definition.generated_values();
                if kind != PasswordKind::RconPassword
                    && !generated.any(|value| value == kind.placeholder())
                {
                    continue;
                }
                if kind.current(&row).is_some() {
                    continue;
                }
                let made = self.seal_generated(&server_id, kind.column(), Some(&definition))?;
                *kind.current_mut(&mut row) = Some(made.row.id.clone());
                sealed.push(made);
            }
            let os = host_os(&host.os).ok_or_else(|| {
                ApiError::internal(anyhow::anyhow!("host os {} is not known", host.os))
            })?;
            let wait = install_wait::needed(&self.db, &game, os).await?;
            let manual = if wait.is_some_and(|wait| !wait.has_file) {
                install_plan::check_usable(&effective)?;
                None
            } else {
                // An older file is planned to refuse at once what it would be refused for later.
                let plan = self.manual_plan(&game, &row, os, &effective).await?;
                plan.filter(|_| wait.is_none())
            };
            (
                manual,
                SentProfile {
                    hash: layers.process_hash(&effective),
                    definition: definition_hash(&effective.resolved),
                    paths: paths_on(&definition, os),
                    assumed: Vec::new(),
                    archive_folder: archive_folder_on(
                        &definition,
                        install_plan::is_manual(&game),
                        Some(os),
                    ),
                },
                wait,
            )
        };
        // A Steam install asks for its definition when it runs; what it gets is recorded then.
        let sent = manual.is_some().then_some(profile);
        let install = self.commands().prepare(NewCommand::new(
            host.id.clone(),
            CommandKind::ServerInstall {
                server_id: server_uuid(&server_id)?,
                game_id: game.id.clone(),
                branch: None,
                manual: manual.map(Box::new),
            },
            CommandActor::of(authz),
        ))?;
        let (install, hold) = match wait {
            Some(wait) => {
                let (install, hold) = wait.hold(install, &row);
                (install, Some(hold))
            }
            None => (install, None),
        };
        let ctx = Arc::new(CreateContext {
            authz: authz.clone(),
            request,
            idempotency_key,
            server_id: server_id.clone(),
            activity_id: install.row().id.clone(),
        });

        let failure: Arc<Mutex<Option<ApiError>>> = Arc::new(Mutex::new(None));
        let (hooks, repo, commands, secrets, waits) = (
            self.hooks(),
            self.repo.clone(),
            Arc::clone(self.commands()),
            Arc::clone(&self.secrets),
            SqlInstallWaitRepo::new(self.db.clone()),
        );
        let (insert, prepared, slot, context) = (
            row.clone(),
            install.clone(),
            Arc::clone(&failure),
            Arc::clone(&ctx),
        );
        let made_up: Vec<SecretColumn> = sealed
            .iter()
            .filter(|s| s.generated)
            .map(|s| s.column)
            .collect();
        let secret_rows: Vec<SecretRow> = sealed.into_iter().map(|s| s.row).collect();
        let outcome = self
            .db
            .tx(move |tx| {
                Box::pin(async move {
                    let stash = |error: HookError| match error {
                        HookError::Reject(error) => {
                            *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(error);
                            DbError::Conflict
                        }
                        HookError::Db(error) => error,
                    };
                    match hooks.run_guards(tx, &context).await.map_err(&stash)? {
                        GuardOutcome::Replay(replay) => return Ok(Some(replay)),
                        GuardOutcome::Proceed => {}
                    }
                    profiles.create_in(tx, &override_profile).await?;
                    for secret in &secret_rows {
                        secrets.insert_in(tx, secret).await?;
                    }
                    repo.create_in(tx, &insert).await?;
                    for column in &made_up {
                        repo.mark_generated_in(tx, &insert.id, *column).await?;
                    }
                    hooks
                        .run_effects(tx, &context, &insert)
                        .await
                        .map_err(&stash)?;
                    commands.insert_in(tx, &prepared).await?;
                    if let Some(hold) = &hold {
                        waits.create_in(tx, hold).await?;
                    }
                    if let Some(sent) = &sent {
                        repo.profile_sent_in(tx, &insert.id, &prepared.row().id, sent)
                            .await?;
                    }
                    Ok(None)
                })
            })
            .await;
        let replay: Option<Replay> = match outcome {
            Ok(replay) => replay,
            Err(error) => {
                if let Some(rejection) = failure
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take()
                {
                    return Err(rejection);
                }
                return Err(match error {
                    DbError::Conflict => ApiError::Conflict(
                        "the server conflicts with existing data; check the host, game and profiles"
                            .into(),
                    ),
                    other => ApiError::internal(other),
                });
            }
        };
        if let Some(replay) = replay {
            return Ok(CreateOutcome {
                server: self.find(&replay.server_id).await?,
                activity_id: replay.activity_id,
                replayed: true,
            });
        }
        self.commands().enqueued(&install);
        if wait.is_some() {
            self.install_waits.wake();
        }
        // The create effects (port allocation) wrote to the row after it was built.
        let row = self.find(&row.id).await.unwrap_or(row);
        self.rbac.cache.invalidate(&Invalidation::User(owner));
        self.auth.audit(
            AuditEvent::new("server.create", audit_actor(authz))
                .target("server", &row.id)
                .ip(ip)
                .summary(format!(
                    "created server {} on host {}",
                    crate::audit::summary::label(&row.name),
                    row.host_id
                )),
        );
        events::publish(&self.events, &row);
        Ok(CreateOutcome {
            server: row,
            activity_id: install.row().id.clone(),
            replayed: false,
        })
    }

    /// Whether the host holds the server's files: configuration can only be written once the
    /// install finished, and not while the server is being removed.
    pub(crate) fn has_files(row: &GameServerRow) -> bool {
        row.delete_requested_at.is_none()
            && !matches!(
                row.actual_state.as_str(),
                STATE_NOT_INSTALLED | "installing"
            )
    }

    /// The `config_apply` that brings `row` to `effective` at `revision`, or `None` when no
    /// resource has anything to write. Items without a value are logged by name, never by
    /// value.
    async fn config_command(
        &self,
        actor: CommandActor,
        row: &GameServerRow,
        effective: &EffectiveConfig,
        revision: i64,
    ) -> Result<Option<PreparedCommand>, ApiError> {
        let files = self.config_files(row, effective).await?;
        if files.is_empty() {
            return Ok(None);
        }
        let kind = CommandKind::ConfigApply {
            server_id: server_uuid(&row.id)?,
            scope: ConfigScope::Full,
            revision: u64::try_from(revision).unwrap_or(0),
            files,
        };
        Ok(Some(self.commands().prepare(NewCommand::new(
            row.host_id.clone(),
            kind,
            actor,
        ))?))
    }

    /// The configuration files of `row` at `effective`. Items without a value are logged by
    /// name, never by value.
    pub(super) async fn config_files(
        &self,
        row: &GameServerRow,
        effective: &EffectiveConfig,
    ) -> Result<Vec<ConfigFile>, ApiError> {
        let os = self.os_of(&row.host_id).await?;
        let max_bytes = self
            .settings
            .as_deref()
            .and_then(|s| ProfileRules::from_settings(s).ok())
            .map_or(
                u64::try_from(DEFAULT_MAX_FILE_BYTES).unwrap_or(0),
                |rules| u64::try_from(rules.limit()).unwrap_or(u64::MAX),
            );
        let ConfigPlan { files, skipped } =
            ConfigBuilder::new(Arc::clone(&self.secrets), max_bytes)
                .build(row, os, &effective.resolved)
                .await?;
        for item in &skipped {
            tracing::warn!(
                server = %row.id,
                resource = %item.resource,
                item = %item.item,
                placeholder = item.placeholder,
                "a config item has no value and is left out"
            );
        }
        let removes = |file: &ConfigFile| {
            let edit = file.edit.as_ref();
            edit.is_some_and(|e| e.items.iter().any(|item| item.remove))
        };
        if files.iter().any(removes)
            && !self
                .announces(&row.host_id, capability::CONFIG_REMOVE)
                .await?
        {
            return Err(coded(
                StatusCode::CONFLICT,
                "woven_too_old",
                "the game's configuration leaves settings out while their value is empty and the \
                 host's Woven cannot do that; update the host first",
            ));
        }
        Ok(files)
    }

    /// The system host `id` runs; 409 `host_os_unknown` until it reported one.
    pub(super) async fn os_of(&self, id: &str) -> Result<gw_gamedef::Os, ApiError> {
        host_os(&self.host(id).await?.os).ok_or_else(|| {
            coded(
                StatusCode::CONFLICT,
                "host_os_unknown",
                "the host has not reported its operating system yet; wait until it connects",
            )
        })
    }

    /// The manual install plan of `row` with the record of the definition it carries, or
    /// `None` when its game installs through Steam. `start_follows` says that a start with the
    /// whole profile comes right after it.
    async fn install_plan(
        &self,
        row: &GameServerRow,
        start_follows: bool,
    ) -> Result<Option<(gw_protocol::install::ManualInstallPlan, SentProfile)>, ApiError> {
        let game = self.game(&row.game_id).await?;
        let state = match self.host_state(row).await {
            Ok(state) => state,
            // Steam installs work without a definition.
            Err(_) if !install_plan::is_manual(&game) => return Ok(None),
            Err(error) => return Err(error),
        };
        if !start_follows {
            Self::check_replaceable(row, &state)?;
        }
        if !install_plan::is_manual(&game) {
            return Ok(None);
        }
        let os = self.os_of(&row.host_id).await?;
        Ok(self
            .manual_plan(&game, row, os, &state.effective)
            .await?
            .map(|plan| (plan, state.to_send(row, os))))
    }

    /// The command that installs `row`, made from what is stored now, with the record of the
    /// definition it carries.
    pub(super) async fn install_command(
        &self,
        row: &GameServerRow,
    ) -> Result<(CommandKind, Option<SentProfile>), ApiError> {
        self.check_installable(row).await?;
        let (plan, profile) = self.install_plan(row, false).await?.unzip();
        let kind = CommandKind::ServerInstall {
            server_id: server_uuid(&row.id)?,
            game_id: row.game_id.clone(),
            branch: None,
            manual: plan.map(Box::new),
        };
        Ok((kind, profile))
    }

    /// Refuse to install `row` on a host that cannot run its game.
    async fn check_installable(&self, row: &GameServerRow) -> Result<(), ApiError> {
        let game = self.game(&row.game_id).await?;
        let host = self.host(&row.host_id).await?;
        Systems::of(&game).check_host(&game.name, &host.os)?;
        self.check_woven_for(row, &host).await
    }

    /// Whether an install of `row` has to wait for the file of its game. Refuses what the install
    /// would be refused for anyway, and a second install while one waits.
    async fn install_waits_for(
        &self,
        row: &GameServerRow,
    ) -> Result<Option<install_wait::Wait>, ApiError> {
        install_wait::refuse_second(&self.db, &row.id).await?;
        let game = self.game(&row.game_id).await?;
        if !install_plan::is_manual(&game) {
            return Ok(None);
        }
        let os = self.os_of(&row.host_id).await?;
        let wait = install_wait::needed(&self.db, &game, os).await?;
        match wait {
            Some(wait) if wait.has_file => drop(self.install_command(row).await?),
            Some(_) => {
                self.check_installable(row).await?;
                let state = self.host_state(row).await?;
                Self::check_replaceable(row, &state)?;
                install_plan::check_usable(&state.effective)?;
            }
            None => {}
        }
        Ok(wait)
    }

    /// [`install_plan::manual_plan`] for a file that the host of `row` can unpack.
    async fn manual_plan(
        &self,
        game: &GameRow,
        row: &GameServerRow,
        os: Os,
        effective: &EffectiveConfig,
    ) -> Result<Option<gw_protocol::install::ManualInstallPlan>, ApiError> {
        let Some((plan, format)) =
            install_plan::manual_plan(&self.db, game, row, os, effective).await?
        else {
            return Ok(None);
        };
        self.check_format(&row.host_id, &format).await?;
        Ok(Some(plan))
    }

    /// The version an update of `row` brings: that of the current file for the system of its
    /// host, or the newest build of a Steam game on the branch its host gets. `None` while there is none.
    pub async fn available_version(&self, row: &GameServerRow) -> Result<Option<String>, ApiError> {
        let game = self.game(&row.game_id).await?;
        let Some(os) = host_os(&self.host(&row.host_id).await?.os) else {
            return Ok(None);
        };
        if !install_plan::is_manual(&game) {
            let branches = SteamBranches::of(&self.db, &game).await;
            let newest = branches.map_err(ApiError::internal)?;
            let newest = newest.newest(os, &game.latest_version).await;
            return newest.map_err(ApiError::internal);
        }
        let files = SqlGameFileRepo::new(self.db.clone())
            .list(&game.id)
            .await
            .map_err(ApiError::internal)?;
        Ok(current_for(&files, os).map(|file| file.version.clone()))
    }

    /// Refuse to bring the definition of `row` to a `host` whose Woven cannot run it.
    async fn check_woven_for(&self, row: &GameServerRow, host: &HostRow) -> Result<(), ApiError> {
        let definition = match self.effective_config(row).await {
            Ok(effective) => effective.resolved.to_definition(),
            // Steam installs work without a definition.
            Err(ApiError::Coded { .. }) => Definition::empty(),
            Err(error) => return Err(error),
        };
        self.check_woven(&row.game_id, &definition, host).await
    }

    /// Whether a rollback of `row` can bring a version back. A newer Woven answers that itself;
    /// for an older one, which would take the files of a first install away, two installs or an
    /// update have to be on record.
    async fn has_previous_version(&self, row: &GameServerRow) -> Result<bool, ApiError> {
        let host = self.host(&row.host_id).await?;
        if !super::host_profile::is_older(&host, &ROLLBACK_WOVEN) {
            return Ok(true);
        }
        let done = async |kind: &str| {
            let filter = CommandFilter {
                visibility: CommandVisibility {
                    all_server_commands: true,
                    ..CommandVisibility::default()
                },
                server_id: Some(row.id.clone()),
                host_id: None,
                states: vec![states::SUCCEEDED.to_owned()],
                since: None,
                kind: Some(kind.to_owned()),
                exclude_kinds: Vec::new(),
                q: None,
                sort: CommandSort::Created,
                descending: true,
                offset: 0,
                limit: 1,
            };
            let listed = self.commands().repo().list(&filter).await;
            listed.map(|(_, total)| total).map_err(ApiError::internal)
        };
        Ok(done("server_update").await? > 0 || done("server_install").await? > 1)
    }

    /// Refuse a rollback of a server that cannot have files kept by a manual install.
    async fn check_rollback(&self, row: &GameServerRow) -> Result<(), ApiError> {
        let game = self.game(&row.game_id).await?;
        if !install_plan::is_manual(&game) {
            return Err(coded(
                StatusCode::CONFLICT,
                "rollback_unsupported",
                "only servers of manual games keep the previous files for a rollback",
            ));
        }
        if !Self::has_files(row) {
            return Err(coded(
                StatusCode::CONFLICT,
                "server_not_installed",
                "the server is not installed",
            ));
        }
        if !self.has_previous_version(row).await? {
            return Err(coded(
                StatusCode::CONFLICT,
                "no_previous",
                "no earlier version of the server is on record, and without one the Woven of its \
                 host would delete the game; update the host first if there was one",
            ));
        }
        // A rollback brings files back and leaves the definition as it is.
        let host = self
            .repo()
            .host_profile(&row.id)
            .await
            .map_err(ApiError::internal)?;
        if host.archive_folder() != Some(host.previous_archive_folder.as_str()) {
            return Err(coded(
                StatusCode::CONFLICT,
                "rollback_layout_changed",
                "the previous files lie in other folders than the server's profile says, because \
                 the last update took them from another folder of the archive; restore a backup or \
                 install an older version instead",
            ));
        }
        Ok(())
    }

    /// Queue `action` for `row` after checking its verbs; returns the activity.
    pub async fn act(
        &self,
        authz: &Authz,
        row: &GameServerRow,
        action: ServerAction,
        ip: IpAddr,
    ) -> Result<CommandRow, ApiError> {
        let scope = scope_of(row);
        for verb in action.verbs() {
            authz.authorize(*verb, Some(&scope))?;
        }
        self.run_action(Some(authz), None, row, action, Some(ip))
            .await
    }

    /// Queue `action` for `row` without checking verbs: the caller did. `authz` is the person
    /// the action is attributed to; without one `origin` (a schedule) or else the system is
    /// the actor.
    pub(super) async fn run_action(
        &self,
        authz: Option<&Authz>,
        origin: Option<&CommandActor>,
        row: &GameServerRow,
        action: ServerAction,
        ip: Option<IpAddr>,
    ) -> Result<CommandRow, ApiError> {
        let actor = authz.map_or_else(
            || origin.cloned().unwrap_or(CommandActor::System("schedule")),
            CommandActor::of,
        );
        let audit_by = authz.map_or_else(|| actor.audit(), audit_actor);
        // Only somebody who sits in front of the web UI may start a new world where the old one
        // is missing. A token belongs to a program, which cannot tell.
        let first_start = authz.is_some_and(|authz| authz.session.is_some());
        if row.delete_requested_at.is_some() {
            return Err(coded(
                StatusCode::CONFLICT,
                "server_deleting",
                "the server is being deleted",
            ));
        }
        self.check_license(row, action).await?;
        self.check_required_values(row, action).await?;
        let server_id = server_uuid(&row.id)?;
        let mut bundle = None;
        let current = if matches!(action, ServerAction::Start | ServerAction::Restart)
            && Self::has_files(row)
        {
            match self.profile_for_start(row).await? {
                StartWith::Whole(whole) => {
                    bundle = Some(whole);
                    None
                }
                StartWith::Parts(effective) => Some(effective),
                StartWith::Held => None,
            }
        } else {
            None
        };
        let (brought, mut sent) = bundle.map(|b| (b.profile, b.sent)).unzip();
        let mut follow = None;
        let mut wait = None;
        // Prepared first so its id sorts before the action's: a server's commands run in id
        // order and the game must start with the configuration it will read. The host starts the
        // game with the values it holds, so they are brought up to date right before a start.
        let (config, launch) = match current {
            Some(effective) => (
                self.config_command(actor.clone(), row, &effective, row.config_revision)
                    .await?,
                Some(self.launch_command(actor.clone(), row).await?),
            ),
            None => (None, None),
        };
        let kind = match action {
            ServerAction::Install => {
                wait = self.install_waits_for(row).await?;
                if wait.is_some() {
                    CommandKind::ServerInstall {
                        server_id,
                        game_id: row.game_id.clone(),
                        branch: None,
                        manual: None,
                    }
                } else {
                    let (kind, profile) = self.install_command(row).await?;
                    sent = profile;
                    kind
                }
            }
            ServerAction::Update { validate } => {
                install_wait::refuse_second(&self.db, &row.id).await?;
                let host = self.host(&row.host_id).await?;
                self.check_woven_for(row, &host).await?;
                follow = self.start_after_update(row).await?;
                let (plan, profile) = self.install_plan(row, follow.is_some()).await?.unzip();
                sent = profile;
                CommandKind::ServerUpdate {
                    server_id,
                    branch: None,
                    validate,
                    manual: plan.map(Box::new),
                }
            }
            ServerAction::Rollback => {
                self.check_rollback(row).await?;
                CommandKind::ServerRollback { server_id }
            }
            ServerAction::Start => CommandKind::ServerStart {
                server_id,
                profile: brought,
                first_start,
            },
            ServerAction::Stop => CommandKind::ServerStop {
                server_id,
                graceful_timeout_secs: self.stop_timeout(row).await,
            },
            ServerAction::Restart => CommandKind::ServerRestart {
                server_id,
                graceful_timeout_secs: self.stop_timeout(row).await,
                profile: brought,
                first_start,
            },
            ServerAction::Kill => CommandKind::ServerKill { server_id },
        };
        // A backup asked for before updates is queued once the update passed its checks and
        // before the update itself, so the host runs it first.
        if matches!(action, ServerAction::Update { .. })
            && let Some(backups) = self.backups.get()
        {
            backups.before_update(self, authz, origin, row, ip).await?;
        }
        let prepared =
            self.commands()
                .prepare(NewCommand::new(row.host_id.clone(), kind, actor.clone()))?;
        let (prepared, hold) = match wait {
            Some(wait) => {
                let (prepared, hold) = wait.hold(prepared, row);
                (prepared, Some(hold))
            }
            None => (prepared, None),
        };
        let waits = SqlInstallWaitRepo::new(self.db.clone());
        let start = match follow {
            Some(bundle) => {
                sent = Some(bundle.sent);
                let kind = CommandKind::ServerStart {
                    server_id,
                    profile: Some(bundle.profile),
                    // Asked for is the update, not a new world.
                    first_start: false,
                };
                let host = row.host_id.clone();
                Some(
                    self.commands()
                        .prepare(NewCommand::new(host, kind, actor))?,
                )
            }
            None => None,
        };
        let (repo, commands, insert, first, id, desired, at) = (
            self.repo.clone(),
            Arc::clone(self.commands()),
            prepared.clone(),
            config.clone(),
            row.id.clone(),
            action.desired(),
            timestamp(now()),
        );
        let (values, last) = (launch.clone(), start.clone());
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    if let Some(desired) = desired {
                        repo.set_desired_in(tx, &id, desired, &at).await?;
                    }
                    if let Some(config) = &first {
                        commands.insert_in(tx, config).await?;
                    }
                    if let Some(values) = &values {
                        commands.insert_in(tx, values).await?;
                    }
                    commands.insert_in(tx, &insert).await?;
                    if let Some(hold) = &hold {
                        waits.create_in(tx, hold).await?;
                    }
                    if let Some(last) = &last {
                        commands.insert_in(tx, last).await?;
                    }
                    if let Some(sent) = &sent {
                        let carrier = last.as_ref().unwrap_or(&insert);
                        repo.profile_sent_in(tx, &id, &carrier.row().id, sent)
                            .await?;
                    }
                    Ok(())
                })
            })
            .await
            .map_err(|e| ApiError::from(CommandError::from(e)))?;
        if let Some(config) = &config {
            self.commands().enqueued(config);
        }
        if let Some(values) = &launch {
            self.commands().enqueued(values);
        }
        self.commands().enqueued(&prepared);
        if wait.is_some() {
            self.install_waits.wake();
        }
        if let Some(start) = &start {
            self.commands().enqueued(start);
        }
        if action.desired().is_some() || start.is_some() {
            self.desired_changed(&row.host_id).await;
            if let Ok(after) = self.repo.get(&row.id).await {
                events::publish(&self.events, &after);
            }
        }
        let mut event = AuditEvent::new(action.audit_action(), audit_by)
            .target("server", &row.id)
            .summary(format!(
                "{} server {}",
                action.name(),
                crate::audit::summary::label(&row.name)
            ));
        if let Some(ip) = ip {
            event = event.ip(ip);
        }
        self.auth.audit(event);
        Ok(prepared.row().clone())
    }

    /// Send the host its desired state now when it is online; a failure only delays it to the
    /// host's next connection.
    pub(super) async fn desired_changed(&self, host_id: &str) {
        if let Err(error) = self.woven.desired_states().changed(host_id).await {
            tracing::warn!(%error, host = %host_id, "cannot queue the desired state for a host");
        }
    }

    /// Delete `row`: stop and uninstall it on its host, then remove the row once the
    /// uninstall succeeds. Backups stay unless `delete_backups`. A server on a disabled host
    /// is removed at once. Asking again while a deletion waits returns the same activity.
    pub async fn delete(
        &self,
        authz: &Authz,
        row: &GameServerRow,
        delete_backups: bool,
        ip: IpAddr,
    ) -> Result<DeleteOutcome, ApiError> {
        authz.authorize(Verb::ServerDelete, Some(&scope_of(row)))?;
        if let Some(command) = &row.delete_command_id {
            return Ok(DeleteOutcome::Pending {
                activity_id: command.clone(),
            });
        }
        let host = self.host(&row.host_id).await?;
        let audit = |summary: String| {
            self.auth.audit(
                AuditEvent::new("server.delete", audit_actor(authz))
                    .target("server", &row.id)
                    .ip(ip)
                    .summary(summary),
            );
        };
        if !host.enabled {
            self.remove(row, delete_backups).await?;
            audit(format!(
                "removed server {} of a disabled host",
                crate::audit::summary::label(&row.name)
            ));
            return Ok(DeleteOutcome::Removed);
        }
        let server_id = server_uuid(&row.id)?;
        let actor = CommandActor::of(authz);
        let stop = self.commands().prepare(NewCommand::new(
            row.host_id.clone(),
            CommandKind::ServerStop {
                server_id,
                graceful_timeout_secs: self.stop_timeout(row).await,
            },
            actor.clone(),
        ))?;
        let uninstall = self.commands().prepare(NewCommand::new(
            row.host_id.clone(),
            CommandKind::ServerUninstall {
                server_id,
                delete_data: true,
            },
            actor,
        ))?;
        let (repo, commands, first, second, id, at, db) = (
            self.repo.clone(),
            Arc::clone(self.commands()),
            stop.clone(),
            uninstall.clone(),
            row.id.clone(),
            timestamp(now()),
            self.db.clone(),
        );
        let waited = self
            .db
            .tx(move |tx| {
                Box::pin(async move {
                    repo.mark_deleting_in(tx, &id, delete_backups, Some(&second.row().id), &at)
                        .await?;
                    let waited = install_wait::cancel_in(&commands, &db, tx, &id).await?;
                    commands.insert_in(tx, &first).await?;
                    commands.insert_in(tx, &second).await?;
                    Ok(waited)
                })
            })
            .await
            .map_err(|e| ApiError::from(CommandError::from(e)))?;
        if let Some(waited) = &waited {
            self.commands()
                .canceled(waited, &CommandActor::of(authz))
                .await;
        }
        self.commands().enqueued(&stop);
        self.commands().enqueued(&uninstall);
        self.desired_changed(&row.host_id).await;
        if let Ok(after) = self.repo.get(&row.id).await {
            events::publish(&self.events, &after);
        }
        audit(format!(
            "deleting server {}{}",
            crate::audit::summary::label(&row.name),
            if delete_backups {
                " with its backups"
            } else {
                ", keeping its backups"
            }
        ));
        Ok(DeleteOutcome::Pending {
            activity_id: uninstall.row().id.clone(),
        })
    }

    /// Remove the row of `row` with its grants, override profile and sealed passwords, then
    /// run the removal hooks.
    pub(super) async fn remove(
        &self,
        row: &GameServerRow,
        delete_backups: bool,
    ) -> Result<(), ApiError> {
        let (repo, grants, profiles, secrets, server, commands, db) = (
            self.repo.clone(),
            SqlGrantRepo::new(self.db.clone()),
            SqlProfileRepo::new(self.db.clone()),
            Arc::clone(&self.secrets),
            row.clone(),
            Arc::clone(self.commands()),
            self.db.clone(),
        );
        let waited = self
            .db
            .tx(move |tx| {
                Box::pin(async move {
                    let waited = install_wait::cancel_in(&commands, &db, tx, &server.id).await?;
                    repo.delete_in(tx, &server.id).await?;
                    grants
                        .delete_scope_in(tx, ScopeKind::Server.as_str(), &server.id)
                        .await?;
                    profiles.delete_in(tx, &server.override_profile_id).await?;
                    for secret in [
                        &server.password_secret_id,
                        &server.admin_password_secret_id,
                        &server.rcon_password_secret_id,
                        &server.game_token_secret_id,
                    ]
                    .into_iter()
                    .flatten()
                    {
                        secrets.delete_in(tx, secret).await?;
                    }
                    Ok(waited)
                })
            })
            .await
            .map_err(db_error)?;
        if let Some(waited) = &waited {
            self.commands()
                .canceled(waited, &CommandActor::System("server_removal"))
                .await;
        }
        self.rbac
            .cache
            .invalidate(&Invalidation::Server(row.id.clone()));
        let hooks: Vec<Arc<dyn ServerRemoval>> = self
            .removals
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        for hook in hooks {
            match hook.removed(row, delete_backups).await {
                Ok(()) => {}
                Err(HookError::Reject(error)) => {
                    tracing::warn!(%error, server = %row.id, "a removal hook failed");
                }
                Err(HookError::Db(error)) => {
                    tracing::warn!(%error, server = %row.id, "a removal hook failed");
                }
            }
        }
        Ok(())
    }

    /// Change the settings of `row` when its version is still `expected`.
    pub async fn update(
        &self,
        authz: &Authz,
        row: &GameServerRow,
        patch: ServerPatch,
        expected: i64,
        rules: ProfileRules,
        ip: IpAddr,
    ) -> Result<PatchOutcome, ApiError> {
        authz.authorize(Verb::ServerEdit, Some(&scope_of(row)))?;
        if row.version != expected {
            return Ok(PatchOutcome::Stale(row.clone()));
        }
        let at = timestamp(now());
        let mut next = row.clone();
        if let Some(name) = &patch.name {
            next.name = clean_name(name)?;
            // A name from before the game had a rule stays until somebody changes it.
            if next.name != row.name
                && let Ok(effective) = self.effective_config(row).await
            {
                let definition = effective.resolved.to_definition();
                check_text(&definition, Placeholder::ServerName, &next.name)?;
            }
        }
        // Sending the current profile again changes nothing.
        if let Some(shared) = &patch.shared_profile_id
            && *shared != row.shared_profile_id
        {
            if let Some(id) = shared {
                authorize_assign(authz, &self.shared_profile(authz, &row.game_id, id).await?)?;
            }
            if let Some(left) = &row.shared_profile_id {
                let left = SqlProfileRepo::new(self.db.clone())
                    .get(left)
                    .await
                    .map_err(ApiError::internal)?;
                authorize_assign(authz, &left)?;
            }
            next.shared_profile_id.clone_from(shared);
        }
        if let Some(private) = patch.is_private {
            next.is_private = private;
        }
        if patch.eula_accepted == Some(true)
            && row.eula_accepted_at.is_none()
            && self.license(&next).await?.is_some()
        {
            next.eula_accepted_by = authz.account_id().map(str::to_owned);
            next.eula_accepted_at = Some(at.clone());
        }
        let before_limits = ServerLimits::of(row);
        let limits = patch.limits_of(before_limits);
        let limits_changed = limits != before_limits;
        if limits_changed {
            let host = self.host(&row.host_id).await?;
            limits.validate(host_memory_bytes(&self.db, &host.id).await)?;
            let cleared = ServerLimits {
                max_players: before_limits
                    .max_players
                    .filter(|_| limits.max_players.is_none()),
                memory_min_mb: before_limits
                    .memory_min_mb
                    .filter(|_| limits.memory_min_mb.is_none()),
                memory_max_mb: before_limits
                    .memory_max_mb
                    .filter(|_| limits.memory_max_mb.is_none()),
            };
            if cleared != ServerLimits::default() {
                let definition = self.effective_config(row).await?.resolved.to_definition();
                let needed: Vec<&str> = limits
                    .missing(&definition)
                    .into_iter()
                    .filter(|name| match *name {
                        "max_players" => cleared.max_players.is_some(),
                        "memory_min_mb" => cleared.memory_min_mb.is_some(),
                        _ => cleared.memory_max_mb.is_some(),
                    })
                    .collect();
                if !needed.is_empty() {
                    return Err(ApiError::Validation(format!(
                        "the game needs {} to start; it cannot be cleared",
                        needed.join(", ")
                    )));
                }
            }
            limits.apply(&mut next);
        }
        next.updated_at.clone_from(&at);
        let profiles = SqlProfileRepo::new(self.db.clone());
        let mut new_overlay = None;
        let new_override = match &patch.override_document {
            Some(document) => {
                let overlay = rules.parse_overlay(document)?;
                ProfileRules::check_items(&overlay)?;
                let current = profiles
                    .get(&row.override_profile_id)
                    .await
                    .map_err(ApiError::internal)?;
                // The write below fails when `current` is no longer the stored version.
                authorize_overlay(authz, &overlay, Some(&stored_overlay(&current)?))?;
                let effective = self.layers(&next).await?.effective(&overlay);
                if let Some(issue) = effective.issues.first() {
                    return Err(ApiError::Validation(format!(
                        "{} validation issue(s), first: {issue}",
                        effective.issues.len()
                    )));
                }
                let mut profile = current;
                profile.definition_json =
                    serde_json::to_string(&overlay).map_err(ApiError::internal)?;
                profile.schema_version = i64::from(overlay.schema_version);
                profile.updated_at.clone_from(&at);
                new_overlay = Some(overlay);
                Some(profile)
            }
            None => None,
        };
        let config_changed =
            new_override.is_some() || next.shared_profile_id != row.shared_profile_id;
        if config_changed {
            let own = self.own_overlay(row).await?;
            authorize_backup_content(
                authz,
                &self.layers(row).await?.missing_in_backup(&own),
                &self
                    .layers(&next)
                    .await?
                    .missing_in_backup(new_overlay.as_ref().unwrap_or(&own)),
            )?;
        }
        // An installed server gets the new configuration at once. A configuration that cannot
        // be rendered yet does not stop the save; the next start reports it.
        let push = if config_changed && Self::has_files(&next) {
            self.pushed_config(authz, &next, new_overlay, row.config_revision + 1)
                .await
        } else {
            None
        };
        let (repo, commands, update, stamp, queued) = (
            self.repo.clone(),
            Arc::clone(self.commands()),
            next.clone(),
            at.clone(),
            push.clone(),
        );
        let saved = self
            .db
            .tx(move |tx| {
                Box::pin(async move {
                    repo.update_in(tx, &update, expected).await?;
                    if let Some(profile) = new_override {
                        let version = profile.version;
                        profiles.update_in(tx, &profile, version).await?;
                    }
                    if config_changed {
                        repo.bump_config_revision_in(tx, &update.id, &stamp).await?;
                    }
                    if let Some(command) = &queued {
                        commands.insert_in(tx, command).await?;
                    }
                    Ok(())
                })
            })
            .await;
        match saved {
            Ok(()) => {}
            Err(DbError::VersionConflict) => {
                return Ok(PatchOutcome::Stale(self.find(&row.id).await?));
            }
            Err(other) => return Err(db_error(other)),
        }
        if let Some(command) = &push {
            self.commands().enqueued(command);
        }
        if config_changed {
            self.desired_changed(&row.host_id).await;
        }
        self.auth.audit(
            AuditEvent::new("server.update", audit_actor(authz))
                .target("server", &row.id)
                .ip(ip)
                .summary(crate::audit::summary::changed(
                    &format!("server {}", crate::audit::summary::label(&next.name)),
                    &[
                        ("name", next.name != row.name),
                        (
                            "shared profile",
                            next.shared_profile_id != row.shared_profile_id,
                        ),
                        ("privacy", next.is_private != row.is_private),
                        (
                            "EULA acceptance",
                            next.eula_accepted_at != row.eula_accepted_at,
                        ),
                        (
                            "max players",
                            limits.max_players != before_limits.max_players,
                        ),
                        (
                            "memory",
                            (limits.memory_min_mb, limits.memory_max_mb)
                                != (before_limits.memory_min_mb, before_limits.memory_max_mb),
                        ),
                        ("game settings", patch.override_document.is_some()),
                    ],
                )),
        );
        let after = self.find(&row.id).await?;
        if patch.name.is_some()
            || patch.eula_accepted == Some(true)
            || limits_changed
            || config_changed
        {
            self.push_launch_values(authz, &after).await;
        }
        events::publish(&self.events, &after);
        Ok(PatchOutcome::Saved(after))
    }

    /// The `config_apply` for a changed configuration of `next`, built from the new override
    /// `overlay` (the stored one when `None`). `None` when the host keeps the whole old profile
    /// until its next update; see [`super::host_profile`]. Failures are logged, without values,
    /// and answer `None` too.
    pub(super) async fn pushed_config(
        &self,
        authz: &Authz,
        next: &GameServerRow,
        overlay: Option<ProfileOverlay>,
        revision: i64,
    ) -> Option<PreparedCommand> {
        let built = async {
            let layers = self.layers(next).await?;
            let overlay = if let Some(overlay) = overlay {
                overlay
            } else {
                self.own_overlay(next).await?
            };
            let effective = layers.effective(&overlay);
            let state = self.host_state_of(next, &layers, effective).await?;
            if state.is_held() {
                return Ok(None);
            }
            self.config_command(CommandActor::of(authz), next, &state.effective, revision)
                .await
        }
        .await;
        match built {
            Ok(command) => command,
            Err(error) => {
                tracing::warn!(%error, server = %next.id, "the new configuration is not pushed");
                None
            }
        }
    }

    /// The stored layers below the server's own override.
    async fn layers(&self, row: &GameServerRow) -> Result<ProfileLayers, ApiError> {
        let profiles = SqlProfileRepo::new(self.db.clone());
        let default = profiles
            .default_for_game(&row.game_id)
            .await
            .map_err(ApiError::internal)?
            .ok_or_else(|| {
                coded(
                    StatusCode::CONFLICT,
                    NO_DEFAULT_PROFILE,
                    "the game has no default profile",
                )
            })?;
        let shared = match &row.shared_profile_id {
            Some(id) => Some(profiles.get(id).await.map_err(ApiError::internal)?),
            None => None,
        };
        ProfileLayers::parse(&default, shared.as_ref())
    }

    /// The effective configuration of `row`: game default, shared profile, then its override.
    /// Values stay templates, so no password appears.
    pub async fn effective_config(&self, row: &GameServerRow) -> Result<EffectiveConfig, ApiError> {
        Ok(self.layered_config(row).await?.1)
    }

    /// [`Self::effective_config`] with the layers below the server's override.
    pub(super) async fn layered_config(
        &self,
        row: &GameServerRow,
    ) -> Result<(ProfileLayers, EffectiveConfig), ApiError> {
        let layers = self.layers(row).await?;
        let effective = layers.effective(&self.own_overlay(row).await?);
        Ok((layers, effective))
    }

    /// The server's own override.
    async fn own_overlay(&self, row: &GameServerRow) -> Result<ProfileOverlay, ApiError> {
        let stored = SqlProfileRepo::new(self.db.clone())
            .get(&row.override_profile_id)
            .await
            .map_err(ApiError::internal)?;
        stored_overlay(&stored)
    }

    /// Set, generate or clear a password of `row`; the old sealed row is removed. One the game
    /// needs cannot be cleared.
    pub async fn set_password(
        &self,
        authz: &Authz,
        row: &GameServerRow,
        kind: PasswordKind,
        change: PasswordChange,
        ip: IpAddr,
    ) -> Result<(), ApiError> {
        authz.authorize(Verb::ServerEdit, Some(&scope_of(row)))?;
        let effective = self.effective_config(row).await;
        let definition = effective.map(|effective| effective.resolved.to_definition());
        let (sealed, done) = match &change {
            PasswordChange::Set(value) => {
                check_secret(kind, value.expose_secret())?;
                if kind == PasswordKind::GameToken {
                    check_takes_token(&definition?)?;
                } else if let Ok(definition) = &definition {
                    check_text(definition, kind.placeholder(), value.expose_secret())?;
                }
                let sealed = self.seal(&row.id, kind.column(), value.expose_secret())?;
                (Some(sealed), "set")
            }
            PasswordChange::Generate if kind == PasswordKind::GameToken => {
                return Err(ApiError::Validation(
                    "game_token: only the company behind the game hands out a token".into(),
                ));
            }
            PasswordChange::Generate => (
                Some(self.seal_generated(&row.id, kind.column(), definition.as_ref().ok())?),
                "generated",
            ),
            PasswordChange::Clear => {
                if kind.current(row).is_some() && definition.is_ok_and(|d| needs(&d, kind)) {
                    return Err(ApiError::Validation(format!(
                        "the game needs {} to start; it cannot be cleared",
                        kind.as_str()
                    )));
                }
                (None, "cleared")
            }
        };
        let (repo, secrets, id, old, at) = (
            self.repo.clone(),
            Arc::clone(&self.secrets),
            row.id.clone(),
            kind.current(row).cloned(),
            timestamp(now()),
        );
        let new_id = sealed.as_ref().map(|s| s.row.id.clone());
        let generated = sealed.as_ref().is_some_and(|s| s.generated);
        let new_row = sealed.map(|s| s.row);
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    if let Some(secret) = &new_row {
                        secrets.insert_in(tx, secret).await?;
                    }
                    repo.set_secret_in(tx, &id, kind.column(), new_id.as_deref(), generated, &at)
                        .await?;
                    if let Some(old) = old {
                        secrets.delete_in(tx, &old).await?;
                    }
                    Ok(())
                })
            })
            .await
            .map_err(db_error)?;
        self.push_launch_values(authz, row).await;
        self.auth.audit(
            AuditEvent::new("server.secret", audit_actor(authz))
                .target("server", &row.id)
                .ip(ip)
                .summary(format!(
                    "{done} the {} of server {}",
                    kind.as_str(),
                    crate::audit::summary::label(&row.name)
                )),
        );
        Ok(())
    }

    /// Lock the row of `server_id` for a change of its owner.
    pub(super) async fn lock_owner_in(&self, tx: &mut Tx, server_id: &str) -> Result<(), DbError> {
        self.repo.lock_in(tx, server_id).await
    }

    /// Record `owner_id` as the owner of `server_id`, in the transaction that moves the owner
    /// grant; `false` when it is recorded already.
    pub(super) async fn record_owner_in(
        &self,
        tx: &mut Tx,
        server_id: &str,
        owner_id: &str,
    ) -> Result<bool, DbError> {
        self.repo
            .set_owner_in(tx, server_id, owner_id, &timestamp(now()))
            .await
    }

    /// Audit an event by the server itself about `server_id`.
    pub(super) fn audit_system(&self, action: &'static str, server_id: &str, summary: String) {
        self.auth.audit(
            AuditEvent::new(action, AuditActor::System { name: "servers" })
                .target("server", server_id)
                .summary(summary),
        );
    }
}

/// Whether the pools of `db` are closed; sources registered in process-wide registries
/// answer nothing then, so a closed database never fails the other registered sources.
fn closed(db: &Db) -> bool {
    match db {
        Db::Sqlite(pools) => pools.reader.is_closed() || pools.writer.is_closed(),
        Db::Postgres(pools) => pools.pool.is_closed(),
    }
}

/// Server data for the catalog, the command queue, authorization and Woven.
#[derive(Debug, Clone)]
pub struct ServerSources {
    db: Db,
    repo: SqlGameServerRepo,
}

impl ServerSources {
    /// Sources over `db`.
    pub fn new(db: Db) -> Self {
        Self {
            repo: SqlGameServerRepo::new(db.clone()),
            db,
        }
    }

    fn tolerant<T: Default>(&self, result: Result<T, DbError>) -> Result<T, DbError> {
        match result {
            Err(_) if closed(&self.db) => Ok(T::default()),
            other => other,
        }
    }

    async fn update_gate(&self, host_id: &str, game_id: &str) -> Result<bool, DbError> {
        let commands = gw_db::repo::commands::SqlCommandRepo::new(self.db.clone());
        for command in commands.open_of_kind(host_id, "server_update").await? {
            if !ACTIVE.contains(&command.state.as_str()) {
                continue;
            }
            let Some(CommandKind::ServerUpdate { server_id, .. }) = stored_kind(&command) else {
                continue;
            };
            match self.repo.get(&server_id.to_string()).await {
                Ok(server) if server.game_id == game_id && server.host_id == host_id => {
                    return Ok(true);
                }
                Ok(_) | Err(DbError::NotFound) => {}
                Err(other) => return Err(other),
            }
        }
        Ok(false)
    }
}

impl GameUsage for ServerSources {
    fn game_ids_with_servers(&self) -> GameUsageFuture<'_> {
        Box::pin(async move {
            if closed(&self.db) {
                return Ok(Vec::new());
            }
            let ids = self.repo.game_ids_in_use().await;
            self.tolerant(ids)
        })
    }
}

impl ProfileUsage for ServerSources {
    fn profile_ids_in_use(&self) -> ProfileUsageFuture<'_> {
        Box::pin(async move {
            if closed(&self.db) {
                return Ok(Vec::new());
            }
            let ids = SqlProfileRepo::new(self.db.clone()).ids_in_use().await;
            self.tolerant(ids)
        })
    }
}

impl ServerOwners for ServerSources {
    fn owners_of_game<'a>(&'a self, game_id: &'a str) -> OwnersFuture<'a> {
        Box::pin(async move {
            if closed(&self.db) {
                return Ok(Vec::new());
            }
            let owners = self.repo.owners_of_game(game_id).await;
            self.tolerant(owners)
        })
    }
}

impl DownloadGate for ServerSources {
    fn allows<'a>(&'a self, host_id: &'a str, game_id: &'a str) -> GateFuture<'a> {
        Box::pin(async move {
            if closed(&self.db) {
                return Ok(false);
            }
            let allowed = self.update_gate(host_id, game_id).await;
            self.tolerant(allowed)
        })
    }
}

impl DesiredStateSource for ServerSources {
    fn host_servers<'a>(&'a self, host_id: &'a str) -> SourceFuture<'a> {
        Box::pin(async move {
            let mut query = GameServerQuery::all();
            query.host_id = Some(host_id.to_owned());
            let rows = self.repo.list(&query).await?;
            let starting: HashMap<String, String> = self
                .repo
                .starts_in_transit(host_id)
                .await?
                .into_iter()
                .collect();
            Ok(rows
                .into_iter()
                .filter_map(|row| {
                    Some(DesiredServer {
                        server_id: Uuid::parse_str(&row.id).ok()?,
                        running: row.desired_state == DESIRED_RUNNING
                            && row.delete_requested_at.is_none(),
                        config_revision: u64::try_from(row.config_revision).unwrap_or(0),
                        start_pending: starting.contains_key(&row.id),
                        start_command: starting
                            .get(&row.id)
                            .and_then(|id| Uuid::parse_str(id).ok()),
                    })
                })
                .collect())
        })
    }
}

impl EntityLookup for ServerSources {
    fn find<'a>(&'a self, id: &'a str) -> LookupFuture<'a> {
        Box::pin(async move {
            match self.repo.get(id).await {
                Ok(row) => Ok(Some(scope_of(&row))),
                Err(DbError::NotFound) => Ok(None),
                Err(other) => Err(other),
            }
        })
    }
}

/// Start the servers feature: register its sources with authorization, the catalog, the
/// command queue, file downloads and desired-state delivery, start the event handler, and
/// attach the service to `state`. Call after the Woven state and the settings are attached
/// and before the Woven listener starts.
pub fn start(state: AppState) -> anyhow::Result<AppState> {
    let service = Arc::new(ServerService::new(&state)?);
    let sources = Arc::new(ServerSources::new(service.db.clone()));
    state.rbac.entities.register(
        ScopeKind::Server,
        Arc::clone(&sources) as Arc<dyn EntityLookup>,
    );
    service
        .woven
        .desired_states()
        .register_source(Arc::clone(&sources) as Arc<dyn DesiredStateSource>);
    GameUsages::register(Arc::clone(&sources) as Arc<dyn GameUsage>);
    ProfileUsages::register(Arc::clone(&sources) as Arc<dyn ProfileUsage>);
    ServerOwnerSources::register(Arc::clone(&sources) as Arc<dyn ServerOwners>);
    DownloadGates::register(sources as Arc<dyn DownloadGate>);
    drop(events::start(Arc::clone(&service), state.shutdown.clone()));
    drop(install_wait::start(
        Arc::clone(&service),
        state.shutdown.clone(),
    ));
    drop(super::launch_drift::start(
        Arc::clone(&service),
        state.shutdown.clone(),
    ));
    drop(super::console::start(
        Arc::clone(&service),
        state.shutdown.clone(),
    ));
    drop(super::metrics::start(
        Arc::clone(&service),
        state.shutdown.clone(),
    ));
    super::steam_accounts::register(&service);
    super::console::register(&service);
    super::backups::register(
        &service,
        &state.config.jobs.timezone,
        state.shutdown.clone(),
    );
    super::files::register(&service, &state);
    super::schedules::register(&service, &state.config.jobs.timezone);
    crate::currency::register(&service, &state);
    Ok(state.with_servers(service))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_passwords_are_safe_launch_arguments() {
        for _ in 0..50 {
            let password = generate_password(None).unwrap_or_default();
            assert_eq!(password.len(), GENERATED_PASSWORD_LEN);
            assert!(password.chars().all(|c| c.is_ascii_alphanumeric()));
            assert!(check_password(&password).is_ok());
        }
    }

    #[test]
    fn passwords_and_names_are_checked() {
        assert!(check_password("").is_err());
        assert!(check_password("-flag").is_err());
        assert!(check_password("@file").is_err());
        assert!(check_password("a\nb").is_err());
        assert!(check_password(&"x".repeat(MAX_PASSWORD + 1)).is_err());
        assert!(check_password("fine one").is_ok());
        assert_eq!(
            clean_name("  My server ").ok().as_deref(),
            Some("My server")
        );
        assert!(clean_name("").is_err());
        assert!(clean_name(&"n".repeat(MAX_NAME + 1)).is_err());
    }

    #[test]
    fn actions_need_their_verbs_and_set_desired_state() {
        assert_eq!(ServerAction::Kill.desired(), Some(DESIRED_STOPPED));
        assert_eq!(ServerAction::Restart.desired(), Some(DESIRED_RUNNING));
        assert_eq!(ServerAction::Install.desired(), None);
        assert_eq!(
            ServerAction::Restart.verbs(),
            [Verb::ServerStart, Verb::ServerStop]
        );
        assert_eq!(ServerAction::Kill.verbs(), [Verb::ServerStop]);
        for kind in ["password", "admin_password", "rcon_password"] {
            assert_eq!(
                PasswordKind::parse(kind).map(PasswordKind::as_str),
                Some(kind)
            );
        }
        assert_eq!(PasswordKind::parse("other"), None);
    }
}
