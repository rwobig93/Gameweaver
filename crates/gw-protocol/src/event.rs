//! Messages Woven sends about work and state: acknowledgments, progress, results, events,
//! heartbeats, and the server's `busy` and `receipt` answers.

use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

use crate::inventory::Inventory;
use crate::launch::PortState;
use crate::limits::{
    self, MAX_CONSOLE_BATCH, MAX_CONSOLE_LINE_BYTES, MAX_CRASH_TAIL_LINES, MAX_FILE_CHUNK_BYTES,
    MAX_LIST_ITEMS, MAX_RCON_REPLY_BYTES, MAX_RECEIPT_IDS, Validate, ValidationError,
    ValidationResult,
};
use crate::metrics::{HostMetrics, ServerMetrics};

/// Woven took a command and will work on it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ack {
    /// The command taken.
    pub command_id: Uuid,
}

/// How far a command got.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "woven/")]
pub struct Progress {
    /// The command reporting.
    #[ts(type = "string")]
    pub command_id: Uuid,
    /// Machine-readable phase (`downloading`, `validating`, `extracting`).
    pub phase: String,
    /// Completion of the phase, 0 to 100, when it can be measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub percent: Option<u8>,
    /// Human-readable detail.
    pub message: String,
}

/// How a command ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandResult {
    /// The command that ended.
    pub command_id: Uuid,
    /// How it ended.
    pub outcome: Outcome,
    /// Data the command produced, for commands that return some.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<ResultData>,
}

/// Final state of a command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Outcome {
    /// The command did what it was asked to.
    Succeeded,
    /// The command failed.
    Failed {
        /// Stable machine-readable error code.
        code: String,
        /// Human-readable detail.
        message: String,
    },
    /// The command was canceled or its lease expired before it finished.
    Canceled,
}

/// Data a finished command returns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResultData {
    /// Entries of a directory.
    FileList {
        /// The entries.
        entries: Vec<FileEntry>,
    },
    /// A chunk of a file.
    FileContent {
        /// Chunk, base64 encoded.
        data_base64: String,
        /// Whether the chunk reaches the end of the file.
        eof: bool,
    },
    /// Log lines.
    Logs {
        /// The lines, oldest first.
        lines: Vec<ConsoleLine>,
    },
    /// A backup that was written.
    Backup {
        /// Id the backup was created under.
        backup_id: Uuid,
        /// Archive size in bytes.
        size_bytes: u64,
        /// SHA-256 of the archive, lowercase hex.
        sha256: String,
        /// Regular files archived.
        #[serde(default)]
        files: u64,
        /// Entries left out (links, hard-linked or foreign files, missing includes), at most
        /// [`crate::backup::MAX_BACKUP_SKIPPED`].
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        skipped: Vec<crate::backup::BackupSkipped>,
        /// Every entry left out, also those beyond the list.
        #[serde(default)]
        skipped_total: u64,
        /// Save commands before the backup that did not reach the running game, at most
        /// [`crate::backup::MAX_BACKUP_UNSENT`].
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        unsent: Vec<crate::backup::BackupUnsent>,
    },
    /// The host holds the profile a start or restart brought. A start that kept another one,
    /// because the server was running, answers without data.
    ProfileHeld,
    /// Configuration files that were written or deleted.
    ConfigApplied {
        /// SHA-256 over the per-file results (path and digest, sorted by path), lowercase hex.
        config_hash: String,
        /// A changed file needs a server restart to take effect.
        restart_required: bool,
        /// One entry per file of the command.
        files: Vec<ConfigFileResult>,
    },
    /// A manually installed game server was installed or updated.
    ManualInstalled {
        /// The version now installed.
        build_version: String,
        /// SHA-256 of the installed artifact, lowercase hex.
        artifact_sha256: String,
        /// The previous files were kept for a rollback.
        previous_kept: bool,
        /// Files the game wrote during the first-run discovery, relative to the server
        /// directory; empty when discovery did not run.
        #[serde(default)]
        discovered_files: Vec<String>,
    },
    /// The ports Woven holds for a server and whether each is in use on the host.
    PortStatus {
        /// One entry per role and transport of the game definition that has a port.
        ports: Vec<PortState>,
    },
    /// The reply of a game server to an RCON command, cleaned of control characters.
    RconReply {
        /// The reply text; lines are separated by line feeds.
        text: String,
        /// The reply was longer than [`MAX_RCON_REPLY_BYTES`] and was cut.
        #[serde(default)]
        truncated: bool,
    },
    /// A Steam game server was installed, updated or validated through `SteamCMD`.
    SteamInstalled {
        /// The Steam build id now installed, from the app manifest.
        build_version: String,
        /// The Steam app id that was installed.
        app_id: u32,
        /// Links planted in the install directory that Woven removed before the run.
        #[serde(default)]
        removed_links: u32,
    },
    /// A mod was installed or updated.
    ModInstalled {
        /// The mod.
        mod_id: Uuid,
        /// The version now installed: the workshop item's update time (Unix seconds) or the
        /// version of the file.
        version: String,
        /// Files placed for the mod.
        files: u32,
    },
    /// The files of a mod were removed.
    ModUninstalled {
        /// The mod.
        mod_id: Uuid,
        /// Files removed.
        removed: u32,
        /// Recorded files and folders left in place because they are no longer what the
        /// install placed (a folder where a file was, or a folder the game wrote into).
        kept: u32,
    },
    /// Entries of a directory, for the file manager.
    DirListing {
        /// The entries, sorted by name.
        entries: Vec<crate::files::DirEntry>,
        /// The directory has more entries than one listing carries.
        #[serde(default)]
        truncated: bool,
        /// Entries left out because their names are not valid relative paths.
        #[serde(default)]
        skipped: u32,
    },
    /// The executable and configuration candidates of a server's directory.
    DiscoveryScan {
        /// The candidates, shallowest first.
        files: Vec<crate::discovery::DiscoveredFile>,
        /// The directory has more candidates than one report carries.
        #[serde(default)]
        truncated: bool,
        /// Files left out because they are links, have an untrusted owner or a name that is
        /// not a valid relative path.
        #[serde(default)]
        skipped: u32,
    },
    /// A file was sent to the server over its transfer.
    FileSent {
        /// Size in bytes.
        size_bytes: u64,
        /// Modification time in milliseconds since the Unix epoch.
        modified_at: i64,
    },
    /// A file was written from a transfer.
    FileWritten {
        /// Size in bytes.
        size_bytes: u64,
        /// Modification time after the write, in milliseconds since the Unix epoch.
        modified_at: i64,
    },
    /// The ownership policy was applied to a server's directory again.
    PermissionsRepaired {
        /// Entries that were fixed.
        fixed: u32,
        /// Entries that could not be fixed.
        failed: u32,
    },
}

/// What a config apply did to one file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigFileResult {
    /// Path relative to the server directory.
    pub path: String,
    /// Resource name, when the command named one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    /// SHA-256 of the file after the apply, lowercase hex; absent when it was deleted or
    /// did not exist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// Whether the apply changed the file on disk.
    pub changed: bool,
}

/// One directory entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    /// Entry name, without its directory.
    pub name: String,
    /// Whether the entry is a directory.
    pub is_dir: bool,
    /// Size in bytes; zero for directories.
    pub size_bytes: u64,
    /// Modification time in milliseconds since the Unix epoch.
    pub modified_at: i64,
}

/// Something that happened on the host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Event {
    /// A game server changed state.
    ServerState {
        /// The server.
        server_id: Uuid,
        /// Its new state.
        state: ServerRunState,
        /// Why, for crashes and failures.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        /// Exit code of the process, when it exited.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        /// SHA-256 of the configuration last applied on the host, lowercase hex, when known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        config_hash: Option<String>,
        /// The last console lines before a crash, oldest first; at most
        /// [`MAX_CRASH_TAIL_LINES`].
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        console_tail: Vec<ConsoleLine>,
        /// Keys of the launch steps that are down while the primary step runs, in start
        /// order; at most [`crate::launch::MAX_LAUNCH_STEPS`]. Empty when every step runs,
        /// the server has one step or the sender predates launch steps. `detail` says the
        /// same as text (`degraded: <keys>`).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        degraded_steps: Vec<String>,
    },
    /// New console output of a game server.
    ConsoleLines {
        /// The server.
        server_id: Uuid,
        /// Sequence number of the first line; later lines follow consecutively.
        from_seq: u64,
        /// The lines, oldest first.
        lines: Vec<ConsoleLine>,
        /// The launch step whose output this is, for a step other than the primary; absent
        /// for the primary step. Each step has its own sequence numbers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step: Option<String>,
    },
    /// Resource use of the host.
    HostMetrics(HostMetrics),
    /// Resource use of one game server.
    ServerMetrics(ServerMetrics),
    /// Hardware and installed servers of the host.
    Inventory(Inventory),
    /// A line of Woven's own log.
    Log {
        /// Severity.
        level: LogLevel,
        /// The message.
        message: String,
        /// The server it concerns, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        server_id: Option<Uuid>,
    },
    /// A mark in a server's console stream: the launch whose sequence numbers the following
    /// `console_lines` of the server use (they start at 1 for every launch), sent before the
    /// first lines after a launch change or a Woven start, and lines of that launch that were
    /// lost on the host.
    ConsoleMark {
        /// The server.
        server_id: Uuid,
        /// The launch the following lines belong to.
        launch_id: Uuid,
        /// Lines of the launch that were lost, when any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lost: Option<SeqRange>,
        /// The launch step the mark is for, as in `console_lines`; absent for the primary.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step: Option<String>,
    },
}

/// An inclusive range of console sequence numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeqRange {
    /// First sequence number.
    pub from_seq: u64,
    /// Last sequence number, not below `from_seq`.
    pub to_seq: u64,
}

/// Lifecycle state of a game server on its host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "woven/")]
pub enum ServerRunState {
    /// Nothing is installed.
    NotInstalled,
    /// The game is being installed.
    Installing,
    /// Installed and not running.
    Stopped,
    /// The process is starting and not ready yet.
    Starting,
    /// The process is running.
    Running,
    /// The process is shutting down.
    Stopping,
    /// The game files are being updated.
    Updating,
    /// The process exited unexpectedly.
    Crashed,
    /// An operation failed and the server needs attention.
    Failed,
}

/// Severity of a log line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    /// Detailed diagnostics.
    Debug,
    /// Normal operation.
    Info,
    /// Something unexpected that was handled.
    Warn,
    /// Something failed.
    Error,
}

/// One line of console or log output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "woven/")]
pub struct ConsoleLine {
    /// Capture time in milliseconds since the Unix epoch.
    #[ts(type = "number")]
    pub at: i64,
    /// Which stream the line came from.
    pub stream: ConsoleStream,
    /// The text, without its line ending.
    pub text: String,
}

/// Origin of a console line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "woven/")]
pub enum ConsoleStream {
    /// Standard output of the game process.
    Stdout,
    /// Standard error of the game process.
    Stderr,
    /// Input an operator sent to the console.
    Input,
}

/// Woven lists the commands it is executing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Heartbeat {
    /// Commands in progress; the server extends their leases.
    #[serde(default)]
    pub running: Vec<Uuid>,
}

/// The server cannot take ingest messages right now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Busy {
    /// Why.
    pub reason: BusyReason,
    /// Seconds Woven waits before resending from its outbox.
    pub retry_after_secs: u32,
}

/// Why the server is busy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BusyReason {
    /// The server is in maintenance mode.
    Maintenance,
    /// The server restored its database and is not ready yet.
    DbRestored,
}

/// The server has handled these Woven frames: what they carried is stored, or they were
/// ignored on purpose (a duplicate, a late answer, an answer for another host's command).
/// Woven deletes the outbox rows behind them and stops sending them again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    /// Envelope ids of the handled frames, as Woven sent them on this session.
    pub ids: Vec<Uuid>,
}

impl Validate for Ack {
    fn validate(&self) -> ValidationResult {
        Ok(())
    }
}

impl Validate for Progress {
    fn validate(&self) -> ValidationResult {
        limits::name("phase", &self.phase)?;
        if self.percent.is_some_and(|p| p > 100) {
            return Err(ValidationError::new("percent", "above 100"));
        }
        limits::message("message", &self.message)
    }
}

impl Validate for CommandResult {
    fn validate(&self) -> ValidationResult {
        if let Outcome::Failed { code, message } = &self.outcome {
            limits::name("code", code)?;
            limits::message("message", message)?;
        }
        self.data.as_ref().map_or(Ok(()), Validate::validate)
    }
}

impl Validate for ResultData {
    fn validate(&self) -> ValidationResult {
        match self {
            Self::FileList { entries } => {
                limits::count("entries", entries.len(), MAX_LIST_ITEMS)?;
                entries
                    .iter()
                    .try_for_each(|e| limits::name("entries.name", &e.name))
            }
            Self::FileContent { data_base64, .. } => {
                limits::max_len("data_base64", data_base64, MAX_FILE_CHUNK_BYTES)
            }
            Self::Logs { lines } => validate_lines(lines),
            Self::Backup {
                sha256,
                skipped,
                unsent,
                ..
            } => {
                hex_digest("sha256", sha256)?;
                limits::count("skipped", skipped.len(), crate::backup::MAX_BACKUP_SKIPPED)?;
                skipped.iter().try_for_each(Validate::validate)?;
                limits::count("unsent", unsent.len(), crate::backup::MAX_BACKUP_UNSENT)?;
                unsent.iter().try_for_each(Validate::validate)
            }
            Self::ConfigApplied {
                config_hash, files, ..
            } => {
                hex_digest("config_hash", config_hash)?;
                limits::count("files", files.len(), MAX_LIST_ITEMS)?;
                files.iter().try_for_each(|f| {
                    limits::path("files.path", &f.path)?;
                    f.sha256
                        .as_deref()
                        .map_or(Ok(()), |d| hex_digest("files.sha256", d))
                })
            }
            Self::ManualInstalled {
                build_version,
                artifact_sha256,
                discovered_files,
                ..
            } => {
                limits::name("build_version", build_version)?;
                hex_digest("artifact_sha256", artifact_sha256)?;
                limits::count("discovered_files", discovered_files.len(), MAX_LIST_ITEMS)?;
                discovered_files
                    .iter()
                    .try_for_each(|f| limits::path("discovered_files", f))
            }
            Self::PortStatus { ports } => {
                limits::count("ports", ports.len(), MAX_LIST_ITEMS)?;
                ports.iter().try_for_each(Validate::validate)
            }
            Self::RconReply { text, .. } => limits::max_len("text", text, MAX_RCON_REPLY_BYTES),
            Self::SteamInstalled { build_version, .. } => {
                limits::name("build_version", build_version)
            }
            Self::ModInstalled { version, .. } => limits::name("version", version),
            Self::ProfileHeld | Self::ModUninstalled { .. } | Self::PermissionsRepaired { .. } => {
                Ok(())
            }
            Self::DirListing { entries, .. } => crate::files::validate_entries(entries),
            Self::DiscoveryScan { files, .. } => {
                limits::count("files", files.len(), crate::discovery::MAX_DISCOVERED_FILES)?;
                files
                    .iter()
                    .try_for_each(crate::discovery::DiscoveredFile::validate)
            }
            Self::FileSent { size_bytes, .. } | Self::FileWritten { size_bytes, .. } => {
                crate::files::validate_size("size_bytes", *size_bytes)
            }
        }
    }
}

fn hex_digest(field: &'static str, value: &str) -> ValidationResult {
    if value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(ValidationError::new(field, "not a SHA-256 hex digest"))
    }
}

fn validate_step(step: Option<&str>) -> ValidationResult {
    crate::launch::validate_step("step", step)
}

fn validate_lines(lines: &[ConsoleLine]) -> ValidationResult {
    limits::count("lines", lines.len(), MAX_CONSOLE_BATCH)?;
    lines
        .iter()
        .try_for_each(|l| limits::max_len("lines.text", &l.text, MAX_CONSOLE_LINE_BYTES))
}

impl Validate for Event {
    fn validate(&self) -> ValidationResult {
        match self {
            Self::ServerState {
                detail,
                config_hash,
                console_tail,
                degraded_steps,
                ..
            } => {
                detail
                    .as_deref()
                    .map_or(Ok(()), |d| limits::message("detail", d))?;
                config_hash
                    .as_deref()
                    .map_or(Ok(()), |h| hex_digest("config_hash", h))?;
                limits::count("console_tail", console_tail.len(), MAX_CRASH_TAIL_LINES)?;
                limits::count(
                    "degraded_steps",
                    degraded_steps.len(),
                    crate::launch::MAX_LAUNCH_STEPS,
                )?;
                for key in degraded_steps {
                    crate::launch::validate_step("degraded_steps", Some(key))?;
                }
                validate_lines(console_tail)
            }
            Self::ConsoleLines { lines, step, .. } => {
                validate_step(step.as_deref())?;
                validate_lines(lines)
            }
            Self::HostMetrics(m) => m.validate(),
            Self::ServerMetrics(m) => m.validate(),
            Self::Inventory(m) => m.validate(),
            Self::Log { message, .. } => limits::message("message", message),
            Self::ConsoleMark { lost, step, .. } => {
                validate_step(step.as_deref())?;
                match lost {
                    Some(range) if range.from_seq == 0 || range.to_seq < range.from_seq => {
                        Err(ValidationError::new("lost", "not a sequence range"))
                    }
                    _ => Ok(()),
                }
            }
        }
    }
}

impl Validate for Heartbeat {
    fn validate(&self) -> ValidationResult {
        limits::count("running", self.running.len(), MAX_LIST_ITEMS)
    }
}

impl Validate for Busy {
    fn validate(&self) -> ValidationResult {
        Ok(())
    }
}

impl Validate for Receipt {
    fn validate(&self) -> ValidationResult {
        if self.ids.is_empty() {
            return Err(ValidationError::new("ids", "empty"));
        }
        limits::count("ids", self.ids.len(), MAX_RECEIPT_IDS)
    }
}
