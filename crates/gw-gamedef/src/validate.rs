//! Validation of definitions and overlays.
//!
//! The server validates on every write and Woven re-validates every resolved definition it
//! receives before use, so a compromised or buggy panel cannot point a launch at a binary
//! outside the install dir, write outside it, or smuggle arguments through placeholders.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::formats;
use crate::launch::primary_step;
use crate::model::{
    ContentType, Definition, FirstStart, Interpreter, ItemPatch, LaunchPatch, LaunchStep,
    MAX_STOP_BEFORE, MAX_STOP_WAIT_SECS, OVERLAY_SCHEMA_VERSION, Os, PortRole, ProfileOverlay,
    QueryProtocol, ReadinessCheck, Resource, ResourceFile, ResourcePatch, ResourceType,
    SCHEMA_VERSION, StepDefinition, StepStop, StopMethod, StopPatch, StopSignal, StopSpec,
};
use crate::placeholders::{Escape, Placeholder, Segment, Template};
use crate::values::{
    MAX_HELP_BYTES, MAX_RULE_CHARS, MAX_RULE_LENGTH, MIN_PASSWORD_LIMIT, TextRule, ValueSpec,
    is_page_address,
};
use crate::variables::{MAX_CHOICES, MAX_VARIABLES, is_name, is_value};

pub use crate::admin::AdminReason;
pub use gw_common::paths::{MAX_PATH_BYTES, MAX_PATH_DEPTH};
/// Maximum resources per definition or overlay.
pub const MAX_RESOURCES: usize = 512;
/// Maximum config items per resource.
pub const MAX_ITEMS: usize = 4096;
/// Maximum launch steps.
pub const MAX_LAUNCH_STEPS: usize = 16;
/// Maximum launch steps that apply to one OS: each runs as its own process under its own
/// supervisor, unit or job.
pub const MAX_STEPS_PER_OS: usize = 4;
/// Maximum arguments per list (args, interpreter args, option args, extra args).
pub const MAX_ARGS: usize = 256;
/// Maximum options per launch step.
pub const MAX_OPTIONS: usize = 64;
/// Maximum environment variables per launch step.
pub const MAX_ENV: usize = 64;
/// Maximum readiness checks.
pub const MAX_READINESS_CHECKS: usize = 8;
/// Maximum length of keys and item locators in bytes.
pub const MAX_KEY_BYTES: usize = 256;
/// Maximum length of a stop command in bytes.
pub const MAX_COMMAND_BYTES: usize = 1024;
/// Maximum length of a readiness regex in bytes.
pub const MAX_REGEX_BYTES: usize = 512;
/// Largest compiled size of a readiness regex in bytes.
pub const MAX_REGEX_NFA_BYTES: usize = 1 << 20;
/// Largest Java major version a definition may require; guards against typos.
pub const MAX_JAVA_MAJOR: u16 = 99;
/// Largest `requires.min_ram_mb`.
pub const MAX_MIN_RAM_MB: u32 = 16_777_216;
/// Largest `requires.min_disk_gb`.
pub const MAX_MIN_DISK_GB: u32 = 1_048_576;

/// Environment variables a definition may not set: they inject code into the process or its
/// interpreter, or change how programs are found.
const DENIED_ENV: &[&str] = &[
    "LD_PRELOAD",
    "LD_AUDIT",
    "DYLD_INSERT_LIBRARIES",
    "BASH_ENV",
    "ENV",
    "SHELLOPTS",
    "PATH",
    "PATHEXT",
    "COMSPEC",
    "JAVA_TOOL_OPTIONS",
    "_JAVA_OPTIONS",
    "JDK_JAVA_OPTIONS",
    "NODE_OPTIONS",
    "PERL5OPT",
    "PYTHONSTARTUP",
    "PYTHONPATH",
    "PSMODULEPATH",
    "LD_DEBUG_OUTPUT",
    "LD_PROFILE_OUTPUT",
    "GCONV_PATH",
    "LOCPATH",
    "NLSPATH",
    "MALLOC_CONF",
    "PYTHONHOME",
    "RUBYOPT",
    "PERL5LIB",
    "CLASSPATH",
    "JAVA_OPTIONS",
    "IFS",
    "PS4",
    "SYSTEMROOT",
    "WINDIR",
    "PROMPT",
    "DOTNET_STARTUP_HOOKS",
    "DOTNET_ADDITIONAL_DEPS",
    "DOTNET_SHARED_STORE",
    "DOTNET_SERVICING",
    "DOTNET_GCNAME",
    "DOTNET_GCPATH",
    "COMPLUS_GCNAME",
    "COMPLUS_GCPATH",
];

/// Prefixes of environment variables a definition may not set, for the same reason:
/// `DOTNET_ROOT*` names the .NET installation, `CORECLR_*` and `COR_*` load a profiler.
const DENIED_ENV_PREFIXES: &[&str] = &[
    "GW_",
    "DYLD_",
    "BASH_FUNC_",
    "_JAVA_",
    "DOTNET_ROOT",
    "CORECLR_",
    "COR_",
];

/// Prefixes the .NET runtime and its host read settings from. Many are undocumented, so a
/// `dotnet` step may only set those in [`DOTNET_ALLOWED_ENV`].
const DOTNET_ENV_PREFIXES: &[&str] = &["DOTNET_", "COMPLUS_", "COREHOST_"];

/// .NET settings a `dotnet` step may set: memory, compilation, culture and version choice.
const DOTNET_ALLOWED_ENV: &[&str] = &[
    "DOTNET_GCSERVER",
    "DOTNET_GCCONCURRENT",
    "DOTNET_GCHEAPCOUNT",
    "DOTNET_GCHEAPHARDLIMIT",
    "DOTNET_GCHEAPHARDLIMITPERCENT",
    "DOTNET_GCCONSERVEMEMORY",
    "DOTNET_TIEREDCOMPILATION",
    "DOTNET_TIEREDPGO",
    "DOTNET_TC_QUICKJITFORLOOPS",
    "DOTNET_READYTORUN",
    "DOTNET_ROLL_FORWARD",
    "DOTNET_SYSTEM_GLOBALIZATION_INVARIANT",
    "DOTNET_SYSTEM_NET_DISABLEIPV6",
    "DOTNET_ENABLEDIAGNOSTICS",
    "DOTNET_NOLOGO",
    "DOTNET_CLI_TELEMETRY_OPTOUT",
];

/// Values of `--roll-forward`, the choice between installed .NET versions.
const DOTNET_ROLL_FORWARD: &[&str] = &[
    "LatestPatch",
    "Minor",
    "LatestMinor",
    "Major",
    "LatestMajor",
    "Disable",
];

/// Files next to `<name>.dll` that tell the .NET host what else to load.
const DOTNET_HOST_FILES: &[&str] = &[
    ".runtimeconfig.json",
    ".runtimeconfig.dev.json",
    ".deps.json",
];

/// JVM options allowed in `interpreter_args` as a whole: GC selection and plain switches.
const JVM_ALLOWED_FLAGS: &[&str] = &[
    "-server",
    "-ea",
    "-da",
    "--enable-preview",
    "-XX:+UseG1GC",
    "-XX:+UseZGC",
    "-XX:+ZGenerational",
    "-XX:-ZGenerational",
    "-XX:+UseShenandoahGC",
    "-XX:+UseParallelGC",
    "-XX:+UseSerialGC",
    "-XX:+ParallelRefProcEnabled",
    "-XX:+DisableExplicitGC",
    "-XX:+AlwaysPreTouch",
    "-XX:+UseStringDeduplication",
    "-XX:+PerfDisableSharedMem",
    "-XX:+UseNUMA",
    "-XX:+UseTransparentHugePages",
    "-XX:+UseLargePages",
    "-XX:+UseCompressedOops",
    "-XX:-UseCompressedOops",
    "-XX:+ExitOnOutOfMemoryError",
    "-XX:+CrashOnOutOfMemoryError",
];

/// JVM option prefixes allowed in `interpreter_args`; the rest of the option is the value.
/// Everything else is rejected: `-XX:Flags=`, `-XX:VMOptionsFile=`, the `-XX:+Unlock...`
/// switches, `-XX:OnError`, `-javaagent`, `@argfiles`, `-jar`, and `-D` properties that load
/// classes, libraries or policies.
const JVM_ALLOWED_PREFIXES: &[&str] = &[
    "-Xms",
    "-Xmx",
    "-Xmn",
    "-Xss",
    "-Xlog:",
    "-Xshare:",
    "-XX:MaxRAMPercentage=",
    "-XX:InitialRAMPercentage=",
    "-XX:MinRAMPercentage=",
    "-XX:MaxGCPauseMillis=",
    "-XX:G1HeapRegionSize=",
    "-XX:G1NewSizePercent=",
    "-XX:G1MaxNewSizePercent=",
    "-XX:G1ReservePercent=",
    "-XX:G1HeapWastePercent=",
    "-XX:G1MixedGCCountTarget=",
    "-XX:G1MixedGCLiveThresholdPercent=",
    "-XX:G1RSetUpdatingPauseTimePercent=",
    "-XX:InitiatingHeapOccupancyPercent=",
    "-XX:SurvivorRatio=",
    "-XX:MaxTenuringThreshold=",
    "-XX:ParallelGCThreads=",
    "-XX:ConcGCThreads=",
    "-XX:MetaspaceSize=",
    "-XX:MaxMetaspaceSize=",
    "-XX:ReservedCodeCacheSize=",
    "-XX:MaxDirectMemorySize=",
    "-XX:SoftMaxHeapSize=",
    "-Dfile.encoding=",
    "-Dstdout.encoding=",
    "-Dstderr.encoding=",
    "-Dsun.stdout.encoding=",
    "-Dsun.stderr.encoding=",
    "-Dsun.jnu.encoding=",
    "-Dlog4j2.formatMsgNoLookups=",
    "-Djava.awt.headless=",
    "-Djava.net.preferIPv4Stack=",
    "-Duser.language=",
    "-Duser.country=",
    "-Duser.timezone=",
    "-Dterminal.jline=",
    "-Dterminal.ansi=",
    "--add-opens=",
    "--add-exports=",
    "--add-modules=",
    "--enable-native-access=",
];

/// Extensions that need an explicit interpreter so the right argument rules apply.
const INTERPRETED_EXTENSIONS: &[&str] = &[
    "bat", "cmd", "ps1", "jar", "dll", "vbs", "js", "wsf", "py", "lua",
];

pub use gw_common::paths::PathError;

/// Validates a relative path inside a root and returns it normalized to `/` separators.
///
/// The rules are those of [`gw_common::paths::validate_relative`], shared with Woven's
/// confined file access and archive extraction.
pub fn validate_relative_path(path: &str) -> Result<String, PathError> {
    gw_common::paths::validate_relative(path)
}

/// Category of a validation issue.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueCode {
    /// Unsupported schema version.
    SchemaVersion,
    /// A path breaks the path rules.
    InvalidPath,
    /// A key is malformed or too long.
    InvalidKey,
    /// A key or identity appears twice.
    Duplicate,
    /// A template is unsafe for its context.
    Template,
    /// A count or length limit is exceeded.
    TooLarge,
    /// Launch or interpreter rules are broken.
    Launch,
    /// An environment variable is malformed or denied.
    Env,
    /// A value is out of range or inconsistent.
    InvalidValue,
    /// Two definitions of the same thing conflict.
    Conflict,
    /// More launch steps apply to one OS than Woven runs per server.
    #[serde(rename = "launch.too_many_steps")]
    TooManySteps,
    /// More than one launch step applying to one OS is marked primary.
    #[serde(rename = "launch.multiple_primary")]
    MultiplePrimary,
}

/// One validation problem with its location in the document.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Issue {
    /// Location, for example `resources[2].items[0].value`.
    pub location: String,
    /// Category.
    pub code: IssueCode,
    /// Human-readable description.
    pub message: String,
}

impl fmt::Display for Issue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.location, self.message)
    }
}

/// Every issue found in a document.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{} validation issue(s); first: {}", .issues.len(), .issues.first().map_or_else(String::new, ToString::to_string))]
pub struct ValidationErrors {
    /// All issues, in document order.
    pub issues: Vec<Issue>,
}

/// Outcome of a successful validation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Validated {
    /// Reasons the document requires an admin; empty if any editor may write it.
    pub requires_admin: Vec<AdminReason>,
    /// What somebody should be told about but that stops no start.
    pub warnings: Vec<Issue>,
}

impl Validated {
    /// Whether writing the document requires an admin.
    pub fn requires_admin(&self) -> bool {
        !self.requires_admin.is_empty()
    }
}

#[derive(Default)]
struct Collector {
    issues: Vec<Issue>,
    warnings: Vec<Issue>,
    admin: Vec<AdminReason>,
}

impl Collector {
    fn push(&mut self, location: impl Into<String>, code: IssueCode, message: impl Into<String>) {
        self.issues.push(Issue {
            location: location.into(),
            code,
            message: message.into(),
        });
    }

    fn finish(self) -> Result<Validated, ValidationErrors> {
        if self.issues.is_empty() {
            Ok(Validated {
                requires_admin: self.admin,
                warnings: self.warnings,
            })
        } else {
            Err(ValidationErrors {
                issues: self.issues,
            })
        }
    }

    fn schema_version(&mut self, found: u16) {
        if found != SCHEMA_VERSION {
            self.push(
                "schema_version",
                IssueCode::SchemaVersion,
                format!("unsupported schema_version {found}; expected {SCHEMA_VERSION}"),
            );
        }
    }

    fn count(&mut self, location: &str, len: usize, max: usize) -> bool {
        if len > max {
            self.push(
                location,
                IssueCode::TooLarge,
                format!("more than {max} entries"),
            );
            return false;
        }
        true
    }

    fn key(&mut self, location: &str, key: &str) {
        let ok = !key.is_empty()
            && key.len() <= 64
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'));
        if !ok {
            self.push(
                location,
                IssueCode::InvalidKey,
                "keys are 1-64 characters of A-Z, a-z, 0-9, `_`, `-` and `.`",
            );
        }
    }

    fn text(&mut self, location: &str, text: &str, max: usize) {
        if text.len() > max {
            self.push(
                location,
                IssueCode::TooLarge,
                format!("longer than {max} bytes"),
            );
        } else if text.chars().any(char::is_control) {
            self.push(
                location,
                IssueCode::InvalidValue,
                "control characters are not allowed",
            );
        }
    }

    fn template(&mut self, location: &str, template: &Template, escape: Escape) {
        if let Err(e) = template.check(escape) {
            self.push(location, IssueCode::Template, e.to_string());
        }
    }

    fn path(&mut self, location: &str, path: &str) -> Option<String> {
        match validate_relative_path(path) {
            Ok(p) => Some(p),
            Err(e) => {
                self.push(location, IssueCode::InvalidPath, e.to_string());
                None
            }
        }
    }
}

/// Validates a complete definition (a game default or a resolved definition).
pub fn validate_definition(def: &Definition) -> Result<Validated, ValidationErrors> {
    let mut c = Collector::default();
    c.schema_version(def.schema_version);

    if c.count("resources", def.resources.len(), MAX_RESOURCES) {
        let mut keys = BTreeSet::new();
        for (i, res) in def.resources.iter().enumerate() {
            let loc = format!("resources[{i}]");
            if !keys.insert(res.key.as_str()) {
                c.push(
                    format!("{loc}.key"),
                    IssueCode::Duplicate,
                    format!("duplicate resource key `{}`", res.key),
                );
            }
            check_resource(&mut c, &loc, res);
        }
    }

    if c.count("launch", def.launch.len(), MAX_LAUNCH_STEPS) {
        let mut keys = BTreeSet::new();
        for (i, step) in def.launch.iter().enumerate() {
            let loc = format!("launch[{i}]");
            if !keys.insert(step.key.as_str()) {
                c.push(
                    format!("{loc}.key"),
                    IssueCode::Duplicate,
                    format!("duplicate launch step `{}`", step.key),
                );
            }
            check_launch_step(&mut c, &loc, step);
        }
        check_step_counts(&mut c, def);
    }

    c.warnings.extend(unfilled_items(def));
    check_no_overwrite_of_executables(&mut c, def);
    check_runtime_specs(&mut c, def);
    if let Some(major) = def.requires.and_then(|r| r.java_min_major)
        && !(1..=MAX_JAVA_MAJOR).contains(&major)
    {
        c.push(
            "requires.java_min_major",
            IssueCode::InvalidValue,
            format!("must be 1 to {MAX_JAVA_MAJOR}"),
        );
    }
    check_host_minimums(&mut c, def);
    check_mods(&mut c, def);
    check_archive_folder(&mut c, def);
    check_profile_folder(&mut c, def);
    check_steam_branch(&mut c, def);
    check_values(&mut c, def);
    check_memory_defaults(&mut c, def);
    check_variables(&mut c, def);
    for (location, message) in crate::backup::BackupSpec::issues(def) {
        c.push(location, IssueCode::InvalidValue, message);
    }
    c.finish()
}

/// The memory and disk the host must have free are within sane bounds.
fn check_host_minimums(c: &mut Collector, def: &Definition) {
    let Some(requires) = def.requires else {
        return;
    };
    if let Some(ram) = requires.min_ram_mb
        && !(1..=MAX_MIN_RAM_MB).contains(&ram)
    {
        c.push(
            "requires.min_ram_mb",
            IssueCode::InvalidValue,
            format!("must be 1 to {MAX_MIN_RAM_MB}"),
        );
    }
    if let Some(disk) = requires.min_disk_gb
        && !(1..=MAX_MIN_DISK_GB).contains(&disk)
    {
        c.push(
            "requires.min_disk_gb",
            IssueCode::InvalidValue,
            format!("must be 1 to {MAX_MIN_DISK_GB}"),
        );
    }
}

/// The mod spec names an existing `mod_path_root` resource and a real workshop app.
fn check_mods(c: &mut Collector, def: &Definition) {
    let Some(mods) = &def.mods else {
        return;
    };
    match def.resource(&mods.mod_dir) {
        Some(res) if res.kind == ResourceType::ModPathRoot => {}
        Some(_) => c.push(
            "mods.mod_dir",
            IssueCode::InvalidValue,
            "must name a resource of kind mod_path_root",
        ),
        None => c.push(
            "mods.mod_dir",
            IssueCode::InvalidValue,
            format!("no resource has the key `{}`", mods.mod_dir),
        ),
    }
    if mods.workshop_app_id == Some(0) {
        c.push(
            "mods.workshop_app_id",
            IssueCode::InvalidValue,
            "must not be zero",
        );
    }
}

/// Validates an overlay on its own: structure, keys, paths of new resources and admin flags.
///
/// Template contexts of patched items depend on the inherited resource format, so writers
/// also validate the resolved definition with [`validate_definition`].
pub fn validate_overlay(overlay: &ProfileOverlay) -> Result<Validated, ValidationErrors> {
    let mut c = Collector::default();
    let required = overlay.required_version();
    if !(required..=OVERLAY_SCHEMA_VERSION).contains(&overlay.schema_version) {
        c.push(
            "schema_version",
            IssueCode::SchemaVersion,
            format!(
                "unsupported schema_version {}; this overlay needs {required}",
                overlay.schema_version
            ),
        );
    }

    if c.count("variables", overlay.variables.len(), MAX_VARIABLES) {
        for (name, value) in &overlay.variables {
            // The definition says whether it may be empty.
            if !is_name(name) || !(value.is_empty() || is_value(value)) {
                c.push(
                    format!("variables.{name}"),
                    IssueCode::InvalidValue,
                    VALUE_RULE,
                );
            }
        }
    }
    if c.count("resources", overlay.resources.len(), MAX_RESOURCES) {
        let mut keys = BTreeSet::new();
        for (i, patch) in overlay.resources.iter().enumerate() {
            let loc = format!("resources[{i}]");
            c.key(&format!("{loc}.key"), &patch.key);
            if !keys.insert(patch.key.as_str()) {
                c.push(
                    format!("{loc}.key"),
                    IssueCode::Duplicate,
                    format!("resource `{}` is patched twice", patch.key),
                );
            }
            let moved = patch.path_windows.is_some() || patch.path_linux.is_some();
            if patch.remove && (patch.define.is_some() || moved || !patch.items.is_empty()) {
                c.push(
                    &loc,
                    IssueCode::Conflict,
                    "a removed resource cannot also be defined or patched",
                );
            }
            if let Some(file) = &patch.define {
                check_resource_file(&mut c, &loc, file);
            }
            check_path_patch(&mut c, &loc, patch);
            let escape = patch
                .define
                .as_ref()
                .and_then(|f| Escape::for_content(f.content));
            if patch
                .define
                .as_ref()
                .is_some_and(|f| !f.content.accepts_items())
                && !patch.items.is_empty()
            {
                c.push(
                    format!("{loc}.items"),
                    IssueCode::InvalidValue,
                    "this content type takes no config items",
                );
            }
            if c.count(&format!("{loc}.items"), patch.items.len(), MAX_ITEMS) {
                check_item_patches(&mut c, &loc, &patch.items, escape);
            }
        }
    }

    if c.count("launch", overlay.launch.len(), MAX_LAUNCH_STEPS) {
        let mut steps = BTreeSet::new();
        for (i, patch) in overlay.launch.iter().enumerate() {
            let loc = format!("launch[{i}]");
            c.key(&format!("{loc}.step"), &patch.step);
            if !steps.insert(patch.step.as_str()) {
                c.push(
                    format!("{loc}.step"),
                    IssueCode::Duplicate,
                    format!("step `{}` is patched twice", patch.step),
                );
            }
            if c.count(&format!("{loc}.options"), patch.options.len(), MAX_OPTIONS) {
                for key in patch.options.keys() {
                    c.key(&format!("{loc}.options.{key}"), key);
                }
            }
            // The step's interpreter is unknown here; the batch rules are the stricter superset
            // and are re-checked on the resolved definition.
            if let Some(extra) = &patch.extra_args {
                check_args(&mut c, &format!("{loc}.extra_args"), extra, Escape::Arg);
            }
            check_process_patch(&mut c, &loc, patch);
        }
    }

    if let Some(readiness) = &overlay.readiness {
        if let Some(stall) = readiness.stall_timeout_secs {
            check_stall_timeout(&mut c, "readiness.stall_timeout_secs", stall);
        }
        if let Some(checks) = &readiness.checks {
            check_readiness_checks(&mut c, checks);
        }
    }
    if let Some(stop) = &overlay.stop {
        check_stop_patch(&mut c, stop);
    }
    if let Some(backup) = &overlay.backup {
        for (location, message) in backup.limits() {
            c.push(location, IssueCode::InvalidValue, message);
        }
    }
    c.admin = overlay
        .admin_patches()
        .into_iter()
        .map(|patch| patch.reason)
        .collect();
    c.finish()
}

/// The replaced paths of a resource patch.
fn check_path_patch(c: &mut Collector, loc: &str, patch: &ResourcePatch) {
    if let Some(p) = &patch.path_windows {
        c.path(&format!("{loc}.path_windows"), p);
    }
    if let Some(p) = &patch.path_linux {
        c.path(&format!("{loc}.path_linux"), p);
    }
    if patch.define.is_some() && (patch.path_windows.is_some() || patch.path_linux.is_some()) {
        c.push(
            loc,
            IssueCode::Conflict,
            "a new resource names its paths in `define`",
        );
    }
}

/// The parts of a launch patch that change the process: a new or removed step, the program, the
/// arguments and the environment.
fn check_process_patch(c: &mut Collector, loc: &str, patch: &LaunchPatch) {
    let LaunchPatch {
        step,
        remove,
        define,
        program,
        args,
        env,
        options,
        extra_args,
        primary,
        stop,
    } = patch;
    let replaces = program.is_some() || args.is_some() || !env.is_empty() || stop.is_some();
    let adjusts = !options.is_empty() || extra_args.is_some() || primary.is_some();
    if *remove && (define.is_some() || replaces || adjusts) {
        c.push(
            loc,
            IssueCode::Conflict,
            "a removed step cannot also be defined or patched",
        );
    }
    if define.is_some() && replaces {
        c.push(
            loc,
            IssueCode::Conflict,
            "a new step names its program, arguments, environment and stop in `define`",
        );
    }
    if let Some(define) = define {
        check_launch_step(c, &format!("{loc}.define"), &define.to_step(step.clone()));
    }
    if let Some(program) = program {
        // Which systems the step runs on is only known in the resolved definition.
        let step = StepDefinition {
            os: program.interpreter.and_then(Interpreter::only_os),
            executable: program.executable.clone(),
            working_dir: program.working_dir.clone(),
            interpreter: program.interpreter,
            interpreter_args: program.interpreter_args.clone(),
            args: Vec::new(),
            priority: 0,
            env: BTreeMap::new(),
            options: Vec::new(),
            stop: None,
            first_start: None,
        }
        .to_step(step.clone());
        check_launch_step(c, &format!("{loc}.program"), &step);
    }
    if let Some(args) = args {
        check_args(c, &format!("{loc}.args"), args, Escape::Arg);
    }
    if let Some(stop) = stop {
        check_step_stop(c, &format!("{loc}.stop"), stop);
    }
    if c.count(&format!("{loc}.env"), env.len(), MAX_ENV) {
        for (name, value) in env {
            let eloc = format!("{loc}.env.{name}");
            // The rules of the step's interpreter are checked on the resolved definition.
            check_env_name(c, &eloc, name, None);
            if let Some(value) = value {
                c.template(&eloc, value, Escape::Env);
            }
        }
    }
}

fn check_stop_patch(c: &mut Collector, stop: &StopPatch) {
    match stop.method {
        Some(method) => check_stop_method(
            c,
            "stop",
            &StopSpec {
                method,
                command: stop.command.clone(),
                before: stop.before.clone(),
                wait_secs: stop.wait_secs,
                signal: stop.signal.unwrap_or_default(),
                // The one in force is checked on the resolved definition.
                graceful_timeout_secs: 1,
            },
        ),
        None => {
            for (field, is_set) in [
                ("command", stop.command.is_some()),
                ("signal", stop.signal.is_some()),
                ("before", !stop.before.is_empty()),
                ("wait_secs", stop.wait_secs > 0),
            ] {
                if is_set {
                    c.push(
                        format!("stop.{field}"),
                        IssueCode::InvalidValue,
                        format!("a stop {field} needs its method"),
                    );
                }
            }
        }
    }
    if let Some(secs) = stop.graceful_timeout_secs {
        check_graceful_timeout(c, secs);
    }
}

const NOTHING_TO_LEAVE_EMPTY: &str = "needs a password or limit in the value that can be empty";

fn check_resource(c: &mut Collector, loc: &str, res: &Resource) {
    c.key(&format!("{loc}.key"), &res.key);
    check_paths(
        c,
        loc,
        res.path_windows.as_deref(),
        res.path_linux.as_deref(),
    );
    let escape = Escape::for_content(res.content);
    if escape.is_none() && !res.items.is_empty() {
        c.push(
            format!("{loc}.items"),
            IssueCode::InvalidValue,
            "this content type takes no config items",
        );
        return;
    }
    if !c.count(&format!("{loc}.items"), res.items.len(), MAX_ITEMS) {
        return;
    }
    let mut groups: BTreeMap<_, (usize, bool)> = BTreeMap::new();
    for (j, item) in res.items.iter().enumerate() {
        let item_loc = format!("{loc}.items[{j}]");
        check_item_id(
            c,
            &item_loc,
            &item.path,
            &item.category,
            &item.key,
            res.content,
        );
        if let Some(name) = &item.friendly_name {
            c.text(&format!("{item_loc}.friendly_name"), name, MAX_KEY_BYTES);
        }
        if let Some(escape) = escape {
            c.template(&format!("{item_loc}.value"), &item.value, escape);
        }
        if item.omit_when_empty && !item.value.has_user_value() {
            c.push(
                format!("{item_loc}.omit_when_empty"),
                IssueCode::InvalidValue,
                NOTHING_TO_LEAVE_EMPTY,
            );
        }
        let entry = groups.entry(item.id()).or_insert((0, true));
        entry.0 += 1;
        entry.1 &= item.duplicate_key;
    }
    for (id, (count, all_dup)) in groups {
        if count > 1 && !all_dup {
            c.push(
                format!("{loc}.items"),
                IssueCode::Duplicate,
                format!("item `{id}` repeats without duplicate_key on every entry"),
            );
        }
    }
    for unfit in formats::unfit_omissions(res.content, res.load_existing, &res.items) {
        c.push(
            format!("{loc}.items[{}].omit_when_empty", unfit.item),
            IssueCode::InvalidValue,
            unfit.reason,
        );
    }
    // Woven validates the stored definition before every start, so a set that only the next
    // config apply refuses must not become an error here.
    for overlap in formats::overlaps(res.content, &res.items) {
        c.warnings.push(Issue {
            location: format!("{loc}.items[{}]", overlap.item),
            code: IssueCode::Conflict,
            message: overlap.reason,
        });
    }
}

fn check_resource_file(c: &mut Collector, loc: &str, file: &ResourceFile) {
    check_paths(
        c,
        &format!("{loc}.define"),
        file.path_windows.as_deref(),
        file.path_linux.as_deref(),
    );
}

fn check_paths(c: &mut Collector, loc: &str, windows: Option<&str>, linux: Option<&str>) {
    if windows.is_none() && linux.is_none() {
        c.push(
            loc,
            IssueCode::InvalidPath,
            "a resource needs path_windows, path_linux or both",
        );
    }
    if let Some(p) = windows {
        c.path(&format!("{loc}.path_windows"), p);
    }
    if let Some(p) = linux {
        c.path(&format!("{loc}.path_linux"), p);
    }
}

fn check_item_id(
    c: &mut Collector,
    loc: &str,
    path: &str,
    category: &str,
    key: &str,
    content: ContentType,
) {
    c.text(&format!("{loc}.path"), path, MAX_KEY_BYTES);
    c.text(&format!("{loc}.category"), category, MAX_KEY_BYTES);
    c.text(&format!("{loc}.key"), key, MAX_KEY_BYTES);
    if path.is_empty() && key.is_empty() {
        c.push(
            loc,
            IssueCode::InvalidKey,
            "an item needs a path, a key or both",
        );
    }
    if content == ContentType::Ini {
        if key.is_empty() || key.contains(['=', '[', ']']) || key.trim() != key {
            c.push(
                format!("{loc}.key"),
                IssueCode::InvalidKey,
                "INI keys are non-empty, untrimmed and without `=`, `[` or `]`",
            );
        }
        if category.contains([']', '[']) {
            c.push(
                format!("{loc}.category"),
                IssueCode::InvalidKey,
                "INI sections cannot contain `[` or `]`",
            );
        }
    }
}

fn check_item_patches(c: &mut Collector, loc: &str, items: &[ItemPatch], escape: Option<Escape>) {
    let mut removed = BTreeSet::new();
    let mut set = BTreeSet::new();
    for (j, item) in items.iter().enumerate() {
        let item_loc = format!("{loc}.items[{j}]");
        c.text(&format!("{item_loc}.path"), &item.path, MAX_KEY_BYTES);
        c.text(
            &format!("{item_loc}.category"),
            &item.category,
            MAX_KEY_BYTES,
        );
        c.text(&format!("{item_loc}.key"), &item.key, MAX_KEY_BYTES);
        if item.path.is_empty() && item.key.is_empty() {
            c.push(
                &item_loc,
                IssueCode::InvalidKey,
                "an item needs a path, a key or both",
            );
        }
        if let Some(name) = &item.friendly_name {
            c.text(&format!("{item_loc}.friendly_name"), name, MAX_KEY_BYTES);
        }
        match (&item.value, item.remove) {
            (Some(_), true) => c.push(
                &item_loc,
                IssueCode::Conflict,
                "an item patch cannot both remove and set a value",
            ),
            (None, false) => c.push(
                &item_loc,
                IssueCode::InvalidValue,
                "an item patch needs a value or remove",
            ),
            (Some(value), false) => {
                if let Some(escape) = escape {
                    c.template(&format!("{item_loc}.value"), value, escape);
                }
                set.insert(item.id());
            }
            (None, true) => {
                removed.insert(item.id());
            }
        }
    }
    for id in removed.intersection(&set) {
        c.push(
            format!("{loc}.items"),
            IssueCode::Conflict,
            format!("item `{id}` is both removed and set"),
        );
    }
}

const HOST_ONLY: &str = "`{{gw.install_dir}}` is known only to the host, so the setting is never written; use a path relative to the server folder, or pass the folder as an argument";

fn host_only(location: String, value: &Template) -> Option<Issue> {
    let mut used = value.placeholders();
    used.any(|p| !p.fills_files()).then(|| Issue {
        location,
        code: IssueCode::Template,
        message: HOST_ONLY.to_owned(),
    })
}

/// The config items of `def` with a value only the host knows. The server writes the files and
/// leaves such an item out, so nobody may store a new one. A definition that has one already
/// stays valid, because its server would not start any more.
pub fn unfilled_items(def: &Definition) -> Vec<Issue> {
    let mut found = Vec::new();
    for (i, res) in def.resources.iter().enumerate() {
        for (j, item) in res.items.iter().enumerate() {
            let location = format!("resources[{i}].items[{j}].value");
            found.extend(host_only(location, &item.value));
        }
    }
    found
}

/// [`unfilled_items`] for the items an overlay sets.
pub fn unfilled_patches(overlay: &ProfileOverlay) -> Vec<Issue> {
    let mut found = Vec::new();
    for (i, patch) in overlay.resources.iter().enumerate() {
        for (j, item) in patch.items.iter().enumerate() {
            let Some(value) = &item.value else { continue };
            let location = format!("resources[{i}].items[{j}].value");
            found.extend(host_only(location, value));
        }
    }
    found
}

/// Per OS (a step without `os` counts for both): at most [`MAX_STEPS_PER_OS`] steps and at
/// most one `primary`. No applicable step is not an error here; a start reports it.
fn check_step_counts(c: &mut Collector, def: &Definition) {
    for os in [Os::Linux, Os::Windows] {
        let applicable = def.launch.iter().filter(|s| s.os.is_none_or(|o| o == os));
        let (steps, primaries, first) =
            applicable.fold((0_usize, 0_usize, 0_usize), |(n, p, f), s| {
                (
                    n + 1,
                    p + usize::from(s.primary == Some(true)),
                    f + usize::from(s.first_start.is_some()),
                )
            });
        let name = match os {
            Os::Linux => "linux",
            Os::Windows => "windows",
        };
        if steps > MAX_STEPS_PER_OS {
            c.push(
                "launch",
                IssueCode::TooManySteps,
                format!(
                    "{steps} launch steps apply to {name}; at most {MAX_STEPS_PER_OS} run per server"
                ),
            );
        }
        if first > 1 {
            c.push(
                "launch",
                IssueCode::TooManySteps,
                format!("{first} steps run before the first start on {name}; at most one may"),
            );
        }
        if primaries > 1 {
            c.push(
                "launch",
                IssueCode::MultiplePrimary,
                format!(
                    "{primaries} launch steps for {name} are marked primary; at most one may be"
                ),
            );
        }
    }
}

/// Whether `path` lies in the folder Woven keeps its own files of a server in.
fn is_woven_folder(path: &str) -> bool {
    let first = path.split('/').next().unwrap_or_default();
    first.eq_ignore_ascii_case(".gameweaver")
}

/// `folder` is a plain one, and `pattern` is for names in it only.
fn check_unless(c: &mut Collector, at: String, folder: &str, pattern: &str) {
    let problem = if folder.is_empty() || pattern.is_empty() {
        "name a folder and the files in it, for example `saves/*.zip`"
    } else if pattern.contains("**") {
        "`**` does not reach into folders here; use `*`"
    } else {
        let example = format!("{folder}/{}", pattern.replace(['*', '?'], "x"));
        match c.path(&at, &example) {
            Some(path) if path != example => "use `/` between the parts",
            Some(path) if is_woven_folder(&path) => "that folder belongs to Woven",
            _ => return,
        }
    };
    c.push(at, IssueCode::InvalidPath, problem);
}

fn check_first_start(c: &mut Collector, loc: &str, step: &LaunchStep, first: &FirstStart) {
    let at = format!("{loc}.first_start");
    if let Some(path) = c.path(&format!("{at}.creates"), &first.creates) {
        if path != first.creates {
            c.push(
                format!("{at}.creates"),
                IssueCode::InvalidPath,
                "use `/` between the parts",
            );
        } else if is_woven_folder(&path) {
            c.push(
                format!("{at}.creates"),
                IssueCode::InvalidPath,
                "that folder belongs to Woven",
            );
        }
    }
    if let Some((folder, pattern)) = first.unless_parts() {
        check_unless(c, format!("{at}.unless"), folder, pattern);
    }
    if !(1..=FirstStart::MAX_TIMEOUT_SECS).contains(&first.timeout_secs) {
        c.push(
            format!("{at}.timeout_secs"),
            IssueCode::InvalidValue,
            format!("must be 1 to {} seconds", FirstStart::MAX_TIMEOUT_SECS),
        );
    }
    if step.primary == Some(true) || step.stop.is_some() {
        c.push(
            at,
            IssueCode::Conflict,
            "a step that ends by itself is not the primary one and has no stop",
        );
    }
}

fn check_launch_step(c: &mut Collector, loc: &str, step: &LaunchStep) {
    c.key(&format!("{loc}.key"), &step.key);
    if let Some(stop) = &step.stop {
        check_step_stop(c, &format!("{loc}.stop"), stop);
    }
    if let Some(first) = &step.first_start {
        check_first_start(c, loc, step, first);
    }
    if let Some(dir) = &step.working_dir {
        let loc = format!("{loc}.working_dir");
        let plain = c.path(&loc, dir);
        if plain.is_some_and(|dir| is_woven_folder(&dir)) {
            c.push(loc, IssueCode::InvalidPath, "that folder belongs to Woven");
        }
    }
    let Some(executable) = c.path(&format!("{loc}.executable"), &step.executable) else {
        return;
    };
    let extension = executable
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase());
    match step.interpreter {
        Some(interp) => {
            if !extension
                .as_deref()
                .is_some_and(|ext| interp.script_extensions().contains(&ext))
            {
                c.push(
                    format!("{loc}.executable"),
                    IssueCode::Launch,
                    format!(
                        "{interp:?} runs only {} files",
                        interp.script_extensions().join(", ")
                    ),
                );
            }
            if let Some(only) = interp.only_os()
                && step.os != Some(only)
            {
                c.push(
                    format!("{loc}.os"),
                    IssueCode::Launch,
                    format!("{interp:?} steps must set os to {only:?}"),
                );
            }
        }
        None => {
            if let Some(ext) = extension
                .as_deref()
                .filter(|e| INTERPRETED_EXTENSIONS.contains(e))
            {
                c.push(
                    format!("{loc}.interpreter"),
                    IssueCode::Launch,
                    format!("`.{ext}` files need an allowlisted interpreter"),
                );
            }
        }
    }

    let escape = arg_escape(step.interpreter);
    let takes_options = matches!(
        step.interpreter,
        Some(Interpreter::Java | Interpreter::Dotnet)
    );
    if !step.interpreter_args.is_empty() && !takes_options {
        c.push(
            format!("{loc}.interpreter_args"),
            IssueCode::Launch,
            "interpreter_args are only allowed for java and dotnet",
        );
    }
    if c.count(
        &format!("{loc}.interpreter_args"),
        step.interpreter_args.len(),
        MAX_ARGS,
    ) {
        for (j, arg) in step.interpreter_args.iter().enumerate() {
            let aloc = format!("{loc}.interpreter_args[{j}]");
            c.template(&aloc, arg, escape);
            if step.interpreter != Some(Interpreter::Dotnet) {
                check_jvm_option(c, &aloc, arg);
            }
        }
        if step.interpreter == Some(Interpreter::Dotnet) {
            check_dotnet_options(c, loc, &step.interpreter_args);
        }
    }
    check_args(c, &format!("{loc}.args"), &step.args, escape);
    check_args(c, &format!("{loc}.extra_args"), &step.extra_args, escape);
    if !step.extra_args.is_empty() {
        c.admin.push(AdminReason::ExtraArgs {
            step: step.key.clone(),
        });
    }
    if c.count(&format!("{loc}.options"), step.options.len(), MAX_OPTIONS) {
        let mut keys = BTreeSet::new();
        for (j, option) in step.options.iter().enumerate() {
            let oloc = format!("{loc}.options[{j}]");
            c.key(&format!("{oloc}.key"), &option.key);
            if !keys.insert(option.key.as_str()) {
                c.push(
                    format!("{oloc}.key"),
                    IssueCode::Duplicate,
                    format!("duplicate option `{}`", option.key),
                );
            }
            if let Some(name) = &option.friendly_name {
                c.text(&format!("{oloc}.friendly_name"), name, MAX_KEY_BYTES);
            }
            check_args(c, &format!("{oloc}.args"), &option.args, escape);
            // Which variables may be empty is known only with the whole definition.
            let mut args = option.args.iter();
            if option.omit_when_empty
                && !args.any(|a| a.has_user_value() || a.variables().next().is_some())
            {
                c.push(
                    format!("{oloc}.omit_when_empty"),
                    IssueCode::InvalidValue,
                    NOTHING_TO_LEAVE_EMPTY,
                );
            }
        }
    }
    if c.count(&format!("{loc}.env"), step.env.len(), MAX_ENV) {
        for (name, value) in &step.env {
            let eloc = format!("{loc}.env.{name}");
            check_env_name(c, &eloc, name, step.interpreter);
            c.template(&eloc, value, Escape::Env);
        }
    }
}

/// The argument context for a launch step's interpreter.
pub(crate) fn arg_escape(interpreter: Option<Interpreter>) -> Escape {
    if interpreter == Some(Interpreter::Cmd) {
        Escape::BatchArg
    } else {
        Escape::Arg
    }
}

fn check_args(c: &mut Collector, loc: &str, args: &[Template], escape: Escape) {
    if c.count(loc, args.len(), MAX_ARGS) {
        for (j, arg) in args.iter().enumerate() {
            c.template(&format!("{loc}[{j}]"), arg, escape);
        }
    }
}

fn check_jvm_option(c: &mut Collector, loc: &str, arg: &Template) {
    let mut segments = arg.segments();
    let leading = match segments.next() {
        Some(Segment::Literal(text)) => text,
        Some(Segment::Placeholder(_) | Segment::Variable(_)) | None => "",
    };
    let whole = segments.next().is_none();
    let allowed = (whole && JVM_ALLOWED_FLAGS.contains(&leading))
        || JVM_ALLOWED_PREFIXES.iter().any(|p| leading.starts_with(p));
    if !allowed {
        let name: String = leading
            .split('=')
            .next()
            .unwrap_or_default()
            .chars()
            .filter(|ch| !ch.is_control())
            .take(64)
            .collect();
        c.push(
            loc,
            IssueCode::Launch,
            format!("JVM option `{name}` is not on the allowlist"),
        );
    }
}

/// A folder inside an archive follows the rules of every path; a part may be `*`.
fn check_archive_folder(c: &mut Collector, def: &Definition) {
    for os in [Os::Windows, Os::Linux] {
        let Some(folder) = def.archive_folder.as_ref().and_then(|f| f.for_os(os)) else {
            continue;
        };
        let parts: Vec<&str> = folder
            .split('/')
            .map(|part| if part == "*" { "x" } else { part })
            .collect();
        let plain = parts.join("/");
        let loc = match os {
            Os::Windows => "archive_folder.windows",
            Os::Linux => "archive_folder.linux",
        };
        if c.path(loc, &plain).is_some_and(|path| path != plain) {
            c.push(loc, IssueCode::InvalidPath, "use `/` between the parts");
        }
    }
}

/// As long as Woven takes in a command.
const MAX_STEAM_BRANCH: usize = 64;

/// A branch is one word of `SteamCMD`'s script, so it can neither end the line nor look like an
/// option.
fn check_steam_branch(c: &mut Collector, def: &Definition) {
    for os in [Os::Windows, Os::Linux] {
        let Some(branch) = def.steam_branch.as_ref().and_then(|b| b.for_os(os)) else {
            continue;
        };
        let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_');
        if branch.len() > MAX_STEAM_BRANCH
            || !branch.starts_with(|c: char| c.is_ascii_alphanumeric())
            || !branch.bytes().all(plain)
        {
            c.push(
                match os {
                    Os::Windows => "steam_branch.windows",
                    Os::Linux => "steam_branch.linux",
                },
                IssueCode::InvalidValue,
                "1 to 64 letters, digits, dots, dashes or underscores, and a letter or digit first",
            );
        }
    }
}

/// The environment variables that point a game on `os` at the profile of its user.
/// `profile_folder` sets all of them.
pub const fn profile_variables(os: Os) -> &'static [&'static str] {
    match os {
        Os::Windows => &[
            "USERPROFILE",
            "HOMEDRIVE",
            "HOMEPATH",
            "APPDATA",
            "LOCALAPPDATA",
            "TEMP",
            "TMP",
        ],
        Os::Linux => &["HOME"],
    }
}

/// The user profile stays inside the install dir, and no step points a part of it elsewhere.
fn check_profile_folder(c: &mut Collector, def: &Definition) {
    for os in [Os::Windows, Os::Linux] {
        let Some(folder) = def.profile_folder.as_ref().and_then(|f| f.for_os(os)) else {
            continue;
        };
        let loc = match os {
            Os::Windows => "profile_folder.windows",
            Os::Linux => "profile_folder.linux",
        };
        if let Some(path) = c.path(loc, folder) {
            if path != folder {
                c.push(loc, IssueCode::InvalidPath, "use `/` between the parts");
            } else if is_woven_folder(&path) {
                c.push(loc, IssueCode::InvalidPath, "that folder belongs to Woven");
            }
        }
        for step in def.launch.iter().filter(|s| s.os.is_none_or(|o| o == os)) {
            for name in step.env.keys() {
                if profile_variables(os)
                    .iter()
                    .any(|v| v.eq_ignore_ascii_case(name))
                {
                    c.push(
                        format!("launch.{}.env.{name}", step.key),
                        IssueCode::Conflict,
                        "profile_folder sets this variable",
                    );
                }
            }
        }
    }
}

/// Only values a user sets can be needed, and only passwords can be made up.
fn check_values(c: &mut Collector, def: &Definition) {
    for (value, spec) in &def.values {
        let loc = format!("values.{value}");
        if *value == Placeholder::ServerName {
            if spec.required || spec.generate || spec.default.is_some() {
                c.push(
                    loc.as_str(),
                    IssueCode::InvalidValue,
                    "every server has a name, so only a label, help and a rule fit here",
                );
                continue;
            }
        } else if !value.is_user_value() {
            c.push(
                loc.as_str(),
                IssueCode::InvalidValue,
                "not a value that a user sets for a server",
            );
        }
        if let Some(rule) = &spec.rule {
            check_text_rule(c, &format!("{loc}.rule"), *value, rule);
        }
        if spec.generate && !value.is_password() {
            c.push(
                format!("{loc}.generate"),
                IssueCode::InvalidValue,
                "only a password can be generated",
            );
        }
        if let Some(help) = &spec.help {
            c.text(&format!("{loc}.help"), help, MAX_HELP_BYTES);
        }
        if spec.url.as_deref().is_some_and(|url| !is_page_address(url)) {
            c.push(format!("{loc}.url"), IssueCode::InvalidValue, PAGE_RULE);
        }
        if let Some(label) = &spec.label {
            c.text(&format!("{loc}.label"), label, MAX_KEY_BYTES);
        }
        if let Some(default) = spec.default {
            let fits = value
                .limit_range()
                .is_some_and(|(low, high)| (low..=high).contains(&default));
            if !fits {
                c.push(
                    format!("{loc}.default"),
                    IssueCode::InvalidValue,
                    "needs a limit: 1 to 100000 players or 64 to 1048576 MB of memory",
                );
            }
            if spec.required {
                c.push(
                    format!("{loc}.required"),
                    IssueCode::Conflict,
                    "a value with a default is never missing",
                );
            }
        }
        if *spec == ValueSpec::default() {
            c.push(loc, IssueCode::InvalidValue, "says nothing");
        }
    }
}

fn check_text_rule(c: &mut Collector, loc: &str, value: Placeholder, rule: &TextRule) {
    let mut bad = |message: String| c.push(loc, IssueCode::InvalidValue, message);
    if value != Placeholder::ServerName && !value.is_password() {
        bad("only the server name and passwords have a rule".to_owned());
    }
    if *rule == TextRule::default() {
        bad("says nothing".to_owned());
    }
    let least = if value.is_password() {
        MIN_PASSWORD_LIMIT
    } else {
        1
    };
    if rule
        .max_length
        .is_some_and(|max| !(least..=MAX_RULE_LENGTH).contains(&max))
    {
        bad(format!("max_length needs {least} to {MAX_RULE_LENGTH}"));
    }
    if rule.letters_digits_and.is_some() && rule.without.is_some() {
        bad("`letters_digits_and` and `without` exclude each other".to_owned());
    }
    for list in [&rule.letters_digits_and, &rule.without]
        .into_iter()
        .flatten()
    {
        if list.chars().count() > MAX_RULE_CHARS
            || list
                .chars()
                .any(|c| c.is_control() || c.is_ascii_alphanumeric())
        {
            bad(format!(
                "a list has up to {MAX_RULE_CHARS} characters other than letters and digits"
            ));
        }
    }
    if rule.without.as_deref() == Some("") {
        bad("`without` names no character".to_owned());
    }
}

const PAGE_RULE: &str = "needs an https address with a host name and without a port or user name";

/// Without this a server that sets no memory could not start.
fn check_memory_defaults(c: &mut Collector, def: &Definition) {
    let (min, max) = (Placeholder::MemoryMin, Placeholder::MemoryMax);
    if let (Some(min), Some(max)) = (def.default_of(min), def.default_of(max))
        && min > max
    {
        c.push(
            "values.memory_min.default",
            IssueCode::Conflict,
            "is above the default of `memory_max`",
        );
    }
}

/// The declarations of the variables and the templates that use them. A definition that was
/// resolved has only those without a value.
fn check_variables(c: &mut Collector, def: &Definition) {
    if !c.count("variables", def.variables.len(), MAX_VARIABLES) {
        return;
    }
    for (name, variable) in &def.variables {
        let loc = format!("variables.{name}");
        if !is_name(name) {
            c.push(
                loc.as_str(),
                IssueCode::InvalidKey,
                "a name has up to 32 lower-case letters, digits and `_`",
            );
        }
        if let Some(label) = &variable.label {
            c.text(&format!("{loc}.label"), label, MAX_KEY_BYTES);
        }
        if let Some(help) = &variable.help {
            c.text(&format!("{loc}.help"), help, MAX_HELP_BYTES);
        }
        if c.count(
            &format!("{loc}.choices"),
            variable.choices.len(),
            MAX_CHOICES,
        ) {
            for (j, choice) in variable.choices.iter().enumerate() {
                if !is_value(choice) {
                    c.push(
                        format!("{loc}.choices[{j}]"),
                        IssueCode::InvalidValue,
                        VALUE_RULE,
                    );
                }
            }
        }
        if variable
            .url
            .as_deref()
            .is_some_and(|url| !is_page_address(url))
        {
            c.push(format!("{loc}.url"), IssueCode::InvalidValue, PAGE_RULE);
        }
        if variable.required && variable.optional {
            c.push(
                format!("{loc}.optional"),
                IssueCode::Conflict,
                "a value the game needs cannot stay empty",
            );
        }
        if variable.required || variable.optional {
            if !variable.default.is_empty() {
                c.push(
                    format!("{loc}.default"),
                    IssueCode::Conflict,
                    "a value with a default is never missing or empty",
                );
            }
        } else if variable.default.is_empty() {
            c.push(
                format!("{loc}.default"),
                IssueCode::InvalidValue,
                "needs a default, or `required` or `optional`",
            );
        } else if !variable.takes(&variable.default) {
            c.push(
                format!("{loc}.default"),
                IssueCode::InvalidValue,
                format!("{VALUE_RULE}, and one of the choices when there are any"),
            );
        }
    }
    for name in def.variables_that_must_be_set() {
        if def.variables.get(name).is_some_and(|v| v.optional) {
            c.push(
                format!("variables.{name}"),
                IssueCode::Conflict,
                "an optional value works only in a launch option with `omit_when_empty`",
            );
        }
    }
    let unknown: BTreeSet<&str> = def
        .used_variables()
        .filter(|name| !def.variables.contains_key(*name))
        .collect();
    for name in unknown {
        c.push(
            format!("variables.{name}"),
            IssueCode::Template,
            "used in a template and not declared",
        );
    }
    for step in &def.launch {
        for option in step.options.iter().filter(|o| o.omit_when_empty) {
            let mut names = option.args.iter().flat_map(Template::variables);
            let optional = names.any(|n| def.variables.get(n).is_some_and(|v| v.optional));
            if !optional && !option.args.iter().any(Template::has_user_value) {
                c.push(
                    format!("launch.{}.options.{}", step.key, option.key),
                    IssueCode::InvalidValue,
                    NOTHING_TO_LEAVE_EMPTY,
                );
            }
        }
        // The options of an interpreter are an allowlist that is checked as literal text.
        if step
            .interpreter_args
            .iter()
            .any(|arg| arg.variables().next().is_some())
        {
            c.push(
                format!("launch.{}.interpreter_args", step.key),
                IssueCode::Launch,
                "variables are not allowed here",
            );
        }
    }
}

const VALUE_RULE: &str = "a value has up to 64 letters, digits, spaces, `_`, `-` and `.`, with a letter or digit at both ends";

/// `dotnet` takes `--roll-forward <setting>` and `--fx-version <version>`, each as two literal
/// arguments. Everything else of the host names files to load code or dependencies from
/// (`--additionalprobingpath`, `--additional-deps`, `--depsfile`, `--runtimeconfig`) or is a
/// command of the SDK.
fn check_dotnet_options(c: &mut Collector, loc: &str, args: &[Template]) {
    let literal = |arg: &Template| {
        let mut segments = arg.segments();
        match (segments.next(), segments.next()) {
            (Some(Segment::Literal(text)), None) => Some(text.to_owned()),
            _ => None,
        }
    };
    let is_version = |text: &str| {
        text.len() <= 64
            && text.starts_with(|ch: char| ch.is_ascii_digit())
            && text
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
    };
    for (j, pair) in args.chunks(2).enumerate() {
        let name = literal(&pair[0]).unwrap_or_default();
        let value = pair.get(1).and_then(literal).unwrap_or_default();
        let problem = match name.as_str() {
            "--roll-forward" if DOTNET_ROLL_FORWARD.contains(&value.as_str()) => continue,
            "--fx-version" if is_version(&value) => continue,
            "--roll-forward" => format!(
                "--roll-forward needs one of {} as the next argument",
                DOTNET_ROLL_FORWARD.join(", ")
            ),
            "--fx-version" => "--fx-version needs a version as the next argument".to_owned(),
            _ => "dotnet takes only --roll-forward and --fx-version".to_owned(),
        };
        c.push(
            format!("{loc}.interpreter_args[{}]", j * 2),
            IssueCode::Launch,
            problem,
        );
    }
}

fn check_env_name(c: &mut Collector, loc: &str, name: &str, interpreter: Option<Interpreter>) {
    let well_formed = name.len() <= 128
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if !well_formed {
        c.push(
            loc,
            IssueCode::Env,
            "environment names are letters, digits and `_`, not starting with a digit",
        );
        return;
    }
    let upper = name.to_ascii_uppercase();
    let starts_with_any =
        |prefixes: &[&str]| prefixes.iter().any(|prefix| upper.starts_with(prefix));
    let unknown_to_dotnet = interpreter == Some(Interpreter::Dotnet)
        && starts_with_any(DOTNET_ENV_PREFIXES)
        && !DOTNET_ALLOWED_ENV.contains(&upper.as_str());
    if DENIED_ENV.contains(&upper.as_str())
        || starts_with_any(DENIED_ENV_PREFIXES)
        || unknown_to_dotnet
    {
        c.push(
            loc,
            IssueCode::Env,
            format!("environment variable `{name}` is not allowed"),
        );
    }
}

/// What a launch step runs, and for `dotnet` the files that steer what is loaded with it.
fn program_files(step: &LaunchStep) -> Vec<String> {
    let Ok(program) = validate_relative_path(&step.executable) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    if step.interpreter == Some(Interpreter::Dotnet) {
        let name = program.rsplit_once('.').map_or(&*program, |(name, _)| name);
        files.extend(DOTNET_HOST_FILES.iter().map(|end| format!("{name}{end}")));
    }
    files.push(program);
    files
}

/// Rejects writing resources (config, raw, deleted) that target a launch executable, which
/// would let config content replace the program that runs.
fn check_no_overwrite_of_executables(c: &mut Collector, def: &Definition) {
    for os in [Os::Windows, Os::Linux] {
        let executables: BTreeSet<String> = def
            .launch
            .iter()
            .filter(|s| s.os.is_none_or(|o| o == os))
            .flat_map(program_files)
            .map(|p| fold_case(&p, os))
            .collect();
        for (i, res) in def.resources.iter().enumerate() {
            if !res.content.writes_file() {
                continue;
            }
            let Some(path) = res
                .path_for(os)
                .and_then(|p| validate_relative_path(p).ok())
            else {
                continue;
            };
            if executables.contains(&fold_case(&path, os)) {
                c.push(
                    format!("resources[{i}]"),
                    IssueCode::Conflict,
                    format!(
                        "resource `{}` would write over a launch executable",
                        res.key
                    ),
                );
            }
        }
    }
}

fn fold_case(path: &str, os: Os) -> String {
    match os {
        Os::Windows => path.to_lowercase(),
        Os::Linux => path.to_owned(),
    }
}

/// Checks a stop at `loc` except for its timeout.
fn check_stop_method(c: &mut Collector, loc: &str, stop: &StopSpec) {
    let mut bad = |field: &str, message: String| {
        c.push(format!("{loc}.{field}"), IssueCode::InvalidValue, message);
    };
    if stop.method == StopMethod::Stdin && stop.signal != StopSignal::default() {
        bad("signal", "the stdin method sends no signal".to_owned());
    }
    match (stop.method, &stop.command) {
        (StopMethod::Signal, Some(_)) => {
            bad("command", "the signal method takes no command".to_owned());
        }
        (StopMethod::Stdin | StopMethod::Rcon, None) => {
            bad("command", "stdin and rcon stops need a command".to_owned());
        }
        _ => {}
    }
    if stop.method == StopMethod::Signal && !stop.before.is_empty() {
        bad("before", "the signal method takes no commands".to_owned());
    }
    if stop.before.len() > MAX_STOP_BEFORE {
        bad("before", format!("at most {MAX_STOP_BEFORE} commands"));
    }
    if stop.wait_secs > 0 && stop.before.is_empty() {
        bad("wait_secs", "there is no command to wait for".to_owned());
    }
    if stop.wait_secs > MAX_STOP_WAIT_SECS {
        bad("wait_secs", format!("at most {MAX_STOP_WAIT_SECS} seconds"));
    }
    let before = stop.before.iter().enumerate();
    let before = before.map(|(i, command)| (format!("{loc}.before[{i}]"), command));
    let command = stop.command.iter().map(|c| (format!("{loc}.command"), c));
    for (at, command) in before.chain(command).take(MAX_STOP_BEFORE + 1) {
        c.text(&at, command, MAX_COMMAND_BYTES);
        if command.trim().is_empty() {
            c.push(at, IssueCode::InvalidValue, "the stop command is empty");
        }
    }
}

/// The wait is part of the graceful timeout, so it must leave the game time to stop.
fn check_stop_wait(c: &mut Collector, loc: &str, stop: &StopSpec) {
    if stop.wait_secs > 0 && stop.wait_secs >= stop.graceful_timeout_secs {
        c.push(
            format!("{loc}.wait_secs"),
            IssueCode::InvalidValue,
            "must be shorter than the graceful timeout",
        );
    }
}

/// The stops of single steps, once every layer is applied: the primary step has the one of the
/// server.
fn check_step_stops(c: &mut Collector, def: &Definition) {
    for (i, step) in def.launch.iter().enumerate() {
        let Some(stop) = &step.stop else { continue };
        let loc = format!("launch[{i}].stop");
        check_stop_wait(c, &loc, &stop.with_timeout(def.stop.graceful_timeout_secs));
        let on = |os: &Os| step.os.is_none_or(|only| only == *os);
        let primary = |os: Os| primary_step(def, os).is_some_and(|p| p.key == step.key);
        if let Some(os) = Os::ALL.into_iter().filter(on).find(|os| primary(*os)) {
            c.push(
                loc,
                IssueCode::Conflict,
                format!(
                    "the step is the primary one on {}, which `stop` of the definition stops",
                    os.name()
                ),
            );
        }
    }
}

fn check_step_stop(c: &mut Collector, loc: &str, stop: &StepStop) {
    // The timeout belongs to the server and is checked there.
    check_stop_method(c, loc, &stop.with_timeout(1));
    if stop.method == StopMethod::Rcon {
        c.push(
            format!("{loc}.method"),
            IssueCode::InvalidValue,
            "RCON belongs to the primary step; use stdin or signal",
        );
    }
}

fn check_graceful_timeout(c: &mut Collector, secs: u32) {
    if !(1..=3600).contains(&secs) {
        c.push(
            "stop.graceful_timeout_secs",
            IssueCode::InvalidValue,
            "must be 1 to 3600 seconds",
        );
    }
}

fn check_runtime_specs(c: &mut Collector, def: &Definition) {
    check_stop_method(c, "stop", &def.stop);
    check_graceful_timeout(c, def.stop.graceful_timeout_secs);
    check_stop_wait(c, "stop", &def.stop);
    check_step_stops(c, def);

    let mut roles = BTreeMap::new();
    if c.count("ports.ports", def.ports.ports.len(), 16) {
        for (i, port) in def.ports.ports.iter().enumerate() {
            if roles.insert(port.role, port.offset_from).is_some() {
                c.push(
                    format!("ports.ports[{i}].role"),
                    IssueCode::Duplicate,
                    format!("port role {:?} is declared twice", port.role),
                );
            }
        }
        for (i, port) in def.ports.ports.iter().enumerate() {
            let Some(offset) = port.offset_from else {
                continue;
            };
            let loc = format!("ports.ports[{i}].offset_from");
            match roles.get(&offset.role) {
                None => c.push(
                    &loc,
                    IssueCode::InvalidValue,
                    format!("base role {:?} is not declared", offset.role),
                ),
                Some(Some(_)) => c.push(
                    &loc,
                    IssueCode::InvalidValue,
                    "the base role must not itself be an offset",
                ),
                Some(None) if offset.role == port.role => {
                    c.push(
                        &loc,
                        IssueCode::InvalidValue,
                        "a port cannot be offset from itself",
                    );
                }
                Some(None) => {}
            }
            if !(1..=1000).contains(&offset.offset) {
                c.push(
                    format!("{loc}.offset"),
                    IssueCode::InvalidValue,
                    "must be 1 to 1000",
                );
            }
        }
    }
    let declared = |role: PortRole| roles.contains_key(&role);

    if let Some(query) = def.query
        && query.protocol != QueryProtocol::None
        && !declared(query.port_role)
    {
        c.push(
            "query.port_role",
            IssueCode::InvalidValue,
            format!("port role {:?} is not declared", query.port_role),
        );
    }

    check_stall_timeout(
        c,
        "readiness.stall_timeout_secs",
        def.readiness.stall_timeout_secs,
    );
    if check_readiness_checks(c, &def.readiness.checks) {
        for (i, check) in def.readiness.checks.iter().enumerate() {
            let loc = format!("readiness.checks[{i}]");
            match check {
                ReadinessCheck::Port { role } if !declared(*role) => {
                    c.push(
                        &loc,
                        IssueCode::InvalidValue,
                        format!("port role {role:?} is not declared"),
                    );
                }
                ReadinessCheck::Query
                    if def.query.is_none_or(|q| q.protocol == QueryProtocol::None) =>
                {
                    c.push(
                        &loc,
                        IssueCode::InvalidValue,
                        "a query check needs a query spec",
                    );
                }
                _ => {}
            }
        }
    }
}

/// The count of readiness checks and their patterns; whether the count is within bounds.
fn check_readiness_checks(c: &mut Collector, checks: &[ReadinessCheck]) -> bool {
    if !c.count("readiness.checks", checks.len(), MAX_READINESS_CHECKS) {
        return false;
    }
    for (i, check) in checks.iter().enumerate() {
        if let ReadinessCheck::LogRegex { pattern } = check {
            check_regex(c, &format!("readiness.checks[{i}]"), pattern);
        }
    }
    true
}

fn check_stall_timeout(c: &mut Collector, loc: &str, secs: u32) {
    if !(10..=86_400).contains(&secs) {
        c.push(loc, IssueCode::InvalidValue, "must be 10 to 86400 seconds");
    }
}

fn check_regex(c: &mut Collector, loc: &str, pattern: &str) {
    if pattern.is_empty() || pattern.len() > MAX_REGEX_BYTES {
        c.push(
            loc,
            IssueCode::InvalidValue,
            format!("the pattern must be 1 to {MAX_REGEX_BYTES} bytes"),
        );
        return;
    }
    let parsed = regex_syntax::ParserBuilder::new()
        .nest_limit(32)
        .build()
        .parse(pattern);
    if let Err(e) = parsed {
        c.push(
            loc,
            IssueCode::InvalidValue,
            format!("invalid regular expression: {e}"),
        );
        return;
    }
    // The syntax check does not expand repetitions; compiling does, so a size limit catches
    // `((a{100}){100}){100}` style bombs.
    let compiled = regex_automata::nfa::thompson::Compiler::new()
        .configure(
            regex_automata::nfa::thompson::Config::new().nfa_size_limit(Some(MAX_REGEX_NFA_BYTES)),
        )
        .build(pattern);
    if compiled.is_err() {
        c.push(
            loc,
            IssueCode::InvalidValue,
            "the regular expression is too complex",
        );
    }
}
