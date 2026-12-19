//! Commands the server leases to Woven.
//!
//! Payloads carry ids and typed data only. They never hold an executable command line: how a
//! game server is launched comes from the validated game definition on the host.

use std::fmt;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::install::ManualInstallPlan;
use crate::launch::{LaunchValue, validate_launch_values};
use crate::limits::{
    self, MAX_CONFIG_FILE_BYTES, MAX_CONFIG_FILES, MAX_CONFIG_ITEMS, MAX_CONSOLE_LINE_BYTES,
    MAX_FILE_CHUNK_BYTES, MAX_GRACEFUL_TIMEOUT_SECS, MAX_LEASE_SECS, MAX_LIST_ITEMS,
    MAX_LOG_TAIL_LINES, MAX_MANIFEST_BYTES, MAX_PATH_BYTES, MAX_URL_BYTES, Validate,
    ValidationError, ValidationResult,
};

/// A secret value. `Debug` never prints it; use [`Sensitive::expose`] to read it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Sensitive<T>(T);

impl<T> Sensitive<T> {
    /// Wraps a secret.
    pub const fn new(value: T) -> Self {
        Self(value)
    }

    /// Reads the secret.
    pub const fn expose(&self) -> &T {
        &self.0
    }
}

impl From<String> for Sensitive<String> {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for Sensitive<String> {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

impl<T> fmt::Debug for Sensitive<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Sensitive(<redacted>)")
    }
}

/// A unit of work leased to Woven.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Command {
    /// Id the acknowledgement, progress and result refer to.
    pub command_id: Uuid,
    /// Seconds Woven may hold the command before the server may hand it out again.
    pub lease_secs: u32,
    /// Delivery attempt, starting at 1; Woven deduplicates on `command_id`.
    pub attempt: u32,
    /// What to do.
    pub kind: CommandKind,
}

/// What a command asks Woven to do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CommandKind {
    /// Install a game server.
    ServerInstall {
        /// The server.
        server_id: Uuid,
        /// Game definition to install.
        game_id: String,
        /// Branch or beta channel, when the game has them.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
        /// The plan of a manual game; absent for Steam games, whose source Woven fetches.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        manual: Option<Box<ManualInstallPlan>>,
    },
    /// Update an installed game server.
    ServerUpdate {
        /// The server.
        server_id: Uuid,
        /// Branch or beta channel, when the game has them.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
        /// Verify existing files while updating.
        validate: bool,
        /// The plan of a manual game; absent for Steam games, whose source Woven fetches.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        manual: Option<Box<ManualInstallPlan>>,
    },
    /// Remove a game server.
    ServerUninstall {
        /// The server.
        server_id: Uuid,
        /// Also delete saves and configuration.
        delete_data: bool,
    },
    /// Start a game server.
    ServerStart {
        /// The server.
        server_id: Uuid,
    },
    /// Stop a game server gracefully, then forcefully after the timeout.
    ServerStop {
        /// The server.
        server_id: Uuid,
        /// Seconds to wait for a clean exit.
        graceful_timeout_secs: u32,
    },
    /// Stop and start a game server.
    ServerRestart {
        /// The server.
        server_id: Uuid,
        /// Seconds to wait for a clean exit.
        graceful_timeout_secs: u32,
    },
    /// Kill a game server's processes immediately.
    ServerKill {
        /// The server.
        server_id: Uuid,
    },
    /// Write configuration files for a game server.
    ConfigApply {
        /// The server.
        server_id: Uuid,
        /// Whether the files replace the whole configuration or one resource.
        scope: ConfigScope,
        /// Revision of the configuration these files belong to.
        revision: u64,
        /// The files, paths relative to the server directory.
        files: Vec<ConfigFile>,
    },
    /// Send a line to a game server's console input.
    ConsoleInput {
        /// The server.
        server_id: Uuid,
        /// The line, without a line ending; it can hold passwords (`rcon_password ...`).
        line: Sensitive<String>,
    },
    /// Send a command over a game server's RCON connection.
    RconCommand {
        /// The server.
        server_id: Uuid,
        /// The game command, interpreted by the game and never by a shell.
        command: Sensitive<String>,
    },
    /// Create a backup.
    BackupCreate {
        /// The server.
        server_id: Uuid,
        /// Id to record the backup under.
        backup_id: Uuid,
    },
    /// Restore a backup.
    BackupRestore {
        /// The server.
        server_id: Uuid,
        /// The backup.
        backup_id: Uuid,
    },
    /// Delete a backup from the host.
    BackupDelete {
        /// The server.
        server_id: Uuid,
        /// The backup.
        backup_id: Uuid,
    },
    /// List a directory in a server's directory.
    FileList {
        /// The server.
        server_id: Uuid,
        /// Directory, relative to the server directory.
        path: String,
    },
    /// Read a chunk of a file.
    FileRead {
        /// The server.
        server_id: Uuid,
        /// File, relative to the server directory.
        path: String,
        /// Byte offset to start at.
        offset: u64,
        /// Most bytes to return.
        max_bytes: u32,
    },
    /// Write a chunk of a file.
    FileWrite {
        /// The server.
        server_id: Uuid,
        /// File, relative to the server directory.
        path: String,
        /// Byte offset to write at.
        offset: u64,
        /// The chunk, base64 encoded.
        data_base64: String,
        /// Cut the file to the end of this chunk.
        truncate: bool,
    },
    /// Delete a file or directory.
    FileDelete {
        /// The server.
        server_id: Uuid,
        /// Target, relative to the server directory.
        path: String,
        /// Delete directories with their contents.
        recursive: bool,
    },
    /// Fetch recent log lines.
    LogFetch {
        /// The server.
        server_id: Uuid,
        /// Which log.
        source: LogSource,
        /// Most lines to return.
        tail_lines: u32,
    },
    /// Download and apply a new Woven release through the host update helper.
    WovenUpdate {
        /// Signed update manifest, as published.
        manifest: String,
        /// Where to download the artifact; verified against the manifest before use.
        artifact_url: String,
    },
    /// Report hardware and installed servers again.
    InventoryRefresh,
    /// Answer a Steam Guard prompt of a running install.
    SteamGuardCode {
        /// The install command waiting for the code.
        command_id: Uuid,
        /// The one-time code.
        code: Sensitive<String>,
    },
    /// Reconcile the host with the server's desired state.
    DesiredStateSync {
        /// Desired state of every server on the host.
        servers: Vec<DesiredServer>,
        /// Grows with every sync the server builds, so Woven can ignore a sync older than one
        /// it already applied when two run at once. Zero means unordered.
        #[serde(default)]
        generation: u64,
    },
    /// Stop working on another command. Woven answers that command with a `cancelled`
    /// result, and ignores the request when the command already finished.
    Cancel {
        /// The command to stop.
        command_id: Uuid,
    },
    /// Replace the values Woven launches a game server with: ports, name, passwords, limits.
    /// Woven keeps them sealed, so a restart by the reconciler works while the server is
    /// offline.
    LaunchValuesSet {
        /// The server.
        server_id: Uuid,
        /// The complete set of values; a value left out is removed.
        values: Vec<LaunchValue>,
    },
    /// Put back the files the last manual install or update replaced. The server must be
    /// stopped.
    ServerRollback {
        /// The server.
        server_id: Uuid,
    },
    /// Report which of the ports Woven holds for a server are in use on the host.
    PortStatus {
        /// The server.
        server_id: Uuid,
    },
}

impl CommandKind {
    /// The wire tag of the kind, such as `server_start`.
    pub const fn name(&self) -> &'static str {
        match self {
            Self::ServerInstall { .. } => "server_install",
            Self::ServerUpdate { .. } => "server_update",
            Self::ServerUninstall { .. } => "server_uninstall",
            Self::ServerStart { .. } => "server_start",
            Self::ServerStop { .. } => "server_stop",
            Self::ServerRestart { .. } => "server_restart",
            Self::ServerKill { .. } => "server_kill",
            Self::ConfigApply { .. } => "config_apply",
            Self::ConsoleInput { .. } => "console_input",
            Self::RconCommand { .. } => "rcon_command",
            Self::BackupCreate { .. } => "backup_create",
            Self::BackupRestore { .. } => "backup_restore",
            Self::BackupDelete { .. } => "backup_delete",
            Self::FileList { .. } => "file_list",
            Self::FileRead { .. } => "file_read",
            Self::FileWrite { .. } => "file_write",
            Self::FileDelete { .. } => "file_delete",
            Self::LogFetch { .. } => "log_fetch",
            Self::WovenUpdate { .. } => "woven_update",
            Self::InventoryRefresh => "inventory_refresh",
            Self::SteamGuardCode { .. } => "steam_guard_code",
            Self::DesiredStateSync { .. } => "desired_state_sync",
            Self::Cancel { .. } => "cancel",
            Self::LaunchValuesSet { .. } => "launch_values_set",
            Self::PortStatus { .. } => "port_status",
            Self::ServerRollback { .. } => "server_rollback",
        }
    }

    /// The game server the command acts on; `None` for host-wide kinds and for kinds that
    /// refer to another command.
    pub const fn server_id(&self) -> Option<Uuid> {
        match self {
            Self::ServerInstall { server_id, .. }
            | Self::ServerUpdate { server_id, .. }
            | Self::ServerUninstall { server_id, .. }
            | Self::ServerStart { server_id }
            | Self::ServerStop { server_id, .. }
            | Self::ServerRestart { server_id, .. }
            | Self::ServerKill { server_id }
            | Self::ConfigApply { server_id, .. }
            | Self::ConsoleInput { server_id, .. }
            | Self::RconCommand { server_id, .. }
            | Self::BackupCreate { server_id, .. }
            | Self::BackupRestore { server_id, .. }
            | Self::BackupDelete { server_id, .. }
            | Self::FileList { server_id, .. }
            | Self::FileRead { server_id, .. }
            | Self::FileWrite { server_id, .. }
            | Self::FileDelete { server_id, .. }
            | Self::LogFetch { server_id, .. }
            | Self::LaunchValuesSet { server_id, .. }
            | Self::PortStatus { server_id }
            | Self::ServerRollback { server_id } => Some(*server_id),
            Self::WovenUpdate { .. }
            | Self::InventoryRefresh
            | Self::SteamGuardCode { .. }
            | Self::DesiredStateSync { .. }
            | Self::Cancel { .. } => None,
        }
    }

    /// The command this one refers to, for kinds that act on another command.
    pub const fn target_command(&self) -> Option<Uuid> {
        match self {
            Self::SteamGuardCode { command_id, .. } | Self::Cancel { command_id } => {
                Some(*command_id)
            }
            _ => None,
        }
    }

    /// Every secret field of the command in a stable order, so a stored copy can swap them
    /// for references and put them back before sending.
    pub fn sensitive_fields_mut(&mut self) -> Vec<&mut Sensitive<String>> {
        match self {
            Self::ConsoleInput { line, .. } => vec![line],
            Self::RconCommand { command, .. } => vec![command],
            Self::SteamGuardCode { code, .. } => vec![code],
            Self::ConfigApply { files, .. } => {
                let mut fields = Vec::new();
                for file in files {
                    fields.push(&mut file.content);
                    if let Some(edit) = &mut file.edit {
                        fields.extend(edit.items.iter_mut().map(|i| &mut i.value));
                    }
                }
                fields
            }
            Self::LaunchValuesSet { values, .. } => {
                values.iter_mut().map(|v| &mut v.value).collect()
            }
            _ => Vec::new(),
        }
    }
}

/// How much of a configuration a `ConfigApply` replaces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "scope", rename_all = "snake_case")]
pub enum ConfigScope {
    /// The whole configuration.
    Full,
    /// One named resource of it.
    Resource {
        /// Resource name from the game definition.
        resource: String,
    },
}

/// A configuration file to write.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigFile {
    /// Path relative to the server directory.
    pub path: String,
    /// File content; it can hold passwords. Without `edit` it is the whole new file; with
    /// `edit` it is unused and empty.
    pub content: Sensitive<String>,
    /// How to produce the file from rendered items instead of writing `content` as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edit: Option<ConfigEdit>,
}

impl ConfigFile {
    /// A file written as it is.
    pub fn whole(path: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            content: Sensitive::new(content.into()),
            edit: None,
        }
    }
}

/// Config items to merge into one file, or a request to delete it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigEdit {
    /// The file format; decides how items are placed.
    pub format: ConfigFormat,
    /// Merge into the existing file or replace it.
    pub mode: ConfigMode,
    /// The rendered items, already escaped for the format.
    #[serde(default)]
    pub items: Vec<ConfigEditItem>,
    /// Largest file Woven reads or writes for this resource, in bytes; Woven applies its own
    /// cap when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
    /// The game only reads this file at start, so a change needs a restart.
    #[serde(default)]
    pub restart_required: bool,
    /// Resource name from the game definition, echoed in the result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
}

/// File format of a [`ConfigEdit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigFormat {
    /// INI with sections, duplicate keys and tuple values.
    Ini,
    /// JSON edited by JSON Pointer.
    Json,
    /// XML edited by element and attribute path.
    Xml,
    /// Plain text edited by line.
    Raw,
    /// Delete the file.
    Deleted,
}

/// How a [`ConfigEdit`] meets an existing file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigMode {
    /// Keep what the items do not name.
    Merge,
    /// Write only the items.
    Overwrite,
}

/// One rendered config item; the identity fields mean what they do in the game definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigEditItem {
    /// Format-specific locator (XML path, JSON Pointer, raw line, INI tuple sub-key).
    #[serde(default)]
    pub path: String,
    /// INI section.
    #[serde(default)]
    pub category: String,
    /// Key inside the section or path.
    #[serde(default)]
    pub key: String,
    /// The rendered value; it can hold passwords.
    pub value: Sensitive<String>,
    /// The key may repeat.
    #[serde(default)]
    pub duplicate_key: bool,
}

/// Which log a `LogFetch` reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogSource {
    /// The game server's console log.
    Console,
    /// Woven's own log.
    Woven,
}

/// Desired state of one server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesiredServer {
    /// The server.
    pub server_id: Uuid,
    /// Whether it should run.
    pub running: bool,
    /// Revision of the configuration it should have.
    pub config_revision: u64,
}

impl Validate for Command {
    fn validate(&self) -> ValidationResult {
        if self.lease_secs == 0 || self.lease_secs > MAX_LEASE_SECS {
            return Err(ValidationError::new("lease_secs", "out of range"));
        }
        if self.attempt == 0 {
            return Err(ValidationError::new("attempt", "must be at least 1"));
        }
        self.kind.validate()
    }
}

impl Validate for ConfigEdit {
    fn validate(&self) -> ValidationResult {
        limits::count("edit.items", self.items.len(), MAX_CONFIG_ITEMS)?;
        if let Some(resource) = &self.resource {
            limits::name("edit.resource", resource)?;
        }
        let mut total = 0usize;
        self.items.iter().try_for_each(|i| {
            limits::max_len("edit.items.path", &i.path, MAX_PATH_BYTES)?;
            limits::max_len("edit.items.category", &i.category, MAX_PATH_BYTES)?;
            limits::max_len("edit.items.key", &i.key, MAX_PATH_BYTES)?;
            limits::max_len("edit.items.value", i.value.expose(), MAX_CONFIG_FILE_BYTES)?;
            total = total.saturating_add(i.value.expose().len());
            if total > MAX_CONFIG_FILE_BYTES {
                return Err(ValidationError::new("edit.items", "too long in total"));
            }
            Ok(())
        })
    }
}

fn timeout(value: u32) -> ValidationResult {
    if value > MAX_GRACEFUL_TIMEOUT_SECS {
        return Err(ValidationError::new("graceful_timeout_secs", "too long"));
    }
    Ok(())
}

impl Validate for CommandKind {
    fn validate(&self) -> ValidationResult {
        match self {
            Self::ServerInstall {
                game_id,
                branch,
                manual,
                ..
            } => {
                limits::name("game_id", game_id)?;
                limits::opt_name("branch", branch.as_ref())?;
                manual.as_deref().map_or(Ok(()), Validate::validate)
            }
            Self::ServerUpdate { branch, manual, .. } => {
                limits::opt_name("branch", branch.as_ref())?;
                manual.as_deref().map_or(Ok(()), Validate::validate)
            }
            Self::ServerStop {
                graceful_timeout_secs,
                ..
            }
            | Self::ServerRestart {
                graceful_timeout_secs,
                ..
            } => timeout(*graceful_timeout_secs),
            Self::ServerUninstall { .. }
            | Self::ServerStart { .. }
            | Self::ServerKill { .. }
            | Self::BackupCreate { .. }
            | Self::BackupRestore { .. }
            | Self::BackupDelete { .. }
            | Self::InventoryRefresh
            | Self::PortStatus { .. }
            | Self::ServerRollback { .. }
            | Self::Cancel { .. } => Ok(()),
            Self::ConfigApply { scope, files, .. } => {
                if let ConfigScope::Resource { resource } = scope {
                    limits::name("resource", resource)?;
                }
                limits::count("files", files.len(), MAX_CONFIG_FILES)?;
                files.iter().try_for_each(|f| {
                    limits::path("files.path", &f.path)?;
                    limits::max_len("files.content", f.content.expose(), MAX_CONFIG_FILE_BYTES)?;
                    f.edit.as_ref().map_or(Ok(()), Validate::validate)
                })
            }
            Self::ConsoleInput { line, .. } => {
                let line = line.expose();
                limits::max_len("line", line, MAX_CONSOLE_LINE_BYTES)?;
                if line.contains(['\n', '\r']) {
                    return Err(ValidationError::new("line", "line break"));
                }
                Ok(())
            }
            Self::RconCommand { command, .. } => {
                limits::non_empty("command", command.expose(), MAX_CONSOLE_LINE_BYTES)
            }
            Self::FileList { path, .. } | Self::FileDelete { path, .. } => {
                limits::path("path", path)
            }
            Self::FileRead {
                path, max_bytes, ..
            } => {
                limits::path("path", path)?;
                if usize::try_from(*max_bytes).is_ok_and(|n| n <= MAX_FILE_CHUNK_BYTES) {
                    Ok(())
                } else {
                    Err(ValidationError::new("max_bytes", "too large"))
                }
            }
            Self::FileWrite {
                path, data_base64, ..
            } => {
                limits::path("path", path)?;
                limits::max_len("data_base64", data_base64, MAX_FILE_CHUNK_BYTES)
            }
            Self::LogFetch { tail_lines, .. } => {
                if *tail_lines > MAX_LOG_TAIL_LINES {
                    return Err(ValidationError::new("tail_lines", "too many"));
                }
                Ok(())
            }
            Self::WovenUpdate {
                manifest,
                artifact_url,
            } => {
                limits::non_empty("manifest", manifest, MAX_MANIFEST_BYTES)?;
                limits::non_empty("artifact_url", artifact_url, MAX_URL_BYTES)?;
                if artifact_url.chars().any(char::is_control) {
                    return Err(ValidationError::new("artifact_url", "control character"));
                }
                Ok(())
            }
            Self::SteamGuardCode { code, .. } => limits::non_empty("code", code.expose(), 32),
            Self::DesiredStateSync { servers, .. } => {
                limits::count("servers", servers.len(), MAX_LIST_ITEMS)
            }
            Self::LaunchValuesSet { values, .. } => validate_launch_values(values),
        }
    }
}
