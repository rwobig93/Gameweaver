//! Definition model: resources, config items, launch steps, runtime specs and profile overlays.
//!
//! A [`Definition`] is the full game default layer, written by users who may manage games. A
//! [`ProfileOverlay`] is a shared or per-server profile layer that stores differences only.
//! Patches that choose what runs on the host, where files go or what a backup holds need an
//! admin; [`crate::admin`] names them.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::placeholders::{Placeholder, Template};
use crate::values::ValueSpec;
use crate::variables::Variable;

/// Schema version of definitions, and the lowest one of overlays.
pub const SCHEMA_VERSION: u16 = 1;
/// Highest schema version of overlays. Version 2 added patches for launch steps, resource
/// paths, stop, readiness checks, query and backup.
pub const OVERLAY_SCHEMA_VERSION: u16 = 2;

/// Target operating system of a path or launch step.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Os {
    /// Windows hosts.
    Windows,
    /// Linux hosts.
    Linux,
}

impl Os {
    /// Every system.
    pub const ALL: [Self; 2] = [Self::Windows, Self::Linux];

    /// `Windows` or `Linux`, for messages.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Windows => "Windows",
            Self::Linux => "Linux",
        }
    }

    /// The operating system this binary was built for (non-Windows targets map to Linux).
    pub const fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else {
            Self::Linux
        }
    }
}

/// A complete game definition: the game default layer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Definition {
    /// Schema version; must equal [`SCHEMA_VERSION`].
    pub schema_version: u16,
    /// Files and directories the definition manages or refers to.
    #[serde(default)]
    pub resources: Vec<Resource>,
    /// Processes started for the server, in ascending priority order.
    #[serde(default)]
    pub launch: Vec<LaunchStep>,
    /// How a running server is stopped.
    #[serde(default)]
    pub stop: StopSpec,
    /// How a started server is detected as ready.
    #[serde(default)]
    pub readiness: ReadinessSpec,
    /// Status query protocol, if the game supports one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<QuerySpec>,
    /// Ports the server needs.
    #[serde(default)]
    pub ports: PortSpec,
    /// What the host must provide before the server can be installed or started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires: Option<Requirements>,
    /// How the game loads mods; absent when it does not support them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mods: Option<ModSpec>,
    /// What backups include and how the game is quiesced for them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<crate::backup::BackupSpec>,
    /// Which folder of an archive of a manual game holds the server files; without it the
    /// whole archive is installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_folder: Option<ArchiveFolder>,
    /// Folder inside the install dir that every launch step gets as the profile of its user, for
    /// games that keep saves or settings there: `%USERPROFILE%` with `AppData` on Windows,
    /// `$HOME` on Linux. Without it a game on Windows has no profile variables and `$HOME` is
    /// the install dir.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_folder: Option<PerSystem>,
    /// Public Steam branch that servers are installed from, for games whose dedicated server is
    /// not on the default branch. The server names it with each install and update; a host never
    /// sees it in its definition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steam_branch: Option<PerSystem>,
    /// The game loads the Steam client library from the home folder of its user on Linux, so
    /// Woven keeps a copy there. Only for Steam games.
    #[serde(default, skip_serializing_if = "is_false")]
    pub steam_client: bool,
    /// What the game needs of the values of a server, by placeholder name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub values: BTreeMap<Placeholder, ValueSpec>,
    /// Values the user chooses, by name; templates use them as `{{gw.var.<name>}}`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub variables: BTreeMap<String, Variable>,
}

/// One text per operating system.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PerSystem {
    /// For Windows hosts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows: Option<String>,
    /// For Linux hosts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linux: Option<String>,
}

impl PerSystem {
    /// The text for hosts that run `os`.
    pub fn for_os(&self, os: Os) -> Option<&str> {
        match os {
            Os::Windows => self.windows.as_deref(),
            Os::Linux => self.linux.as_deref(),
        }
    }
}

/// A folder inside an archive per operating system. Its content goes into the install dir,
/// what lies outside of it is not installed. The part `*` stands for the only folder at its
/// place, for names that change with the version: `*/Linux`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ArchiveFolder {
    /// The folder on Windows hosts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows: Option<String>,
    /// The folder on Linux hosts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linux: Option<String>,
}

impl ArchiveFolder {
    /// The folder for hosts that run `os`.
    pub fn for_os(&self, os: Os) -> Option<&str> {
        match os {
            Os::Windows => self.windows.as_deref(),
            Os::Linux => self.linux.as_deref(),
        }
    }
}

/// Where and how a game loads mods.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModSpec {
    /// Key of the `mod_path_root` resource whose path is the mods directory.
    pub mod_dir: String,
    /// Steam app whose workshop items the game loads; workshop mods need it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workshop_app_id: Option<u32>,
    /// How each mod's files are placed in the mods directory.
    #[serde(default)]
    pub file_layout: ModFileLayout,
}

/// How each mod's files are placed in the mods directory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModFileLayout {
    /// Every mod gets its own folder (named after the workshop item or the file).
    #[default]
    Folder,
    /// Files go straight into the mods directory (plugin jars, flat archives).
    Flat,
}

/// Host prerequisites of a game. The definition only carries them; Woven checks them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Requirements {
    /// Lowest Java major version the game runs on (1 to 99); the operator installs Java.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub java_min_major: Option<u16>,
    /// Memory the host needs free for one server, in MB (1 to 16,777,216). The server checks
    /// it when a server is created; Woven does not enforce it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_ram_mb: Option<u32>,
    /// Disk space the host needs free for one server, in GB (1 to 1,048,576). The server
    /// checks it when a server is created; Woven does not enforce it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_disk_gb: Option<u32>,
}

impl Definition {
    /// An empty definition at the current schema version.
    pub fn empty() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            resources: Vec::new(),
            launch: Vec::new(),
            stop: StopSpec::default(),
            readiness: ReadinessSpec::default(),
            query: None,
            ports: PortSpec::default(),
            requires: None,
            mods: None,
            backup: None,
            archive_folder: None,
            profile_folder: None,
            steam_branch: None,
            steam_client: false,
            values: BTreeMap::new(),
            variables: BTreeMap::new(),
        }
    }

    /// Parses a definition from JSON, reporting the JSON path of the first error.
    ///
    /// The caller enforces the input size limit before calling. Parsing does not validate;
    /// call [`crate::validate::validate_definition`] next.
    pub fn from_json(json: &str) -> Result<Self, ParseError> {
        let def: Self = parse_json(json)?;
        check_schema_version(def.schema_version)?;
        Ok(def)
    }

    /// Finds a resource by key.
    pub fn resource(&self, key: &str) -> Option<&Resource> {
        self.resources.iter().find(|r| r.key == key)
    }
}

/// Resource role, kept from the original vocabulary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ResourceType {
    /// Root directory for mods.
    ModPathRoot,
    /// Root directory for config files.
    ConfigPathRoot,
    /// Root directory for log files.
    LogPathRoot,
    /// A single log file.
    LogFile,
    /// A config file rendered from config items.
    ConfigFile,
    /// A script file run by an interpreter.
    ScriptFile,
    /// An executable file.
    Executable,
    /// A save data file.
    SaveData,
    /// Root directory for save data.
    SavePathRoot,
    /// A path included in backups.
    BackupPath,
}

/// Content format of a resource.
///
/// The original `VisualBasic`, `Lua` and `Python` script types are dropped: no interpreter on
/// the allowlist runs them. `Shell` is added for `.sh` scripts run by the `bash` interpreter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ContentType {
    /// Plain text, edited by line or as a whole.
    Raw,
    /// INI file with sections and keys.
    Ini,
    /// JSON document edited by JSON Pointer.
    Json,
    /// XML document edited by element and attribute path.
    Xml,
    /// Not touched by config apply.
    Ignore,
    /// Windows batch script.
    Batch,
    /// PowerShell script.
    Powershell,
    /// POSIX shell script.
    Shell,
    /// Binary file.
    Binary,
    /// The file is deleted on config apply.
    Deleted,
}

impl ContentType {
    /// Whether config items can be rendered into this content type.
    pub const fn accepts_items(self) -> bool {
        matches!(self, Self::Raw | Self::Ini | Self::Json | Self::Xml)
    }

    /// Whether config apply writes or deletes the file.
    pub const fn writes_file(self) -> bool {
        matches!(
            self,
            Self::Raw | Self::Ini | Self::Json | Self::Xml | Self::Deleted
        )
    }
}

/// A file or directory inside the install dir.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Resource {
    /// Stable key that overlays use to patch this resource.
    pub key: String,
    /// Resource role.
    pub kind: ResourceType,
    /// Content format.
    pub content: ContentType,
    /// Relative path on Windows hosts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_windows: Option<String>,
    /// Relative path on Linux hosts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_linux: Option<String>,
    /// Merge items into the existing file (true) or overwrite it (false).
    #[serde(default = "default_true")]
    pub load_existing: bool,
    /// Applying a change to this resource needs a server restart to take effect.
    #[serde(default, skip_serializing_if = "is_false")]
    pub restart_required: bool,
    /// Config items rendered into the file.
    #[serde(default)]
    pub items: Vec<ConfigItem>,
}

impl Resource {
    /// The relative path for `os`, if the resource exists on that OS.
    pub fn path_for(&self, os: Os) -> Option<&str> {
        match os {
            Os::Windows => self.path_windows.as_deref(),
            Os::Linux => self.path_linux.as_deref(),
        }
    }

    /// Builds a resource from a file description and a key, without items.
    pub fn from_file(key: impl Into<String>, file: &ResourceFile) -> Self {
        Self {
            key: key.into(),
            kind: file.kind,
            content: file.content,
            path_windows: file.path_windows.clone(),
            path_linux: file.path_linux.clone(),
            load_existing: file.load_existing,
            restart_required: file.restart_required,
            items: Vec::new(),
        }
    }
}

/// The file part of a resource, used by overlays that define a new resource.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResourceFile {
    /// Resource role.
    pub kind: ResourceType,
    /// Content format.
    pub content: ContentType,
    /// Relative path on Windows hosts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_windows: Option<String>,
    /// Relative path on Linux hosts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_linux: Option<String>,
    /// Merge items into the existing file (true) or overwrite it (false).
    #[serde(default = "default_true")]
    pub load_existing: bool,
    /// Applying a change to this resource needs a server restart to take effect.
    #[serde(default, skip_serializing_if = "is_false")]
    pub restart_required: bool,
}

/// Identity of a config item inside a resource: `(path, category, key)`.
#[derive(
    Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
pub struct ItemId {
    /// Format-specific locator (XML path, JSON Pointer, raw line); empty for INI.
    pub path: String,
    /// INI section; empty for other formats.
    pub category: String,
    /// Key inside the section or path.
    pub key: String,
}

impl std::fmt::Display for ItemId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}[{}]{}", self.path, self.category, self.key)
    }
}

/// A structured setting rendered into a config file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfigItem {
    /// Format-specific locator (XML path, JSON Pointer, raw line).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
    /// INI section.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub category: String,
    /// Key inside the section or path.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key: String,
    /// Value template; placeholders are escaped for the resource format when rendered.
    pub value: Template,
    /// The key may repeat (INI duplicate keys); items with the same identity form one group.
    #[serde(default, skip_serializing_if = "is_false")]
    pub duplicate_key: bool,
    /// Display name in the UI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub friendly_name: Option<String>,
    /// Keep the item out of the file while a password or limit in its value is unset or empty.
    /// For INI and JSON files, and for `line:N` items of a raw file that is written whole.
    #[serde(default, skip_serializing_if = "is_false")]
    pub omit_when_empty: bool,
}

impl ConfigItem {
    /// The identity used for layering.
    pub fn id(&self) -> ItemId {
        ItemId {
            path: self.path.clone(),
            category: self.category.clone(),
            key: self.key.clone(),
        }
    }
}

/// Interpreter allowlist. Woven resolves each to an absolute path; nothing else runs scripts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Interpreter {
    /// `java -jar <executable>`; JVM options come from `interpreter_args`.
    Java,
    /// `dotnet exec <executable>`; the options that pick a runtime version come from
    /// `interpreter_args`.
    Dotnet,
    /// `powershell`/`pwsh -NoProfile -NonInteractive -File <executable>`.
    Powershell,
    /// `bash --noprofile --norc -- <executable>` (Linux only).
    Bash,
    /// Windows batch file (Windows only). The batch file itself is the program, so the
    /// spawner's batch argument escaping applies; `cmd /c` is never built by hand.
    Cmd,
}

impl Interpreter {
    /// File extensions (lower case, without the dot) this interpreter accepts.
    pub const fn script_extensions(self) -> &'static [&'static str] {
        match self {
            Self::Java => &["jar"],
            Self::Dotnet => &["dll"],
            Self::Powershell => &["ps1"],
            Self::Bash => &["sh"],
            Self::Cmd => &["bat", "cmd"],
        }
    }

    /// The only OS this interpreter runs on, if restricted.
    pub const fn only_os(self) -> Option<Os> {
        match self {
            Self::Java | Self::Dotnet | Self::Powershell => None,
            Self::Bash => Some(Os::Linux),
            Self::Cmd => Some(Os::Windows),
        }
    }
}

/// One process started for the server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LaunchStep {
    /// Stable key that overlays use to toggle options and set extra args.
    pub key: String,
    /// Restrict the step to one OS; `None` runs on both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<Os>,
    /// Relative path inside the install dir: the program, or what its interpreter runs.
    pub executable: String,
    /// Relative path inside the install dir of the folder the process starts in; the install dir
    /// itself when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    /// Allowlisted interpreter that runs `executable`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interpreter: Option<Interpreter>,
    /// Interpreter options before the script (`java` and `dotnet` only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub interpreter_args: Vec<Template>,
    /// Arguments; each renders to exactly one argv element.
    #[serde(default)]
    pub args: Vec<Template>,
    /// Lower priorities start first; equal priorities keep declaration order.
    #[serde(default)]
    pub priority: u16,
    /// Extra environment variables for the process.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, Template>,
    /// Allowlisted optional arguments that profiles may toggle.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<LaunchOption>,
    /// Free-form extra arguments; setting any requires an admin.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_args: Vec<Template>,
    /// The step whose process is the game: the server counts as running while it runs, and
    /// readiness, stop, RCON and the query probe apply to it. At most one applicable step per
    /// OS may set it; without one the last step in start order is the primary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary: Option<bool>,
    /// How this step is asked to stop; `signal` to its process group when absent. Only for a step
    /// that is not the primary one, which `stop` of the definition is for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<StepStop>,
    /// The step is no part of the running server: it makes a file the game needs and ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_start: Option<FirstStart>,
}

/// When a step runs that prepares a server for its first start.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FirstStart {
    /// Relative path inside the install dir of the file the step makes. A start runs the step
    /// while the file is missing, and the game only starts once it is there.
    pub creates: String,
    /// Files that make the step unnecessary, such as `saves/*.zip` for a game that loads its
    /// newest save: a relative folder inside the install dir and a pattern for the names in it,
    /// where `*` is any text and `?` one character. Links and folders do not count, and neither
    /// does a file that the step left unfinished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unless: Option<String>,
    /// Seconds the step may take, up to [`FirstStart::MAX_TIMEOUT_SECS`].
    #[serde(default = "FirstStart::default_timeout_secs")]
    pub timeout_secs: u32,
}

impl FirstStart {
    /// The most `timeout_secs` may be.
    pub const MAX_TIMEOUT_SECS: u32 = 1800;

    const fn default_timeout_secs() -> u32 {
        300
    }

    /// The folder and the pattern of `unless`. Without a folder, the folder is empty.
    pub fn unless_parts(&self) -> Option<(&str, &str)> {
        let unless = self.unless.as_deref()?;
        Some(unless.rsplit_once('/').unwrap_or(("", unless)))
    }
}

/// An optional group of arguments declared by the definition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LaunchOption {
    /// Stable key that overlays use to toggle the option.
    pub key: String,
    /// Arguments appended after the step args when enabled.
    pub args: Vec<Template>,
    /// Whether the option is on.
    #[serde(default)]
    pub enabled: bool,
    /// Display name in the UI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub friendly_name: Option<String>,
    /// Leave the arguments out while a password, a limit or an optional variable in them is unset
    /// or empty.
    #[serde(default, skip_serializing_if = "is_false")]
    pub omit_when_empty: bool,
}

/// How a server is asked to stop before it is killed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StopMethod {
    /// `signal` to the process group (Linux) or `CTRL_BREAK_EVENT` (Windows).
    #[default]
    Signal,
    /// Write `command` to the server's stdin.
    Stdin,
    /// Send `command` over RCON.
    Rcon,
}

/// The signal that asks a process on Linux to stop.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StopSignal {
    /// SIGTERM.
    #[default]
    Sigterm,
    /// SIGINT, which a program gets for Ctrl+C.
    Sigint,
}

impl StopSignal {
    #[allow(
        clippy::trivially_copy_pass_by_ref,
        reason = "serde passes a reference"
    )]
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Graceful stop specification.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StopSpec {
    /// Stop method.
    #[serde(default)]
    pub method: StopMethod,
    /// Single-line command for `stdin` and `rcon`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Commands sent in order before `command`, over the same way.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub before: Vec<String>,
    /// Seconds between the last of `before` and `command`. They count toward
    /// `graceful_timeout_secs`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub wait_secs: u32,
    /// The signal of the methods `signal` and `rcon` on Linux.
    #[serde(default, skip_serializing_if = "StopSignal::is_default")]
    pub signal: StopSignal,
    /// Seconds to wait before killing the process tree.
    #[serde(default = "default_graceful_timeout")]
    pub graceful_timeout_secs: u32,
}

impl Default for StopSpec {
    fn default() -> Self {
        Self {
            method: StopMethod::Signal,
            command: None,
            before: Vec::new(),
            wait_secs: 0,
            signal: StopSignal::Sigterm,
            graceful_timeout_secs: default_graceful_timeout(),
        }
    }
}

/// Most commands before the command that stops a process.
pub const MAX_STOP_BEFORE: usize = 4;
/// Longest wait between the commands and the one that stops a process, in seconds.
pub const MAX_STOP_WAIT_SECS: u32 = 300;

/// How a step that is not the primary one is asked to stop. It gets the graceful timeout of the
/// server.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StepStop {
    /// `signal` or `stdin`. RCON belongs to the primary step.
    #[serde(default)]
    pub method: StopMethod,
    /// Single-line command for `stdin`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Commands sent in order before `command`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub before: Vec<String>,
    /// Seconds between the last of `before` and `command`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub wait_secs: u32,
    /// The signal of the method `signal` on Linux.
    #[serde(default, skip_serializing_if = "StopSignal::is_default")]
    pub signal: StopSignal,
}

impl StepStop {
    /// The same as the stop of a server, for the checks and the launch.
    pub fn with_timeout(&self, graceful_timeout_secs: u32) -> StopSpec {
        let Self {
            method,
            command,
            before,
            wait_secs,
            signal,
        } = self.clone();
        StopSpec {
            method,
            command,
            before,
            wait_secs,
            signal,
            graceful_timeout_secs,
        }
    }
}

/// One readiness signal; any passing signal marks the server ready.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReadinessCheck {
    /// The port for `role` is listening.
    Port {
        /// Port role from the port spec.
        role: PortRole,
    },
    /// The query probe succeeds.
    Query,
    /// A console line matches `pattern` (Rust `regex` syntax).
    LogRegex {
        /// Regular expression.
        pattern: String,
    },
}

/// Readiness specification.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadinessSpec {
    /// Signals checked after start; empty means ready once the process runs.
    #[serde(default)]
    pub checks: Vec<ReadinessCheck>,
    /// Seconds after start without readiness before the server is reported stalled.
    #[serde(default = "default_stall_timeout")]
    pub stall_timeout_secs: u32,
}

impl Default for ReadinessSpec {
    fn default() -> Self {
        Self {
            checks: Vec::new(),
            stall_timeout_secs: default_stall_timeout(),
        }
    }
}

/// Status query protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QueryProtocol {
    /// Valve A2S over UDP.
    A2s,
    /// Minecraft Server List Ping over TCP.
    Minecraft,
    /// No query support.
    None,
}

/// Query specification.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuerySpec {
    /// Query protocol.
    pub protocol: QueryProtocol,
    /// Port role the query targets.
    pub port_role: PortRole,
}

/// Role of a server port.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum PortRole {
    /// Main game port.
    Game,
    /// Peer or secondary game port.
    Peer,
    /// Query port.
    Query,
    /// RCON port.
    Rcon,
}

impl PortRole {
    /// The placeholder that renders this port.
    pub const fn placeholder(self) -> Placeholder {
        match self {
            Self::Game => Placeholder::GamePort,
            Self::Peer => Placeholder::PeerPort,
            Self::Query => Placeholder::QueryPort,
            Self::Rcon => Placeholder::RconPort,
        }
    }
}

/// Transport protocol of a port.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PortProtocol {
    /// TCP only.
    Tcp,
    /// UDP only.
    Udp,
    /// TCP and UDP on the same number.
    Both,
}

/// A port fixed relative to another role, such as query = game + 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PortOffset {
    /// Base role.
    pub role: PortRole,
    /// Offset added to the base port (1 to 1000).
    pub offset: u16,
}

/// One port the server needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PortRequirement {
    /// Port role.
    pub role: PortRole,
    /// Transport protocol.
    pub protocol: PortProtocol,
    /// Fixed offset from another role instead of free allocation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset_from: Option<PortOffset>,
}

/// Ports the server needs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PortSpec {
    /// One entry per role.
    #[serde(default)]
    pub ports: Vec<PortRequirement>,
}

impl PortSpec {
    /// The requirement for `role`, if declared.
    pub fn get(&self, role: PortRole) -> Option<&PortRequirement> {
        self.ports.iter().find(|p| p.role == role)
    }
}

/// A shared or per-server profile layer applied on top of a [`Definition`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProfileOverlay {
    /// Schema version, [`SCHEMA_VERSION`] to [`OVERLAY_SCHEMA_VERSION`]; at least
    /// [`ProfileOverlay::required_version`].
    pub schema_version: u16,
    /// Resource patches, applied in order.
    #[serde(default)]
    pub resources: Vec<ResourcePatch>,
    /// Launch step patches.
    #[serde(default)]
    pub launch: Vec<LaunchPatch>,
    /// Readiness patch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readiness: Option<ReadinessPatch>,
    /// Changes how the server is stopped (the method and its command require an admin).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<StopPatch>,
    /// Replaces the query spec; protocol `none` switches the query off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<QuerySpec>,
    /// Replaces the backup spec (requires an admin); an empty one means the default content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<crate::backup::BackupSpec>,
    /// Chosen values of the variables the definition declares.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub variables: BTreeMap<String, String>,
}

impl Default for ProfileOverlay {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            resources: Vec::new(),
            launch: Vec::new(),
            readiness: None,
            stop: None,
            query: None,
            backup: None,
            variables: BTreeMap::new(),
        }
    }
}

impl ProfileOverlay {
    /// Parses an overlay from JSON, reporting the JSON path of the first error.
    pub fn from_json(json: &str) -> Result<Self, ParseError> {
        let overlay: Self = parse_json(json)?;
        if !(SCHEMA_VERSION..=OVERLAY_SCHEMA_VERSION).contains(&overlay.schema_version) {
            return Err(ParseError::OverlaySchemaVersion {
                found: overlay.schema_version,
            });
        }
        Ok(overlay)
    }

    /// The lowest schema version that can express this overlay.
    pub fn required_version(&self) -> u16 {
        let newer = self.stop.is_some()
            || self.query.is_some()
            || self.backup.is_some()
            || !self.variables.is_empty()
            || self.readiness.as_ref().is_some_and(|r| r.checks.is_some())
            || self
                .resources
                .iter()
                .any(|r| r.path_windows.is_some() || r.path_linux.is_some())
            || self.launch.iter().any(LaunchPatch::changes_process);
        if newer {
            OVERLAY_SCHEMA_VERSION
        } else {
            SCHEMA_VERSION
        }
    }

    /// The overlay marked with the lowest schema version that can express it, so an overlay
    /// without newer patches stays readable for older releases.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.schema_version = self.required_version();
        self
    }

    /// Whether the overlay changes nothing.
    pub fn is_empty(&self) -> bool {
        let Self {
            schema_version: _,
            resources,
            launch,
            readiness,
            stop,
            query,
            backup,
            variables,
        } = self;
        resources.is_empty()
            && launch.is_empty()
            && readiness.is_none()
            && stop.is_none()
            && query.is_none()
            && backup.is_none()
            && variables.is_empty()
    }
}

/// Changes to one resource in an overlay.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResourcePatch {
    /// Key of the inherited resource, or of the new resource for `define`.
    pub key: String,
    /// Delete marker: removes the inherited resource.
    #[serde(default, skip_serializing_if = "is_false")]
    pub remove: bool,
    /// Defines a new resource (requires an admin).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub define: Option<ResourceFile>,
    /// Replaces the path on Windows hosts (requires an admin). Files are not moved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_windows: Option<String>,
    /// Replaces the path on Linux hosts (requires an admin). Files are not moved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_linux: Option<String>,
    /// Item patches, applied in order.
    #[serde(default)]
    pub items: Vec<ItemPatch>,
}

/// A change to one config item (or one duplicate-key group).
///
/// Patches with the same identity in one resource patch replace the whole inherited group.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ItemPatch {
    /// Format-specific locator.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
    /// INI section.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub category: String,
    /// Key inside the section or path.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key: String,
    /// Delete marker: removes the inherited item group.
    #[serde(default, skip_serializing_if = "is_false")]
    pub remove: bool,
    /// New value; required unless `remove` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Template>,
    /// The key may repeat.
    #[serde(default, skip_serializing_if = "is_false")]
    pub duplicate_key: bool,
    /// Display name; inherited when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub friendly_name: Option<String>,
}

impl ItemPatch {
    /// The identity of the targeted item group.
    pub fn id(&self) -> ItemId {
        ItemId {
            path: self.path.clone(),
            category: self.category.clone(),
            key: self.key.clone(),
        }
    }
}

/// Changes to one launch step in an overlay.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LaunchPatch {
    /// Key of the inherited launch step, or of the new step for `define`.
    pub step: String,
    /// Delete marker: removes the inherited step (requires an admin).
    #[serde(default, skip_serializing_if = "is_false")]
    pub remove: bool,
    /// Defines a step (requires an admin). An inherited step with the same key is replaced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub define: Option<Box<StepDefinition>>,
    /// Replaces the program with its interpreter and interpreter options (requires an admin).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<ProgramPatch>,
    /// Replaces the arguments (requires an admin).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<Template>>,
    /// Sets environment variables, or removes inherited ones with `null` (requires an admin).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, Option<Template>>,
    /// Option key to enabled state.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub options: BTreeMap<String, bool>,
    /// Replaces the free-form extra args; a non-empty list requires an admin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_args: Option<Vec<Template>>,
    /// Replaces the step's `primary` flag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary: Option<bool>,
    /// Replaces how the step is asked to stop (requires an admin).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<StepStop>,
}

impl LaunchPatch {
    /// Whether the patch changes the process itself: anything but options, extra arguments and
    /// the primary flag.
    pub fn changes_process(&self) -> bool {
        self.remove
            || self.define.is_some()
            || self.program.is_some()
            || self.args.is_some()
            || !self.env.is_empty()
            || self.stop.is_some()
    }
}

/// A launch step an overlay adds. Extra arguments and the primary flag are fields of the patch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StepDefinition {
    /// Restrict the step to one OS; `None` runs on both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<Os>,
    /// Relative path inside the install dir: the program, or what its interpreter runs.
    pub executable: String,
    /// Relative path inside the install dir of the folder the process starts in; the install dir
    /// itself when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    /// Allowlisted interpreter that runs `executable`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interpreter: Option<Interpreter>,
    /// Interpreter options before the script (`java` and `dotnet` only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub interpreter_args: Vec<Template>,
    /// Arguments; each renders to exactly one argv element.
    #[serde(default)]
    pub args: Vec<Template>,
    /// Lower priorities start first; equal priorities keep declaration order.
    #[serde(default)]
    pub priority: u16,
    /// Extra environment variables for the process.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, Template>,
    /// Allowlisted optional arguments that later layers may toggle.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<LaunchOption>,
    /// How this step is asked to stop, for a step that is not the primary one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<StepStop>,
    /// The step makes a file the game needs, before the first start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_start: Option<FirstStart>,
}

impl StepDefinition {
    /// The definition part of `step`.
    pub fn of(step: &LaunchStep) -> Self {
        let LaunchStep {
            key: _,
            os,
            executable,
            working_dir,
            interpreter,
            interpreter_args,
            args,
            priority,
            env,
            options,
            extra_args: _,
            primary: _,
            stop,
            first_start,
        } = step.clone();
        Self {
            os,
            executable,
            working_dir,
            interpreter,
            interpreter_args,
            args,
            priority,
            env,
            options,
            stop,
            first_start,
        }
    }

    /// The launch step this defines under `key`.
    pub fn to_step(&self, key: impl Into<String>) -> LaunchStep {
        let Self {
            os,
            executable,
            working_dir,
            interpreter,
            interpreter_args,
            args,
            priority,
            env,
            options,
            stop,
            first_start,
        } = self.clone();
        LaunchStep {
            key: key.into(),
            os,
            executable,
            working_dir,
            interpreter,
            interpreter_args,
            args,
            priority,
            env,
            options,
            extra_args: Vec::new(),
            primary: None,
            stop,
            first_start,
        }
    }
}

/// The program of a launch step. Its parts depend on each other, so a patch names them all.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProgramPatch {
    /// Relative path inside the install dir: the program, or what its interpreter runs.
    pub executable: String,
    /// Relative path inside the install dir of the folder the process starts in; the install dir
    /// itself when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    /// Allowlisted interpreter that runs `executable`; none when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interpreter: Option<Interpreter>,
    /// Interpreter options before the script (`java` and `dotnet` only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub interpreter_args: Vec<Template>,
}

/// Changes to the stop spec in an overlay.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StopPatch {
    /// Replaces the stop method together with its command and signal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<StopMethod>,
    /// Single-line command of the new `stdin` or `rcon` method.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Commands of the new method sent before `command`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub before: Vec<String>,
    /// Seconds between the last of `before` and `command`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub wait_secs: u32,
    /// Signal of the new `signal` or `rcon` method on Linux; SIGTERM when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<StopSignal>,
    /// Overrides the seconds to wait before killing the process tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graceful_timeout_secs: Option<u32>,
}

/// Changes to the readiness spec in an overlay.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadinessPatch {
    /// Overrides the stall timeout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stall_timeout_secs: Option<u32>,
    /// Replaces the readiness signals; an empty list means ready once the process runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<Vec<ReadinessCheck>>,
}

/// A JSON parse failure with the path of the offending value.
#[derive(Debug, thiserror::Error)]
pub enum ParseError {
    /// The JSON is malformed or does not match the schema.
    #[error("invalid definition at {path}: {message}")]
    Json {
        /// JSON path of the error (for example `resources[0].items[2].value`).
        path: String,
        /// Parser message.
        message: String,
    },
    /// The schema version is not supported.
    #[error("unsupported schema_version {found}; expected {SCHEMA_VERSION}")]
    SchemaVersion {
        /// Version found in the input.
        found: u16,
    },
    /// The schema version of an overlay is not supported.
    #[error(
        "unsupported schema_version {found}; expected {SCHEMA_VERSION} to {OVERLAY_SCHEMA_VERSION}"
    )]
    OverlaySchemaVersion {
        /// Version found in the input.
        found: u16,
    },
}

fn parse_json<T: DeserializeOwned>(json: &str) -> Result<T, ParseError> {
    let mut de = serde_json::Deserializer::from_str(json);
    let value: T = serde_path_to_error::deserialize(&mut de).map_err(|e| ParseError::Json {
        path: e.path().to_string(),
        message: e.inner().to_string(),
    })?;
    de.end().map_err(|e| ParseError::Json {
        path: ".".to_owned(),
        message: e.to_string(),
    })?;
    Ok(value)
}

fn check_schema_version(found: u16) -> Result<(), ParseError> {
    if found == SCHEMA_VERSION {
        Ok(())
    } else {
        Err(ParseError::SchemaVersion { found })
    }
}

const fn default_true() -> bool {
    true
}

const fn default_graceful_timeout() -> u32 {
    60
}

const fn default_stall_timeout() -> u32 {
    900
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if passes a reference"
)]
const fn is_false(value: &bool) -> bool {
    !*value
}

#[allow(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde passes a reference"
)]
fn is_zero(value: &u32) -> bool {
    *value == 0
}
