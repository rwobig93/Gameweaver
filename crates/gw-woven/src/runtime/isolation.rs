//! Game process isolation: game servers run as the dedicated low-privilege account
//! `gameweaver-game`, detached from Woven, and their files follow one ownership policy
//! (docs/dev/adr/0002-game-process-isolation.md, docs/dev/adr/0003-persistent-game-processes.md).
//!
//! Two launch modes:
//!
//! - [`IsolationLauncher::prepare_server`] / [`IsolationLauncher::launch_server`]: a game
//!   server under `gw-shim`, owned by the OS service manager so it outlives Woven. Linux starts
//!   the template unit `gw-game@<id>.service` through `systemctl` (polkit grants Woven only
//!   start, stop and kill on that template); Windows starts the shim as the game account with
//!   `CreateProcessAsUserW` inside the named per-server Job Object `Global\gameweaver-<id>`.
//! - [`IsolationLauncher::run_task`]: a short-lived child of Woven (backups, restores,
//!   `SteamCMD`) that dies with Woven and runs as the account it needs ([`RunAs`]).
//!
//! The launch is two-phase so the runtime record is stored before the shim can dial:
//! `prepare_server` returns a [`PendingLaunch`] whose record the caller stores
//! (`RuntimeRepo::register_launch`), then [`PendingLaunch::start`] lets the shim run.
//! Dropping a pending launch undoes it.
//!
//! Ownership ([`GameOwnerHandBack`], [`check_drift`], [`repair_permissions`]): every server
//! directory grants the game account read and write without changing file owners, because an
//! unprivileged Woven cannot `chown` to another account. Linux uses the shared group
//! `gameweaver-game` (set-group-id directories, group read-write modes and a default ACL);
//! Windows uses an inheritable `Modify` entry for the game account on `servers_root`.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use gw_shim::spec::LaunchSpec;
use serde::Deserialize;
use tokio::io::{AsyncRead, AsyncWrite};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::RuntimeError;
use crate::exec::handlers::config_apply::OwnershipHandBack;
use crate::state::{RuntimeKind, RuntimeRecord, RuntimeRepo, StateError, StepRef};

#[cfg(unix)]
use super::isolation_linux as platform;
#[cfg(windows)]
use super::isolation_windows as platform;

#[cfg(unix)]
pub use super::isolation_linux::{LinuxAccounts, SystemdUnits, prepare_runtime_dir};
#[cfg(windows)]
pub use super::isolation_windows::{
    GameCredential, MODIFY, READ_EXECUTE, ServerJob, WindowsAccounts, prepare_layout,
    prepare_steam_layout, process_owner_sid,
};
#[cfg(windows)]
pub use super::isolation_windows_ffi::JobReadback;

/// The account game servers run as.
pub const GAME_ACCOUNT: &str = "gameweaver-game";
/// The account `SteamCMD` runs as (ADR 0003); never the game account.
pub const STEAM_ACCOUNT: &str = "gameweaver-steam";
/// Woven's own account on Linux.
pub const WOVEN_ACCOUNT: &str = "gameweaver-woven";
/// Seconds the unit's stop timeout must exceed the graceful stop timeout by, so the shim can
/// kill the game, write `last-exit.json` and report before systemd sends `SIGKILL`.
pub const STOP_MARGIN_SECS: u64 = 15;
/// `TimeoutStopSec` of the packaged template unit.
pub const TEMPLATE_TIMEOUT_STOP_SECS: u64 = 90;

/// The systemd unit of `server_id`: `gw-game@<id>.service`.
pub fn unit_name(server_id: Uuid) -> String {
    format!("gw-game@{}.service", server_id.as_hyphenated())
}

/// The server id in a `gw-game@<id>.service` or `gw-game@<id>-s<n>.service` name, or `None`
/// for any other name.
pub fn server_of_unit(unit: &str) -> Option<Uuid> {
    instance_of_unit(unit).map(|i| i.server_id)
}

/// The instance a game unit name stands for. Only the canonical lowercase hyphenated id,
/// optionally with `-s1` to `-s3`, names one; the polkit rule matches exactly these forms.
pub fn instance_of_unit(unit: &str) -> Option<Instance> {
    let name = unit.strip_prefix("gw-game@")?.strip_suffix(".service")?;
    let (server_id, step) = gw_shim::spec::parse_instance(name)?;
    Some(Instance { server_id, step })
}

/// The named per-server Job Object on Windows: `Global\gameweaver-<id>`.
pub fn job_name(server_id: Uuid) -> String {
    format!(r"Global\gameweaver-{}", server_id.as_hyphenated())
}

/// One launch of a server as the OS knows it: the primary launch step, or another step by
/// its start-order index (1 to 3). Each is its own unit (Linux) or job (Windows), named from
/// the server id and the index, never from anything a definition chooses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Instance {
    /// The server.
    pub server_id: Uuid,
    /// `None` for the primary step, else the step's index in start order.
    pub step: Option<u8>,
}

impl From<Uuid> for Instance {
    fn from(server_id: Uuid) -> Self {
        Self::primary(server_id)
    }
}

impl Instance {
    /// The primary launch step of `server_id`.
    pub const fn primary(server_id: Uuid) -> Self {
        Self {
            server_id,
            step: None,
        }
    }

    /// Launch step `index` (1 to 3) of `server_id`.
    pub const fn step(server_id: Uuid, index: u8) -> Self {
        Self {
            server_id,
            step: Some(index),
        }
    }

    /// The instance of a launch spec.
    pub fn of_spec(spec: &LaunchSpec) -> Self {
        Self {
            server_id: spec.server_id,
            step: spec.step.as_ref().map(|s| s.index),
        }
    }

    /// The runtime record of a new launch from `spec`: server, launch and kind, and the
    /// step reference and console log path. The OS identity fields are left to the caller.
    pub fn new_record(spec: &LaunchSpec, kind: RuntimeKind) -> RuntimeRecord {
        let mut record = RuntimeRecord::new(
            spec.server_id.to_string(),
            spec.launch_id.to_string(),
            kind,
            crate::state::unix_now(),
        );
        record.step = spec.step.as_ref().map(|s| StepRef {
            key: s.key.clone(),
            index: s.index,
            channel_id: s.channel_id.to_string(),
        });
        record.console_log_path = Some(
            spec.state_dir()
                .join("console.log")
                .to_string_lossy()
                .into_owned(),
        );
        record
    }

    /// The instance of a runtime record.
    pub fn of_record(record: &RuntimeRecord) -> Option<Self> {
        let server_id = Uuid::parse_str(&record.server_id).ok()?;
        Some(Self {
            server_id,
            step: record.step.as_ref().map(|s| s.index),
        })
    }

    /// `<id>` or `<id>-s<n>`: the unit instance, the spec directory and secret file names.
    pub fn name(&self) -> String {
        gw_shim::spec::instance_name(self.server_id, self.step)
    }

    /// `gw-game@<id>.service` or `gw-game@<id>-s<n>.service`.
    pub fn unit_name(&self) -> String {
        format!("gw-game@{}.service", self.name())
    }

    /// `Global\gameweaver-<id>` or `Global\gameweaver-<id>-s<n>`.
    pub fn job_name(&self) -> String {
        format!(r"Global\gameweaver-{}", self.name())
    }
}

/// The stop timeout a unit needs for a graceful stop of `graceful_secs`.
pub const fn required_stop_timeout(graceful_secs: u32) -> Duration {
    Duration::from_secs(graceful_secs as u64 + STOP_MARGIN_SECS)
}

/// How game processes are isolated on this host (`[runtime] isolation` in `woven.toml`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IsolationMode {
    /// Game processes run as `gameweaver-game`.
    #[default]
    Dedicated,
    /// Game processes run as Woven's account, still detached from Woven. Only with explicit
    /// configuration; the host page shows [`IsolationMode::host_warning`].
    None,
}

impl IsolationMode {
    /// The red host warning for a weakened mode.
    pub const fn host_warning(self) -> Option<&'static str> {
        match self {
            Self::Dedicated => None,
            Self::None => Some(
                "Game isolation is off: game servers run as the Woven account and can read Woven's identity, state and backups",
            ),
        }
    }

    /// The account the game template must run as in this mode.
    pub const fn game_account(self) -> &'static str {
        match self {
            Self::Dedicated => GAME_ACCOUNT,
            Self::None => WOVEN_ACCOUNT,
        }
    }
}

/// The account a short-lived task runs as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunAs {
    /// The game account, for work inside server directories that must not run as Woven.
    GameUser,
    /// Woven's own account: backups and restores. Never for code from a game or a mod.
    Woven,
    /// The `SteamCMD` account `gameweaver-steam` (ADR 0003).
    Steam,
}

impl RunAs {
    /// The account name.
    pub const fn account(self) -> &'static str {
        match self {
            Self::GameUser => GAME_ACCOUNT,
            Self::Woven => WOVEN_ACCOUNT,
            Self::Steam => STEAM_ACCOUNT,
        }
    }
}

/// Per-server resource limits. On Windows they are set on the server's job; on Linux the
/// limits come from the template unit and its drop-ins (ADR 0003 rejects granting Woven
/// `set-property`), so a launch that asks for limits there is refused.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResourceLimits {
    /// Memory for all processes of the server together, in bytes.
    pub memory_max_bytes: Option<u64>,
    /// CPU time as a percentage of the whole machine, 1 to 100.
    pub cpu_percent: Option<u32>,
    /// Processes alive at once.
    pub max_processes: Option<u32>,
}

impl ResourceLimits {
    /// Smallest memory limit accepted: below it a game cannot even load its runtime.
    pub const MIN_MEMORY_BYTES: u64 = 32 * 1024 * 1024;

    /// Whether any limit is set.
    pub const fn is_empty(&self) -> bool {
        self.memory_max_bytes.is_none()
            && self.cpu_percent.is_none()
            && self.max_processes.is_none()
    }

    /// Checks the ranges.
    pub fn validate(&self) -> Result<(), IsolationError> {
        if let Some(bytes) = self.memory_max_bytes
            && bytes < Self::MIN_MEMORY_BYTES
        {
            return Err(IsolationError::Invalid(format!(
                "memory limit {bytes} is below {} bytes",
                Self::MIN_MEMORY_BYTES
            )));
        }
        if let Some(percent) = self.cpu_percent
            && !(1..=100).contains(&percent)
        {
            return Err(IsolationError::Invalid(format!(
                "CPU limit {percent}% is not between 1 and 100"
            )));
        }
        if self.max_processes == Some(0) {
            return Err(IsolationError::Invalid(
                "process limit must be at least 1".to_owned(),
            ));
        }
        Ok(())
    }
}

/// One server launch: the spec the shim reads, the per-launch IPC secret and the limits.
pub struct ServerLaunch {
    /// The launch spec, validated again before it is written.
    pub spec: LaunchSpec,
    /// The per-launch IPC secret (32 random bytes); never in argv, environment or the spec.
    pub secret: Zeroizing<Vec<u8>>,
    /// Resource limits (Windows only; see [`ResourceLimits`]).
    pub limits: ResourceLimits,
}

impl fmt::Debug for ServerLaunch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerLaunch")
            .field("server_id", &self.spec.server_id)
            .field("launch_id", &self.spec.launch_id)
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

/// A short-lived task: an absolute program run directly, never through a shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskSpec {
    /// Absolute path of the program.
    pub program: PathBuf,
    /// Arguments, one per entry.
    pub args: Vec<String>,
    /// Absolute working directory.
    pub cwd: PathBuf,
    /// The whole environment of the task; Woven's own environment is not passed on.
    pub env: BTreeMap<String, String>,
    /// Give the task a stdin pipe; otherwise stdin is empty.
    pub stdin: bool,
}

impl TaskSpec {
    /// A task running `program` in `cwd` with no arguments, environment or stdin.
    pub fn new(program: impl Into<PathBuf>, cwd: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            cwd: cwd.into(),
            env: BTreeMap::new(),
            stdin: false,
        }
    }

    /// Checks paths, arguments and environment names.
    pub fn validate(&self) -> Result<(), IsolationError> {
        for (what, path) in [("program", &self.program), ("cwd", &self.cwd)] {
            if !path.is_absolute() {
                return Err(IsolationError::Invalid(format!(
                    "task {what} {} is not absolute",
                    path.display()
                )));
            }
        }
        if self.args.iter().any(|a| a.contains('\0')) {
            return Err(IsolationError::Invalid(
                "a task argument holds NUL".to_owned(),
            ));
        }
        for (name, value) in &self.env {
            if name.is_empty() || name.contains(['=', '\0']) || value.contains('\0') {
                return Err(IsolationError::Invalid(format!(
                    "task environment entry `{name}` is not valid"
                )));
            }
        }
        Ok(())
    }
}

/// How a task ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskExit {
    /// Exit code, when it exited normally.
    pub code: Option<i32>,
    /// Signal that ended it (Unix).
    pub signal: Option<i32>,
}

impl TaskExit {
    /// Whether it exited with code 0.
    pub const fn success(self) -> bool {
        matches!(self.code, Some(0))
    }
}

/// A pipe to a task's stdin.
pub type TaskWriter = Pin<Box<dyn AsyncWrite + Send>>;
/// A pipe from a task's stdout or stderr.
pub type TaskReader = Pin<Box<dyn AsyncRead + Send>>;

/// A running short-lived task. Dropping it kills the task and everything it started.
pub struct TaskChild {
    /// Stdin, when [`TaskSpec::stdin`] was set.
    pub stdin: Option<TaskWriter>,
    /// Stdout.
    pub stdout: Option<TaskReader>,
    /// Stderr.
    pub stderr: Option<TaskReader>,
    pid: u32,
    process: platform::TaskProcess,
}

impl fmt::Debug for TaskChild {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TaskChild")
            .field("pid", &self.pid)
            .finish_non_exhaustive()
    }
}

impl TaskChild {
    pub(super) fn new(
        pid: u32,
        process: platform::TaskProcess,
        stdin: Option<TaskWriter>,
        stdout: Option<TaskReader>,
        stderr: Option<TaskReader>,
    ) -> Self {
        Self {
            stdin,
            stdout,
            stderr,
            pid,
            process,
        }
    }

    /// The task's process id.
    pub const fn id(&self) -> u32 {
        self.pid
    }

    /// Waits for the task to end.
    pub async fn wait(&mut self) -> io::Result<TaskExit> {
        self.process.wait().await
    }

    /// Kills the task and every process it started.
    pub fn kill(&mut self) -> io::Result<()> {
        self.process.kill()
    }
}

/// A launch the caller still has to store and start; see [`IsolationLauncher::prepare_server`].
/// Dropping it without [`start`](Self::start) undoes it (Windows: the suspended shim is
/// terminated; Linux: the secret and spec files are removed).
#[derive(Debug)]
pub struct PendingLaunch {
    record: RuntimeRecord,
    inner: platform::Pending,
}

impl PendingLaunch {
    pub(super) const fn new(record: RuntimeRecord, inner: platform::Pending) -> Self {
        Self { record, inner }
    }

    /// The runtime record to store before [`start`](Self::start). On Windows it is complete;
    /// on Linux `invocation_id` and `main_pid` are filled in by `start`.
    pub const fn record(&self) -> &RuntimeRecord {
        &self.record
    }

    /// Lets the shim run (Linux `StartUnit`, Windows `ResumeThread`) and returns the final
    /// record.
    pub async fn start(self) -> Result<RuntimeRecord, IsolationError> {
        self.inner.start(self.record).await
    }
}

/// Where the launcher reads and writes, and in which mode.
#[derive(Debug, Clone)]
pub struct IsolationConfig {
    /// Isolation mode.
    pub mode: IsolationMode,
    /// Parent of every server directory.
    pub servers_root: PathBuf,
    /// Backup archives; never reachable by the game account.
    pub backups_root: PathBuf,
    /// Woven's state directory.
    pub state_dir: PathBuf,
    /// Linux: Woven's runtime directory holding `runtime.sock` and the launch specs
    /// (`/run/gameweaver-woven`, `RuntimeDirectory=` of the Woven unit).
    pub runtime_dir: PathBuf,
    /// Linux: where Woven writes the per-launch secret the unit loads with
    /// `LoadCredential=` (`/var/lib/gameweaver-woven/launch`).
    pub secret_dir: PathBuf,
    /// Windows: `%ProgramData%\Gameweaver\Woven`; the versioned shims live in
    /// `runtime\shim` and launch specs in `runtime\launch`.
    pub woven_root: PathBuf,
    /// Windows: the shim shipped next to Woven, copied into the versioned shim directory.
    pub shim_source: PathBuf,
}

/// Linux runtime directory of the packaged Woven unit.
pub const LINUX_RUNTIME_DIR: &str = "/run/gameweaver-woven";
/// Linux directory of the per-launch secrets named by the template's `LoadCredential=`.
pub const LINUX_SECRET_DIR: &str = "/var/lib/gameweaver-woven/launch";

impl IsolationConfig {
    /// The packaged layout for Woven's paths and configuration.
    pub fn from_woven(
        paths: &crate::paths::WovenPaths,
        config: &crate::config::WovenConfig,
    ) -> Self {
        let woven_root = paths
            .state_dir
            .parent()
            .map_or_else(|| paths.state_dir.clone(), Path::to_path_buf);
        let shim_source = std::env::current_exe()
            .ok()
            .and_then(|exe| {
                exe.parent()
                    .map(|dir| dir.join(gw_shim::placement::WINDOWS_SHIM_FILE))
            })
            .unwrap_or_default();
        Self {
            mode: config.runtime.isolation,
            servers_root: config.paths.servers_root.clone(),
            backups_root: config.paths.backups_root.clone(),
            state_dir: paths.state_dir.clone(),
            runtime_dir: PathBuf::from(LINUX_RUNTIME_DIR),
            secret_dir: PathBuf::from(LINUX_SECRET_DIR),
            woven_root,
            shim_source,
        }
    }

    /// Windows: the directory of launch specs, `<woven_root>\runtime\launch`.
    pub fn windows_launch_dir(&self) -> PathBuf {
        self.woven_root.join("runtime").join("launch")
    }
}

/// Starts game servers and tasks isolated per this host's mode.
#[derive(Debug, Clone)]
pub struct IsolationLauncher {
    inner: Arc<platform::Launcher>,
}

impl IsolationLauncher {
    /// A launcher for `config`. Looks up the accounts the mode needs; a missing game account
    /// in [`IsolationMode::Dedicated`] fails here rather than at the first launch.
    pub fn new(config: IsolationConfig) -> Result<Self, IsolationError> {
        Ok(Self {
            inner: Arc::new(platform::Launcher::new(config)?),
        })
    }

    /// The configuration.
    pub fn config(&self) -> &IsolationConfig {
        self.inner.config()
    }

    /// Writes the spec and secret and creates the server's runtime object (Windows: the job
    /// and the suspended shim), returning the record to store before
    /// [`PendingLaunch::start`].
    pub async fn prepare_server(
        &self,
        launch: ServerLaunch,
    ) -> Result<PendingLaunch, IsolationError> {
        launch
            .spec
            .validate()
            .map_err(|e| IsolationError::Invalid(e.to_string()))?;
        launch.limits.validate()?;
        let server_dir = &launch.spec.server_dir;
        let plain = server_dir.components().all(|c| {
            !matches!(
                c,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        });
        if !plain
            || !server_dir.starts_with(&self.config().servers_root)
            || server_dir == &self.config().servers_root
        {
            return Err(IsolationError::Invalid(format!(
                "server dir {} is outside servers_root {}",
                launch.spec.server_dir.display(),
                self.config().servers_root.display()
            )));
        }
        let inner = Arc::clone(&self.inner);
        inner.prepare(launch).await
    }

    /// [`prepare_server`](Self::prepare_server), store the record with its secret in `repo`,
    /// start, then store the Linux unit identity. Returns the final record.
    pub async fn launch_server(
        &self,
        launch: ServerLaunch,
        repo: &RuntimeRepo,
    ) -> Result<RuntimeRecord, IsolationError> {
        let secret = launch.secret.clone();
        let pending = self.prepare_server(launch).await?;
        repo.register_launch(pending.record(), &secret).await?;
        let record = pending.start().await?;
        if let (Some(invocation), Some(pid)) = (&record.invocation_id, record.main_pid) {
            repo.set_unit_identity(record.channel(), invocation, pid)
                .await?;
        }
        Ok(record)
    }

    /// Starts a short-lived task as `run_as`. It is a child of Woven and dies with it.
    pub async fn run_task(
        &self,
        spec: TaskSpec,
        run_as: RunAs,
    ) -> Result<TaskChild, IsolationError> {
        spec.validate()?;
        let inner = Arc::clone(&self.inner);
        inner.run_task(spec, run_as).await
    }
}

/// A launcher or ownership call that failed. Messages are safe to log and show.
#[derive(Debug, thiserror::Error)]
pub enum IsolationError {
    /// An account the mode needs does not exist.
    #[error("the account {account} does not exist: {detail}")]
    AccountMissing {
        /// The account.
        account: String,
        /// What the lookup said.
        detail: String,
    },
    /// Woven lacks a privilege the launch needs (Windows error 1314).
    #[error(
        "Woven lacks the privilege to start processes as another account ({0}); grant SeAssignPrimaryTokenPrivilege and SeIncreaseQuotaPrivilege to the Woven service"
    )]
    MissingPrivilege(String),
    /// Logging on as an account failed (wrong password, disabled, no batch logon right).
    #[error("cannot log on as {account}: {detail}")]
    Logon {
        /// The account.
        account: String,
        /// The OS error.
        detail: String,
    },
    /// The server already has a runtime object (a running server, or a name squatter).
    #[error("{0} already exists")]
    AlreadyExists(String),
    /// The OS denied access.
    #[error("access denied: {0}")]
    AccessDenied(String),
    /// A systemd call failed.
    #[error("systemctl {verb} {unit} failed: {detail}")]
    Systemd {
        /// The systemctl verb.
        verb: String,
        /// The unit.
        unit: String,
        /// Its error output.
        detail: String,
    },
    /// The installed unit does not match what this mode and server need.
    #[error("{0}")]
    UnitMismatch(String),
    /// Not available on this platform or in this mode.
    #[error("{0}")]
    Unsupported(String),
    /// Bad input.
    #[error("{0}")]
    Invalid(String),
    /// An I/O call failed.
    #[error("{what}: {source}")]
    Io {
        /// What was being done.
        what: String,
        /// The OS error.
        source: io::Error,
    },
    /// Woven's local state failed.
    #[error(transparent)]
    State(#[from] StateError),
}

impl IsolationError {
    /// An I/O error with context.
    pub fn io(what: impl Into<String>, source: io::Error) -> Self {
        Self::Io {
            what: what.into(),
            source,
        }
    }

    /// Maps a Win32 error `code` from `what` (on behalf of `account`, when there is one).
    pub fn from_win32(what: &str, account: Option<&str>, code: u32) -> Self {
        let detail = format!(
            "{what}: {}",
            io::Error::from_raw_os_error(code.cast_signed())
        );
        match code {
            // ERROR_PRIVILEGE_NOT_HELD, ERROR_NOT_ALL_ASSIGNED
            1314 | 1300 => Self::MissingPrivilege(detail),
            // ERROR_LOGON_FAILURE, ERROR_ACCOUNT_RESTRICTION, ERROR_INVALID_LOGON_HOURS,
            // ERROR_ACCOUNT_DISABLED, ERROR_PASSWORD_EXPIRED, ERROR_LOGON_TYPE_NOT_GRANTED,
            // ERROR_ACCOUNT_LOCKED_OUT, ERROR_PASSWORD_MUST_CHANGE
            1326 | 1327 | 1328 | 1331 | 1330 | 1385 | 1909 | 1907 => Self::Logon {
                account: account.unwrap_or("the account").to_owned(),
                detail,
            },
            // ERROR_NONE_MAPPED, ERROR_NO_SUCH_USER
            1332 | 1317 => Self::AccountMissing {
                account: account.unwrap_or("the account").to_owned(),
                detail,
            },
            // ERROR_ALREADY_EXISTS
            183 => Self::AlreadyExists(what.to_owned()),
            // ERROR_ACCESS_DENIED
            5 => Self::AccessDenied(detail),
            _ => Self::io(what, io::Error::from_raw_os_error(code.cast_signed())),
        }
    }
}

impl From<IsolationError> for RuntimeError {
    fn from(error: IsolationError) -> Self {
        match error {
            IsolationError::State(state) => Self::State(state),
            other => Self::Failed(other.to_string()),
        }
    }
}

/// Gives files Woven wrote inside a server directory to the game account. Registered with
/// `config_apply`; the file manager and installs call [`hand_back`](Self::hand_back) too.
///
/// - Linux: the file and every directory between it and the server root that Woven owns get
///   the group `gameweaver-game` and group read-write (directories also set-group-id and
///   group search). Entries owned by another account are left as they are.
/// - Windows: the inheritable `Modify` entry on `servers_root` already reaches every file
///   Woven writes (an atomic write creates its temporary file in the target directory), so
///   the hand-back only checks that the file grants the game account write access.
///
/// Without a game account (isolation off, or a development machine) it does nothing.
#[derive(Debug, Clone, Default)]
pub struct GameOwnerHandBack {
    account: Option<platform::GameAccount>,
}

impl GameOwnerHandBack {
    /// Looks up the game account; a host without one gets a hand-back that does nothing.
    pub fn detect() -> Self {
        match platform::GameAccount::lookup() {
            Ok(account) => Self {
                account: Some(account),
            },
            Err(error) => {
                tracing::debug!(%error, "no game account; written files keep Woven's ownership");
                Self { account: None }
            }
        }
    }

    /// A hand-back to `account`.
    pub const fn new(account: platform::GameAccount) -> Self {
        Self {
            account: Some(account),
        }
    }

    /// Whether a game account was found.
    pub const fn is_active(&self) -> bool {
        self.account.is_some()
    }
}

impl OwnershipHandBack for GameOwnerHandBack {
    fn hand_back(&self, root: &gw_common::paths::Confined, rel: &str) -> io::Result<()> {
        match &self.account {
            Some(account) => platform::hand_back(account, root.root(), rel),
            None => Ok(()),
        }
    }
}

pub use platform::GameAccount;

/// The owner of files `SteamCMD` writes into server directories, when the `gameweaver-steam`
/// account exists on this host.
pub fn steam_owner() -> Option<gw_common::fs_meta::FileOwner> {
    platform::account_owner(STEAM_ACCOUNT)
}

/// One ownership or permission problem found by [`check_drift`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriftFinding {
    /// The path.
    pub path: PathBuf,
    /// What is wrong, for the host warning.
    pub problem: String,
}

impl fmt::Display for DriftFinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path.display(), self.problem)
    }
}

/// Checks the ownership policy at Woven start, for host warnings: `servers_root` grants the
/// game account access, `backups_root` and Woven's state do not, and (Linux)
/// `fs.protected_hardlinks` and `fs.protected_symlinks` are on. Never changes anything.
pub fn check_drift(config: &IsolationConfig) -> Vec<DriftFinding> {
    platform::check_drift(config)
}

/// What [`repair_permissions`] changed and what it could not.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepairReport {
    /// Entries whose group, mode or ACL was fixed.
    pub fixed: Vec<PathBuf>,
    /// Entries that could not be fixed, with the reason.
    pub failed: Vec<DriftFinding>,
}

/// Re-applies the ownership policy to the server directory `server_dir` (below
/// `servers_root`), without following links. Linux fixes group, modes and the default ACL of
/// entries Woven owns and reports the others; Windows re-enables inheritance from
/// `servers_root`.
pub fn repair_permissions(
    config: &IsolationConfig,
    server_dir: &Path,
) -> Result<RepairReport, IsolationError> {
    if !server_dir.starts_with(&config.servers_root) || server_dir == config.servers_root {
        return Err(IsolationError::Invalid(format!(
            "{} is not a server directory below {}",
            server_dir.display(),
            config.servers_root.display()
        )));
    }
    platform::repair_permissions(config, server_dir)
}

/// Creates the directory of a new server below `servers_root` with the ownership policy
/// applied (Linux: group `gameweaver-game`, mode 2770 and the default ACL; Windows:
/// inherited from `servers_root`). Returns its path.
pub fn prepare_server_dir(
    config: &IsolationConfig,
    server_id: Uuid,
) -> Result<PathBuf, IsolationError> {
    platform::prepare_server_dir(config, server_id)
}

// ---------------------------------------------------------------------------------------------
// systemd helpers, pure so every platform tests them.

/// Parses a systemd time span as `systemctl show` prints it (`1min 30s`, `90s`, `500ms`,
/// `infinity`). `None` for `infinity`.
pub fn parse_timespan(text: &str) -> Result<Option<Duration>, IsolationError> {
    let text = text.trim();
    if text == "infinity" {
        return Ok(None);
    }
    let bad = || IsolationError::Invalid(format!("`{text}` is not a systemd time span"));
    let mut total = Duration::ZERO;
    let mut seen = false;
    for token in text.split_whitespace() {
        let split = token
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .unwrap_or(token.len());
        let (number, unit) = token.split_at(split);
        let value: f64 = number.parse().map_err(|_| bad())?;
        let seconds = match unit {
            "us" | "usec" => 1e-6,
            "ms" | "msec" => 1e-3,
            "" | "s" | "sec" | "second" | "seconds" => 1.0,
            "m" | "min" | "minute" | "minutes" => 60.0,
            "h" | "hr" | "hour" | "hours" => 3600.0,
            "d" | "day" | "days" => 86_400.0,
            "w" | "week" | "weeks" => 604_800.0,
            "M" | "month" | "months" => 2_629_800.0,
            "y" | "year" | "years" => 31_557_600.0,
            _ => return Err(bad()),
        };
        total += Duration::try_from_secs_f64(value * seconds).map_err(|_| bad())?;
        seen = true;
    }
    if seen { Ok(Some(total)) } else { Err(bad()) }
}

/// `Key=Value` lines of `systemctl show`.
pub fn parse_show(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

/// The `systemctl` arguments for `verb` on the game unit of `instance` (a server id names its
/// primary unit). Never interactive, never through a shell; `kill` sends `SIGKILL` to every
/// process of the unit.
pub fn systemctl_args(verb: UnitVerb, instance: impl Into<Instance>) -> Vec<String> {
    let unit = instance.into().unit_name();
    let mut args = vec!["--no-ask-password".to_owned(), "--quiet".to_owned()];
    match verb {
        UnitVerb::Start => args.extend(["start".to_owned(), unit]),
        UnitVerb::Stop => args.extend(["stop".to_owned(), unit]),
        UnitVerb::Kill => args.extend([
            "kill".to_owned(),
            "--kill-whom=all".to_owned(),
            "--signal=SIGKILL".to_owned(),
            unit,
        ]),
        UnitVerb::Show => args.extend([
            "show".to_owned(),
            format!("--property={}", SHOW_PROPERTIES.join(",")),
            unit,
        ]),
    }
    args
}

/// `systemctl` arguments listing the game units that run, for the orphan sweep. Listing
/// needs no polkit grant.
pub const LIST_UNITS_ARGS: [&str; 6] = [
    "list-units",
    "--plain",
    "--no-legend",
    "--no-pager",
    "--state=active,activating,deactivating,reloading",
    "gw-game@*.service",
];

/// The instances of the units in `systemctl list-units --plain --no-legend` output; lines
/// that are not game units are skipped.
pub fn parse_unit_list(text: &str) -> Vec<Instance> {
    text.lines()
        .filter_map(|line| line.split_whitespace().next())
        .filter_map(instance_of_unit)
        .collect()
}

/// The unit properties Woven reads.
pub const SHOW_PROPERTIES: [&str; 9] = [
    "LoadState",
    "ActiveState",
    "SubState",
    "Result",
    "InvocationID",
    "MainPID",
    "User",
    "TimeoutStopUSec",
    "ReadWritePaths",
];

/// What Woven asks systemd to do with a game unit. These are the only verbs the polkit rule
/// grants, plus the unprivileged `show`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitVerb {
    /// `StartUnit`.
    Start,
    /// `StopUnit`: `SIGTERM` to the shim, which runs the stop spec.
    Stop,
    /// `KillUnit` with `SIGKILL` for every process.
    Kill,
    /// Read properties (no polkit check).
    Show,
}

/// Checks the loaded template instance before a start: it must be the packaged unit, run as
/// the mode's account, stop slowly enough for `graceful_secs` and be able to write
/// `server_dir`.
pub fn check_unit_before_start(
    props: &BTreeMap<String, String>,
    mode: IsolationMode,
    graceful_secs: u32,
    server_dir: &Path,
) -> Result<(), IsolationError> {
    let get = |key: &str| props.get(key).map_or("", String::as_str);
    if get("LoadState") != "loaded" {
        return Err(IsolationError::UnitMismatch(format!(
            "the game unit template gw-game@.service is not installed (LoadState={})",
            get("LoadState")
        )));
    }
    let expected = mode.game_account();
    if get("User") != expected {
        return Err(IsolationError::UnitMismatch(format!(
            "gw-game@.service runs as `{}`, but isolation mode {mode:?} needs `{expected}`",
            get("User")
        )));
    }
    let needed = required_stop_timeout(graceful_secs);
    match parse_timespan(get("TimeoutStopUSec"))? {
        Some(timeout) if timeout < needed => {
            return Err(IsolationError::UnitMismatch(format!(
                "the server's graceful stop timeout ({graceful_secs} s) plus {STOP_MARGIN_SECS} s does not fit the unit's TimeoutStopSec ({} s); add a drop-in with a longer TimeoutStopSec",
                timeout.as_secs()
            )));
        }
        _ => {}
    }
    let writable = get("ReadWritePaths")
        .split_whitespace()
        .map(|p| p.trim_start_matches(['-', '+']))
        .any(|p| server_dir.starts_with(p));
    if !writable {
        return Err(IsolationError::UnitMismatch(format!(
            "gw-game@.service cannot write {} (ReadWritePaths={}); add servers_root to ReadWritePaths in a drop-in",
            server_dir.display(),
            get("ReadWritePaths")
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// POSIX ACL extended attribute encoding, pure so every platform tests it.

/// A POSIX ACL entry tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AclTag {
    /// The owning user.
    UserObj,
    /// A named user.
    User(u32),
    /// The owning group.
    GroupObj,
    /// A named group.
    Group(u32),
    /// The mask.
    Mask,
    /// Everyone else.
    Other,
}

/// Encodes `entries` (tag, `rwx` bits) as a `system.posix_acl_*` extended attribute value:
/// version 2 header, then sorted `(tag u16, perm u16, id u32)` little-endian entries.
pub fn encode_posix_acl(entries: &[(AclTag, u8)]) -> Vec<u8> {
    let mut sorted: Vec<(AclTag, u8)> = entries.to_vec();
    sorted.sort_by_key(|(tag, _)| *tag);
    let mut out = Vec::with_capacity(4 + sorted.len() * 8);
    out.extend_from_slice(&2_u32.to_le_bytes());
    for (tag, perm) in sorted {
        let (code, id): (u16, u32) = match tag {
            AclTag::UserObj => (0x01, u32::MAX),
            AclTag::User(uid) => (0x02, uid),
            AclTag::GroupObj => (0x04, u32::MAX),
            AclTag::Group(gid) => (0x08, gid),
            AclTag::Mask => (0x10, u32::MAX),
            AclTag::Other => (0x20, u32::MAX),
        };
        out.extend_from_slice(&code.to_le_bytes());
        out.extend_from_slice(&u16::from(perm & 0o7).to_le_bytes());
        out.extend_from_slice(&id.to_le_bytes());
    }
    out
}

/// The default ACL of server directories: owner and group `rwx`, others nothing, plus
/// `extra_users` (the `SteamCMD` account on install directories) with a `rwx` mask. New
/// entries then get group read-write whatever the creator's umask.
pub fn server_dir_default_acl(extra_users: &[u32]) -> Vec<u8> {
    let mut entries = vec![
        (AclTag::UserObj, 0o7),
        (AclTag::GroupObj, 0o7),
        (AclTag::Other, 0),
    ];
    if !extra_users.is_empty() {
        entries.extend(extra_users.iter().map(|uid| (AclTag::User(*uid), 0o7)));
        entries.push((AclTag::Mask, 0o7));
    }
    encode_posix_acl(&entries)
}

// ---------------------------------------------------------------------------------------------
// Windows command line and environment block, pure so every platform tests them.

/// Quotes one argument for a Windows command line so `CommandLineToArgvW` and the MSVC
/// runtime read it back unchanged.
pub fn quote_windows_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\u{b}', '"']) {
        return arg.to_owned();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0_usize;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            other => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                out.push(other);
                backslashes = 0;
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
    out
}

/// A full Windows command line: the program (always quoted) then each argument.
pub fn windows_command_line(program: &Path, args: &[String]) -> String {
    let mut line = format!("\"{}\"", program.display());
    for arg in args {
        line.push(' ');
        line.push_str(&quote_windows_arg(arg));
    }
    line
}

/// A `CREATE_UNICODE_ENVIRONMENT` block: `NAME=value` entries sorted case-insensitively by
/// name, each NUL-terminated, then a final NUL.
pub fn windows_env_block(env: &BTreeMap<String, String>) -> Vec<u16> {
    let mut entries: Vec<(&String, &String)> = env.iter().collect();
    entries.sort_by_key(|(k, _)| k.to_uppercase());
    let mut block = Vec::new();
    for (name, value) in entries {
        block.extend(format!("{name}={value}").encode_utf16());
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    block
}

/// Variables copied from Woven's environment into the shim's on Windows. Everything else
/// is left out; the game's environment comes from the launch spec.
pub const WINDOWS_SHIM_ENV: [&str; 8] = [
    "SystemRoot",
    "SystemDrive",
    "windir",
    "ProgramData",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
    "OS",
    "PATHEXT",
];

/// The shim's environment on Windows: [`WINDOWS_SHIM_ENV`] from `lookup` plus a `PATH` of
/// the system directories.
pub fn windows_shim_env(lookup: impl Fn(&str) -> Option<String>) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for name in WINDOWS_SHIM_ENV {
        if let Some(value) = lookup(name) {
            env.insert(name.to_owned(), value);
        }
    }
    if let Some(root) = env.get("SystemRoot").cloned() {
        env.insert(
            "PATH".to_owned(),
            format!(r"{root}\System32;{root};{root}\System32\Wbem"),
        );
    }
    env
}

// ---------------------------------------------------------------------------------------------
// The SteamCMD task unit (Linux), pure so every platform tests it.
//
// Woven cannot start a process as another account on Linux. `gw-steam.socket` (root's,
// `Accept=yes`, a socket only `gameweaver-woven` may connect to) starts one
// `gw-steam@.service` instance per connection as `gameweaver-steam`, with the connection as
// its stdin and stdout. The instance runs `gw-woven steam-task`, which reads one
// [`SteamTaskRequest`] line, runs `SteamCMD` from the named home with the named runscript,
// relays stdin, and writes [`SteamFrame`]s back. A closed connection kills the run, so the
// task still dies with Woven.

/// Root of the `SteamCMD` account's files on Linux: the per-login homes, the runscripts and
/// the downloaded `SteamCMD` archive.
pub const LINUX_STEAM_ROOT: &str = "/var/lib/gameweaver-steam";
/// The socket of `gw-steam.socket`.
pub const STEAM_TASK_SOCKET: &str = "/run/gameweaver-steam/task.sock";
/// Task environment entry naming the install directory whose files the `SteamCMD` account
/// opens to the game group after the run (Linux).
pub const STEAM_INSTALL_DIR_ENV: &str = "GW_STEAM_INSTALL_DIR";
/// Longest request line.
pub const MAX_STEAM_REQUEST: usize = 4096;
/// Largest frame payload.
pub const MAX_STEAM_FRAME: usize = 64 * 1024;

/// What Woven asks the `SteamCMD` task unit to run. It names a login home and a runscript,
/// never a program, arguments or environment: the unit builds the command itself.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SteamTaskRequest {
    /// Protocol version, [`SteamTaskRequest::VERSION`].
    pub version: u8,
    /// The login home: `anonymous` or a lowercase hyphenated UUID.
    pub home: String,
    /// The runscript's file name in `runscripts/`: a lowercase hyphenated UUID plus `.txt`.
    pub runscript: String,
    /// The install directory to open to the game group after the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_dir: Option<PathBuf>,
}

impl SteamTaskRequest {
    /// The current protocol version.
    pub const VERSION: u8 = 1;

    /// The request for `spec`, which must be the task `SteamLayout::task_spec` builds over
    /// `root`: `<root>/<home>/steamcmd.sh +runscript <root>/runscripts/<name>` in
    /// `<root>/<home>` with `HOME` set to it. Anything else is refused.
    pub fn from_spec(spec: &TaskSpec, root: &Path) -> Result<Self, IsolationError> {
        let refuse = |why: &str| {
            IsolationError::Invalid(format!(
                "the SteamCMD task unit runs only SteamCMD from a login home: {why}"
            ))
        };
        let home = spec
            .cwd
            .strip_prefix(root)
            .ok()
            .and_then(Path::to_str)
            .ok_or_else(|| refuse("the working directory is not a home"))?
            .to_owned();
        let home_dir = root.join(&home);
        if spec.program != home_dir.join("steamcmd.sh") {
            return Err(refuse("the program is not the home's steamcmd.sh"));
        }
        let script = match spec.args.as_slice() {
            [flag, script] if flag == "+runscript" => Path::new(script),
            _ => return Err(refuse("the arguments are not `+runscript <file>`")),
        };
        if script.parent() != Some(root.join("runscripts").as_path()) {
            return Err(refuse("the runscript is not in the runscript directory"));
        }
        let runscript = script
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| refuse("the runscript name is not UTF-8"))?
            .to_owned();
        for (name, value) in &spec.env {
            let allowed = match name.as_str() {
                "HOME" => Path::new(value) == home_dir,
                STEAM_INSTALL_DIR_ENV => true,
                _ => false,
            };
            if !allowed {
                return Err(refuse(&format!("environment entry `{name}`")));
            }
        }
        let request = Self {
            version: Self::VERSION,
            home,
            runscript,
            install_dir: spec.env.get(STEAM_INSTALL_DIR_ENV).map(PathBuf::from),
        };
        request.validate()?;
        Ok(request)
    }

    /// Checks every field.
    pub fn validate(&self) -> Result<(), IsolationError> {
        let invalid =
            |what: &str| IsolationError::Invalid(format!("SteamCMD task: invalid {what}"));
        if self.version != Self::VERSION {
            return Err(invalid("version"));
        }
        let canonical = |text: &str| {
            Uuid::parse_str(text).is_ok_and(|id| id.as_hyphenated().to_string() == text)
        };
        if self.home != "anonymous" && !canonical(&self.home) {
            return Err(invalid("home"));
        }
        if !self.runscript.strip_suffix(".txt").is_some_and(canonical) {
            return Err(invalid("runscript"));
        }
        if let Some(dir) = &self.install_dir {
            let plain = dir.has_root()
                && dir.components().all(|c| {
                    matches!(
                        c,
                        std::path::Component::RootDir | std::path::Component::Normal(_)
                    )
                });
            if !plain || dir.to_str().is_none_or(|d| d.contains(['\n', '\0'])) {
                return Err(invalid("install directory"));
            }
        }
        Ok(())
    }

    /// The request as one JSON line.
    pub fn encode(&self) -> Vec<u8> {
        let mut line = serde_json::to_vec(self).unwrap_or_default();
        line.push(b'\n');
        line
    }

    /// Parses and checks one request line (without its line break).
    pub fn decode(line: &[u8]) -> Result<Self, IsolationError> {
        if line.len() > MAX_STEAM_REQUEST {
            return Err(IsolationError::Invalid(
                "SteamCMD task: request too long".to_owned(),
            ));
        }
        let request: Self = serde_json::from_slice(line)
            .map_err(|e| IsolationError::Invalid(format!("SteamCMD task: {e}")))?;
        request.validate()?;
        Ok(request)
    }

    /// The login home below `root`.
    pub fn home_dir(&self, root: &Path) -> PathBuf {
        root.join(&self.home)
    }

    /// The runscript below `root`.
    pub fn runscript_path(&self, root: &Path) -> PathBuf {
        root.join("runscripts").join(&self.runscript)
    }
}

/// What the `SteamCMD` task unit sends back: `type` (1 byte), payload length (4 bytes, big
/// endian), payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SteamFrame {
    /// `SteamCMD` output (stdout and stderr merged).
    Output(Vec<u8>),
    /// `SteamCMD` ended; always the last frame of a run.
    Exit(TaskExit),
    /// The unit could not run `SteamCMD` (a bad request, a missing home); the last frame.
    Failed(String),
}

impl SteamFrame {
    /// The frame's bytes. Output longer than [`MAX_STEAM_FRAME`] must be split by the caller.
    pub fn encode(&self) -> Vec<u8> {
        let (kind, payload): (u8, Vec<u8>) = match self {
            Self::Output(bytes) => (1, bytes.clone()),
            Self::Exit(exit) => {
                let mut payload = Vec::with_capacity(10);
                payload.push(u8::from(exit.code.is_some()));
                payload.extend_from_slice(&exit.code.unwrap_or(0).to_be_bytes());
                payload.push(u8::from(exit.signal.is_some()));
                payload.extend_from_slice(&exit.signal.unwrap_or(0).to_be_bytes());
                (2, payload)
            }
            Self::Failed(message) => (3, message.as_bytes().to_vec()),
        };
        let len = u32::try_from(payload.len()).unwrap_or(u32::MAX);
        let mut out = Vec::with_capacity(5 + payload.len());
        out.push(kind);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&payload);
        out
    }
}

/// Splits a byte stream into [`SteamFrame`]s.
#[derive(Debug, Default)]
pub struct SteamFrameDecoder {
    buffer: Vec<u8>,
}

impl SteamFrameDecoder {
    /// Adds `bytes` and returns every complete frame.
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<SteamFrame>, IsolationError> {
        self.buffer.extend_from_slice(bytes);
        let mut frames = Vec::new();
        while let Some((&kind, rest)) = self.buffer.split_first() {
            let Some(len) = rest.get(..4) else { break };
            let len = u32::from_be_bytes([len[0], len[1], len[2], len[3]]) as usize;
            if len > MAX_STEAM_FRAME {
                return Err(IsolationError::Invalid(
                    "SteamCMD task: frame too large".to_owned(),
                ));
            }
            let Some(payload) = rest.get(4..4 + len) else {
                break;
            };
            let frame = match kind {
                1 => SteamFrame::Output(payload.to_vec()),
                2 if len == 10 => {
                    let int = |at: usize| {
                        i32::from_be_bytes([
                            payload[at],
                            payload[at + 1],
                            payload[at + 2],
                            payload[at + 3],
                        ])
                    };
                    SteamFrame::Exit(TaskExit {
                        code: (payload[0] == 1).then(|| int(1)),
                        signal: (payload[5] == 1).then(|| int(6)),
                    })
                }
                3 => SteamFrame::Failed(String::from_utf8_lossy(payload).into_owned()),
                _ => {
                    return Err(IsolationError::Invalid(
                        "SteamCMD task: unknown frame".to_owned(),
                    ));
                }
            };
            frames.push(frame);
            self.buffer.drain(..5 + len);
        }
        Ok(frames)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    const TEMPLATE: &str = include_str!("../../../../packaging/systemd/gw-game@.service");
    const WOVEN_UNIT: &str = include_str!("../../../../packaging/systemd/gameweaver-woven.service");
    const POLKIT_RULE: &str =
        include_str!("../../../../packaging/linux/polkit/50-gameweaver-woven.rules");

    fn directives(unit: &str) -> Vec<(String, String)> {
        unit.lines()
            .map(str::trim)
            .filter(|l| !l.starts_with('#') && !l.starts_with('['))
            .filter_map(|l| l.split_once('='))
            .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
            .collect()
    }

    fn values<'a>(all: &'a [(String, String)], key: &str) -> Vec<&'a str> {
        all.iter()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
            .collect()
    }

    #[test]
    fn names_follow_the_polkit_pattern() {
        let id = Uuid::parse_str("4ab0c92f-e353-4d23-9a97-0f2881ff3097").unwrap();
        assert_eq!(
            unit_name(id),
            "gw-game@4ab0c92f-e353-4d23-9a97-0f2881ff3097.service"
        );
        assert_eq!(server_of_unit(&unit_name(id)), Some(id));
        assert_eq!(
            job_name(id),
            r"Global\gameweaver-4ab0c92f-e353-4d23-9a97-0f2881ff3097"
        );
        for other in [
            "gw-game@4AB0C92F-E353-4D23-9A97-0F2881FF3097.service",
            "gw-game@4ab0c92fe3534d239a970f2881ff3097.service",
            "gw-game@x.service",
            "gameweaver-woven.service",
            "gw-game@4ab0c92f-e353-4d23-9a97-0f2881ff3097.service.d",
            "gw-game@4ab0c92f-e353-4d23-9a97-0f2881ff3097-s0.service",
            "gw-game@4ab0c92f-e353-4d23-9a97-0f2881ff3097-s4.service",
            "gw-game@4ab0c92f-e353-4d23-9a97-0f2881ff3097-S1.service",
            "gw-game@4AB0C92F-E353-4D23-9A97-0F2881FF3097-s1.service",
            "gw-game@4ab0c92f-e353-4d23-9a97-0f2881ff3097-s1-s1.service",
            "gw-game@4ab0c92f-e353-4d23-9a97-0f2881ff3097-db.service",
        ] {
            assert_eq!(server_of_unit(other), None, "{other}");
        }

        let step = Instance::step(id, 2);
        assert_eq!(
            step.unit_name(),
            "gw-game@4ab0c92f-e353-4d23-9a97-0f2881ff3097-s2.service"
        );
        assert_eq!(instance_of_unit(&step.unit_name()), Some(step));
        assert_eq!(server_of_unit(&step.unit_name()), Some(id));
        assert_eq!(
            step.job_name(),
            r"Global\gameweaver-4ab0c92f-e353-4d23-9a97-0f2881ff3097-s2"
        );
        assert_eq!(Instance::from(id).unit_name(), unit_name(id));
        assert_eq!(Instance::from(id).job_name(), job_name(id));
        assert_eq!(
            parse_unit_list(&format!(
                "{} loaded active running x\n{} loaded active running y\nother.service a b\n",
                unit_name(id),
                step.unit_name()
            )),
            [Instance::primary(id), step]
        );
        assert_eq!(
            systemctl_args(UnitVerb::Stop, step)[3],
            "gw-game@4ab0c92f-e353-4d23-9a97-0f2881ff3097-s2.service"
        );
    }

    #[test]
    fn the_template_fixes_the_account_hardening_and_kill_mode() {
        let all = directives(TEMPLATE);
        let one = |key: &str| {
            let v = values(&all, key);
            assert_eq!(v.len(), 1, "{key}: {v:?}");
            v[0].to_owned()
        };
        assert_eq!(one("User"), GAME_ACCOUNT);
        assert_eq!(one("Group"), GAME_ACCOUNT);
        assert_eq!(one("KillMode"), "mixed");
        assert_eq!(one("Type"), "exec");
        assert_eq!(one("UMask"), "0007");
        // The shim survives an OOM kill of the game and reports it as a crash.
        assert_eq!(one("OOMPolicy"), "continue");
        assert_eq!(one("CollectMode"), "inactive-or-failed");
        let exec = one("ExecStart");
        assert!(
            exec.starts_with(&format!(
                "{} --server %i --spec ",
                gw_shim::placement::LINUX_SHIM_PATHS[0]
            )),
            "{exec}"
        );
        assert!(
            exec.ends_with(&format!("{LINUX_RUNTIME_DIR}/%i/launch.json")),
            "{exec}"
        );
        assert_eq!(
            one("LoadCredential"),
            format!("ipc-secret:{LINUX_SECRET_DIR}/%i.secret")
        );
        assert_eq!(
            parse_timespan(&one("TimeoutStopSec")).unwrap(),
            Some(Duration::from_secs(TEMPLATE_TIMEOUT_STOP_SECS))
        );
        // The default graceful stop (60 s) fits with the margin.
        assert!(required_stop_timeout(60).as_secs() <= TEMPLATE_TIMEOUT_STOP_SECS);
        for (key, value) in [
            ("NoNewPrivileges", "yes"),
            ("ProtectSystem", "strict"),
            ("PrivateTmp", "yes"),
            ("PrivateDevices", "yes"),
            ("ProtectHome", "yes"),
            ("ProtectProc", "invisible"),
            ("RestrictSUIDSGID", "yes"),
            ("CapabilityBoundingSet", ""),
            ("IPAddressDeny", "169.254.169.254"),
        ] {
            assert_eq!(one(key), value, "{key}");
        }
        assert!(one("ReadWritePaths").contains("/srv/gameweaver-woven/servers"));
        let inaccessible = one("InaccessiblePaths");
        for path in [
            "/var/lib/gameweaver-woven",
            "/var/lib/gameweaver-steam",
            "/etc/gameweaver-woven",
        ] {
            assert!(inaccessible.contains(path), "{inaccessible}");
        }
        for key in ["MemoryMax", "TasksMax", "CPUQuota"] {
            assert_eq!(values(&all, key).len(), 1, "{key} default");
        }
        // JIT runtimes need W+X pages, 32-bit servers need the x86 system calls, and other
        // servers' SysV IPC must survive this unit stopping.
        for absent in [
            "MemoryDenyWriteExecute",
            "SystemCallArchitectures",
            "RemoveIPC",
            "Restart",
            "Requires",
            "BindsTo",
            "PartOf",
            "DynamicUser",
            "Delegate",
        ] {
            assert!(values(&all, absent).is_empty(), "{absent} must not be set");
        }
        assert!(
            !TEMPLATE.contains("[Install]"),
            "systemd must never start instances"
        );
    }

    #[test]
    fn the_woven_unit_can_manage_game_units_and_host_the_ipc_dir() {
        let all = directives(WOVEN_UNIT);
        assert_eq!(values(&all, "SupplementaryGroups"), vec![GAME_ACCOUNT]);
        assert_eq!(values(&all, "RuntimeDirectory"), vec!["gameweaver-woven"]);
        assert_eq!(values(&all, "RuntimeDirectoryMode"), vec!["0750"]);
        assert_eq!(values(&all, "RuntimeDirectoryPreserve"), vec!["yes"]);
        assert!(values(&all, "ReadWritePaths").contains(&"-/srv/gameweaver-woven"));
        for absent in [
            "Requires",
            "BindsTo",
            "PartOf",
            "ProtectProc",
            "PrivateUsers",
        ] {
            assert!(values(&all, absent).is_empty(), "{absent} must not be set");
        }
    }

    #[test]
    fn the_polkit_rule_names_only_the_template_and_three_verbs() {
        assert!(POLKIT_RULE.contains(r#"subject.user !== "gameweaver-woven""#));
        assert!(POLKIT_RULE.contains(r#"action.id !== "org.freedesktop.systemd1.manage-units""#));
        assert!(POLKIT_RULE.contains(r#"["start", "stop", "kill"]"#));
        assert!(POLKIT_RULE.contains(
            r"/^gw-game@[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}(-s[1-3])?\.service$/"
        ));
        assert!(POLKIT_RULE.contains(r#"message.indexOf("transient") >= 0"#));
        assert!(!POLKIT_RULE.contains("polkit.Result.AUTH"));
    }

    // Evaluates the rule under Node with a stub `polkit` object, when Node is installed.
    #[test]
    fn the_polkit_rule_decides_as_documented() {
        let Ok(node) = which_node() else {
            eprintln!("SKIPPED: node is not on PATH");
            return;
        };
        let harness = format!(
            "{POLKIT_RULE}\n{}",
            r#"
            function decide(user, unit, verb, message) {
                var details = { "unit": unit, "verb": verb, "polkit.message": message };
                var action = { id: "org.freedesktop.systemd1.manage-units",
                               lookup: function (k) { return details[k]; } };
                return rule(action, { user: user });
            }
            var id = "4ab0c92f-e353-4d23-9a97-0f2881ff3097";
            var unit = "gw-game@" + id + ".service";
            var start = "Authentication is required to start '$(unit)'.";
            var transient = "Authentication is required to start transient unit '$(unit)'.";
            var cases = [
                ["gameweaver-woven", unit, "start", start, "yes"],
                ["gameweaver-woven", unit, "stop", start, "yes"],
                ["gameweaver-woven", unit, "kill", start, "yes"],
                ["gameweaver-woven", unit, "start", transient, "no"],
                ["gameweaver-woven", unit, "restart", start, "not_handled"],
                ["gameweaver-woven", unit, "set-property", start, "not_handled"],
                ["gameweaver-woven", unit, "reset-failed", start, "not_handled"],
                ["gameweaver-woven", "gameweaver-woven.service", "start", start, "not_handled"],
                ["gameweaver-woven", "gw-game@" + id.toUpperCase() + ".service", "start", start, "not_handled"],
                ["gameweaver-woven", "gw-game@" + id + ".service.d", "start", start, "not_handled"],
                ["gameweaver-woven", "x" + unit, "start", start, "not_handled"],
                ["gameweaver-woven", "gw-game@" + id + "-s1.service", "start", start, "yes"],
                ["gameweaver-woven", "gw-game@" + id + "-s2.service", "stop", start, "yes"],
                ["gameweaver-woven", "gw-game@" + id + "-s3.service", "kill", start, "yes"],
                ["gameweaver-woven", "gw-game@" + id + "-s1.service", "start", transient, "no"],
                ["gameweaver-woven", "gw-game@" + id + "-s0.service", "start", start, "not_handled"],
                ["gameweaver-woven", "gw-game@" + id + "-s4.service", "start", start, "not_handled"],
                ["gameweaver-woven", "gw-game@" + id + "-s10.service", "start", start, "not_handled"],
                ["gameweaver-woven", "gw-game@" + id + "-S1.service", "start", start, "not_handled"],
                ["gameweaver-woven", "gw-game@" + id.toUpperCase() + "-s1.service", "start", start, "not_handled"],
                ["gameweaver-woven", "gw-game@" + id + "-s1-s1.service", "start", start, "not_handled"],
                ["gameweaver-woven", "gw-game@" + id + "-s1x.service", "start", start, "not_handled"],
                ["gameweaver-woven", "gw-game@" + id + "s1.service", "start", start, "not_handled"],
                ["gameweaver-woven", "gw-game@" + id + "-s.service", "start", start, "not_handled"],
                ["gameweaver-woven", "gw-game@" + id + "-s1.service\n", "start", start, "not_handled"],
                ["gameweaver-woven", "gw-game@" + id + "-s1.service.d", "start", start, "not_handled"],
                ["gameweaver-woven", "gw-game@" + id + "-s1.socket", "start", start, "not_handled"],
                ["gameweaver-woven", "gw-game@" + id + "-s1.service", "restart", start, "not_handled"],
                ["gameweaver-game", "gw-game@" + id + "-s1.service", "start", start, "not_handled"],
                ["gameweaver-woven", undefined, "start", start, "not_handled"],
                ["gameweaver-game", unit, "start", start, "not_handled"],
                ["root", unit, "start", start, "not_handled"]
            ];
            var failed = 0;
            cases.forEach(function (c) {
                var got = decide(c[0], c[1], c[2], c[3]);
                if (got !== c[4]) { failed++; console.log("FAIL", JSON.stringify(c), got); }
            });
            var other = { id: "org.freedesktop.login1.reboot", lookup: function () { return ""; } };
            if (rule(other, { user: "gameweaver-woven" }) !== "not_handled") { failed++; console.log("FAIL other action"); }
            console.log(failed === 0 ? "OK" : "FAILED " + failed);
            "#
        );
        let script = format!(
            "var rule; var polkit = {{ Result: {{ YES: 'yes', NO: 'no', NOT_HANDLED: 'not_handled' }}, addRule: function (f) {{ rule = f; }} }};\n{harness}"
        );
        let output = std::process::Command::new(node)
            .arg("-e")
            .arg(script)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(stdout.trim(), "OK", "{stdout}");
    }

    fn which_node() -> Result<PathBuf, ()> {
        let name = if cfg!(windows) { "node.exe" } else { "node" };
        std::env::var_os("PATH")
            .iter()
            .flat_map(std::env::split_paths)
            .map(|dir| dir.join(name))
            .find(|p| p.is_file())
            .ok_or(())
    }

    #[test]
    fn timespans_parse_as_systemctl_prints_them() {
        let secs = |s| parse_timespan(s).unwrap().map(|d| d.as_secs_f64());
        assert_eq!(secs("1min 30s"), Some(90.0));
        assert_eq!(secs("90s"), Some(90.0));
        assert_eq!(secs("90"), Some(90.0));
        assert_eq!(secs("1h 2min 3s"), Some(3723.0));
        assert_eq!(secs("500ms"), Some(0.5));
        assert_eq!(secs("infinity"), None);
        for bad in ["", "1 fortnight", "abc", "-5s"] {
            assert!(parse_timespan(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn systemctl_calls_are_non_interactive_and_name_one_unit() {
        let id = Uuid::new_v4();
        let unit = unit_name(id);
        assert_eq!(
            systemctl_args(UnitVerb::Start, id),
            ["--no-ask-password", "--quiet", "start", unit.as_str()]
        );
        assert_eq!(
            systemctl_args(UnitVerb::Stop, id),
            ["--no-ask-password", "--quiet", "stop", unit.as_str()]
        );
        assert_eq!(
            systemctl_args(UnitVerb::Kill, id),
            [
                "--no-ask-password",
                "--quiet",
                "kill",
                "--kill-whom=all",
                "--signal=SIGKILL",
                unit.as_str()
            ]
        );
        let show = systemctl_args(UnitVerb::Show, id);
        assert_eq!(show[2], "show");
        assert!(show[3].starts_with("--property=LoadState,"));
        assert_eq!(show[4], unit);
    }

    fn props(user: &str, timeout: &str, rw: &str) -> BTreeMap<String, String> {
        parse_show(&format!(
            "LoadState=loaded\nActiveState=inactive\nUser={user}\nTimeoutStopUSec={timeout}\nReadWritePaths={rw}\nIgnored\n"
        ))
    }

    #[test]
    fn a_start_is_refused_when_the_unit_does_not_fit() {
        let dir = Path::new("/srv/gameweaver-woven/servers/abc");
        let rw = "-/srv/gameweaver-woven/servers";
        let mode = IsolationMode::Dedicated;
        check_unit_before_start(&props(GAME_ACCOUNT, "1min 30s", rw), mode, 60, dir).unwrap();
        check_unit_before_start(&props(GAME_ACCOUNT, "1min 30s", rw), mode, 75, dir).unwrap();
        check_unit_before_start(&props(GAME_ACCOUNT, "infinity", rw), mode, 3600, dir).unwrap();

        let too_slow = check_unit_before_start(&props(GAME_ACCOUNT, "1min 30s", rw), mode, 76, dir)
            .unwrap_err()
            .to_string();
        assert!(too_slow.contains("TimeoutStopSec (90 s)"), "{too_slow}");
        let root = check_unit_before_start(&props("root", "1min 30s", rw), mode, 60, dir)
            .unwrap_err()
            .to_string();
        assert!(root.contains("runs as `root`"), "{root}");
        let woven = check_unit_before_start(
            &props(GAME_ACCOUNT, "1min 30s", rw),
            IsolationMode::None,
            60,
            dir,
        )
        .unwrap_err()
        .to_string();
        assert!(woven.contains("needs `gameweaver-woven`"), "{woven}");
        let elsewhere = check_unit_before_start(
            &props(GAME_ACCOUNT, "1min 30s", rw),
            mode,
            60,
            Path::new("/home/games/abc"),
        )
        .unwrap_err()
        .to_string();
        assert!(
            elsewhere.contains("cannot write /home/games/abc"),
            "{elsewhere}"
        );
        let mut missing = props(GAME_ACCOUNT, "1min 30s", rw);
        missing.insert("LoadState".to_owned(), "not-found".to_owned());
        assert!(check_unit_before_start(&missing, mode, 60, dir).is_err());
    }

    #[test]
    fn posix_acls_encode_sorted_with_undefined_ids() {
        let bytes = server_dir_default_acl(&[]);
        assert_eq!(
            bytes,
            [
                2, 0, 0, 0, // version
                1, 0, 7, 0, 255, 255, 255, 255, // user::rwx
                4, 0, 7, 0, 255, 255, 255, 255, // group::rwx
                0x20, 0, 0, 0, 255, 255, 255, 255, // other::---
            ]
        );
        let with_steam = server_dir_default_acl(&[1002]);
        assert_eq!(with_steam.len(), 4 + 5 * 8);
        // user::, user:1002, group::, mask::, other:: in tag order.
        let tags: Vec<u16> = with_steam[4..]
            .chunks(8)
            .map(|e| u16::from_le_bytes([e[0], e[1]]))
            .collect();
        assert_eq!(tags, [0x01, 0x02, 0x04, 0x10, 0x20]);
        assert_eq!(
            u32::from_le_bytes(with_steam[16..20].try_into().unwrap()),
            1002
        );
    }

    #[test]
    fn windows_arguments_round_trip_through_the_msvc_rules() {
        for (arg, quoted) in [
            ("plain", "plain"),
            ("", r#""""#),
            ("two words", r#""two words""#),
            (r"C:\Program Files\x\", r#""C:\Program Files\x\\""#),
            (r#"say "hi""#, r#""say \"hi\"""#),
            (r#"a\"b"#, r#""a\\\"b""#),
            (r"no\space", r"no\space"),
        ] {
            assert_eq!(quote_windows_arg(arg), quoted, "{arg}");
        }
        let line = windows_command_line(
            Path::new(r"C:\ProgramData\Gameweaver\Woven\runtime\shim\1.0.0\gw-shim.exe"),
            &["--spec".to_owned(), r"C:\Program Data\a.json".to_owned()],
        );
        assert_eq!(
            line,
            r#""C:\ProgramData\Gameweaver\Woven\runtime\shim\1.0.0\gw-shim.exe" --spec "C:\Program Data\a.json""#
        );
    }

    #[test]
    fn the_shim_environment_is_an_allowlist_with_a_system_path() {
        let env = windows_shim_env(|name| match name {
            "SystemRoot" => Some(r"C:\Windows".to_owned()),
            "NUMBER_OF_PROCESSORS" => Some("8".to_owned()),
            _ => None,
        });
        assert_eq!(env.len(), 3);
        assert_eq!(
            env["PATH"],
            r"C:\Windows\System32;C:\Windows;C:\Windows\System32\Wbem"
        );
        let block = windows_env_block(&env);
        let text = String::from_utf16(&block).unwrap();
        assert_eq!(
            text,
            "NUMBER_OF_PROCESSORS=8\0PATH=C:\\Windows\\System32;C:\\Windows;C:\\Windows\\System32\\Wbem\0SystemRoot=C:\\Windows\0\0"
        );
        assert_eq!(windows_env_block(&BTreeMap::new()), [0, 0]);
    }

    #[test]
    fn limits_and_tasks_are_validated() {
        ResourceLimits::default().validate().unwrap();
        assert!(ResourceLimits::default().is_empty());
        let mut limits = ResourceLimits {
            memory_max_bytes: Some(1024),
            ..ResourceLimits::default()
        };
        assert!(limits.validate().is_err());
        limits.memory_max_bytes = Some(256 * 1024 * 1024);
        limits.cpu_percent = Some(101);
        assert!(limits.validate().is_err());
        limits.cpu_percent = Some(50);
        limits.max_processes = Some(0);
        assert!(limits.validate().is_err());
        limits.max_processes = Some(64);
        limits.validate().unwrap();

        let root = std::env::temp_dir();
        let mut task = TaskSpec::new(root.join("tool"), &root);
        task.validate().unwrap();
        task.env.insert("A=B".to_owned(), "x".to_owned());
        assert!(task.validate().is_err());
        assert!(TaskSpec::new("tool", &root).validate().is_err());
    }

    #[test]
    fn win32_errors_map_to_actionable_kinds() {
        assert!(matches!(
            IsolationError::from_win32("CreateProcessAsUserW", None, 1314),
            IsolationError::MissingPrivilege(_)
        ));
        assert!(matches!(
            IsolationError::from_win32("LogonUserW", Some(GAME_ACCOUNT), 1326),
            IsolationError::Logon { ref account, .. } if account == GAME_ACCOUNT
        ));
        assert!(matches!(
            IsolationError::from_win32("LogonUserW", Some(GAME_ACCOUNT), 1385),
            IsolationError::Logon { .. }
        ));
        assert!(matches!(
            IsolationError::from_win32("LookupAccountNameW", Some(GAME_ACCOUNT), 1332),
            IsolationError::AccountMissing { .. }
        ));
        assert!(matches!(
            IsolationError::from_win32("CreateJobObjectW", None, 183),
            IsolationError::AlreadyExists(_)
        ));
        assert!(matches!(
            IsolationError::from_win32("OpenJobObjectW", None, 5),
            IsolationError::AccessDenied(_)
        ));
        assert!(matches!(
            IsolationError::from_win32("x", None, 87),
            IsolationError::Io { .. }
        ));
        let runtime: RuntimeError = IsolationError::Unsupported("nope".to_owned()).into();
        assert_eq!(runtime.to_string(), "nope");
    }

    #[tokio::test]
    async fn servers_launch_only_from_below_servers_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let config = IsolationConfig {
            mode: IsolationMode::None,
            servers_root: root.join("servers"),
            backups_root: root.join("backups"),
            state_dir: root.join("state"),
            runtime_dir: root.join("run"),
            secret_dir: root.join("state").join("launch"),
            woven_root: root.clone(),
            shim_source: PathBuf::new(),
        };
        let launcher = IsolationLauncher::new(config.clone()).unwrap();
        let endpoint = if cfg!(windows) {
            r"\\.\pipe\gameweaver-woven-test".to_owned()
        } else {
            root.join("run")
                .join("runtime.sock")
                .to_string_lossy()
                .into_owned()
        };
        let launch = |server_dir: PathBuf| ServerLaunch {
            spec: LaunchSpec {
                version: gw_shim::spec::SPEC_VERSION,
                server_id: Uuid::new_v4(),
                launch_id: Uuid::new_v4(),
                program: root.join("game"),
                args: Vec::new(),
                cwd: server_dir.clone(),
                server_dir,
                env: BTreeMap::new(),
                inherit_env: Vec::new(),
                stop: gw_shim::spec::StopSpec {
                    before: Vec::new(),
                    wait_secs: 0,
                    method: gw_shim::spec::StopMethod::Signal,
                    command: None,
                    signal: gw_shim::spec::StopSignal::Sigterm,
                    graceful_timeout_secs: 30,
                },
                log: gw_shim::spec::LogLimits::default(),
                ipc_endpoint: endpoint.clone(),
                step: None,
            },
            secret: Zeroizing::new(vec![0; 32]),
            limits: ResourceLimits::default(),
        };
        let servers = &config.servers_root;
        for dir in [root.join("backups").join("x"), servers.clone()] {
            let error = launcher
                .prepare_server(launch(dir.clone()))
                .await
                .unwrap_err();
            assert!(
                matches!(&error, IsolationError::Invalid(m) if m.contains("outside servers_root")),
                "{}: {error}",
                dir.display()
            );
        }
        // `..` is refused whether the spec check (Unix) or the launcher (Windows) sees it first.
        for dir in [
            servers.join("..").join("state"),
            servers.join("a").join("..").join("..").join("state"),
        ] {
            let error = launcher
                .prepare_server(launch(dir.clone()))
                .await
                .unwrap_err();
            assert!(
                matches!(&error, IsolationError::Invalid(_)),
                "{}: {error}",
                dir.display()
            );
        }
    }

    #[test]
    fn isolation_off_is_a_warned_mode_with_the_woven_account() {
        assert_eq!(IsolationMode::default(), IsolationMode::Dedicated);
        assert_eq!(IsolationMode::Dedicated.host_warning(), None);
        assert!(IsolationMode::None.host_warning().is_some());
        assert_eq!(IsolationMode::None.game_account(), WOVEN_ACCOUNT);
        assert_eq!(RunAs::Steam.account(), STEAM_ACCOUNT);
        assert_ne!(RunAs::Steam.account(), RunAs::GameUser.account());
    }

    const STEAM_SOCKET_UNIT: &str = include_str!("../../../../packaging/systemd/gw-steam.socket");
    const STEAM_TEMPLATE: &str = include_str!("../../../../packaging/systemd/gw-steam@.service");
    const STEAM_TMPFILES: &str =
        include_str!("../../../../packaging/linux/tmpfiles.d/gameweaver-steam.conf");

    #[test]
    fn the_steam_socket_admits_only_woven_and_starts_one_instance_per_connection() {
        let all = directives(STEAM_SOCKET_UNIT);
        assert_eq!(values(&all, "ListenStream"), vec![STEAM_TASK_SOCKET]);
        assert_eq!(values(&all, "Accept"), vec!["yes"]);
        assert_eq!(values(&all, "SocketUser"), vec![WOVEN_ACCOUNT]);
        assert_eq!(values(&all, "SocketMode"), vec!["0600"]);

        let all = directives(STEAM_TEMPLATE);
        assert_eq!(values(&all, "User"), vec![STEAM_ACCOUNT]);
        assert_eq!(values(&all, "Group"), vec![STEAM_ACCOUNT]);
        assert_eq!(values(&all, "SupplementaryGroups"), vec![GAME_ACCOUNT]);
        assert_eq!(values(&all, "StandardInput"), vec!["socket"]);
        assert_eq!(values(&all, "StandardOutput"), vec!["socket"]);
        assert_eq!(
            values(&all, "ExecStart"),
            vec!["/opt/gameweaver/bin/gw-woven steam-task"]
        );
        for (key, value) in [
            ("NoNewPrivileges", "yes"),
            ("CapabilityBoundingSet", ""),
            ("RestrictSUIDSGID", "yes"),
            ("ProtectSystem", "strict"),
            ("ProtectHome", "yes"),
            ("UMask", "0007"),
        ] {
            assert_eq!(values(&all, key), vec![value], "{key}");
        }
        let hidden = values(&all, "InaccessiblePaths").join(" ");
        assert!(hidden.contains("/var/lib/gameweaver-woven"));
        assert!(hidden.contains("/etc/gameweaver-woven"));
        assert!(values(&all, "ReadWritePaths")[0].starts_with(LINUX_STEAM_ROOT));
        assert_eq!(values(&all, "SystemCallArchitectures"), Vec::<&str>::new());

        let woven = values(&directives(WOVEN_UNIT), "ReadWritePaths").join(" ");
        assert!(woven.contains("-/var/lib/gameweaver-steam/runscripts"));
        assert!(woven.contains("-/var/lib/gameweaver-steam/steamcmd"));
        assert!(!woven.contains("-/var/lib/gameweaver-steam "));

        let lines: Vec<Vec<&str>> = STEAM_TMPFILES
            .lines()
            .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
            .map(|l| l.split_whitespace().collect())
            .collect();
        assert_eq!(
            lines,
            vec![
                vec![
                    "d",
                    LINUX_STEAM_ROOT,
                    "0711",
                    STEAM_ACCOUNT,
                    STEAM_ACCOUNT,
                    "-"
                ],
                vec![
                    "d",
                    "/var/lib/gameweaver-steam/runscripts",
                    "2750",
                    WOVEN_ACCOUNT,
                    STEAM_ACCOUNT,
                    "-"
                ],
                vec![
                    "d",
                    "/var/lib/gameweaver-steam/steamcmd",
                    "2750",
                    WOVEN_ACCOUNT,
                    STEAM_ACCOUNT,
                    "-"
                ],
            ]
        );
    }

    fn steam_task(root: &Path, home: &str, script: &str) -> TaskSpec {
        let home_dir = root.join(home);
        let mut spec = TaskSpec::new(home_dir.join("steamcmd.sh"), &home_dir);
        spec.args = vec![
            "+runscript".to_owned(),
            root.join("runscripts")
                .join(script)
                .to_string_lossy()
                .into_owned(),
        ];
        spec.env
            .insert("HOME".to_owned(), home_dir.to_string_lossy().into_owned());
        spec
    }

    #[test]
    fn steam_task_requests_name_only_a_home_and_a_runscript() {
        let root = PathBuf::from(LINUX_STEAM_ROOT);
        let script = "67e55044-10b1-426f-9247-bb680e5fe0c8.txt";
        let account = "4ab0c92f-e353-4d23-9a97-0f2881ff3097";
        let mut spec = steam_task(&root, account, script);
        spec.env.insert(
            STEAM_INSTALL_DIR_ENV.to_owned(),
            "/srv/gameweaver-woven/servers/x".to_owned(),
        );
        let request = SteamTaskRequest::from_spec(&spec, &root).unwrap();
        assert_eq!(request.home, account);
        assert_eq!(request.runscript, script);
        assert_eq!(
            request.install_dir.as_deref(),
            Some(Path::new("/srv/gameweaver-woven/servers/x"))
        );
        let line = request.encode();
        assert_eq!(line.last(), Some(&b'\n'));
        assert_eq!(
            SteamTaskRequest::decode(&line[..line.len() - 1]).unwrap(),
            request
        );
        assert_eq!(request.home_dir(&root), root.join(account));
        assert_eq!(
            request.runscript_path(&root),
            root.join("runscripts").join(script)
        );

        let refused = |spec: &TaskSpec| SteamTaskRequest::from_spec(spec, &root).is_err();
        let mut other = spec.clone();
        other.program = PathBuf::from("/bin/sh");
        assert!(refused(&other));
        let mut other = spec.clone();
        other.args.push("+quit".to_owned());
        assert!(refused(&other));
        let mut other = spec.clone();
        other.args[1] = "/tmp/a.txt".to_owned();
        assert!(refused(&other));
        let mut other = spec.clone();
        other.env.insert("LD_PRELOAD".to_owned(), "x".to_owned());
        assert!(refused(&other));
        let mut other = spec.clone();
        other.env.insert("HOME".to_owned(), "/root".to_owned());
        assert!(refused(&other));
        for (home, script) in [
            ("..", script),
            ("Anonymous", script),
            ("4AB0C92F-E353-4D23-9A97-0F2881FF3097", script),
            ("anonymous", "../x.txt"),
            ("anonymous", "a.txt"),
            ("anonymous", "67e55044-10b1-426f-9247-bb680e5fe0c8.sh"),
        ] {
            assert!(refused(&steam_task(&root, home, script)), "{home} {script}");
        }
        let mut other = spec;
        other
            .env
            .insert(STEAM_INSTALL_DIR_ENV.to_owned(), "/srv/../etc".to_owned());
        assert!(refused(&other));

        for bad in [
            &br#"{"version":2,"home":"anonymous","runscript":"67e55044-10b1-426f-9247-bb680e5fe0c8.txt"}"#[..],
            br#"{"version":1,"home":"anonymous","runscript":"67e55044-10b1-426f-9247-bb680e5fe0c8.txt","program":"/bin/sh"}"#,
            br#"{"version":1,"home":"anonymous","runscript":"67e55044-10b1-426f-9247-bb680e5fe0c8.txt","install_dir":"rel"}"#,
            b"not json",
        ] {
            assert!(SteamTaskRequest::decode(bad).is_err());
        }
        assert!(SteamTaskRequest::decode(&vec![b' '; MAX_STEAM_REQUEST + 1]).is_err());
    }

    #[test]
    fn steam_frames_round_trip_in_any_split() {
        let frames = vec![
            SteamFrame::Output(b"Update state (0x61) downloading, progress: 1.00".to_vec()),
            SteamFrame::Output(Vec::new()),
            SteamFrame::Exit(TaskExit {
                code: Some(-7),
                signal: None,
            }),
            SteamFrame::Exit(TaskExit {
                code: None,
                signal: Some(9),
            }),
            SteamFrame::Failed("bad request".to_owned()),
        ];
        let bytes: Vec<u8> = frames.iter().flat_map(SteamFrame::encode).collect();
        for step in [1, 2, 3, 7, bytes.len()] {
            let mut decoder = SteamFrameDecoder::default();
            let mut got = Vec::new();
            for chunk in bytes.chunks(step) {
                got.extend(decoder.push(chunk).unwrap());
            }
            assert_eq!(got, frames, "chunks of {step}");
        }
        let mut too_big = vec![1_u8];
        too_big.extend_from_slice(&u32::try_from(MAX_STEAM_FRAME + 1).unwrap().to_be_bytes());
        assert!(SteamFrameDecoder::default().push(&too_big).is_err());
        assert!(SteamFrameDecoder::default().push(&[9, 0, 0, 0, 0]).is_err());
        assert!(
            SteamFrameDecoder::default()
                .push(&[2, 0, 0, 0, 1, 0])
                .is_err()
        );
    }
}
