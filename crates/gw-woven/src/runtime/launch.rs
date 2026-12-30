//! Turns a server's stored definition into what the shim runs: program, argv, environment,
//! the shim's stop spec and the readiness plan.
//!
//! The definition is validated again before every start. Programs are absolute: files inside
//! the install directory joined component by component, or an interpreter from the configured
//! allowlist ([`Interpreters`]). Nothing is ever run through a shell and `PATH` is never
//! searched.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use futures_util::future::BoxFuture;
use gw_common::fs_meta::EntryKind;
use gw_common::paths::{Confined, FsError};
use gw_gamedef::{
    Definition, Interpreter, LaunchCommand, Os, PlaceholderValues, PortRole, Program,
    QueryProtocol, QuerySpec, ReadinessCheck, StopMethod, StopSignal, StopSpec, build_launch,
    primary_index,
};
use gw_shim::spec::{
    StopMethod as ShimStopMethod, StopSignal as ShimStopSignal, StopSpec as ShimStopSpec,
};

use super::isolation::GameOwnerHandBack;
use super::readiness::{LogPattern, ReadinessPlan, ReadyCheck};
use crate::exec::handlers::config_apply::OwnershipHandBack;
use crate::state::ServerRecord;

/// Graceful stop time of a definition without one.
pub const DEFAULT_GRACEFUL_SECS: u32 = 60;

/// Absolute paths of the interpreters a definition may name (`[runtime.interpreters]`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Interpreters {
    /// `java`.
    pub java: Option<PathBuf>,
    /// `dotnet`.
    pub dotnet: Option<PathBuf>,
    /// `powershell` on Windows, `pwsh` on Linux.
    pub powershell: Option<PathBuf>,
    /// `bash` (Linux only).
    pub bash: Option<PathBuf>,
}

impl Interpreters {
    /// The defaults of this platform: the distribution paths on Linux, Windows PowerShell and
    /// the folder of the .NET installer on Windows. Java has no default on Windows.
    pub fn platform_default() -> Self {
        if cfg!(windows) {
            let root = std::env::var_os("SystemRoot")
                .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
            let programs = std::env::var_os("ProgramFiles")
                .map_or_else(|| PathBuf::from(r"C:\Program Files"), PathBuf::from);
            Self {
                java: None,
                dotnet: Some(programs.join("dotnet").join("dotnet.exe")),
                powershell: Some(
                    root.join("System32")
                        .join("WindowsPowerShell")
                        .join("v1.0")
                        .join("powershell.exe"),
                ),
                bash: None,
            }
        } else {
            Self {
                java: Some(PathBuf::from("/usr/bin/java")),
                dotnet: Some(PathBuf::from("/usr/bin/dotnet")),
                powershell: Some(PathBuf::from("/usr/bin/pwsh")),
                bash: Some(PathBuf::from("/usr/bin/bash")),
            }
        }
    }

    /// Checks every configured path is absolute and plain.
    pub fn validate(&self) -> Result<(), String> {
        for (name, path) in [
            ("java", &self.java),
            ("dotnet", &self.dotnet),
            ("powershell", &self.powershell),
            ("bash", &self.bash),
        ] {
            if let Some(path) = path
                && !plain_absolute(path)
            {
                return Err(format!(
                    "runtime.interpreters.{name}: must be an absolute path without `.` or `..`"
                ));
            }
        }
        Ok(())
    }

    /// The configured path of `interpreter`. Batch files run as the program itself, so
    /// [`Interpreter::Cmd`] never asks for a path.
    pub fn path(&self, interpreter: Interpreter) -> Result<&Path, LaunchPlanError> {
        let (name, path) = match interpreter {
            Interpreter::Java => ("java", &self.java),
            Interpreter::Dotnet => ("dotnet", &self.dotnet),
            Interpreter::Powershell => ("powershell", &self.powershell),
            Interpreter::Bash => ("bash", &self.bash),
            Interpreter::Cmd => ("cmd", &None),
        };
        path.as_deref().ok_or(LaunchPlanError::Interpreter(name))
    }
}

/// Placeholder values and port numbers of one start.
#[derive(Debug, Clone, Default)]
pub struct LaunchValues {
    /// Values the launch templates render.
    pub placeholders: PlaceholderValues,
    /// Port of each role, for readiness and query probes.
    pub ports: BTreeMap<PortRole, u16>,
    /// The server pushed a set of values for this server; false when only the install
    /// directory is known.
    pub pushed: bool,
}

impl LaunchValues {
    /// Values holding only the install directory.
    pub fn for_install_dir(install_dir: &str) -> Self {
        Self {
            placeholders: PlaceholderValues::default().with_install_dir(install_dir),
            ports: BTreeMap::new(),
            pushed: false,
        }
    }

    /// Adds the port of `role`, both as a placeholder and for probes.
    #[must_use]
    pub fn with_port(mut self, role: PortRole, port: u16) -> Self {
        self.placeholders = self.placeholders.with_port(role, port);
        self.ports.insert(role, port);
        self
    }
}

/// Where a start gets its placeholder values and ports. A start whose templates need a value
/// the source does not supply fails, naming the placeholder.
pub trait LaunchValueSource: fmt::Debug + Send + Sync + 'static {
    /// Values for starting `server` with `definition`.
    fn values<'a>(
        &'a self,
        server: &'a ServerRecord,
        definition: &'a Definition,
    ) -> BoxFuture<'a, Result<LaunchValues, String>>;
}

/// The values Woven knows by itself: the install directory. Ports, names and passwords are
/// not stored on the host yet.
#[derive(Debug, Default)]
pub struct RecordValues;

impl LaunchValueSource for RecordValues {
    fn values<'a>(
        &'a self,
        server: &'a ServerRecord,
        _definition: &'a Definition,
    ) -> BoxFuture<'a, Result<LaunchValues, String>> {
        Box::pin(std::future::ready(Ok(LaunchValues::for_install_dir(
            &server.install_dir,
        ))))
    }
}

/// Everything one start needs besides the launch identity.
#[derive(Clone)]
pub struct LaunchPlan {
    /// Absolute program.
    pub program: PathBuf,
    /// Arguments, one per entry.
    pub args: Vec<String>,
    /// Install directory: the server directory.
    pub install_dir: PathBuf,
    /// Game environment on top of nothing (Linux) or of the inherited names (Windows).
    pub env: BTreeMap<String, String>,
    /// Names the shim copies from its own environment.
    pub inherit_env: Vec<String>,
    /// The shim's stop spec. RCON stops become a signal stop here; Woven sends the RCON
    /// command first when it can.
    pub stop: ShimStopSpec,
    /// The RCON stop, when the definition stops over RCON.
    pub rcon_stop: Option<RconCommands>,
    /// How readiness is decided.
    pub readiness: ReadinessPlan,
    /// The query probe for health checks, with its port.
    pub query: Option<(QuerySpec, u16)>,
}

/// The commands of a stop over RCON.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RconCommands {
    /// Sent in order first.
    pub before: Vec<String>,
    /// How long to wait after them.
    pub wait: Duration,
    /// Stops the game.
    pub command: String,
}

impl fmt::Debug for LaunchPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Arguments and environment values may hold passwords.
        f.debug_struct("LaunchPlan")
            .field("program", &self.program)
            .field("args", &format_args!("<{} redacted>", self.args.len()))
            .field("install_dir", &self.install_dir)
            .field("env", &self.env.keys().collect::<Vec<_>>())
            .field("stop", &self.stop.method)
            .field("readiness", &self.readiness)
            .finish_non_exhaustive()
    }
}

/// Why a start could not be planned. Messages are safe to log and show.
#[derive(Debug, thiserror::Error)]
pub enum LaunchPlanError {
    /// The stored definition does not parse.
    #[error("the stored game definition cannot be read: {0}")]
    Definition(String),
    /// The definition fails validation or a template fails to render.
    #[error(transparent)]
    Launch(#[from] gw_gamedef::LaunchError),
    /// No launch step applies to this OS.
    #[error("the game definition has no launch step for {0:?}")]
    NoLaunchStep(Os),
    /// More launch steps apply than Woven runs per server.
    #[error(
        "the game definition has {0} launch steps for this OS; Woven runs at most {max} per server",
        max = MAX_EXTRA_STEPS + 1
    )]
    MultipleSteps(usize),
    /// A named interpreter is not configured.
    #[error("the game needs the {0} interpreter, which is not set in [runtime.interpreters]")]
    Interpreter(&'static str),
    /// The install directory is not a plain absolute path.
    #[error("the install directory is not an absolute path")]
    InstallDir,
    /// A launch step cannot start in the folder it names.
    #[error("the game cannot start in the folder `{dir}`: {reason}")]
    WorkingDir {
        /// The folder, relative to the install directory.
        dir: String,
        /// What is wrong with it.
        reason: String,
    },
    /// The folder for the user profile of the game cannot be used.
    #[error("the folder `{folder}` for the user profile of the game cannot be used: {reason}")]
    ProfileFolder {
        /// The folder, relative to the install directory.
        folder: String,
        /// What is wrong with it.
        reason: String,
    },
    /// The launch values could not be supplied.
    #[error("launch values: {0}")]
    Values(String),
}

/// The definition of `server`, parsed.
pub fn definition(server: &ServerRecord) -> Result<Definition, LaunchPlanError> {
    server
        .definition::<Definition>()
        .map_err(|e| LaunchPlanError::Definition(e.to_string()))
}

/// The graceful stop time of `server`'s definition, or [`DEFAULT_GRACEFUL_SECS`].
pub fn graceful_timeout(server: &ServerRecord) -> Duration {
    let secs = definition(server).map_or(DEFAULT_GRACEFUL_SECS, |d| d.stop.graceful_timeout_secs);
    Duration::from_secs(u64::from(secs))
}

/// Launch steps a server runs besides its primary step, at most.
pub const MAX_EXTRA_STEPS: u8 = gw_shim::spec::MAX_STEP_INDEX;

/// One launch step's process: what its shim runs.
#[derive(Clone)]
pub struct StepProcess {
    /// Launch step key.
    pub key: String,
    /// `None` for the primary step; otherwise the step's position among the other steps in
    /// start order, 1 to [`MAX_EXTRA_STEPS`]. It names the unit or job.
    pub index: Option<u8>,
    /// Absolute program.
    pub program: PathBuf,
    /// Folder inside the install directory the process starts in, as a relative path; the
    /// install directory itself when `None`.
    pub working_dir: Option<String>,
    /// Arguments, one per entry.
    pub args: Vec<String>,
    /// Game environment, as in [`LaunchPlan::env`].
    pub env: BTreeMap<String, String>,
    /// Names the shim copies from its own environment.
    pub inherit_env: Vec<String>,
    /// The shim's stop spec: the profile's for the primary; for the others the one of the step, or
    /// a signal stop, with the profile's graceful timeout.
    pub stop: ShimStopSpec,
}

impl StepProcess {
    /// The absolute folder the process starts in. A folder that is missing, or a link in its
    /// path, is refused: the game could otherwise read and write settings outside its server.
    pub fn working_dir(&self, install_dir: &Path) -> Result<PathBuf, LaunchPlanError> {
        let Some(dir) = &self.working_dir else {
            return Ok(install_dir.to_path_buf());
        };
        let refused = |reason: String| LaunchPlanError::WorkingDir {
            dir: dir.clone(),
            reason,
        };
        let root = Confined::open_root(install_dir).map_err(|e| refused(e.to_string()))?;
        for below in folders_to(dir) {
            if !is_real_folder(&root, below).map_err(refused)? {
                return Err(refused(format!("`{below}` does not exist")));
            }
        }
        Ok(join(install_dir, dir))
    }
}

/// `path` and every folder above it, from the top.
fn folders_to(path: &str) -> impl Iterator<Item = &str> {
    let above = path.match_indices('/').map(|(end, _)| &path[..end]);
    above.chain([path])
}

/// The relative `path` below `install_dir`, part by part so it gets the separators of the host.
fn join(install_dir: &Path, path: &str) -> PathBuf {
    let mut joined = install_dir.to_path_buf();
    joined.extend(path.split('/'));
    joined
}

/// Whether `rel` is there. Anything but a folder of its own is an error, a link above all.
fn is_real_folder(root: &Confined, rel: &str) -> Result<bool, String> {
    match root.kind(rel).map_err(|e| e.to_string())? {
        Some(EntryKind::Dir) => Ok(true),
        Some(EntryKind::Link) => Err(format!("`{rel}` is a link")),
        Some(_) => Err(format!("`{rel}` is not a folder")),
        None => Ok(false),
    }
}

impl fmt::Debug for StepProcess {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StepProcess")
            .field("key", &self.key)
            .field("index", &self.index)
            .field("program", &self.program)
            .field("args", &format_args!("<{} redacted>", self.args.len()))
            .field("env", &self.env.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// Every launch step of one start, from one set of launch values.
#[derive(Debug, Clone)]
pub struct LaunchSet {
    /// The steps in start order (ascending priority, ties in declaration order).
    pub steps: Vec<StepProcess>,
    /// Position of the primary step in `steps`.
    pub primary: usize,
    /// The primary step's plan: its process, stop, readiness and query probe.
    pub plan: LaunchPlan,
    /// The folders of the game's user profile inside the install directory, as relative paths.
    pub profile_folders: Vec<String>,
}

impl LaunchSet {
    /// Creates the folders of the user profile that are missing and gives them to the game.
    /// Windows answers a game that asks for one that is not there with an error.
    pub fn create_profile(&self, owner: &GameOwnerHandBack) -> Result<(), LaunchPlanError> {
        let install_dir = &self.plan.install_dir;
        for folder in &self.profile_folders {
            let refused = |reason: String| LaunchPlanError::ProfileFolder {
                folder: folder.clone(),
                reason,
            };
            let failed = |e: FsError| refused(e.to_string());
            let root = Confined::open_root(install_dir).map_err(failed)?;
            let mut created = false;
            for below in folders_to(folder) {
                if !is_real_folder(&root, below).map_err(refused)? {
                    root.create_dir_all(below).map_err(failed)?;
                    created = true;
                }
            }
            if created {
                owner
                    .hand_back(&root, folder)
                    .map_err(|e| refused(e.to_string()))?;
            }
        }
        Ok(())
    }

    /// The primary step's key.
    pub fn primary_key(&self) -> &str {
        &self.steps[self.primary].key
    }

    /// The steps besides the primary, in start order.
    pub fn others(&self) -> impl Iterator<Item = &StepProcess> {
        self.steps.iter().filter(|s| s.index.is_some())
    }
}

/// Builds the launch plan of `server`'s primary launch step for `os`; see [`build_set`].
pub fn build_plan(
    server: &ServerRecord,
    definition: &Definition,
    values: &LaunchValues,
    interpreters: &Interpreters,
    os: Os,
) -> Result<LaunchPlan, LaunchPlanError> {
    build_set(server, definition, values, interpreters, os).map(|set| set.plan)
}

/// Builds every launch step of `server` for `os` from one set of `values`.
///
/// Fails when the definition is invalid, a template needs a value `values` lacks, no or more
/// than [`MAX_EXTRA_STEPS`] + 1 launch steps apply, or a needed interpreter is not configured.
pub fn build_set(
    server: &ServerRecord,
    definition: &Definition,
    values: &LaunchValues,
    interpreters: &Interpreters,
    os: Os,
) -> Result<LaunchSet, LaunchPlanError> {
    let install_dir = PathBuf::from(&server.install_dir);
    if !plain_absolute(&install_dir) {
        return Err(LaunchPlanError::InstallDir);
    }
    let placeholders = values
        .placeholders
        .clone()
        .with_install_dir(server.install_dir.clone());
    let commands = build_launch(definition, os, &placeholders)?;
    let primary = match commands.len() {
        0 => return Err(LaunchPlanError::NoLaunchStep(os)),
        n if n > usize::from(MAX_EXTRA_STEPS) + 1 => {
            return Err(LaunchPlanError::MultipleSteps(n));
        }
        _ => primary_index(&commands).unwrap_or(0),
    };
    let folder = definition.profile_folder.as_ref();
    let profile = folder
        .and_then(|f| f.for_os(os))
        .map(|folder| UserProfile::new(&server.install_dir, folder, os));
    let graceful_timeout_secs = definition.stop.graceful_timeout_secs;
    let mut steps = Vec::with_capacity(commands.len());
    let mut next_index = 1_u8;
    let kit = StepKit {
        install_dir: &install_dir,
        interpreters,
        os,
        profile: profile.as_ref(),
    };
    for (position, command) in commands.into_iter().enumerate() {
        let index = if position == primary {
            None
        } else {
            let index = next_index;
            next_index += 1;
            Some(index)
        };
        let stop = definition
            .launch
            .iter()
            .find(|step| step.key == command.key)
            .and_then(|step| step.stop.clone())
            .unwrap_or_default()
            .with_timeout(graceful_timeout_secs);
        steps.push(kit.process(command, index, &stop)?);
    }
    let plan = primary_plan(definition, values, &install_dir, &steps[primary])?;
    steps[primary].stop = plan.stop.clone();
    Ok(LaunchSet {
        steps,
        primary,
        plan,
        profile_folders: profile.map_or_default(|p| p.folders),
    })
}

/// The step that runs before the first start of `server` on `os`, when its definition has one. It
/// gets the values, the profile folder and the environment of the other steps.
pub fn build_first_start(
    server: &ServerRecord,
    definition: &Definition,
    values: &LaunchValues,
    interpreters: &Interpreters,
    os: Os,
) -> Result<Option<StepProcess>, LaunchPlanError> {
    let install_dir = PathBuf::from(&server.install_dir);
    let placeholders = values
        .placeholders
        .clone()
        .with_install_dir(server.install_dir.clone());
    let Some(command) = gw_gamedef::build_first_start(definition, os, &placeholders)? else {
        return Ok(None);
    };
    let folder = definition.profile_folder.as_ref();
    let profile = folder
        .and_then(|f| f.for_os(os))
        .map(|folder| UserProfile::new(&server.install_dir, folder, os));
    let kit = StepKit {
        install_dir: &install_dir,
        interpreters,
        os,
        profile: profile.as_ref(),
    };
    let stop = StopSpec::default();
    // The definition counts this step among those of its system, so the last index is free.
    kit.process(command, Some(MAX_EXTRA_STEPS), &stop).map(Some)
}

/// What every step of a server has in common.
struct StepKit<'a> {
    install_dir: &'a Path,
    interpreters: &'a Interpreters,
    os: Os,
    profile: Option<&'a UserProfile>,
}

impl StepKit<'_> {
    fn process(
        &self,
        command: LaunchCommand,
        index: Option<u8>,
        stop: &StopSpec,
    ) -> Result<StepProcess, LaunchPlanError> {
        let program = match command.program {
            Program::InstallDir(_) => command
                .program
                .install_path(self.install_dir)
                .ok_or(LaunchPlanError::InstallDir)?,
            Program::Interpreter(interpreter) => self.interpreters.path(interpreter)?.to_path_buf(),
        };
        let (mut env, inherit_env) = base_env(self.install_dir, self.os);
        env.extend(self.profile.iter().flat_map(|p| p.env.clone()));
        env.extend(command.env);
        Ok(StepProcess {
            key: command.key,
            index,
            program,
            working_dir: command.working_dir,
            args: command.args,
            env,
            inherit_env,
            stop: shim_stop(stop),
        })
    }
}

/// What the shim does for `stop`. It has no RCON: that stop is Woven's, and the shim signals the
/// game when the unit or the host stops it.
fn shim_stop(stop: &StopSpec) -> ShimStopSpec {
    let stdin = stop.method == StopMethod::Stdin;
    ShimStopSpec {
        method: if stdin {
            ShimStopMethod::Stdin
        } else {
            ShimStopMethod::Signal
        },
        command: stop.command.clone().filter(|_| stdin),
        before: stop.before.iter().filter(|_| stdin).cloned().collect(),
        wait_secs: if stdin { stop.wait_secs } else { 0 },
        signal: match stop.signal {
            StopSignal::Sigterm => ShimStopSignal::Sigterm,
            StopSignal::Sigint => ShimStopSignal::Sigint,
        },
        graceful_timeout_secs: stop.graceful_timeout_secs,
    }
}

/// A folder of the install directory in the place of the user profile of the game account.
struct UserProfile {
    env: Vec<(String, String)>,
    folders: Vec<String>,
}

impl UserProfile {
    fn new(install_dir: &str, folder: &str, os: Os) -> Self {
        let owned = |name: &str, value: &str| (name.to_owned(), value.to_owned());
        if os == Os::Linux {
            return Self {
                env: vec![owned("HOME", &format!("{install_dir}/{folder}"))],
                folders: vec![folder.to_owned()],
            };
        }
        let home = format!("{install_dir}\\{}", folder.replace('/', "\\"));
        let local = format!("{home}\\AppData\\Local");
        let temp = format!("{local}\\Temp");
        let mut env = vec![
            owned("USERPROFILE", &home),
            owned("APPDATA", &format!("{home}\\AppData\\Roaming")),
            owned("LOCALAPPDATA", &local),
            owned("TEMP", &temp),
            owned("TMP", &temp),
        ];
        // The two halves of the same path; a share has no drive.
        if let Some((drive, path)) = home.split_at_checked(2).filter(|(d, _)| d.ends_with(':')) {
            env.push(owned("HOMEDRIVE", drive));
            env.push(owned("HOMEPATH", path));
        }
        let folders = ["AppData/Roaming", "AppData/Local/Temp", "Documents"]
            .map(|below| format!("{folder}/{below}"));
        Self {
            env,
            folders: folders.into(),
        }
    }
}

fn primary_plan(
    definition: &Definition,
    values: &LaunchValues,
    install_dir: &Path,
    process: &StepProcess,
) -> Result<LaunchPlan, LaunchPlanError> {
    let program = process.program.clone();
    let env = process.env.clone();
    let inherit_env = process.inherit_env.clone();
    let install_dir = install_dir.to_path_buf();

    let over_rcon = definition.stop.method == StopMethod::Rcon;
    let command = definition.stop.command.clone().filter(|_| over_rcon);
    let rcon_stop = command.map(|command| RconCommands {
        before: definition.stop.before.clone(),
        wait: Duration::from_secs(u64::from(definition.stop.wait_secs)),
        command,
    });
    let stop = shim_stop(&definition.stop);

    let query = definition
        .query
        .as_ref()
        .filter(|q| q.protocol != QueryProtocol::None)
        .and_then(|q| values.ports.get(&q.port_role).map(|port| (*q, *port)));
    let readiness = readiness_plan(definition, values, query.as_ref())?;

    Ok(LaunchPlan {
        program,
        args: process.args.clone(),
        install_dir,
        env,
        inherit_env,
        stop,
        rcon_stop,
        readiness,
        query,
    })
}

fn readiness_plan(
    definition: &Definition,
    values: &LaunchValues,
    query: Option<&(QuerySpec, u16)>,
) -> Result<ReadinessPlan, LaunchPlanError> {
    let mut checks = Vec::new();
    let mut unevaluable = Vec::new();
    for check in &definition.readiness.checks {
        match check {
            ReadinessCheck::Port { role } => {
                match (values.ports.get(role), definition.ports.get(*role)) {
                    (Some(port), Some(requirement)) => checks.push(ReadyCheck::Port {
                        port: *port,
                        protocol: requirement.protocol,
                    }),
                    _ => unevaluable.push(format!("port {role:?} has no number")),
                }
            }
            ReadinessCheck::Query => match query {
                Some((spec, port)) => checks.push(ReadyCheck::Query {
                    spec: *spec,
                    port: *port,
                }),
                None => unevaluable.push("the query probe has no port".to_owned()),
            },
            ReadinessCheck::LogRegex { pattern } => checks.push(ReadyCheck::Log(
                LogPattern::new(pattern).map_err(LaunchPlanError::Values)?,
            )),
        }
    }
    Ok(ReadinessPlan {
        checks,
        unevaluable,
        stall: Duration::from_secs(u64::from(definition.readiness.stall_timeout_secs)),
    })
}

/// The game's base environment: a fixed minimal set on Linux, the shim's own minimal set on
/// Windows (the names Windows networking and runtimes need).
fn base_env(install_dir: &Path, os: Os) -> (BTreeMap<String, String>, Vec<String>) {
    let mut env = BTreeMap::new();
    match os {
        Os::Linux => {
            env.insert("PATH".to_owned(), "/usr/local/bin:/usr/bin:/bin".to_owned());
            env.insert(
                "HOME".to_owned(),
                install_dir.to_string_lossy().into_owned(),
            );
            env.insert("LANG".to_owned(), "C.UTF-8".to_owned());
            (env, Vec::new())
        }
        Os::Windows => {
            let mut inherit: Vec<String> = super::isolation::WINDOWS_SHIM_ENV
                .iter()
                .map(|name| (*name).to_owned())
                .collect();
            inherit.push("PATH".to_owned());
            (env, inherit)
        }
    }
}

fn plain_absolute(path: &Path) -> bool {
    path.is_absolute()
        && path
            .components()
            .all(|c| !matches!(c, Component::ParentDir | Component::CurDir))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn install_dir() -> &'static str {
        if cfg!(windows) {
            r"C:\srv\one"
        } else {
            "/srv/one"
        }
    }

    fn server(definition: &serde_json::Value) -> ServerRecord {
        ServerRecord {
            server_id: "11111111-1111-4111-8111-000000000001".to_owned(),
            game_id: "test".to_owned(),
            install_dir: install_dir().to_owned(),
            desired_state: "stopped".to_owned(),
            actual_state: "stopped".to_owned(),
            build_version: None,
            definition_json: definition.to_string(),
            config_hash: String::new(),
            updated_at: 1,
        }
    }

    fn definition(launch: serde_json::Value, extra: serde_json::Value) -> serde_json::Value {
        let mut def = serde_json::Map::new();
        def.insert(
            "schema_version".to_owned(),
            gw_gamedef::SCHEMA_VERSION.into(),
        );
        def.insert("launch".to_owned(), launch);
        if let serde_json::Value::Object(extra) = extra {
            def.extend(extra);
        }
        serde_json::Value::Object(def)
    }

    fn planned(
        def: &serde_json::Value,
        values: &LaunchValues,
    ) -> Result<LaunchPlan, LaunchPlanError> {
        let server = server(def);
        let parsed = super::definition(&server)?;
        build_plan(
            &server,
            &parsed,
            values,
            &Interpreters {
                java: Some(PathBuf::from(if cfg!(windows) {
                    r"C:\java\bin\java.exe"
                } else {
                    "/opt/java/bin/java"
                })),
                dotnet: Some(PathBuf::from("/opt/dotnet/dotnet")),
                ..Interpreters::default()
            },
            Os::Linux,
        )
    }

    #[test]
    fn a_dotnet_step_runs_the_configured_dotnet() {
        let def = definition(
            serde_json::json!([{
                "key": "server",
                "executable": "tModLoader.dll",
                "interpreter": "dotnet",
                "interpreter_args": ["--roll-forward", "Major"],
                "args": ["-server", "-config", "serverconfig.txt"],
                "env": { "DOTNET_gcServer": "0" },
            }]),
            serde_json::json!({}),
        );
        let plan = planned(&def, &LaunchValues::for_install_dir(install_dir())).unwrap();
        assert_eq!(plan.program, Path::new("/opt/dotnet/dotnet"));
        let expected =
            "exec --roll-forward Major ./tModLoader.dll -server -config serverconfig.txt";
        assert_eq!(plan.args.join(" "), expected);
    }

    #[test]
    fn a_single_step_keeps_arguments_with_spaces_whole() {
        let def = definition(
            serde_json::json!([{
                "key": "server",
                "executable": "bin/server",
                "args": ["--name", "My Server Name", "--dir={{gw.install_dir}}"],
            }]),
            serde_json::json!({}),
        );
        let plan = planned(&def, &LaunchValues::for_install_dir(install_dir())).unwrap();
        assert_eq!(
            plan.program,
            Path::new(install_dir()).join("bin").join("server")
        );
        assert_eq!(
            plan.args,
            [
                "--name",
                "My Server Name",
                &format!("--dir={}", install_dir())
            ]
        );
        assert_eq!(plan.env["HOME"], install_dir());
        assert!(plan.readiness.checks.is_empty());
        assert_eq!(plan.stop.method, ShimStopMethod::Signal);
        assert_eq!(plan.stop.graceful_timeout_secs, DEFAULT_GRACEFUL_SECS);
    }

    #[test]
    fn the_user_profile_of_the_game_lies_in_the_install_dir() {
        let step = serde_json::json!([{ "key": "server", "executable": "server" }]);
        let folders = serde_json::json!({ "windows": "data/profile", "linux": "data/profile" });
        let plain = definition(step.clone(), serde_json::json!({}));
        let own = definition(step, serde_json::json!({ "profile_folder": folders }));
        let set = |def: &serde_json::Value, install_dir: &str, os: Os| {
            let mut server = server(def);
            install_dir.clone_into(&mut server.install_dir);
            let parsed = super::definition(&server).unwrap();
            let values = LaunchValues::for_install_dir(install_dir);
            build_set(&server, &parsed, &values, &Interpreters::default(), os).unwrap()
        };
        let set_for = |def: &serde_json::Value, os: Os| set(def, install_dir(), os);
        for os in [Os::Windows, Os::Linux] {
            let env = &set_for(&own, os).plan.env;
            for name in gw_gamedef::profile_variables(os) {
                let split = ["HOMEDRIVE", "HOMEPATH"].contains(name);
                if !split || cfg!(windows) {
                    let value = &env[*name];
                    assert!(split || value.starts_with(install_dir()), "{name}={value}");
                }
            }
        }
        assert_eq!(
            set_for(&own, Os::Linux).plan.env["HOME"],
            format!("{}/data/profile", install_dir())
        );
        assert_eq!(set_for(&plain, Os::Linux).plan.env["HOME"], install_dir());
        assert_eq!(set_for(&plain, Os::Windows).plan.env.len(), 0);

        #[cfg(windows)]
        {
            let env = set_for(&own, Os::Windows).plan.env;
            assert_eq!(env["HOMEDRIVE"], "C:");
            assert_eq!(env["HOMEPATH"], r"\srv\one\data\profile");
            assert_eq!(
                env["LOCALAPPDATA"],
                r"C:\srv\one\data\profile\AppData\Local"
            );
            let share = set(&own, r"\\host\share\one", Os::Windows).plan.env;
            assert!(!share.contains_key("HOMEDRIVE"));
        }
    }

    /// Unreal Engine and .NET ask Windows for these folders and do not read the environment.
    #[cfg(windows)]
    #[test]
    fn windows_itself_answers_with_the_folders_of_that_profile() {
        let dir = tempfile::tempdir().unwrap();
        let install = dir.path().to_string_lossy().into_owned();
        let mut server = server(&definition(
            serde_json::json!([{ "key": "server", "executable": "server.exe" }]),
            serde_json::json!({ "profile_folder": { "windows": "profile" } }),
        ));
        server.install_dir.clone_from(&install);
        let parsed = super::definition(&server).unwrap();
        let values = LaunchValues::for_install_dir(&install);
        let interpreters = Interpreters::default();
        let set = build_set(&server, &parsed, &values, &interpreters, Os::Windows).unwrap();
        set.create_profile(&GameOwnerHandBack::default()).unwrap();
        let script = "[Environment]::GetFolderPath('LocalApplicationData'); \
                      [Environment]::GetFolderPath('ApplicationData'); \
                      [Environment]::GetFolderPath('MyDocuments')";
        let output = std::process::Command::new("powershell.exe")
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                script,
            ])
            .env_clear()
            .envs(
                set.plan
                    .inherit_env
                    .iter()
                    .filter_map(|name| std::env::var(name).ok().map(|value| (name.clone(), value))),
            )
            .envs(&set.plan.env)
            .output()
            .unwrap();
        let answered = String::from_utf8_lossy(&output.stdout).into_owned();
        let folders: Vec<&str> = answered.lines().map(str::trim).collect();
        let profile = format!(r"{install}\profile");
        assert_eq!(
            folders,
            [
                format!(r"{profile}\AppData\Local"),
                format!(r"{profile}\AppData\Roaming"),
                format!(r"{profile}\Documents"),
            ],
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn interpreters_come_from_the_allowlist() {
        let def = definition(
            serde_json::json!([{
                "key": "server",
                "executable": "server.jar",
                "interpreter": "java",
                "interpreter_args": ["-Xmx1G"],
                "args": ["nogui"],
            }]),
            serde_json::json!({}),
        );
        let plan = planned(&def, &LaunchValues::for_install_dir(install_dir())).unwrap();
        assert!(
            plan.program
                .ends_with(if cfg!(windows) { "java.exe" } else { "java" })
        );
        assert_eq!(plan.args, ["-Xmx1G", "-jar", "./server.jar", "nogui"]);

        let bash = definition(
            serde_json::json!([{
                "key": "server",
                "executable": "start.sh",
                "interpreter": "bash",
                "os": "linux",
            }]),
            serde_json::json!({}),
        );
        let err = planned(&bash, &LaunchValues::for_install_dir(install_dir())).unwrap_err();
        assert!(matches!(err, LaunchPlanError::Interpreter("bash")), "{err}");
    }

    fn plan_set(def: &serde_json::Value) -> LaunchSet {
        let server = server(def);
        let parsed = super::definition(&server).unwrap();
        build_set(
            &server,
            &parsed,
            &LaunchValues::for_install_dir(install_dir()),
            &Interpreters::default(),
            Os::Linux,
        )
        .unwrap()
    }

    #[test]
    fn a_step_gets_its_own_stop_and_rcon_stays_with_the_game() {
        let steps = serde_json::json!([
            {"key": "caves", "executable": "s", "priority": 1,
             "stop": {"method": "stdin", "command": "down", "before": ["save"], "wait_secs": 2}},
            {"key": "helper", "executable": "s", "priority": 2, "stop": {"signal": "sigint"}},
            {"key": "game", "executable": "s", "priority": 3},
        ]);
        let stop = serde_json::json!({"stop": {
            "method": "rcon", "command": "/stop", "before": ["/save"], "wait_secs": 3,
            "graceful_timeout_secs": 40,
        }});
        let set = plan_set(&definition(steps, stop));
        let [caves, helper, game] = &set.steps[..] else {
            panic!("three steps");
        };
        assert_eq!(caves.stop.method, ShimStopMethod::Stdin);
        assert_eq!(caves.stop.command.as_deref(), Some("down"));
        assert_eq!(
            (&caves.stop.before[..], caves.stop.wait_secs),
            (&["save".to_owned()][..], 2)
        );
        assert_eq!(caves.stop.graceful_timeout_secs, 40);
        assert_eq!(helper.stop.signal, ShimStopSignal::Sigint);
        // The shim of the game has no RCON, so it signals.
        assert_eq!(game.stop.method, ShimStopMethod::Signal);
        assert!(game.stop.before.is_empty() && game.stop.wait_secs == 0);
        let rcon = set.plan.rcon_stop.unwrap();
        assert_eq!(
            (rcon.before, rcon.command),
            (vec!["/save".to_owned()], "/stop".to_owned())
        );
        assert_eq!(rcon.wait, Duration::from_secs(3));
    }

    #[test]
    fn several_steps_plan_in_start_order_with_the_primary_last_or_marked() {
        let def = definition(
            serde_json::json!([
                {"key": "game", "executable": "game", "priority": 9},
                {"key": "db", "executable": "db", "priority": 1},
                {"key": "proxy", "executable": "proxy", "priority": 1},
            ]),
            serde_json::json!({"stop": {"method": "stdin", "command": "quit", "graceful_timeout_secs": 20}}),
        );
        let set = plan_set(&def);
        let keys: Vec<(&str, Option<u8>)> = set
            .steps
            .iter()
            .map(|s| (s.key.as_str(), s.index))
            .collect();
        assert_eq!(keys, [("db", Some(1)), ("proxy", Some(2)), ("game", None)]);
        assert_eq!(set.primary_key(), "game");
        assert_eq!(set.plan.program, Path::new(install_dir()).join("game"));
        // Only the primary gets the profile's stop; the others a signal stop with its timeout.
        assert_eq!(set.steps[2].stop.method, ShimStopMethod::Stdin);
        assert_eq!(set.steps[0].stop.method, ShimStopMethod::Signal);
        assert_eq!(set.steps[0].stop.command, None);
        assert_eq!(set.steps[0].stop.graceful_timeout_secs, 20);
        assert_eq!(set.others().count(), 2);

        let signal = |stop: serde_json::Value| {
            let steps = serde_json::json!([
                {"key": "game", "executable": "game", "primary": true},
                {"key": "db", "executable": "db"},
            ]);
            let set = plan_set(&definition(steps, serde_json::json!({ "stop": stop })));
            let mut signals = set.steps.iter().map(|s| (s.index, s.stop.signal));
            (signals.next().unwrap(), signals.next().unwrap())
        };
        // The signal of the profile is for the game, also after a stop command over RCON.
        for stop in [
            serde_json::json!({"method": "signal", "signal": "sigint"}),
            serde_json::json!({"method": "rcon", "command": "quit", "signal": "sigint"}),
        ] {
            assert_eq!(
                signal(stop),
                (
                    (None, ShimStopSignal::Sigint),
                    (Some(1), ShimStopSignal::Sigterm)
                )
            );
        }

        let marked = definition(
            serde_json::json!([
                {"key": "game", "executable": "game", "priority": 1, "primary": true},
                {"key": "tail", "executable": "tail", "priority": 2},
            ]),
            serde_json::json!({}),
        );
        let set = plan_set(&marked);
        assert_eq!(set.primary, 0);
        assert_eq!(set.steps[1].index, Some(1));

        let single = definition(
            serde_json::json!([{"key": "server", "executable": "server"}]),
            serde_json::json!({}),
        );
        let set = plan_set(&single);
        assert_eq!(
            (set.steps.len(), set.primary, set.steps[0].index),
            (1, 0, None)
        );
    }

    #[test]
    fn a_missing_value_is_named() {
        let def = definition(
            serde_json::json!([{
                "key": "server",
                "executable": "server",
                "args": ["--port={{gw.game_port}}"],
            }]),
            serde_json::json!({"ports": {"ports": [{"role": "game", "protocol": "tcp"}]}}),
        );
        let err = planned(&def, &LaunchValues::for_install_dir(install_dir())).unwrap_err();
        assert!(err.to_string().contains("game_port"), "{err}");
        let plan = planned(
            &def,
            &LaunchValues::for_install_dir(install_dir()).with_port(PortRole::Game, 27015),
        )
        .unwrap();
        assert_eq!(plan.args, ["--port=27015"]);
    }

    #[test]
    fn stop_and_readiness_follow_the_definition() {
        let def = definition(
            serde_json::json!([{"key": "server", "executable": "server"}]),
            serde_json::json!({
                "stop": {"method": "stdin", "command": "quit", "graceful_timeout_secs": 30},
                "ports": {"ports": [
                    {"role": "game", "protocol": "udp"},
                    {"role": "query", "protocol": "udp"},
                ]},
                "query": {"protocol": "a2s", "port_role": "query"},
                "readiness": {
                    "checks": [
                        {"type": "port", "role": "game"},
                        {"type": "query"},
                        {"type": "log_regex", "pattern": "^Done \\("},
                    ],
                    "stall_timeout_secs": 120,
                },
            }),
        );
        let values = LaunchValues::for_install_dir(install_dir()).with_port(PortRole::Game, 2456);
        let plan = planned(&def, &values).unwrap();
        assert_eq!(plan.stop.method, ShimStopMethod::Stdin);
        assert_eq!(plan.stop.command.as_deref(), Some("quit"));
        assert_eq!(plan.stop.graceful_timeout_secs, 30);
        assert_eq!(plan.readiness.stall, Duration::from_secs(120));
        // The query port has no number, so the query check cannot be evaluated.
        assert_eq!(plan.readiness.checks.len(), 2);
        assert_eq!(plan.readiness.unevaluable.len(), 1);
        assert!(plan.query.is_none());

        let rcon = definition(
            serde_json::json!([{"key": "server", "executable": "server"}]),
            serde_json::json!({"stop": {"method": "rcon", "command": "save-all"}}),
        );
        let plan = planned(&rcon, &values).unwrap();
        assert_eq!(plan.stop.method, ShimStopMethod::Signal);
        let rcon = plan.rcon_stop.unwrap();
        assert_eq!(
            (rcon.command.as_str(), rcon.wait),
            ("save-all", Duration::ZERO)
        );
    }

    #[test]
    fn graceful_timeout_falls_back_for_an_unreadable_definition() {
        let server = server(&serde_json::json!({"id": "x"}));
        assert_eq!(
            graceful_timeout(&server),
            Duration::from_secs(u64::from(DEFAULT_GRACEFUL_SECS))
        );
    }
}
