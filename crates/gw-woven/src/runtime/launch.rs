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
use gw_common::paths::Confined;
use gw_gamedef::{
    Definition, Interpreter, Os, PlaceholderValues, PortRole, Program, QueryProtocol, QuerySpec,
    ReadinessCheck, StopMethod, StopSignal, build_launch, primary_index,
};
use gw_shim::spec::{
    StopMethod as ShimStopMethod, StopSignal as ShimStopSignal, StopSpec as ShimStopSpec,
};

use super::readiness::{LogPattern, ReadinessPlan, ReadyCheck};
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
    /// The RCON stop command, when the definition stops over RCON.
    pub rcon_stop: Option<String>,
    /// How readiness is decided.
    pub readiness: ReadinessPlan,
    /// The query probe for health checks, with its port.
    pub query: Option<(QuerySpec, u16)>,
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
    /// The shim's stop spec: the profile's for the primary, a signal stop with the profile's
    /// graceful timeout for the others.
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
        let mut path = install_dir.to_path_buf();
        let mut below = String::new();
        for part in dir.split('/') {
            if !below.is_empty() {
                below.push('/');
            }
            below.push_str(part);
            path.push(part);
            match root.kind(&below).map_err(|e| refused(e.to_string()))? {
                Some(EntryKind::Dir) => {}
                Some(EntryKind::Link) => return Err(refused(format!("`{below}` is a link"))),
                Some(_) => return Err(refused(format!("`{below}` is not a folder"))),
                None => return Err(refused(format!("`{below}` does not exist"))),
            }
        }
        Ok(path)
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
}

impl LaunchSet {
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
    let graceful_timeout_secs = definition.stop.graceful_timeout_secs;
    let mut steps = Vec::with_capacity(commands.len());
    let mut next_index = 1_u8;
    for (position, command) in commands.into_iter().enumerate() {
        let index = if position == primary {
            None
        } else {
            let index = next_index;
            next_index += 1;
            Some(index)
        };
        let program = match command.program {
            Program::InstallDir(_) => command
                .program
                .install_path(&install_dir)
                .ok_or(LaunchPlanError::InstallDir)?,
            Program::Interpreter(interpreter) => interpreters.path(interpreter)?.to_path_buf(),
        };
        let (mut env, inherit_env) = base_env(&install_dir, os);
        env.extend(command.env);
        steps.push(StepProcess {
            key: command.key,
            index,
            program,
            working_dir: command.working_dir,
            args: command.args,
            env,
            inherit_env,
            stop: ShimStopSpec {
                method: ShimStopMethod::Signal,
                command: None,
                signal: ShimStopSignal::default(),
                graceful_timeout_secs,
            },
        });
    }
    let plan = primary_plan(definition, values, &install_dir, &steps[primary])?;
    steps[primary].stop = plan.stop.clone();
    Ok(LaunchSet {
        steps,
        primary,
        plan,
    })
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

    let (method, stop_command, rcon_stop) = match definition.stop.method {
        StopMethod::Signal => (ShimStopMethod::Signal, None, None),
        StopMethod::Stdin => (ShimStopMethod::Stdin, definition.stop.command.clone(), None),
        StopMethod::Rcon => (
            ShimStopMethod::Signal,
            None,
            definition.stop.command.clone(),
        ),
    };
    let stop = ShimStopSpec {
        method,
        command: stop_command,
        signal: match definition.stop.signal {
            StopSignal::Sigterm => ShimStopSignal::Sigterm,
            StopSignal::Sigint => ShimStopSignal::Sigint,
        },
        graceful_timeout_secs: definition.stop.graceful_timeout_secs,
    };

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
        assert_eq!(plan.rcon_stop.as_deref(), Some("save-all"));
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
