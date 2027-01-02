//! Game servers: placement, desired and actual state, ports, sealed password references,
//! flags and pending deletion.
//!
//! Timestamps are fixed-width RFC 3339 UTC text supplied by the caller. `version` covers the
//! settings a user edits (name, profiles, flags, passwords, ports, owner) and is bumped by
//! each of those writes; the runtime state Woven reports and the desired state leave it alone.

use std::future::Future;

use serde::{Deserialize, Serialize};

use crate::{Db, DbError, Tx, TxConn};

/// Desired state: the server should run.
pub const DESIRED_RUNNING: &str = "running";
/// Desired state: the server should not run.
pub const DESIRED_STOPPED: &str = "stopped";
/// Actual state of a new server.
pub const STATE_NOT_INSTALLED: &str = "not_installed";

/// Every actual state the table accepts, as Woven reports them.
pub const ACTUAL_STATES: &[&str] = &[
    "not_installed",
    "installing",
    "stopped",
    "starting",
    "running",
    "stopping",
    "updating",
    "crashed",
    "failed",
];

/// One game server.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct GameServerRow {
    /// Row id (`UUIDv7`).
    pub id: String,
    /// Name shown in the UI.
    pub name: String,
    /// The owning account; null once that account is gone.
    pub owner_id: Option<String>,
    /// The host it runs on.
    pub host_id: String,
    /// The game it runs.
    pub game_id: String,
    /// Its own override profile (kind `server`).
    pub override_profile_id: String,
    /// The shared profile it inherits from, if any.
    pub shared_profile_id: Option<String>,
    /// `running` or `stopped`.
    pub desired_state: String,
    /// Last state Woven reported; one of [`ACTUAL_STATES`].
    pub actual_state: String,
    /// Why it is in that state, as Woven reported it.
    pub state_reason: Option<String>,
    /// When the actual state last changed.
    pub state_changed_at: Option<String>,
    /// Installed build or version.
    pub build_version: String,
    /// Hash of the configuration on the host.
    pub config_hash: String,
    /// Revision of the configuration the host should have.
    pub config_revision: i64,
    /// Game port.
    pub game_port: Option<i64>,
    /// Peer port.
    pub peer_port: Option<i64>,
    /// Query port.
    pub query_port: Option<i64>,
    /// RCON port.
    pub rcon_port: Option<i64>,
    /// Sealed join password.
    pub password_secret_id: Option<String>,
    /// Sealed admin password.
    pub admin_password_secret_id: Option<String>,
    /// Sealed RCON password.
    pub rcon_password_secret_id: Option<String>,
    /// Sealed token of the company behind the game.
    pub game_token_secret_id: Option<String>,
    /// Hidden from lists of users without a grant on it.
    pub is_private: bool,
    /// Who accepted the game's EULA.
    pub eula_accepted_by: Option<String>,
    /// When the EULA was accepted.
    pub eula_accepted_at: Option<String>,
    /// Player limit; null while not set.
    pub max_players: Option<i64>,
    /// Minimum memory in megabytes; null while not set.
    pub memory_min_mb: Option<i64>,
    /// Maximum memory in megabytes; null while not set.
    pub memory_max_mb: Option<i64>,
    /// When deletion was asked for; set while the server is being removed.
    pub delete_requested_at: Option<String>,
    /// The deletion also removes the server's backups.
    pub delete_backups: bool,
    /// The uninstall command the deletion waits for.
    pub delete_command_id: Option<String>,
    /// Optimistic concurrency counter of the settings.
    pub version: i64,
    /// Creation time.
    pub created_at: String,
    /// Last change.
    pub updated_at: String,
}

/// Hash of a server whose host may hold any version of its profile, because an install or update
/// did not succeed. No profile has it.
pub const HOST_PROFILE_UNKNOWN: &str = "?";
/// Hash of a server whose host holds one whole older profile that no hash names any more, because
/// the game default below it was replaced. No profile has it.
pub const HOST_PROFILE_OLDER: &str = "!";

/// The path of one resource in a definition a host holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldPath {
    /// Key of the resource.
    pub key: String,
    /// The path on the host's operating system, relative to the server directory.
    pub path: String,
    /// The backup settings of that definition include it.
    pub backup: bool,
}

/// How the command that carries a definition ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// The host has the definition.
    Succeeded,
    /// The host has the definition with the configuration files and launch values.
    Started,
    /// The command ended without success, or its record is gone. The host may have either.
    Failed,
    /// The host stopped reporting. It may have either, and its result may still come.
    Expired,
    /// The command ended before the host got it.
    Unsent,
}

/// Which launch, path, stop, readiness and query patches the host has.
#[derive(Debug, Clone, Default, PartialEq, Eq, sqlx::FromRow)]
pub struct HostProfile {
    /// Hash of the patches in the definition the host holds; empty for none.
    pub host_profile_hash: String,
    /// Hash of the patches in the definition last handed to the host.
    pub sent_profile_hash: String,
    /// The command that carries that definition, until its result is known.
    pub sent_profile_command_id: Option<String>,
    /// The paths in the definition the host holds, as JSON; see [`Self::held`].
    pub host_profile_paths: Option<String>,
    /// The paths in the definition last handed to the host, as JSON.
    pub sent_profile_paths: Option<String>,
    /// The host got the server's configuration files or launch values at least once.
    pub host_configured: bool,
    /// Hash of how the definition the host holds starts, stops and checks the game, whatever
    /// layer said so; empty when it was never recorded.
    pub host_definition_hash: String,
    /// The same hash of the definition last handed to the host.
    pub sent_definition_hash: String,
    /// Folder of the archive that the installed files of a manual game come from: empty for the
    /// whole archive, [`HOST_PROFILE_UNKNOWN`] when two updates left it open.
    pub host_archive_folder: String,
    /// The same of the definition last handed to the host.
    pub sent_archive_folder: String,
    /// The same of the files that the last update kept for a rollback.
    pub previous_archive_folder: String,
}

/// A definition on its way to a host.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SentProfile {
    /// Hash of its patches; empty for none.
    pub hash: String,
    /// Hash of how it starts, stops and checks the game.
    pub definition: String,
    /// Its paths.
    pub paths: Vec<HeldPath>,
    /// The paths to assume for what the host holds now, when they were never recorded.
    pub assumed: Vec<HeldPath>,
    /// The folder of the archive it takes the files from; empty for the whole archive.
    pub archive_folder: String,
}

fn paths_of(stored: Option<&String>) -> Option<Vec<HeldPath>> {
    stored.and_then(|text| serde_json::from_str(text).ok())
}

fn paths_text(paths: &[HeldPath]) -> Option<String> {
    serde_json::to_string(paths).ok()
}

/// Add the paths of `more` that `paths` lacks.
fn merge(paths: &mut Vec<HeldPath>, more: Vec<HeldPath>) {
    for one in more {
        match paths
            .iter_mut()
            .find(|p| p.key == one.key && p.path == one.path)
        {
            Some(known) => known.backup |= one.backup,
            None => paths.push(one),
        }
    }
}

impl HostProfile {
    /// Every path the host may use for its files: those of the definition it holds, and while
    /// another is on its way, or did not arrive for sure, the ones of that too. `None` when they
    /// were never recorded.
    pub fn held(&self) -> Option<Vec<HeldPath>> {
        let mut paths = paths_of(self.host_profile_paths.as_ref())?;
        if self.sent_profile_command_id.is_some() {
            merge(
                &mut paths,
                paths_of(self.sent_profile_paths.as_ref()).unwrap_or_default(),
            );
        }
        Some(paths)
    }

    /// The folder of the archive that the files of the host come from; `None` while it is open,
    /// because another is on its way or did not arrive for sure.
    pub fn archive_folder(&self) -> Option<&str> {
        let open = self.sent_profile_command_id.is_some()
            && self.sent_archive_folder != self.host_archive_folder;
        let known = &self.host_archive_folder;
        (!open && known != HOST_PROFILE_UNKNOWN).then_some(known)
    }

    /// Record the paths of the definition the host holds.
    pub fn set_held(&mut self, paths: &[HeldPath]) {
        self.host_profile_paths = paths_text(paths);
    }

    /// The host may hold either the definition it had or the one last sent.
    fn blur(&mut self) {
        if self.host_profile_hash != self.sent_profile_hash {
            HOST_PROFILE_UNKNOWN.clone_into(&mut self.host_profile_hash);
        }
        if self.host_definition_hash != self.sent_definition_hash {
            HOST_PROFILE_UNKNOWN.clone_into(&mut self.host_definition_hash);
        }
        if let Some(mut paths) = paths_of(self.host_profile_paths.as_ref()) {
            merge(
                &mut paths,
                paths_of(self.sent_profile_paths.as_ref()).unwrap_or_default(),
            );
            self.set_held(&paths);
        }
    }

    /// `command_id` carries `sent` from now on. The result of what is still on its way will not
    /// be looked at any more, so the host may get that definition first.
    pub fn send(&mut self, command_id: &str, sent: &SentProfile) {
        if paths_of(self.host_profile_paths.as_ref()).is_none() {
            self.set_held(&sent.assumed);
        }
        if self.sent_profile_command_id.is_some() {
            // Without a record of the definition, sending the same one again leaves no doubt.
            let unrecorded = self.host_definition_hash.is_empty()
                && self.sent_definition_hash == sent.definition;
            self.blur();
            if unrecorded {
                self.host_definition_hash.clear();
            }
            if self.sent_archive_folder != self.host_archive_folder {
                HOST_PROFILE_UNKNOWN.clone_into(&mut self.host_archive_folder);
            }
        }
        self.sent_archive_folder.clone_from(&sent.archive_folder);
        self.sent_profile_hash.clone_from(&sent.hash);
        self.sent_definition_hash.clone_from(&sent.definition);
        self.sent_profile_paths = paths_text(&sent.paths);
        self.sent_profile_command_id = Some(command_id.to_owned());
    }

    /// The command that carries the last definition ended as `delivery`.
    pub fn settle(&mut self, delivery: Delivery) {
        match delivery {
            Delivery::Succeeded | Delivery::Started => {
                self.host_configured |= delivery == Delivery::Started;
                self.host_profile_hash.clone_from(&self.sent_profile_hash);
                self.host_definition_hash
                    .clone_from(&self.sent_definition_hash);
                self.host_profile_paths.clone_from(&self.sent_profile_paths);
                if delivery == Delivery::Succeeded {
                    self.previous_archive_folder
                        .clone_from(&self.host_archive_folder);
                }
                self.host_archive_folder
                    .clone_from(&self.sent_archive_folder);
            }
            // The files stay as they were: a host keeps the old ones when an update fails.
            Delivery::Failed | Delivery::Expired => self.blur(),
            Delivery::Unsent => {}
        }
        if delivery != Delivery::Expired {
            self.sent_profile_command_id = None;
        }
    }
}

/// Which sealed password column a write targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretColumn {
    /// `password_secret_id`.
    Password,
    /// `admin_password_secret_id`.
    AdminPassword,
    /// `rcon_password_secret_id`.
    RconPassword,
    /// `game_token_secret_id`.
    GameToken,
}

impl SecretColumn {
    /// The column name; a fixed string, never request text.
    pub const fn column(self) -> &'static str {
        match self {
            Self::Password => "password_secret_id",
            Self::AdminPassword => "admin_password_secret_id",
            Self::RconPassword => "rcon_password_secret_id",
            Self::GameToken => "game_token_secret_id",
        }
    }

    /// The column that says whether Gameweaver made the password up; a token never is.
    const fn generated(self) -> Option<&'static str> {
        match self {
            Self::Password => Some("password_generated"),
            Self::AdminPassword => Some("admin_password_generated"),
            Self::RconPassword => Some("rcon_password_generated"),
            Self::GameToken => None,
        }
    }
}

/// The four ports of a server; `None` leaves a port unassigned.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Ports {
    /// Game port.
    pub game: Option<i64>,
    /// Peer port.
    pub peer: Option<i64>,
    /// Query port.
    pub query: Option<i64>,
    /// RCON port.
    pub rcon: Option<i64>,
}

/// Sort columns of [`GameServerRepo::list`]; each maps to a fixed column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameServerSort {
    /// Name, case-insensitive.
    Name,
    /// Creation time.
    CreatedAt,
    /// Last change.
    UpdatedAt,
    /// Actual state.
    State,
}

impl GameServerSort {
    fn column(self) -> &'static str {
        match self {
            Self::Name => "LOWER(name)",
            Self::CreatedAt => "created_at",
            Self::UpdatedAt => "updated_at",
            Self::State => "actual_state",
        }
    }
}

/// The systems a game supports and the one a host runs.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Placement {
    /// The game has a Windows build.
    pub supports_windows: bool,
    /// The game has a Linux build.
    pub supports_linux: bool,
    /// Operating system family of the host; empty until it reported one.
    pub os: String,
}

/// Which servers [`GameServerRepo::list`] returns and in what order.
#[derive(Debug, Clone)]
pub struct GameServerQuery {
    /// Case-insensitive match on the name.
    pub q: Option<String>,
    /// Only servers of this game.
    pub game_id: Option<String>,
    /// Only servers on this host.
    pub host_id: Option<String>,
    /// Only servers in one of these actual states; empty for every state.
    pub actual_states: Vec<String>,
    /// Only servers this account owns.
    pub owner_id: Option<String>,
    /// Only servers this account marked as favorite.
    pub favorite_of: Option<String>,
    /// Sort column.
    pub sort: GameServerSort,
    /// Descending order.
    pub descending: bool,
}

impl GameServerQuery {
    /// Every server, by name.
    pub fn all() -> Self {
        Self {
            q: None,
            game_id: None,
            host_id: None,
            actual_states: Vec::new(),
            owner_id: None,
            favorite_of: None,
            sort: GameServerSort::Name,
            descending: false,
        }
    }
}

/// Storage for game servers.
pub trait GameServerRepo: Send + Sync {
    /// Insert a server. [`DbError::Conflict`] when the id exists, the host, game or a
    /// profile does not, or the override profile belongs to another server.
    fn create_in(
        &self,
        tx: &mut Tx,
        server: &GameServerRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// What decides whether a server of `game_id` fits on `host_id`. The game's systems cannot
    /// change until `tx` ends. [`DbError::NotFound`] when either is unknown.
    fn placement_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
        host_id: &str,
    ) -> impl Future<Output = Result<Placement, DbError>> + Send;
    /// One server; [`DbError::NotFound`] when the id is unknown.
    fn get(&self, id: &str) -> impl Future<Output = Result<GameServerRow, DbError>> + Send;
    /// One server inside `tx`.
    fn get_in(
        &self,
        tx: &mut Tx,
        id: &str,
    ) -> impl Future<Output = Result<GameServerRow, DbError>> + Send;
    /// Lock the row of `id` until the transaction ends, so changes of one server's owner run
    /// one after another; [`DbError::NotFound`] when the id is unknown. On SQLite the
    /// transaction already holds the only writer.
    fn lock_in(&self, tx: &mut Tx, id: &str) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Every server matching the query.
    fn list(
        &self,
        query: &GameServerQuery,
    ) -> impl Future<Output = Result<Vec<GameServerRow>, DbError>> + Send;
    /// Replace name, shared profile, private flag, EULA acceptance and limits when the version is
    /// `expected_version`, and bump it; [`DbError::VersionConflict`] otherwise.
    fn update_in(
        &self,
        tx: &mut Tx,
        server: &GameServerRow,
        expected_version: i64,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Set the desired state; [`DbError::NotFound`] when unknown.
    fn set_desired_in(
        &self,
        tx: &mut Tx,
        id: &str,
        desired: &str,
        at: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Record the actual state Woven reported; [`DbError::NotFound`] when unknown.
    fn set_actual(
        &self,
        id: &str,
        state: &str,
        reason: Option<&str>,
        at: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Record the build a host installed; a server that had no files yet, or was being installed
    /// or updated, is then stopped. Any other state stays. Returns whether something changed.
    fn set_installed(
        &self,
        id: &str,
        build_version: &str,
        at: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Record the launch steps Woven reported as down, in start order; empty when every step
    /// runs. [`DbError::NotFound`] when unknown.
    fn set_degraded_steps(
        &self,
        id: &str,
        steps: &[String],
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// The launch steps last reported as down; empty for an unknown server.
    fn degraded_steps(&self, id: &str)
    -> impl Future<Output = Result<Vec<String>, DbError>> + Send;
    /// Point a password column at `secret_id` (or clear it) and bump the version. `generated`
    /// says that Gameweaver made the password up.
    fn set_secret_in(
        &self,
        tx: &mut Tx,
        id: &str,
        column: SecretColumn,
        secret_id: Option<&str>,
        generated: bool,
        at: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Record that Gameweaver made the password in `column` up. Leaves the version alone.
    fn mark_generated_in(
        &self,
        tx: &mut Tx,
        id: &str,
        column: SecretColumn,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// The password columns that hold a password Gameweaver made up; empty for an unknown
    /// server.
    fn generated_secrets(
        &self,
        id: &str,
    ) -> impl Future<Output = Result<Vec<SecretColumn>, DbError>> + Send;
    /// Set the owner column and bump the version; `false` without a change when it names
    /// `owner_id` already or the id is unknown.
    fn set_owner_in(
        &self,
        tx: &mut Tx,
        id: &str,
        owner_id: &str,
        at: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Set the four ports and bump the version.
    fn set_ports_in(
        &self,
        tx: &mut Tx,
        id: &str,
        ports: Ports,
        at: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Bump the configuration revision; returns the new revision.
    fn bump_config_revision_in(
        &self,
        tx: &mut Tx,
        id: &str,
        at: &str,
    ) -> impl Future<Output = Result<i64, DbError>> + Send;
    /// Mark the server as being deleted, waiting for `command_id` (none when it goes at
    /// once); its desired state becomes `stopped`.
    fn mark_deleting_in(
        &self,
        tx: &mut Tx,
        id: &str,
        delete_backups: bool,
        command_id: Option<&str>,
        at: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Give up a pending deletion, recording `reason` as the state reason.
    fn clear_deleting(
        &self,
        id: &str,
        reason: &str,
        at: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// The server whose deletion waits for command `command_id`, if any.
    fn by_delete_command(
        &self,
        command_id: &str,
    ) -> impl Future<Output = Result<Option<GameServerRow>, DbError>> + Send;
    /// Servers whose deletion waits for a command.
    fn deleting(&self) -> impl Future<Output = Result<Vec<GameServerRow>, DbError>> + Send;
    /// Every server of a game, which cannot change until `tx` ends.
    fn of_game_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
    ) -> impl Future<Output = Result<Vec<GameServerRow>, DbError>> + Send;
    /// Let a server without a shared profile inherit from `profile_id` and bump the version;
    /// [`DbError::NotFound`] when it has one.
    fn set_shared_profile_in(
        &self,
        tx: &mut Tx,
        id: &str,
        profile_id: &str,
        at: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Which patches the host of a server has; [`DbError::NotFound`] when unknown.
    fn host_profile(&self, id: &str) -> impl Future<Output = Result<HostProfile, DbError>> + Send;
    /// [`Self::host_profile`] inside `tx`.
    fn host_profile_in(
        &self,
        tx: &mut Tx,
        id: &str,
    ) -> impl Future<Output = Result<HostProfile, DbError>> + Send;
    /// Replace what is known about the patches the host has.
    fn set_host_profile_in(
        &self,
        tx: &mut Tx,
        id: &str,
        profile: &HostProfile,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Record that `command_id` carries the definition `sent`; see [`HostProfile::send`].
    fn profile_sent_in(
        &self,
        tx: &mut Tx,
        id: &str,
        command_id: &str,
        sent: &SentProfile,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// `command_id` ended as `delivery`; see [`HostProfile::settle`]. Does nothing for a command
    /// that carried no definition.
    fn profile_settled(
        &self,
        command_id: &str,
        delivery: Delivery,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Mark the servers whose host took configuration files or launch values as configured: the
    /// server of `command_id`, or with `None` every one with such a command on record.
    fn note_configured(
        &self,
        command_id: Option<&str>,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// The commands that carry a definition and whose result is not known.
    fn profiles_in_transit(&self) -> impl Future<Output = Result<Vec<String>, DbError>> + Send;
    /// The servers of a host whose start or restart brings a definition and is not finished,
    /// each with the command.
    fn starts_in_transit(
        &self,
        host_id: &str,
    ) -> impl Future<Output = Result<Vec<(String, String)>, DbError>> + Send;
    /// Delete a server and write on its commands whether it was private, so who sees them does not
    /// change; [`DbError::NotFound`] when unknown.
    fn delete_in(&self, tx: &mut Tx, id: &str) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Ids of the games at least one server runs.
    fn game_ids_in_use(&self) -> impl Future<Output = Result<Vec<String>, DbError>> + Send;
    /// Owners of the servers that run `game_id`, each once.
    fn owners_of_game(
        &self,
        game_id: &str,
    ) -> impl Future<Output = Result<Vec<String>, DbError>> + Send;
}

/// [`GameServerRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlGameServerRepo {
    db: Db,
}

impl SqlGameServerRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

macro_rules! columns {
    () => {
        "id, name, owner_id, host_id, game_id, override_profile_id, shared_profile_id, \
         desired_state, actual_state, state_reason, state_changed_at, build_version, \
         config_hash, config_revision, game_port, peer_port, query_port, rcon_port, \
         password_secret_id, admin_password_secret_id, rcon_password_secret_id, is_private, \
         eula_accepted_by, eula_accepted_at, delete_requested_at, delete_backups, \
         delete_command_id, version, created_at, updated_at, max_players, memory_min_mb, \
         memory_max_mb, game_token_secret_id"
    };
}

mod sql {
    pub const INSERT: &str = concat!(
        "INSERT INTO game_servers (",
        columns!(),
        ") VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, \
         $17, $18, $19, $20, $21, $22, $23, $24, $25, $26, $27, $28, $29, $30, $31, $32, $33, \
         $34)"
    );
    pub const GET: &str = concat!("SELECT ", columns!(), " FROM game_servers WHERE id = $1");
    pub const UPDATE: &str = "UPDATE game_servers SET name = $2, shared_profile_id = $3, \
        is_private = $4, eula_accepted_by = $5, eula_accepted_at = $6, updated_at = $7, \
        max_players = $9, memory_min_mb = $10, memory_max_mb = $11, \
        version = version + 1 WHERE id = $1 AND version = $8";
    pub const SET_DESIRED: &str =
        "UPDATE game_servers SET desired_state = $2, updated_at = $3 WHERE id = $1";
    pub const SET_ACTUAL: &str = "UPDATE game_servers SET actual_state = $2, state_reason = $3, \
        state_changed_at = $4 WHERE id = $1";
    pub const SET_BUILD: &str = "UPDATE game_servers SET build_version = $2 \
        WHERE id = $1 AND build_version <> $2";
    pub const SET_PLACED: &str = "UPDATE game_servers SET actual_state = 'stopped', \
        state_reason = NULL, state_changed_at = $2 \
        WHERE id = $1 AND actual_state IN ('not_installed', 'installing', 'updating')";
    pub const SET_DEGRADED: &str = "UPDATE game_servers SET degraded_steps = $2 WHERE id = $1";
    pub const GET_GENERATED: &str = "SELECT password_generated, admin_password_generated, \
         rcon_password_generated FROM game_servers WHERE id = $1";
    pub const GET_DEGRADED: &str = "SELECT degraded_steps FROM game_servers WHERE id = $1";
    pub const LOCK_PG: &str = "SELECT id FROM game_servers WHERE id = $1 FOR UPDATE";
    pub const LOCK_SQLITE: &str = "SELECT id FROM game_servers WHERE id = $1";
    pub const SET_OWNER: &str = "UPDATE game_servers SET owner_id = $2, updated_at = $3, \
        version = version + 1 WHERE id = $1 AND (owner_id IS NULL OR owner_id <> $2)";
    pub const SET_PORTS: &str = "UPDATE game_servers SET game_port = $2, peer_port = $3, \
        query_port = $4, rcon_port = $5, updated_at = $6, version = version + 1 WHERE id = $1";
    pub const BUMP_REVISION: &str = "UPDATE game_servers SET config_revision = config_revision + 1, \
        updated_at = $2 WHERE id = $1";
    pub const REVISION: &str = "SELECT config_revision FROM game_servers WHERE id = $1";
    pub const MARK_DELETING: &str = "UPDATE game_servers SET delete_requested_at = $2, \
        delete_backups = $3, delete_command_id = $4, desired_state = 'stopped', updated_at = $2 \
        WHERE id = $1";
    pub const CLEAR_DELETING: &str = "UPDATE game_servers SET delete_requested_at = NULL, \
        delete_backups = FALSE, delete_command_id = NULL, state_reason = $2, updated_at = $3 \
        WHERE id = $1";
    pub const BY_DELETE_COMMAND: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM game_servers WHERE delete_command_id = $1"
    );
    pub const DELETING: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM game_servers WHERE delete_command_id IS NOT NULL ORDER BY id"
    );
    pub const OF_GAME: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM game_servers WHERE game_id = $1 ORDER BY id"
    );
    pub const OF_GAME_PG: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM game_servers WHERE game_id = $1 ORDER BY id FOR UPDATE"
    );
    pub const SET_SHARED: &str = "UPDATE game_servers SET shared_profile_id = $2, \
        updated_at = $3, version = version + 1 WHERE id = $1 AND shared_profile_id IS NULL";
    pub const HOST_PROFILE: &str = "SELECT host_profile_hash, sent_profile_hash, \
        sent_profile_command_id, host_profile_paths, sent_profile_paths, host_configured, \
        host_definition_hash, sent_definition_hash, host_archive_folder, sent_archive_folder, \
        previous_archive_folder FROM game_servers WHERE id = $1";
    pub const HOST_PROFILE_PG: &str = "SELECT host_profile_hash, sent_profile_hash, \
        sent_profile_command_id, host_profile_paths, sent_profile_paths, host_configured, \
        host_definition_hash, sent_definition_hash, host_archive_folder, sent_archive_folder, \
        previous_archive_folder FROM game_servers WHERE id = $1 FOR UPDATE";
    pub const CONFIGURED_BY: &str = "UPDATE game_servers SET host_configured = TRUE \
        WHERE NOT host_configured AND id = (SELECT server_id FROM commands WHERE id = $1 \
        AND state = 'succeeded' AND kind IN ('config_apply', 'launch_values_set'))";
    pub const CONFIGURED: &str = "UPDATE game_servers SET host_configured = TRUE \
        WHERE NOT host_configured AND EXISTS (SELECT 1 FROM commands \
        WHERE commands.server_id = game_servers.id AND commands.state = 'succeeded' \
        AND commands.kind IN ('config_apply', 'launch_values_set'))";
    pub const SET_HOST_PROFILE: &str = "UPDATE game_servers SET host_profile_hash = $2, \
        sent_profile_hash = $3, sent_profile_command_id = $4, host_profile_paths = $5, \
        sent_profile_paths = $6, host_configured = $7, host_definition_hash = $8, \
        sent_definition_hash = $9, host_archive_folder = $10, sent_archive_folder = $11, \
        previous_archive_folder = $12 WHERE id = $1";
    pub const PROFILE_SENT_BY: &str =
        "SELECT id FROM game_servers WHERE sent_profile_command_id = $1";
    pub const PROFILES_IN_TRANSIT: &str = "SELECT sent_profile_command_id FROM game_servers \
        WHERE sent_profile_command_id IS NOT NULL ORDER BY sent_profile_command_id";
    pub const STARTS_IN_TRANSIT: &str = "SELECT s.id, c.id FROM game_servers s \
        JOIN commands c ON c.id = s.sent_profile_command_id WHERE s.host_id = $1 \
        AND c.kind IN ('server_start', 'server_restart') \
        AND c.state IN ('queued', 'dispatched', 'acked', 'running') ORDER BY s.id";
    pub const DELETE: &str = "DELETE FROM game_servers WHERE id = $1 RETURNING is_private";
    pub const KEEP_PRIVATE: &str = "UPDATE commands SET server_private = $2 WHERE server_id = $1";
    pub const PLACEMENT_SQLITE: &str = "SELECT g.supports_windows, g.supports_linux, h.os \
        FROM games g JOIN hosts h ON h.id = $2 WHERE g.id = $1";
    pub const PLACEMENT_PG: &str = "SELECT g.supports_windows, g.supports_linux, h.os \
        FROM games g JOIN hosts h ON h.id = $2 WHERE g.id = $1 FOR SHARE OF g";
    pub const GAMES: &str = "SELECT DISTINCT game_id FROM game_servers ORDER BY game_id";
    pub const OWNERS: &str = "SELECT DISTINCT owner_id FROM game_servers \
        WHERE game_id = $1 AND owner_id IS NOT NULL ORDER BY owner_id";
}

/// `%term%` with the `LIKE` wildcards of `term` escaped, in lower case.
fn like_pattern(term: &str) -> String {
    let mut out = String::from("%");
    for c in term.to_lowercase().chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('%');
    out
}

/// The `WHERE` clause of a query and its parameters, in placeholder order. Only fixed
/// fragments and `$n` placeholders go into the clause; request values are always bound.
fn filter(query: &GameServerQuery) -> (String, Vec<String>) {
    let mut clauses: Vec<String> = Vec::new();
    let mut binds: Vec<String> = Vec::new();
    if let Some(term) = &query.q {
        binds.push(like_pattern(term));
        clauses.push(format!("LOWER(name) LIKE ${} ESCAPE '\\'", binds.len()));
    }
    for (column, value) in [
        ("game_id", &query.game_id),
        ("host_id", &query.host_id),
        ("owner_id", &query.owner_id),
    ] {
        if let Some(value) = value {
            binds.push(value.clone());
            clauses.push(format!("{column} = ${}", binds.len()));
        }
    }
    if !query.actual_states.is_empty() {
        let first = binds.len() + 1;
        binds.extend(query.actual_states.iter().cloned());
        let list: Vec<String> = (first..=binds.len()).map(|n| format!("${n}")).collect();
        clauses.push(format!("actual_state IN ({})", list.join(", ")));
    }
    if let Some(user) = &query.favorite_of {
        binds.push(user.clone());
        clauses.push(format!(
            "id IN (SELECT server_id FROM favorites WHERE user_id = ${})",
            binds.len()
        ));
    }
    let sql = if clauses.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", clauses.join(" AND "))
    };
    (sql, binds)
}

fn one(affected: u64) -> Result<(), DbError> {
    if affected == 0 {
        Err(DbError::NotFound)
    } else {
        Ok(())
    }
}

macro_rules! read {
    ($db:expr, |$pool:ident| $body:expr) => {
        match $db {
            Db::Sqlite(p) => {
                let $pool = &p.reader;
                $body
            }
            Db::Postgres(p) => {
                let $pool = &p.pool;
                $body
            }
        }
    };
}

macro_rules! on_writer {
    ($db:expr, |$pool:ident| $body:expr) => {
        match $db {
            Db::Sqlite(p) => {
                let $pool = &p.writer;
                $body
            }
            Db::Postgres(p) => {
                let $pool = &p.pool;
                $body
            }
        }
    };
}

macro_rules! in_tx {
    ($tx:expr, |$conn:ident| $body:expr) => {
        match $tx.conn() {
            TxConn::Sqlite($conn) => $body,
            TxConn::Postgres($conn) => $body,
        }
    };
}

impl GameServerRepo for SqlGameServerRepo {
    async fn create_in(&self, tx: &mut Tx, s: &GameServerRow) -> Result<(), DbError> {
        in_tx!(tx, |c| {
            sqlx::query(sql::INSERT)
                .bind(&s.id)
                .bind(&s.name)
                .bind(&s.owner_id)
                .bind(&s.host_id)
                .bind(&s.game_id)
                .bind(&s.override_profile_id)
                .bind(&s.shared_profile_id)
                .bind(&s.desired_state)
                .bind(&s.actual_state)
                .bind(&s.state_reason)
                .bind(&s.state_changed_at)
                .bind(&s.build_version)
                .bind(&s.config_hash)
                .bind(s.config_revision)
                .bind(s.game_port)
                .bind(s.peer_port)
                .bind(s.query_port)
                .bind(s.rcon_port)
                .bind(&s.password_secret_id)
                .bind(&s.admin_password_secret_id)
                .bind(&s.rcon_password_secret_id)
                .bind(s.is_private)
                .bind(&s.eula_accepted_by)
                .bind(&s.eula_accepted_at)
                .bind(&s.delete_requested_at)
                .bind(s.delete_backups)
                .bind(&s.delete_command_id)
                .bind(s.version)
                .bind(&s.created_at)
                .bind(&s.updated_at)
                .bind(s.max_players)
                .bind(s.memory_min_mb)
                .bind(s.memory_max_mb)
                .bind(&s.game_token_secret_id)
                .execute(c)
                .await?
                .rows_affected()
        });
        Ok(())
    }

    async fn placement_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
        host_id: &str,
    ) -> Result<Placement, DbError> {
        macro_rules! run {
            ($c:expr, $sql:expr) => {
                sqlx::query_as($sql)
                    .bind(game_id)
                    .bind(host_id)
                    .fetch_one($c)
                    .await?
            };
        }
        Ok(match tx.conn() {
            TxConn::Sqlite(c) => run!(c, sql::PLACEMENT_SQLITE),
            TxConn::Postgres(c) => run!(c, sql::PLACEMENT_PG),
        })
    }

    async fn get(&self, id: &str) -> Result<GameServerRow, DbError> {
        Ok(read!(&self.db, |pool| sqlx::query_as(sql::GET)
            .bind(id)
            .fetch_one(pool)
            .await?))
    }

    async fn get_in(&self, tx: &mut Tx, id: &str) -> Result<GameServerRow, DbError> {
        Ok(in_tx!(tx, |c| sqlx::query_as(sql::GET)
            .bind(id)
            .fetch_one(c)
            .await?))
    }

    async fn lock_in(&self, tx: &mut Tx, id: &str) -> Result<(), DbError> {
        let found: Option<String> = match tx.conn() {
            TxConn::Sqlite(c) => {
                sqlx::query_scalar(sql::LOCK_SQLITE)
                    .bind(id)
                    .fetch_optional(c)
                    .await?
            }
            TxConn::Postgres(c) => {
                sqlx::query_scalar(sql::LOCK_PG)
                    .bind(id)
                    .fetch_optional(c)
                    .await?
            }
        };
        found.map(|_| ()).ok_or(DbError::NotFound)
    }

    async fn list(&self, query: &GameServerQuery) -> Result<Vec<GameServerRow>, DbError> {
        let (clause, binds) = filter(query);
        let list_sql = format!(
            "SELECT {} FROM game_servers{clause} ORDER BY {} {}, id",
            columns!(),
            query.sort.column(),
            if query.descending { "DESC" } else { "ASC" },
        );
        Ok(read!(&self.db, |pool| {
            let mut rows = sqlx::query_as::<_, GameServerRow>(sqlx::AssertSqlSafe(list_sql));
            for bind in &binds {
                rows = rows.bind(bind);
            }
            rows.fetch_all(pool).await?
        }))
    }

    async fn update_in(
        &self,
        tx: &mut Tx,
        s: &GameServerRow,
        expected_version: i64,
    ) -> Result<(), DbError> {
        let affected = in_tx!(tx, |c| sqlx::query(sql::UPDATE)
            .bind(&s.id)
            .bind(&s.name)
            .bind(&s.shared_profile_id)
            .bind(s.is_private)
            .bind(&s.eula_accepted_by)
            .bind(&s.eula_accepted_at)
            .bind(&s.updated_at)
            .bind(expected_version)
            .bind(s.max_players)
            .bind(s.memory_min_mb)
            .bind(s.memory_max_mb)
            .execute(c)
            .await?
            .rows_affected());
        DbError::expect_version_match(affected)
    }

    async fn set_desired_in(
        &self,
        tx: &mut Tx,
        id: &str,
        desired: &str,
        at: &str,
    ) -> Result<(), DbError> {
        one(in_tx!(tx, |c| sqlx::query(sql::SET_DESIRED)
            .bind(id)
            .bind(desired)
            .bind(at)
            .execute(c)
            .await?
            .rows_affected()))
    }

    async fn set_actual(
        &self,
        id: &str,
        state: &str,
        reason: Option<&str>,
        at: &str,
    ) -> Result<(), DbError> {
        one(on_writer!(&self.db, |pool| sqlx::query(sql::SET_ACTUAL)
            .bind(id)
            .bind(state)
            .bind(reason)
            .bind(at)
            .execute(pool)
            .await?
            .rows_affected()))
    }

    async fn set_installed(
        &self,
        id: &str,
        build_version: &str,
        at: &str,
    ) -> Result<bool, DbError> {
        let (id, build, at) = (id.to_owned(), build_version.to_owned(), at.to_owned());
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    let version = in_tx!(tx, |c| sqlx::query(sql::SET_BUILD)
                        .bind(&id)
                        .bind(&build)
                        .execute(c)
                        .await?
                        .rows_affected());
                    let state = in_tx!(tx, |c| sqlx::query(sql::SET_PLACED)
                        .bind(&id)
                        .bind(&at)
                        .execute(c)
                        .await?
                        .rows_affected());
                    Ok(version + state > 0)
                })
            })
            .await
    }

    async fn of_game_in(&self, tx: &mut Tx, game_id: &str) -> Result<Vec<GameServerRow>, DbError> {
        Ok(match tx.conn() {
            TxConn::Sqlite(c) => {
                sqlx::query_as(sql::OF_GAME)
                    .bind(game_id)
                    .fetch_all(c)
                    .await?
            }
            TxConn::Postgres(c) => {
                sqlx::query_as(sql::OF_GAME_PG)
                    .bind(game_id)
                    .fetch_all(c)
                    .await?
            }
        })
    }

    async fn set_shared_profile_in(
        &self,
        tx: &mut Tx,
        id: &str,
        profile_id: &str,
        at: &str,
    ) -> Result<(), DbError> {
        one(in_tx!(tx, |c| sqlx::query(sql::SET_SHARED)
            .bind(id)
            .bind(profile_id)
            .bind(at)
            .execute(c)
            .await?
            .rows_affected()))
    }

    async fn host_profile(&self, id: &str) -> Result<HostProfile, DbError> {
        Ok(read!(&self.db, |pool| sqlx::query_as(sql::HOST_PROFILE)
            .bind(id)
            .fetch_one(pool)
            .await?))
    }

    async fn host_profile_in(&self, tx: &mut Tx, id: &str) -> Result<HostProfile, DbError> {
        Ok(match tx.conn() {
            TxConn::Sqlite(c) => {
                sqlx::query_as(sql::HOST_PROFILE)
                    .bind(id)
                    .fetch_one(c)
                    .await?
            }
            TxConn::Postgres(c) => {
                sqlx::query_as(sql::HOST_PROFILE_PG)
                    .bind(id)
                    .fetch_one(c)
                    .await?
            }
        })
    }

    async fn set_host_profile_in(
        &self,
        tx: &mut Tx,
        id: &str,
        profile: &HostProfile,
    ) -> Result<(), DbError> {
        one(in_tx!(tx, |c| sqlx::query(sql::SET_HOST_PROFILE)
            .bind(id)
            .bind(&profile.host_profile_hash)
            .bind(&profile.sent_profile_hash)
            .bind(&profile.sent_profile_command_id)
            .bind(&profile.host_profile_paths)
            .bind(&profile.sent_profile_paths)
            .bind(profile.host_configured)
            .bind(&profile.host_definition_hash)
            .bind(&profile.sent_definition_hash)
            .bind(&profile.host_archive_folder)
            .bind(&profile.sent_archive_folder)
            .bind(&profile.previous_archive_folder)
            .execute(c)
            .await?
            .rows_affected()))
    }

    async fn profile_sent_in(
        &self,
        tx: &mut Tx,
        id: &str,
        command_id: &str,
        sent: &SentProfile,
    ) -> Result<(), DbError> {
        let mut profile = self.host_profile_in(tx, id).await?;
        profile.send(command_id, sent);
        self.set_host_profile_in(tx, id, &profile).await
    }

    async fn profile_settled(&self, command_id: &str, delivery: Delivery) -> Result<(), DbError> {
        let (repo, command_id) = (self.clone(), command_id.to_owned());
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    let server: Option<String> =
                        in_tx!(tx, |c| sqlx::query_scalar(sql::PROFILE_SENT_BY)
                            .bind(&command_id)
                            .fetch_optional(c)
                            .await?);
                    let Some(server) = server else {
                        return Ok(());
                    };
                    let mut profile = repo.host_profile_in(tx, &server).await?;
                    // Another command may have taken its place before the row was locked.
                    if profile.sent_profile_command_id.as_ref() != Some(&command_id) {
                        return Ok(());
                    }
                    profile.settle(delivery);
                    repo.set_host_profile_in(tx, &server, &profile).await
                })
            })
            .await
    }

    async fn note_configured(&self, command_id: Option<&str>) -> Result<(), DbError> {
        on_writer!(&self.db, |pool| {
            match command_id {
                Some(id) => sqlx::query(sql::CONFIGURED_BY).bind(id),
                None => sqlx::query(sql::CONFIGURED),
            }
            .execute(pool)
            .await?
            .rows_affected()
        });
        Ok(())
    }

    async fn profiles_in_transit(&self) -> Result<Vec<String>, DbError> {
        Ok(read!(&self.db, |pool| sqlx::query_scalar(
            sql::PROFILES_IN_TRANSIT
        )
        .fetch_all(pool)
        .await?))
    }

    async fn starts_in_transit(&self, host_id: &str) -> Result<Vec<(String, String)>, DbError> {
        Ok(read!(&self.db, |pool| sqlx::query_as(
            sql::STARTS_IN_TRANSIT
        )
        .bind(host_id)
        .fetch_all(pool)
        .await?))
    }

    async fn set_degraded_steps(&self, id: &str, steps: &[String]) -> Result<(), DbError> {
        let joined = steps.join(",");
        one(on_writer!(&self.db, |pool| sqlx::query(sql::SET_DEGRADED)
            .bind(id)
            .bind(&joined)
            .execute(pool)
            .await?
            .rows_affected()))
    }

    async fn degraded_steps(&self, id: &str) -> Result<Vec<String>, DbError> {
        let joined: Option<String> = read!(&self.db, |pool| sqlx::query_scalar(sql::GET_DEGRADED)
            .bind(id)
            .fetch_optional(pool)
            .await?);
        Ok(joined
            .unwrap_or_default()
            .split(',')
            .filter(|key| !key.is_empty())
            .map(str::to_owned)
            .collect())
    }

    async fn set_secret_in(
        &self,
        tx: &mut Tx,
        id: &str,
        column: SecretColumn,
        secret_id: Option<&str>,
        generated: bool,
        at: &str,
    ) -> Result<(), DbError> {
        let flag = column.generated();
        let statement = format!(
            "UPDATE game_servers SET {} = $2, updated_at = $3{}, version = version + 1 \
             WHERE id = $1",
            column.column(),
            flag.map_or_default(|name| format!(", {name} = $4"))
        );
        one(in_tx!(tx, |c| {
            let query = sqlx::query(sqlx::AssertSqlSafe(statement))
                .bind(id)
                .bind(secret_id)
                .bind(at);
            let query = if flag.is_some() {
                query.bind(generated && secret_id.is_some())
            } else {
                query
            };
            query.execute(c).await?.rows_affected()
        }))
    }

    async fn mark_generated_in(
        &self,
        tx: &mut Tx,
        id: &str,
        column: SecretColumn,
    ) -> Result<(), DbError> {
        let Some(flag) = column.generated() else {
            return Ok(());
        };
        let statement = format!(
            "UPDATE game_servers SET {flag} = {} IS NOT NULL WHERE id = $1",
            column.column()
        );
        one(in_tx!(tx, |c| sqlx::query(sqlx::AssertSqlSafe(statement))
            .bind(id)
            .execute(c)
            .await?
            .rows_affected()))
    }

    async fn generated_secrets(&self, id: &str) -> Result<Vec<SecretColumn>, DbError> {
        let flags: Option<(bool, bool, bool)> =
            read!(&self.db, |pool| sqlx::query_as(sql::GET_GENERATED)
                .bind(id)
                .fetch_optional(pool)
                .await?);
        let (password, admin, rcon) = flags.unwrap_or_default();
        Ok([
            (password, SecretColumn::Password),
            (admin, SecretColumn::AdminPassword),
            (rcon, SecretColumn::RconPassword),
        ]
        .into_iter()
        .filter_map(|(generated, column)| generated.then_some(column))
        .collect())
    }

    async fn set_owner_in(
        &self,
        tx: &mut Tx,
        id: &str,
        owner_id: &str,
        at: &str,
    ) -> Result<bool, DbError> {
        let changed = in_tx!(tx, |c| sqlx::query(sql::SET_OWNER)
            .bind(id)
            .bind(owner_id)
            .bind(at)
            .execute(c)
            .await?
            .rows_affected());
        Ok(changed > 0)
    }

    async fn set_ports_in(
        &self,
        tx: &mut Tx,
        id: &str,
        ports: Ports,
        at: &str,
    ) -> Result<(), DbError> {
        one(in_tx!(tx, |c| sqlx::query(sql::SET_PORTS)
            .bind(id)
            .bind(ports.game)
            .bind(ports.peer)
            .bind(ports.query)
            .bind(ports.rcon)
            .bind(at)
            .execute(c)
            .await?
            .rows_affected()))
    }

    async fn bump_config_revision_in(
        &self,
        tx: &mut Tx,
        id: &str,
        at: &str,
    ) -> Result<i64, DbError> {
        in_tx!(tx, |c| {
            let affected = sqlx::query(sql::BUMP_REVISION)
                .bind(id)
                .bind(at)
                .execute(&mut *c)
                .await?
                .rows_affected();
            one(affected)?;
            Ok(sqlx::query_scalar(sql::REVISION)
                .bind(id)
                .fetch_one(&mut *c)
                .await?)
        })
    }

    async fn mark_deleting_in(
        &self,
        tx: &mut Tx,
        id: &str,
        delete_backups: bool,
        command_id: Option<&str>,
        at: &str,
    ) -> Result<(), DbError> {
        one(in_tx!(tx, |c| sqlx::query(sql::MARK_DELETING)
            .bind(id)
            .bind(at)
            .bind(delete_backups)
            .bind(command_id)
            .execute(c)
            .await?
            .rows_affected()))
    }

    async fn clear_deleting(&self, id: &str, reason: &str, at: &str) -> Result<(), DbError> {
        one(on_writer!(&self.db, |pool| sqlx::query(
            sql::CLEAR_DELETING
        )
        .bind(id)
        .bind(reason)
        .bind(at)
        .execute(pool)
        .await?
        .rows_affected()))
    }

    async fn by_delete_command(&self, command_id: &str) -> Result<Option<GameServerRow>, DbError> {
        Ok(read!(&self.db, |pool| sqlx::query_as(
            sql::BY_DELETE_COMMAND
        )
        .bind(command_id)
        .fetch_optional(pool)
        .await?))
    }

    async fn deleting(&self) -> Result<Vec<GameServerRow>, DbError> {
        Ok(read!(&self.db, |pool| sqlx::query_as(sql::DELETING)
            .fetch_all(pool)
            .await?))
    }

    async fn delete_in(&self, tx: &mut Tx, id: &str) -> Result<(), DbError> {
        // Taken from the delete itself, which waits for a change of the privacy going on.
        let private: Option<bool> = in_tx!(tx, |c| sqlx::query_scalar(sql::DELETE)
            .bind(id)
            .fetch_optional(c)
            .await?);
        let private = private.ok_or(DbError::NotFound)?;
        in_tx!(tx, |c| sqlx::query(sql::KEEP_PRIVATE)
            .bind(id)
            .bind(private)
            .execute(c)
            .await?
            .rows_affected());
        Ok(())
    }

    async fn game_ids_in_use(&self) -> Result<Vec<String>, DbError> {
        Ok(read!(&self.db, |pool| sqlx::query_scalar(sql::GAMES)
            .fetch_all(pool)
            .await?))
    }

    async fn owners_of_game(&self, game_id: &str) -> Result<Vec<String>, DbError> {
        Ok(read!(&self.db, |pool| sqlx::query_scalar(sql::OWNERS)
            .bind(game_id)
            .fetch_all(pool)
            .await?))
    }
}
