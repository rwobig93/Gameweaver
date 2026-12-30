//! Linux side of game process isolation: the `gw-game@<id>.service` template started through
//! `systemctl` (polkit grants `gameweaver-woven` start, stop and kill on it, nothing else),
//! the launch files the unit reads, short-lived tasks, and the group-based ownership policy.
//!
//! Woven has no capabilities (`CapabilityBoundingSet=` empty, `NoNewPrivileges=yes`), so it
//! never changes a file's owner. Server files are shared through the group
//! `gameweaver-game`, which Woven holds as a supplementary group: set-group-id directories,
//! group read-write modes, `UMask=0007` in the game unit and a default ACL so files created
//! by any account (including `SteamCMD` with its own umask) stay usable by both.

use std::collections::BTreeMap;
use std::ffi::CStr;
use std::io::{self, Write as _};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use gw_common::fs_meta::FileOwner;
use rustix::fs::{FileType, Gid, Mode, OFlags, XattrFlags};
use rustix::io::Errno;
use uuid::Uuid;

use super::isolation::Instance;
use super::isolation::{
    AclTag, DriftFinding, GAME_ACCOUNT, IsolationConfig, IsolationError, IsolationMode,
    LINUX_STEAM_ROOT, MAX_STEAM_FRAME, RepairReport, RunAs, STEAM_ACCOUNT, STEAM_TASK_SOCKET,
    ServerLaunch, SteamFrame, SteamFrameDecoder, SteamTaskRequest, TaskChild, TaskExit, TaskReader,
    TaskSpec, TaskWriter, UnitVerb, check_unit_before_start, encode_posix_acl, parse_show,
    server_dir_default_acl, systemctl_args,
};
use crate::state::{RuntimeKind, RuntimeRecord};

/// Extended attribute holding a directory's default ACL.
const DEFAULT_ACL_XATTR: &str = "system.posix_acl_default";
/// Extended attribute holding an entry's access ACL.
const ACCESS_ACL_XATTR: &str = "system.posix_acl_access";

// The `SteamCMD` account's uid as extra ACL user of server directories, when the account
// exists: `SteamCMD` writes install directories as `gameweaver-steam` (ADR 0003).
fn steam_users() -> &'static [u32] {
    static USERS: std::sync::OnceLock<Vec<u32>> = std::sync::OnceLock::new();
    USERS.get_or_init(|| {
        LinuxAccounts::read()
            .ok()
            .and_then(|accounts| accounts.uid(STEAM_ACCOUNT))
            .into_iter()
            .collect()
    })
}

/// The owner of files local account `name` creates, when the account exists.
pub(super) fn account_owner(name: &str) -> Option<FileOwner> {
    LinuxAccounts::read()
        .ok()?
        .uid(name)
        .map(FileOwner::from_uid)
}
/// Entries [`repair_permissions`] visits at most, so a hostile tree cannot keep it busy.
const MAX_REPAIR_ENTRIES: usize = 500_000;

/// The game account: its uid and the gid of the shared group `gameweaver-game`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GameAccount {
    /// Uid of `gameweaver-game`.
    pub uid: u32,
    /// Gid of the group `gameweaver-game`.
    pub gid: u32,
}

impl GameAccount {
    /// Looks the account and group up in `/etc/passwd` and `/etc/group`. Only local accounts
    /// count: the installer creates them as system accounts.
    pub fn lookup() -> Result<Self, IsolationError> {
        let accounts = LinuxAccounts::read()?;
        accounts.game()
    }

    /// The owner of files the game account creates, for untrusted reads.
    pub fn owner(&self) -> FileOwner {
        FileOwner::from_uid(self.uid)
    }
}

/// The local account databases.
#[derive(Debug, Clone, Default)]
pub struct LinuxAccounts {
    passwd: String,
    group: String,
}

impl LinuxAccounts {
    /// Reads `/etc/passwd` and `/etc/group`.
    pub fn read() -> Result<Self, IsolationError> {
        let read = |path: &str| {
            std::fs::read_to_string(path).map_err(|e| IsolationError::io(format!("read {path}"), e))
        };
        Ok(Self::from_text(read("/etc/passwd")?, read("/etc/group")?))
    }

    /// Accounts from the text of `passwd` and `group` files.
    pub fn from_text(passwd: impl Into<String>, group: impl Into<String>) -> Self {
        Self {
            passwd: passwd.into(),
            group: group.into(),
        }
    }

    /// Uid of user `name`.
    pub fn uid(&self, name: &str) -> Option<u32> {
        field_of(&self.passwd, name, 2)
    }

    /// Gid of group `name`.
    pub fn gid(&self, name: &str) -> Option<u32> {
        field_of(&self.group, name, 2)
    }

    /// The game account and group.
    pub fn game(&self) -> Result<GameAccount, IsolationError> {
        let missing = |what: &str| IsolationError::AccountMissing {
            account: GAME_ACCOUNT.to_owned(),
            detail: format!("no {what} `{GAME_ACCOUNT}` in /etc/{what}"),
        };
        Ok(GameAccount {
            uid: self.uid(GAME_ACCOUNT).ok_or_else(|| missing("passwd"))?,
            gid: self.gid(GAME_ACCOUNT).ok_or_else(|| missing("group"))?,
        })
    }
}

// Field `index` (numeric) of the colon-separated entry named `name`.
fn field_of(text: &str, name: &str, index: usize) -> Option<u32> {
    text.lines().find_map(|line| {
        let mut fields = line.split(':');
        if fields.next()? != name {
            return None;
        }
        fields.nth(index - 1)?.parse().ok()
    })
}

/// `systemctl` calls on game units. Runs the binary directly with an argument list.
#[derive(Debug, Clone)]
pub struct SystemdUnits {
    program: PathBuf,
}

impl Default for SystemdUnits {
    fn default() -> Self {
        Self::new("/usr/bin/systemctl")
    }
}

impl SystemdUnits {
    /// Calls through `program` (`/usr/bin/systemctl` by default).
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
        }
    }

    /// Runs `verb` on the unit of `instance` (a server id names its primary unit) and returns
    /// its standard output.
    pub async fn run(
        &self,
        verb: UnitVerb,
        instance: impl Into<Instance>,
    ) -> Result<String, IsolationError> {
        let instance = instance.into();
        let args = systemctl_args(verb, instance);
        let output = tokio::process::Command::new(&self.program)
            .args(&args)
            .env_clear()
            .env("SYSTEMD_PAGER", "")
            .env("SYSTEMD_COLORS", "0")
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|e| IsolationError::io(format!("run {}", self.program.display()), e))?;
        if !output.status.success() {
            return Err(IsolationError::Systemd {
                verb: format!("{verb:?}").to_lowercase(),
                unit: instance.unit_name(),
                detail: String::from_utf8_lossy(&output.stderr)
                    .trim()
                    .chars()
                    .take(512)
                    .collect(),
            });
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// The unit's properties ([`super::isolation::SHOW_PROPERTIES`]).
    pub async fn show(
        &self,
        instance: impl Into<Instance>,
    ) -> Result<BTreeMap<String, String>, IsolationError> {
        Ok(parse_show(&self.run(UnitVerb::Show, instance).await?))
    }

    /// `StopUnit`: the shim gets `SIGTERM` and runs the stop spec; systemd kills the rest
    /// after `TimeoutStopSec`.
    pub async fn stop(&self, instance: impl Into<Instance>) -> Result<(), IsolationError> {
        self.run(UnitVerb::Stop, instance).await.map(drop)
    }

    /// `KillUnit` with `SIGKILL` for every process of the unit.
    pub async fn kill(&self, instance: impl Into<Instance>) -> Result<(), IsolationError> {
        self.run(UnitVerb::Kill, instance).await.map(drop)
    }

    /// The game units (primary and other launch steps) that are active, activating or
    /// deactivating.
    pub async fn list_active(&self) -> Result<Vec<Instance>, IsolationError> {
        let output = tokio::process::Command::new(&self.program)
            .args(super::isolation::LIST_UNITS_ARGS)
            .env_clear()
            .env("SYSTEMD_PAGER", "")
            .env("SYSTEMD_COLORS", "0")
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|e| IsolationError::io(format!("run {}", self.program.display()), e))?;
        if !output.status.success() {
            return Err(IsolationError::Systemd {
                verb: "list-units".to_owned(),
                unit: "gw-game@*.service".to_owned(),
                detail: String::from_utf8_lossy(&output.stderr)
                    .trim()
                    .chars()
                    .take(512)
                    .collect(),
            });
        }
        Ok(super::isolation::parse_unit_list(&String::from_utf8_lossy(
            &output.stdout,
        )))
    }
}

pub(super) struct Launcher {
    config: IsolationConfig,
    units: SystemdUnits,
    // The group of the launch spec directory: `gameweaver-game`, or Woven's own group when
    // isolation is off and the shim runs as Woven.
    spec_gid: u32,
}

impl std::fmt::Debug for Launcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Launcher")
            .field("mode", &self.config.mode)
            .field("spec_gid", &self.spec_gid)
            .finish_non_exhaustive()
    }
}

impl Launcher {
    pub(super) fn new(config: IsolationConfig) -> Result<Self, IsolationError> {
        let spec_gid = match config.mode {
            IsolationMode::Dedicated => GameAccount::lookup()?.gid,
            IsolationMode::None => rustix::process::getegid().as_raw(),
        };
        Ok(Self {
            config,
            units: SystemdUnits::default(),
            spec_gid,
        })
    }

    pub(super) const fn config(&self) -> &IsolationConfig {
        &self.config
    }

    pub(super) async fn prepare(
        &self,
        launch: ServerLaunch,
    ) -> Result<super::isolation::PendingLaunch, IsolationError> {
        if !launch.limits.is_empty() {
            return Err(IsolationError::Unsupported(
                "per-server limits on Linux come from drop-ins for gw-game@<id>.service, not from Woven".to_owned(),
            ));
        }
        let instance = Instance::of_spec(&launch.spec);
        let props = self.units.show(instance).await?;
        if matches!(
            props.get("ActiveState").map(String::as_str),
            Some("active" | "activating" | "deactivating" | "reloading")
        ) {
            return Err(IsolationError::AlreadyExists(instance.unit_name()));
        }
        check_unit_before_start(
            &props,
            self.config.mode,
            launch.spec.stop.graceful_timeout_secs,
            &launch.spec.server_dir,
        )?;
        let spec_json = launch
            .spec
            .to_json()
            .map_err(|e| IsolationError::Invalid(e.to_string()))?;
        let id = instance.name();
        let spec_dir = self.config.runtime_dir.join(&id);
        let secret_path = self.config.secret_dir.join(format!("{id}.secret"));
        // Armed from here: an error below or a dropped launch removes what was written.
        let pending = Pending {
            units: self.units.clone(),
            instance,
            secret_path: secret_path.clone(),
            spec_dir: spec_dir.clone(),
            armed: true,
        };
        write_private_dir(&self.config.secret_dir, 0o700, None)?;
        write_file(&secret_path, &launch.secret, 0o600, None)?;
        write_private_dir(&spec_dir, 0o750, Some(self.spec_gid))?;
        write_file(
            &spec_dir.join("launch.json"),
            &spec_json,
            0o640,
            Some(self.spec_gid),
        )?;

        let mut record = Instance::new_record(&launch.spec, RuntimeKind::Systemd);
        record.unit_name = Some(instance.unit_name());
        Ok(super::isolation::PendingLaunch::new(record, pending))
    }

    pub(super) async fn run_task(
        &self,
        spec: TaskSpec,
        run_as: RunAs,
    ) -> Result<TaskChild, IsolationError> {
        if run_as == RunAs::Steam {
            return spawn_steam_task(
                &spec,
                Path::new(LINUX_STEAM_ROOT),
                Path::new(STEAM_TASK_SOCKET),
            )
            .await;
        }
        let as_woven = matches!(run_as, RunAs::Woven)
            || (self.config.mode == IsolationMode::None && run_as == RunAs::GameUser);
        if !as_woven {
            return Err(IsolationError::Unsupported(format!(
                "Woven cannot start a task as {} on Linux: it has no capabilities, and tasks as other accounts need a task unit (docs/dev/adr/0002-game-process-isolation.md)",
                run_as.account()
            )));
        }
        spawn_woven_task(&spec)
    }
}

/// Runs `spec` (a `SteamCMD` task over `root`, [`LINUX_STEAM_ROOT`] in production) through
/// the `gw-steam.socket` unit listening on `socket`: one connection is one
/// `gw-steam@.service` instance as `gameweaver-steam`. Its output arrives as frames and is
/// unpacked into the task's stdout; [`TaskChild::kill`] and dropping the task close the
/// connection, which ends the run.
pub(super) async fn spawn_steam_task(
    spec: &TaskSpec,
    root: &Path,
    socket: &Path,
) -> Result<TaskChild, IsolationError> {
    let request = SteamTaskRequest::from_spec(spec, root)?;
    let mut stream = tokio::net::UnixStream::connect(socket)
        .await
        .map_err(|e| match e.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => {
                IsolationError::Unsupported(format!(
                    "the SteamCMD task socket {} is not available ({e}); install and enable gw-steam.socket",
                    socket.display()
                ))
            }
            io::ErrorKind::PermissionDenied => IsolationError::AccessDenied(format!(
                "{}: only gameweaver-woven may connect",
                socket.display()
            )),
            _ => IsolationError::io(format!("connect {}", socket.display()), e),
        })?;
    tokio::io::AsyncWriteExt::write_all(&mut stream, &request.encode())
        .await
        .map_err(|e| IsolationError::io("send the SteamCMD task request", e))?;
    let std_stream = stream
        .into_std()
        .map_err(|e| IsolationError::io("SteamCMD task socket", e))?;
    let control = std_stream
        .try_clone()
        .map_err(|e| IsolationError::io("SteamCMD task socket", e))?;
    let stream = tokio::net::UnixStream::from_std(std_stream)
        .map_err(|e| IsolationError::io("SteamCMD task socket", e))?;
    let (read, write) = stream.into_split();
    let (output, sink) = tokio::io::duplex(MAX_STEAM_FRAME);
    let (exit_tx, exit_rx) = tokio::sync::oneshot::channel();
    let decoder = tokio::spawn(relay_frames(read, sink, exit_tx));
    let (stdin, held) = if spec.stdin {
        (Some(Box::pin(write) as TaskWriter), None)
    } else {
        (None, Some(write))
    };
    Ok(TaskChild::new(
        0,
        TaskProcess::Steam(SteamTask {
            control,
            exit: Some(exit_rx),
            decoder,
            _held: held,
        }),
        stdin,
        Some(Box::pin(output) as TaskReader),
        None,
    ))
}

// Unpacks frames from the unit: output into `sink`, the exit status (or the unit's own
// failure) into `exit`.
async fn relay_frames(
    mut read: tokio::net::unix::OwnedReadHalf,
    mut sink: tokio::io::DuplexStream,
    exit: tokio::sync::oneshot::Sender<io::Result<TaskExit>>,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut decoder = SteamFrameDecoder::default();
    let mut chunk = vec![0_u8; 16 * 1024];
    let outcome = 'read: loop {
        let n = match read.read(&mut chunk).await {
            Ok(0) => {
                break Err(io::Error::other(
                    "the SteamCMD task unit closed without an exit status",
                ));
            }
            Ok(n) => n,
            Err(e) => break Err(e),
        };
        let frames = match decoder.push(&chunk[..n]) {
            Ok(frames) => frames,
            Err(e) => break Err(io::Error::other(e.to_string())),
        };
        for frame in frames {
            match frame {
                SteamFrame::Output(bytes) => {
                    if sink.write_all(&bytes).await.is_err() {
                        // Nobody reads the output any more; keep waiting for the exit.
                    }
                }
                SteamFrame::Exit(status) => break 'read Ok(status),
                SteamFrame::Failed(message) => {
                    break 'read Err(io::Error::other(format!(
                        "the SteamCMD task unit failed: {message}"
                    )));
                }
            }
        }
    };
    drop(sink);
    let _ = exit.send(outcome);
}

/// A `SteamCMD` run in a `gw-steam@.service` instance.
pub(super) struct SteamTask {
    control: std::os::unix::net::UnixStream,
    exit: Option<tokio::sync::oneshot::Receiver<io::Result<TaskExit>>>,
    decoder: tokio::task::JoinHandle<()>,
    _held: Option<tokio::net::unix::OwnedWriteHalf>,
}

impl SteamTask {
    fn close(&self) {
        let _ = self.control.shutdown(std::net::Shutdown::Both);
    }
}

/// A prepared Linux launch: the secret and spec files exist, the unit is not started.
#[derive(Debug)]
pub(super) struct Pending {
    units: SystemdUnits,
    instance: Instance,
    secret_path: PathBuf,
    spec_dir: PathBuf,
    armed: bool,
}

impl Pending {
    pub(super) async fn start(
        mut self,
        mut record: RuntimeRecord,
    ) -> Result<RuntimeRecord, IsolationError> {
        self.units.run(UnitVerb::Start, self.instance).await?;
        // The unit runs: the shim may still be reading its spec, so nothing is undone from
        // here. systemd copied the credential into the unit's credentials directory at start.
        self.armed = false;
        let _ = std::fs::remove_file(&self.secret_path);
        let props = self.units.show(self.instance).await?;
        let main_pid: i64 = props
            .get("MainPID")
            .and_then(|p| p.parse().ok())
            .unwrap_or(0);
        let invocation = props.get("InvocationID").cloned().unwrap_or_default();
        if main_pid <= 0 || invocation.is_empty() {
            return Err(IsolationError::Systemd {
                verb: "start".to_owned(),
                unit: self.instance.unit_name(),
                detail: format!(
                    "the shim is not running (ActiveState={}, Result={})",
                    props.get("ActiveState").map_or("", String::as_str),
                    props.get("Result").map_or("", String::as_str)
                ),
            });
        }
        record.invocation_id = Some(invocation);
        record.main_pid = Some(main_pid);
        Ok(record)
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.secret_path);
            let _ = std::fs::remove_dir_all(&self.spec_dir);
        }
    }
}

// A directory Woven owns, not a link, with `mode` and optionally group `gid`.
fn write_private_dir(dir: &Path, mode: u32, gid: Option<u32>) -> Result<(), IsolationError> {
    match std::fs::DirBuilder::new().mode(mode).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(IsolationError::io(format!("create {}", dir.display()), e)),
    }
    let fd = rustix::fs::open(
        dir,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| IsolationError::io(format!("open {}", dir.display()), e.into()))?;
    let stat = rustix::fs::fstat(&fd).map_err(|e| IsolationError::io("fstat", e.into()))?;
    if stat.st_uid != rustix::process::geteuid().as_raw() {
        return Err(IsolationError::AccessDenied(format!(
            "{} is not owned by Woven",
            dir.display()
        )));
    }
    if let Some(gid) = gid {
        rustix::fs::fchown(&fd, None, Some(Gid::from_raw(gid)))
            .map_err(|e| IsolationError::io(format!("chgrp {}", dir.display()), e.into()))?;
    }
    rustix::fs::fchmod(&fd, Mode::from_raw_mode(mode))
        .map_err(|e| IsolationError::io(format!("chmod {}", dir.display()), e.into()))?;
    Ok(())
}

// Writes `bytes` to `path` through a temporary file and a rename, with `mode` and group.
fn write_file(
    path: &Path,
    bytes: &[u8],
    mode: u32,
    gid: Option<u32>,
) -> Result<(), IsolationError> {
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let result = (|| -> io::Result<()> {
        // `create_new` is O_CREAT | O_EXCL, which never follows a link at the name.
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&tmp)?;
        if let Some(gid) = gid {
            rustix::fs::fchown(&file, None, Some(Gid::from_raw(gid)))?;
        }
        file.set_permissions(std::fs::Permissions::from_mode(mode))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if let Err(error) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(IsolationError::io(
            format!("write {}", path.display()),
            error,
        ));
    }
    Ok(())
}

fn spawn_woven_task(spec: &TaskSpec) -> Result<TaskChild, IsolationError> {
    let mut command = tokio::process::Command::new(&spec.program);
    command
        .args(&spec.args)
        .current_dir(&spec.cwd)
        .env_clear()
        .envs(&spec.env)
        .stdin(if spec.stdin {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    let mut child = command
        .spawn()
        .map_err(|e| IsolationError::io(format!("start {}", spec.program.display()), e))?;
    let pid = child.id().unwrap_or(0);
    let stdin = child.stdin.take().map(|s| Box::pin(s) as TaskWriter);
    let stdout = child.stdout.take().map(|s| Box::pin(s) as TaskReader);
    let stderr = child.stderr.take().map(|s| Box::pin(s) as TaskReader);
    Ok(TaskChild::new(
        pid,
        TaskProcess::Child(ChildTask {
            child,
            pgid: pid,
            done: false,
        }),
        stdin,
        stdout,
        stderr,
    ))
}

/// A running Linux task: a child of Woven, or a `SteamCMD` run in its task unit.
pub(super) enum TaskProcess {
    /// A child process leading its own process group.
    Child(ChildTask),
    /// A connection to a `gw-steam@.service` instance.
    Steam(SteamTask),
}

impl TaskProcess {
    pub(super) async fn wait(&mut self) -> io::Result<TaskExit> {
        match self {
            Self::Child(task) => task.wait().await,
            Self::Steam(task) => {
                let exit = task
                    .exit
                    .take()
                    .ok_or_else(|| io::Error::other("the SteamCMD task was already waited for"))?;
                let outcome = exit
                    .await
                    .unwrap_or_else(|_| Err(io::Error::other("the SteamCMD task relay ended")));
                task.close();
                outcome
            }
        }
    }

    pub(super) fn kill(&mut self) -> io::Result<()> {
        match self {
            Self::Child(task) => task.kill(),
            Self::Steam(task) => {
                task.close();
                Ok(())
            }
        }
    }
}

impl Drop for SteamTask {
    fn drop(&mut self) {
        self.close();
        self.decoder.abort();
    }
}

/// A child of Woven leading its own process group, so a kill reaches what it started too.
pub(super) struct ChildTask {
    child: tokio::process::Child,
    pgid: u32,
    done: bool,
}

impl ChildTask {
    async fn wait(&mut self) -> io::Result<TaskExit> {
        use std::os::unix::process::ExitStatusExt;
        let status = self.child.wait().await?;
        // The group may still hold processes the task started; they die with it.
        self.kill_group();
        self.done = true;
        Ok(TaskExit {
            code: status.code(),
            signal: status.signal(),
        })
    }

    fn kill(&mut self) -> io::Result<()> {
        self.kill_group();
        match self.child.start_kill() {
            Err(e) if e.kind() == io::ErrorKind::InvalidInput => Ok(()),
            other => other,
        }
    }

    fn kill_group(&self) {
        if let Some(pid) = i32::try_from(self.pgid)
            .ok()
            .and_then(rustix::process::Pid::from_raw)
        {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
    }
}

impl Drop for ChildTask {
    fn drop(&mut self) {
        if !self.done {
            self.kill_group();
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Ownership policy.

fn open_dir_nofollow(dir: Option<&OwnedFd>, path: &Path) -> io::Result<OwnedFd> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    match dir {
        Some(parent) => rustix::fs::openat(parent, path, flags, Mode::empty()),
        None => rustix::fs::open(path, flags, Mode::empty()),
    }
    .map_err(io::Error::from)
}

// Opens an entry of `parent` without following a link and without blocking on a FIFO.
fn open_entry_nofollow(parent: &OwnedFd, name: &Path) -> io::Result<OwnedFd> {
    rustix::fs::openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(io::Error::from)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fixed {
    Changed,
    Unchanged,
    NotOwned,
}

// Group `gid`, set-group-id and group `rwx` on a directory Woven owns; no access for others.
fn fix_dir(fd: impl AsFd, gid: u32, me: u32) -> io::Result<Fixed> {
    let stat = rustix::fs::fstat(&fd)?;
    if stat.st_uid != me {
        return Ok(Fixed::NotOwned);
    }
    let mut changed = Fixed::Unchanged;
    if stat.st_gid != gid {
        rustix::fs::fchown(&fd, None, Some(Gid::from_raw(gid)))?;
        changed = Fixed::Changed;
    }
    let mode = stat.st_mode & 0o7777;
    let wanted = (mode | 0o2770) & !0o007;
    if mode != wanted || changed == Fixed::Changed {
        // chown clears the set-group-id bit, so the mode is set again after it.
        rustix::fs::fchmod(&fd, Mode::from_raw_mode(wanted))?;
        changed = Fixed::Changed;
    }
    Ok(changed)
}

// Group `gid` and group read-write on a regular file Woven owns; no set-id bits, nothing for
// others.
fn fix_file(fd: impl AsFd, gid: u32, me: u32) -> io::Result<Fixed> {
    let stat = rustix::fs::fstat(&fd)?;
    if stat.st_uid != me {
        return Ok(Fixed::NotOwned);
    }
    let mut changed = Fixed::Unchanged;
    if stat.st_gid != gid {
        rustix::fs::fchown(&fd, None, Some(Gid::from_raw(gid)))?;
        changed = Fixed::Changed;
    }
    let mode = stat.st_mode & 0o7777;
    let wanted = (mode & 0o777 | 0o660) & !0o007;
    if mode != wanted || changed == Fixed::Changed {
        rustix::fs::fchmod(&fd, Mode::from_raw_mode(wanted))?;
        changed = Fixed::Changed;
    }
    Ok(changed)
}

// Sets the server directory default ACL, and with `extra_users` (the `SteamCMD` account) an
// access ACL that lets them write the directory itself; a file system without ACLs keeps
// working on the set-group-id bit and the game unit's umask alone.
fn set_default_acl(fd: impl AsFd, extra_users: &[u32]) -> io::Result<bool> {
    match rustix::fs::fsetxattr(
        &fd,
        DEFAULT_ACL_XATTR,
        &server_dir_default_acl(extra_users),
        XattrFlags::empty(),
    ) {
        Ok(()) => {}
        Err(Errno::OPNOTSUPP) => return Ok(false),
        Err(e) => return Err(e.into()),
    }
    if !extra_users.is_empty() {
        rustix::fs::fsetxattr(
            &fd,
            ACCESS_ACL_XATTR,
            &server_dir_access_acl(extra_users),
            XattrFlags::empty(),
        )?;
    }
    Ok(true)
}

// The access ACL of a directory Woven owns that `extra_users` may also write: owner and group
// `rwx`, the extra users `rwx`, others nothing.
fn server_dir_access_acl(extra_users: &[u32]) -> Vec<u8> {
    let mut entries = vec![
        (AclTag::UserObj, 0o7),
        (AclTag::GroupObj, 0o7),
        (AclTag::Mask, 0o7),
        (AclTag::Other, 0),
    ];
    entries.extend(extra_users.iter().map(|uid| (AclTag::User(*uid), 0o7)));
    encode_posix_acl(&entries)
}

fn has_default_acl(fd: impl AsFd) -> bool {
    rustix::fs::fgetxattr_query(&fd, DEFAULT_ACL_XATTR).is_ok_and(|n| n > 0)
}

fn me() -> u32 {
    rustix::process::geteuid().as_raw()
}

// By reference like the Windows account, which holds a SID string.
#[allow(clippy::trivially_copy_pass_by_ref)]
pub(super) fn hand_back(account: &GameAccount, root: &Path, rel: &str) -> io::Result<()> {
    let me = me();
    let mut dir = open_dir_nofollow(None, root)?;
    let mut parts = rel.split('/').peekable();
    while let Some(part) = parts.next() {
        let name = Path::new(part);
        if parts.peek().is_some() {
            let next = open_dir_nofollow(Some(&dir), name)?;
            if fix_dir(&next, account.gid, me)? == Fixed::Changed {
                set_default_acl(&next, steam_users())?;
            }
            dir = next;
        } else {
            let entry = open_entry_nofollow(&dir, name)?;
            let stat = rustix::fs::fstat(&entry)?;
            match FileType::from_raw_mode(stat.st_mode) {
                FileType::RegularFile => {
                    fix_file(&entry, account.gid, me)?;
                }
                FileType::Directory => {
                    if fix_dir(&entry, account.gid, me)? == Fixed::Changed {
                        set_default_acl(&entry, steam_users())?;
                    }
                }
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("{rel} is not a regular file or directory"),
                    ));
                }
            }
        }
    }
    Ok(())
}

pub(super) fn prepare_server_dir(
    config: &IsolationConfig,
    server_id: Uuid,
) -> Result<PathBuf, IsolationError> {
    let gid = match config.mode {
        IsolationMode::Dedicated => GameAccount::lookup()?.gid,
        IsolationMode::None => rustix::process::getegid().as_raw(),
    };
    let root = open_dir_nofollow(None, &config.servers_root)
        .map_err(|e| IsolationError::io(format!("open {}", config.servers_root.display()), e))?;
    let name = server_id.as_hyphenated().to_string();
    match rustix::fs::mkdirat(&root, name.as_str(), Mode::from_raw_mode(0o2770)) {
        Ok(()) | Err(Errno::EXIST) => {}
        Err(e) => {
            return Err(IsolationError::io(
                format!("create server dir {name}"),
                e.into(),
            ));
        }
    }
    let dir = open_dir_nofollow(Some(&root), Path::new(&name))
        .map_err(|e| IsolationError::io(format!("open server dir {name}"), e))?;
    let io_err = |e: io::Error| IsolationError::io(format!("secure server dir {name}"), e);
    if fix_dir(&dir, gid, me()).map_err(io_err)? == Fixed::NotOwned {
        return Err(IsolationError::AccessDenied(format!(
            "server dir {name} is not owned by Woven"
        )));
    }
    if !set_default_acl(&dir, steam_users()).map_err(io_err)? {
        tracing::warn!(server = %server_id, "the file system has no POSIX ACLs; files keep group access through the set-group-id bit and the game unit's umask only");
    }
    Ok(config.servers_root.join(name))
}

pub(super) fn repair_permissions(
    config: &IsolationConfig,
    server_dir: &Path,
) -> Result<RepairReport, IsolationError> {
    let gid = match config.mode {
        IsolationMode::Dedicated => GameAccount::lookup()?.gid,
        IsolationMode::None => rustix::process::getegid().as_raw(),
    };
    let me = me();
    let mut report = RepairReport::default();
    let root = open_dir_nofollow(None, server_dir)
        .map_err(|e| IsolationError::io(format!("open {}", server_dir.display()), e))?;
    let mut stack: Vec<(OwnedFd, PathBuf)> = vec![(root, server_dir.to_path_buf())];
    let mut visited = 0_usize;
    while let Some((dir, path)) = stack.pop() {
        match fix_dir(&dir, gid, me) {
            Ok(Fixed::Changed) => {
                let _ = set_default_acl(&dir, steam_users());
                report.fixed.push(path.clone());
            }
            Ok(Fixed::Unchanged) => {
                if !has_default_acl(&dir) && set_default_acl(&dir, steam_users()).unwrap_or(false) {
                    report.fixed.push(path.clone());
                }
            }
            Ok(Fixed::NotOwned) => check_foreign(&dir, gid, true, &path, &mut report),
            Err(e) => report.failed.push(finding(&path, &e.to_string())),
        }
        let entries = match rustix::fs::Dir::read_from(&dir) {
            Ok(entries) => entries,
            Err(e) => {
                report
                    .failed
                    .push(finding(&path, &io::Error::from(e).to_string()));
                continue;
            }
        };
        for entry in entries {
            visited += 1;
            if visited > MAX_REPAIR_ENTRIES {
                report.failed.push(finding(
                    server_dir,
                    &format!("stopped after {MAX_REPAIR_ENTRIES} entries"),
                ));
                return Ok(report);
            }
            let Ok(entry) = entry else { continue };
            let name = entry.file_name();
            if name == c"." || name == c".." {
                continue;
            }
            let child = path.join(cstr_path(name));
            let name = Path::new(cstr_path(name));
            let kind = match entry.file_type() {
                FileType::Unknown => {
                    rustix::fs::statat(&dir, name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW)
                        .map_or(FileType::Unknown, |s| FileType::from_raw_mode(s.st_mode))
                }
                known => known,
            };
            match kind {
                FileType::Directory => match open_dir_nofollow(Some(&dir), name) {
                    Ok(fd) => stack.push((fd, child)),
                    Err(e) => report.failed.push(finding(&child, &e.to_string())),
                },
                FileType::RegularFile => match open_entry_nofollow(&dir, name)
                    .and_then(|fd| fix_file(&fd, gid, me).map(|r| (fd, r)))
                {
                    Ok((_, Fixed::Changed)) => report.fixed.push(child),
                    Ok((_, Fixed::Unchanged)) => {}
                    Ok((fd, Fixed::NotOwned)) => {
                        check_foreign(&fd, gid, false, &child, &mut report);
                    }
                    Err(e) => report.failed.push(finding(&child, &e.to_string())),
                },
                // Links are never followed or changed; the SteamCMD link check removes them.
                _ => {}
            }
        }
    }
    Ok(report)
}

fn cstr_path(name: &CStr) -> &str {
    name.to_str().unwrap_or("")
}

// An entry Woven does not own: report it when the game group cannot use it.
fn check_foreign(fd: impl AsFd, gid: u32, is_dir: bool, path: &Path, report: &mut RepairReport) {
    let Ok(stat) = rustix::fs::fstat(&fd) else {
        return;
    };
    let needed = if is_dir { 0o070 } else { 0o060 };
    if stat.st_gid != gid || stat.st_mode & needed != needed {
        report.failed.push(finding(
            path,
            &format!(
                "owned by uid {} with group {} and mode {:o}; only its owner can give the game group access",
                stat.st_uid,
                stat.st_gid,
                stat.st_mode & 0o7777
            ),
        ));
    }
}

fn finding(path: &Path, problem: &str) -> DriftFinding {
    DriftFinding {
        path: path.to_path_buf(),
        problem: problem.to_owned(),
    }
}

pub(super) fn check_drift(config: &IsolationConfig) -> Vec<DriftFinding> {
    let mut findings = Vec::new();
    for (sysctl, name) in [
        ("/proc/sys/fs/protected_hardlinks", "fs.protected_hardlinks"),
        ("/proc/sys/fs/protected_symlinks", "fs.protected_symlinks"),
    ] {
        match std::fs::read_to_string(sysctl) {
            Ok(value) if value.trim() == "1" => {}
            Ok(value) => findings.push(finding(
                Path::new(sysctl),
                &format!("{name} is {}; set it to 1 so game processes cannot plant links to other accounts' files", value.trim()),
            )),
            Err(e) => findings.push(finding(Path::new(sysctl), &format!("cannot read {name}: {e}"))),
        }
    }
    if config.mode == IsolationMode::None {
        findings.push(finding(
            &config.servers_root,
            "isolation is off: game servers run as the Woven account",
        ));
        return findings;
    }
    let accounts = match LinuxAccounts::read() {
        Ok(accounts) => accounts,
        Err(e) => {
            findings.push(finding(Path::new("/etc/passwd"), &e.to_string()));
            return findings;
        }
    };
    match accounts.game() {
        Ok(game) => findings.extend(drift_for(
            config,
            game,
            accounts.uid(STEAM_ACCOUNT).is_some(),
        )),
        Err(e) => findings.push(finding(&config.servers_root, &e.to_string())),
    }
    findings
}

/// Home of the `SteamCMD` account: one 0700 home per Steam account and the runscripts.
pub const STEAM_ROOT: &str = LINUX_STEAM_ROOT;

fn drift_for(config: &IsolationConfig, game: GameAccount, steam: bool) -> Vec<DriftFinding> {
    let mut findings = Vec::new();
    check_dir(&mut findings, &config.servers_root, |stat| {
        if stat.st_gid != game.gid {
            Some(format!(
                "group is {} instead of {GAME_ACCOUNT} ({})",
                stat.st_gid, game.gid
            ))
        } else if stat.st_mode & 0o2050 != 0o2050 {
            Some(format!(
                "mode {:o} lacks set-group-id or group read and search",
                stat.st_mode & 0o7777
            ))
        } else if stat.st_mode & 0o007 != 0 {
            Some(format!(
                "mode {:o} gives other users access",
                stat.st_mode & 0o7777
            ))
        } else {
            None
        }
    });
    let private = |what: &'static str| {
        move |stat: &rustix::fs::Stat| {
            if stat.st_uid == game.uid {
                Some(format!("{what} is owned by {GAME_ACCOUNT}"))
            } else if stat.st_gid == game.gid && stat.st_mode & 0o070 != 0 {
                Some(format!(
                    "{what} is open to the {GAME_ACCOUNT} group (mode {:o})",
                    stat.st_mode & 0o7777
                ))
            } else if stat.st_mode & 0o007 != 0 {
                Some(format!(
                    "{what} gives other users access (mode {:o})",
                    stat.st_mode & 0o7777
                ))
            } else {
                None
            }
        }
    };
    check_dir(&mut findings, &config.backups_root, private("backups_root"));
    check_dir(
        &mut findings,
        &config.state_dir,
        private("Woven's state directory"),
    );
    check_dir(
        &mut findings,
        &config.secret_dir,
        private("the launch secret directory"),
    );
    if steam {
        // Woven reaches the runscripts through the SteamCMD root, so others may traverse it
        // but not list it; the account homes inside are 0700.
        check_dir(&mut findings, Path::new(STEAM_ROOT), |stat| {
            if stat.st_uid == game.uid || stat.st_gid == game.gid {
                Some(format!("the SteamCMD directory belongs to {GAME_ACCOUNT}"))
            } else if stat.st_mode & 0o006 != 0 {
                Some(format!(
                    "the SteamCMD directory can be listed or changed by other users (mode {:o})",
                    stat.st_mode & 0o7777
                ))
            } else {
                None
            }
        });
        check_dir(
            &mut findings,
            &Path::new(STEAM_ROOT).join("runscripts"),
            private("the SteamCMD runscript directory"),
        );
        check_dir(
            &mut findings,
            &Path::new(STEAM_ROOT).join("steamcmd"),
            private("the SteamCMD archive directory"),
        );
    }
    check_dir(&mut findings, &config.runtime_dir, |stat| {
        if stat.st_gid != game.gid || stat.st_mode & 0o7777 != 0o750 {
            Some(format!(
                "group {} mode {:o}; the IPC directory needs group {GAME_ACCOUNT} and mode 750",
                stat.st_gid,
                stat.st_mode & 0o7777
            ))
        } else {
            None
        }
    });
    findings
}

// Checks an existing directory (a missing one is not drift) without following a link.
fn check_dir(
    findings: &mut Vec<DriftFinding>,
    path: &Path,
    check: impl Fn(&rustix::fs::Stat) -> Option<String>,
) {
    match rustix::fs::lstat(path) {
        Ok(stat) if FileType::from_raw_mode(stat.st_mode) != FileType::Directory => {
            findings.push(finding(path, "is not a directory (or is a link)"));
        }
        Ok(stat) => {
            if let Some(problem) = check(&stat) {
                findings.push(finding(path, &problem));
            }
        }
        Err(Errno::NOENT) => {}
        Err(e) => findings.push(finding(path, &io::Error::from(e).to_string())),
    }
}

/// Gives the runtime directory (`RuntimeDirectory=`, created `gameweaver-woven:gameweaver-woven`
/// 0750 by systemd) the group `gameweaver-game`, so shims can reach the IPC socket. The
/// directory must belong to Woven; it stays not writable by group or others.
pub fn prepare_runtime_dir(dir: &Path, game_gid: u32) -> Result<(), IsolationError> {
    write_private_dir(dir, 0o750, Some(game_gid))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::os::unix::fs::MetadataExt;

    use gw_common::paths::Confined;

    use super::*;
    use crate::exec::handlers::config_apply::OwnershipHandBack;
    use crate::runtime::isolation::GameOwnerHandBack;

    const PASSWD: &str = "root:x:0:0:root:/root:/bin/bash\n\
        gameweaver-woven:x:998:998::/var/lib/gameweaver-woven:/usr/sbin/nologin\n\
        gameweaver-game:x:997:996::/nonexistent:/usr/sbin/nologin\n";
    const GROUP: &str =
        "root:x:0:\ngameweaver-woven:x:998:\ngameweaver-game:x:996:gameweaver-woven\n";

    #[test]
    fn accounts_come_from_local_files_by_exact_name() {
        let accounts = LinuxAccounts::from_text(PASSWD, GROUP);
        assert_eq!(accounts.game().unwrap(), GameAccount { uid: 997, gid: 996 });
        assert_eq!(
            accounts.uid(super::super::isolation::WOVEN_ACCOUNT),
            Some(998)
        );
        assert_eq!(accounts.uid("gameweaver"), None);
        assert_eq!(accounts.uid(STEAM_ACCOUNT), None);
        let no_group = LinuxAccounts::from_text(PASSWD, "root:x:0:\n");
        assert!(matches!(
            no_group.game(),
            Err(IsolationError::AccountMissing { .. })
        ));
    }

    // The current user's primary group stands in for gameweaver-game: a member may chgrp.
    fn own_account() -> GameAccount {
        GameAccount {
            uid: rustix::process::getuid().as_raw(),
            gid: rustix::process::getegid().as_raw(),
        }
    }

    fn mode(path: &Path) -> u32 {
        std::fs::symlink_metadata(path).unwrap().mode() & 0o7777
    }

    fn test_config(root: &Path) -> IsolationConfig {
        IsolationConfig {
            mode: IsolationMode::None,
            servers_root: root.join("servers"),
            backups_root: root.join("backups"),
            state_dir: root.join("state"),
            runtime_dir: root.join("run"),
            secret_dir: root.join("state/launch"),
            woven_root: root.to_path_buf(),
            shim_source: PathBuf::new(),
        }
    }

    #[test]
    fn hand_back_gives_written_files_and_new_parents_group_read_write() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Confined::create_root(tmp.path().join("srv")).unwrap();
        std::fs::set_permissions(root.root(), std::fs::Permissions::from_mode(0o700)).unwrap();
        root.create_dir_all("cfg/sub").unwrap();
        std::fs::set_permissions(
            root.root().join("cfg"),
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        std::fs::set_permissions(
            root.root().join("cfg/sub"),
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        // A file as `atomic::write` leaves a new one: 0640, owned by Woven.
        let written = root.root().join("cfg/sub/server.properties");
        std::fs::write(&written, b"motd=hi\n").unwrap();
        std::fs::set_permissions(&written, std::fs::Permissions::from_mode(0o640)).unwrap();

        GameOwnerHandBack::new(own_account())
            .hand_back(&root, "cfg/sub/server.properties")
            .unwrap();
        assert_eq!(mode(&root.root().join("cfg/sub/server.properties")), 0o660);
        assert_eq!(mode(&root.root().join("cfg")), 0o2770);
        assert_eq!(mode(&root.root().join("cfg/sub")), 0o2770);
        // The root itself belongs to the caller and is left alone.
        assert_eq!(mode(root.root()), 0o700);
        // A set-id bit kept from a replaced file is dropped.
        std::fs::set_permissions(
            root.root().join("cfg/sub/server.properties"),
            std::fs::Permissions::from_mode(0o4755),
        )
        .unwrap();
        hand_back(&own_account(), root.root(), "cfg/sub/server.properties").unwrap();
        assert_eq!(mode(&root.root().join("cfg/sub/server.properties")), 0o770);
    }

    #[test]
    fn hand_back_never_follows_a_link() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Confined::create_root(tmp.path().join("srv")).unwrap();
        let outside = tmp.path().join("outside.txt");
        std::fs::write(&outside, b"x").unwrap();
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&outside, root.root().join("link.txt")).unwrap();
        assert!(hand_back(&own_account(), root.root(), "link.txt").is_err());
        std::os::unix::fs::symlink(tmp.path(), root.root().join("dirlink")).unwrap();
        assert!(hand_back(&own_account(), root.root(), "dirlink/outside.txt").is_err());
        assert_eq!(mode(&outside), 0o600);
    }

    #[test]
    fn server_dirs_are_set_group_id_with_a_default_acl_and_repairable() {
        let tmp = tempfile::tempdir().unwrap();
        let config = test_config(tmp.path());
        std::fs::create_dir_all(&config.servers_root).unwrap();
        let id = Uuid::new_v4();
        let dir = prepare_server_dir(&config, id).unwrap();
        assert_eq!(dir, config.servers_root.join(id.to_string()));
        assert_eq!(mode(&dir), 0o2770);
        let fd = open_dir_nofollow(None, &dir).unwrap();
        let acl_supported = has_default_acl(&fd);
        if acl_supported {
            // A file created with a restrictive umask still gets group read-write.
            let file = dir.join("from-steamcmd.bin");
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o666)
                .open(&file)
                .unwrap();
            assert_eq!(mode(&file) & 0o070, 0o060, "default ACL applies");
        } else {
            eprintln!("SKIPPED default ACL check: the temp file system has no POSIX ACLs");
        }
        // Drift: a nested dir and file lose their group bits; repair restores them.
        std::fs::create_dir(dir.join("world")).unwrap();
        std::fs::write(dir.join("world/level.dat"), b"x").unwrap();
        std::fs::set_permissions(dir.join("world"), std::fs::Permissions::from_mode(0o700))
            .unwrap();
        std::fs::set_permissions(
            dir.join("world/level.dat"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        let outside = tmp.path().join("outside.txt");
        std::fs::write(&outside, b"x").unwrap();
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("planted")).unwrap();
        let report = repair_permissions(&config, &dir).unwrap();
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        assert!(report.fixed.contains(&dir.join("world")), "{report:?}");
        assert!(
            report.fixed.contains(&dir.join("world/level.dat")),
            "{report:?}"
        );
        assert_eq!(mode(&dir.join("world")), 0o2770);
        assert_eq!(mode(&dir.join("world/level.dat")), 0o660);
        // The link's target outside the server dir is untouched.
        assert_eq!(mode(&outside), 0o600);
        // A second run has nothing left to do.
        assert_eq!(
            repair_permissions(&config, &dir).unwrap().fixed,
            Vec::<PathBuf>::new()
        );
        assert!(
            super::super::isolation::repair_permissions(&config, &config.servers_root).is_err()
        );
    }

    #[test]
    fn drift_check_reports_links_and_open_private_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let mut config = test_config(tmp.path());
        config.mode = IsolationMode::None;
        let findings = check_drift(&config);
        assert!(
            findings
                .iter()
                .any(|f| f.problem.contains("isolation is off")),
            "{findings:?}"
        );
        let mut seen = Vec::new();
        std::fs::create_dir_all(&config.backups_root).unwrap();
        std::fs::set_permissions(&config.backups_root, std::fs::Permissions::from_mode(0o755))
            .unwrap();
        check_dir(&mut seen, &config.backups_root, |stat| {
            (stat.st_mode & 0o007 != 0).then(|| "open".to_owned())
        });
        assert_eq!(seen.len(), 1);
        std::os::unix::fs::symlink(&config.backups_root, tmp.path().join("link")).unwrap();
        check_dir(&mut seen, &tmp.path().join("link"), |_| None);
        assert!(seen[1].problem.contains("link"));
        check_dir(&mut seen, &tmp.path().join("missing"), |_| {
            Some("x".to_owned())
        });
        assert_eq!(seen.len(), 2);

        // The policy for the current user's group as the game group.
        let game = own_account();
        let fresh = tempfile::tempdir().unwrap();
        let config = test_config(fresh.path());
        for (dir, mode) in [
            (&config.servers_root, 0o2770),
            (&config.backups_root, 0o700),
            (&config.state_dir, 0o700),
            (&config.runtime_dir, 0o750),
        ] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        // Owned by the stand-in game uid, private dirs always report; use another uid.
        let other = GameAccount {
            uid: game.uid.wrapping_add(1),
            gid: game.gid,
        };
        assert_eq!(drift_for(&config, other, false), Vec::new());
        std::fs::set_permissions(&config.servers_root, std::fs::Permissions::from_mode(0o770))
            .unwrap();
        std::fs::set_permissions(&config.backups_root, std::fs::Permissions::from_mode(0o750))
            .unwrap();
        let findings = drift_for(&config, other, false);
        assert_eq!(findings.len(), 2, "{findings:?}");
        assert!(findings[0].problem.contains("set-group-id"));
        assert!(
            findings[1]
                .problem
                .contains("open to the gameweaver-game group")
        );
        assert!(
            drift_for(&config, game, false)
                .iter()
                .any(|f| f.problem.contains("owned by gameweaver-game"))
        );
    }

    #[tokio::test]
    async fn woven_tasks_run_without_a_shell_and_die_with_their_group() {
        use tokio::io::AsyncReadExt;
        let tmp = tempfile::tempdir().unwrap();
        let config = test_config(tmp.path());
        let launcher = Launcher {
            config,
            units: SystemdUnits::default(),
            spec_gid: rustix::process::getegid().as_raw(),
        };
        let mut spec = TaskSpec::new("/bin/echo", tmp.path());
        spec.args = vec!["two words; $(id)".to_owned()];
        spec.env.insert("ONLY".to_owned(), "this".to_owned());
        let mut child = launcher.run_task(spec, RunAs::Woven).await.unwrap();
        let mut out = String::new();
        child
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut out)
            .await
            .unwrap();
        assert_eq!(out, "two words; $(id)\n");
        assert!(child.wait().await.unwrap().success());

        let mut sleeper = launcher
            .run_task(
                TaskSpec {
                    args: vec!["30".to_owned()],
                    ..TaskSpec::new("/bin/sleep", tmp.path())
                },
                RunAs::Woven,
            )
            .await
            .unwrap();
        sleeper.kill().unwrap();
        let exit = tokio::time::timeout(std::time::Duration::from_secs(5), sleeper.wait())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(exit.signal, Some(9));

        let refused = launcher
            .run_task(TaskSpec::new("/bin/true", tmp.path()), RunAs::Steam)
            .await;
        assert!(matches!(refused, Err(IsolationError::Invalid(_))));
    }

    // A stand-in for `gw-steam.socket`: checks the request, echoes stdin back as output and
    // ends with exit code 3; or closes on the first byte after the request.
    fn steam_unit(socket: &Path, root: PathBuf) -> tokio::task::JoinHandle<Vec<u8>> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::UnixListener::bind(socket).unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut line = Vec::new();
            let mut byte = [0_u8; 1];
            while stream.read_exact(&mut byte).await.is_ok() && byte[0] != b'\n' {
                line.push(byte[0]);
            }
            let request = SteamTaskRequest::decode(&line).unwrap();
            assert!(
                request
                    .runscript_path(&root)
                    .starts_with(root.join("runscripts"))
            );
            stream
                .write_all(&SteamFrame::Output(b"Steam Guard code:".to_vec()).encode())
                .await
                .unwrap();
            let mut input = vec![0_u8; 7];
            stream.read_exact(&mut input).await.unwrap();
            stream
                .write_all(&SteamFrame::Output(input.clone()).encode())
                .await
                .unwrap();
            stream
                .write_all(
                    &SteamFrame::Exit(TaskExit {
                        code: Some(3),
                        signal: None,
                    })
                    .encode(),
                )
                .await
                .unwrap();
            line
        })
    }

    fn steam_spec(root: &Path) -> TaskSpec {
        let home = root.join("anonymous");
        let mut spec = TaskSpec::new(home.join("steamcmd.sh"), &home);
        spec.args = vec![
            "+runscript".to_owned(),
            root.join("runscripts")
                .join("67e55044-10b1-426f-9247-bb680e5fe0c8.txt")
                .to_string_lossy()
                .into_owned(),
        ];
        spec.env
            .insert("HOME".to_owned(), home.to_string_lossy().into_owned());
        spec.stdin = true;
        spec
    }

    #[tokio::test]
    async fn steam_tasks_relay_stdin_output_and_the_exit_status_over_the_unit_socket() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("steam");
        let socket = tmp.path().join("task.sock");
        let unit = steam_unit(&socket, root.clone());
        let mut child = spawn_steam_task(&steam_spec(&root), &root, &socket)
            .await
            .unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let mut prompt = vec![0_u8; 17];
        stdout.read_exact(&mut prompt).await.unwrap();
        assert_eq!(prompt, b"Steam Guard code:");
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(b"ABCDE1\n").await.unwrap();
        stdin.flush().await.unwrap();
        let mut echoed = String::new();
        stdout.read_to_string(&mut echoed).await.unwrap();
        assert_eq!(echoed, "ABCDE1\n");
        let exit = child.wait().await.unwrap();
        assert_eq!(exit.code, Some(3));
        let request = unit.await.unwrap();
        let request = SteamTaskRequest::decode(&request).unwrap();
        assert_eq!(request.home, "anonymous");
        assert_eq!(request.install_dir, None);
    }

    #[tokio::test]
    async fn a_closed_unit_connection_is_a_failed_task_and_a_missing_socket_is_unsupported() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("steam");
        let missing =
            spawn_steam_task(&steam_spec(&root), &root, &tmp.path().join("none.sock")).await;
        assert!(matches!(missing, Err(IsolationError::Unsupported(_))));

        let socket = tmp.path().join("task.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let closer = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            drop(stream);
        });
        let mut child = spawn_steam_task(&steam_spec(&root), &root, &socket)
            .await
            .unwrap();
        closer.await.unwrap();
        assert!(child.wait().await.is_err());

        let mut other = steam_spec(&root);
        other.program = PathBuf::from("/bin/sh");
        assert!(matches!(
            spawn_steam_task(&other, &root, &socket).await,
            Err(IsolationError::Invalid(_))
        ));
    }

    #[test]
    fn launch_files_are_private_and_never_written_through_a_link() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("launch");
        write_private_dir(&dir, 0o700, None).unwrap();
        assert_eq!(mode(&dir), 0o700);
        write_file(&dir.join("a.secret"), &[7; 32], 0o600, None).unwrap();
        assert_eq!(mode(&dir.join("a.secret")), 0o600);
        assert_eq!(std::fs::read(dir.join("a.secret")).unwrap(), vec![7; 32]);
        // A planted link at the temporary name is refused, not written through.
        let target = tmp.path().join("target");
        std::fs::write(&target, b"keep").unwrap();
        std::os::unix::fs::symlink(&target, dir.join("b.tmp")).unwrap();
        write_file(&dir.join("b.secret"), &[1; 32], 0o600, None).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"keep");
        std::os::unix::fs::symlink(tmp.path(), tmp.path().join("dirlink")).unwrap();
        assert!(write_private_dir(&tmp.path().join("dirlink"), 0o700, None).is_err());
    }

    // Manual check on a systemd host, run as gameweaver-woven with the units, the polkit rule
    // and the accounts installed. Launches GW_ISO_PROGRAM with the arguments in GW_ISO_ARGS
    // (separated by U+001F) as server GW_ISO_SERVER through the real template and prints the
    // identity, or the refusal.
    #[tokio::test]
    #[ignore = "owner check: needs the installed units and accounts; run as gameweaver-woven"]
    async fn owner_check_launch() {
        let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"));
        let server_id = Uuid::parse_str(&var("GW_ISO_SERVER")).unwrap();
        let graceful = var("GW_ISO_GRACEFUL").parse::<u32>().unwrap();
        let config = IsolationConfig {
            mode: IsolationMode::Dedicated,
            servers_root: PathBuf::from("/srv/gameweaver-woven/servers"),
            backups_root: PathBuf::from("/var/lib/gameweaver-woven/backups"),
            state_dir: PathBuf::from("/var/lib/gameweaver-woven"),
            runtime_dir: PathBuf::from(super::super::isolation::LINUX_RUNTIME_DIR),
            secret_dir: PathBuf::from(super::super::isolation::LINUX_SECRET_DIR),
            woven_root: PathBuf::from("/var/lib/gameweaver-woven"),
            shim_source: PathBuf::new(),
        };
        let game = GameAccount::lookup().unwrap();
        prepare_runtime_dir(&config.runtime_dir, game.gid).unwrap();
        for finding in super::super::isolation::check_drift(&config) {
            println!("DRIFT {finding}");
        }
        let launcher = super::super::isolation::IsolationLauncher::new(config.clone()).unwrap();
        let server_dir = super::super::isolation::prepare_server_dir(&config, server_id).unwrap();
        let spec = gw_shim::spec::LaunchSpec {
            version: gw_shim::spec::SPEC_VERSION,
            server_id,
            launch_id: Uuid::new_v4(),
            program: PathBuf::from(var("GW_ISO_PROGRAM")),
            args: var("GW_ISO_ARGS")
                .split('\x1f')
                .map(str::to_owned)
                .collect(),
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
                graceful_timeout_secs: graceful,
            },
            log: gw_shim::spec::LogLimits::default(),
            ipc_endpoint: crate::runtime::ipc_server::LINUX_ENDPOINT.to_owned(),
            step: None,
        };
        let launch = ServerLaunch {
            spec,
            secret: {
                let mut secret = zeroize::Zeroizing::new(vec![0; 32]);
                getrandom::fill(&mut secret).unwrap();
                secret
            },
            limits: super::super::isolation::ResourceLimits::default(),
        };
        match launcher.prepare_server(launch).await {
            Ok(pending) => {
                let record = pending.start().await.unwrap();
                println!(
                    "LAUNCHED unit={} main_pid={} invocation={}",
                    record.unit_name.unwrap_or_default(),
                    record.main_pid.unwrap_or_default(),
                    record.invocation_id.unwrap_or_default()
                );
                let secret = Path::new(super::super::isolation::LINUX_SECRET_DIR)
                    .join(format!("{server_id}.secret"));
                assert!(!secret.exists(), "the secret file outlived the start");
            }
            Err(error) => println!("REFUSED {error}"),
        }
    }
}
