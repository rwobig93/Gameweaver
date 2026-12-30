//! Shared helpers for the shim end-to-end tests: an in-process Woven IPC server over a real
//! runtime.db, launch specs for the test game, and shim processes that are always cleaned up.
#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_panics_doc,
    clippy::struct_field_names
)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use gw_shim::last_exit::{self, LastExit};
use gw_shim::protocol::{ConsoleLine, generate_secret};
use gw_shim::spec::{LaunchSpec, LogLimits, SPEC_VERSION, StopMethod, StopSignal, StopSpec};
use gw_woven::keystore::Principal;
use gw_woven::runtime::ipc_auth::{PeerFacts, PeerLookup};
use gw_woven::runtime::ipc_server::{
    IpcHandle, IpcServerConfig, RuntimeIpc, ShimEvent, ShimEventSink,
};
use gw_woven::state::{RuntimeKind, RuntimeRecord, StateStore, unix_now};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeroize::Zeroizing;

pub const SHIM: &str = env!("CARGO_BIN_EXE_gw-shim");
pub const GAME: &str = env!("CARGO_BIN_EXE_gw-shim-test-game");

/// Polls `check` every 25 ms until it returns true or `limit` passes.
pub async fn wait_until(limit: Duration, mut check: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    loop {
        if check() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// Whether process `pid` exists and is not a zombie.
pub fn alive(pid: u32) -> bool {
    use sysinfo::{Pid, ProcessStatus, ProcessesToUpdate, System};
    let mut system = System::new().unwrap();
    let pid = Pid::from_u32(pid);
    system.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
    system
        .process(pid)
        .is_some_and(|p| p.status() != ProcessStatus::Zombie)
}

#[derive(Debug, Default)]
pub struct RecordingSink {
    events: Mutex<Vec<ShimEvent>>,
    pub warnings: Mutex<Vec<String>>,
}

impl RecordingSink {
    pub fn events(&self) -> Vec<ShimEvent> {
        self.events.lock().unwrap().clone()
    }

    pub fn lines(&self) -> Vec<ConsoleLine> {
        self.events()
            .into_iter()
            .filter_map(|e| match e {
                ShimEvent::Console(lines) => Some(lines),
                _ => None,
            })
            .flatten()
            .collect()
    }

    pub fn has_line(&self, text: &str) -> bool {
        self.lines().iter().any(|l| l.text == text)
    }

    pub fn game_pid(&self) -> Option<u32> {
        self.lines()
            .iter()
            .find_map(|l| l.text.strip_prefix("ready pid=")?.parse().ok())
    }
}

impl ShimEventSink for RecordingSink {
    fn deliver(&self, _server_id: Uuid, event: ShimEvent) -> BoxFuture<'_, ()> {
        self.events.lock().unwrap().push(event);
        Box::pin(async {})
    }

    fn host_warning(&self, _server_id: Option<Uuid>, message: String) {
        self.warnings.lock().unwrap().push(message);
    }
}

/// Maps every pid to one unit name: the in-process tests run the shim outside systemd.
#[derive(Debug)]
pub struct FixedUnit(pub String);

impl PeerLookup for FixedUnit {
    fn facts(&self, _pid: u32) -> std::io::Result<PeerFacts> {
        Ok(PeerFacts {
            unit: Some(self.0.clone()),
            created_at: None,
        })
    }
}

/// One launch: ids, secret, directories, spec.
pub struct Launch {
    pub dir: PathBuf,
    _temp: Option<tempfile::TempDir>,
    pub server: Uuid,
    pub launch: Uuid,
    pub secret: Zeroizing<Vec<u8>>,
    pub endpoint: String,
    pub server_dir: PathBuf,
    pub spec_path: PathBuf,
    pub state: StateStore,
}

pub fn unit_of(server: Uuid) -> String {
    format!("gw-game@{server}.service")
}

impl Launch {
    pub async fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().to_owned();
        Self::create(dir, Some(temp)).await
    }

    /// A launch in `dir`, which outlives the test process (the two-process restart check).
    pub async fn persistent(dir: &Path) -> Self {
        std::fs::create_dir_all(dir).unwrap();
        Self::create(dir.to_owned(), None).await
    }

    async fn create(dir: PathBuf, temp: Option<tempfile::TempDir>) -> Self {
        let server_dir = dir.join("server");
        std::fs::create_dir(&server_dir).unwrap();
        let endpoint = if cfg!(windows) {
            format!(r"\\.\pipe\gw-shim-test-{}", Uuid::new_v4())
        } else {
            let run = dir.join("run");
            std::fs::create_dir(&run).unwrap();
            run.join("runtime.sock").to_string_lossy().into_owned()
        };
        let state = StateStore::open(&dir.join("state"), Principal::CurrentUser)
            .await
            .unwrap();
        Self {
            spec_path: dir.join("launch.json"),
            dir,
            _temp: temp,
            server: Uuid::new_v4(),
            launch: Uuid::new_v4(),
            secret: generate_secret().unwrap(),
            endpoint,
            server_dir,
            state,
        }
    }

    pub fn spec(&self, args: &[&str], stop: StopSpec) -> LaunchSpec {
        LaunchSpec {
            version: SPEC_VERSION,
            server_id: self.server,
            launch_id: self.launch,
            program: PathBuf::from(GAME),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            cwd: self.server_dir.clone(),
            server_dir: self.server_dir.clone(),
            env: BTreeMap::new(),
            inherit_env: vec!["SystemRoot".to_owned()],
            stop,
            log: LogLimits::default(),
            ipc_endpoint: self.endpoint.clone(),
            step: None,
        }
    }

    pub fn write_spec(&self, spec: &LaunchSpec) {
        std::fs::write(&self.spec_path, spec.to_json().unwrap()).unwrap();
    }

    /// Stores the runtime record naming `shim` as this launch's shim.
    pub async fn register(&self, shim: &ShimProcess) {
        let pid = i64::from(shim.pid());
        let mut record = if cfg!(windows) {
            let mut record = RuntimeRecord::new(
                self.server.to_string(),
                self.launch.to_string(),
                RuntimeKind::WindowsJob,
                unix_now(),
            );
            record.shim_pid = Some(pid);
            #[cfg(windows)]
            {
                record.shim_created_at =
                    Some(gw_woven::runtime::ipc_auth::process_created_at(shim.pid()).unwrap());
            }
            record
        } else {
            let mut record = RuntimeRecord::new(
                self.server.to_string(),
                self.launch.to_string(),
                RuntimeKind::Systemd,
                unix_now(),
            );
            record.unit_name = Some(unit_of(self.server));
            record.main_pid = Some(pid);
            record
        };
        record.console_log_path = Some(self.console_log().to_string_lossy().into_owned());
        self.state
            .runtime
            .register_launch(&record, &self.secret)
            .await
            .unwrap();
    }

    pub fn console_log(&self) -> PathBuf {
        self.server_dir.join(".gameweaver").join("console.log")
    }

    pub fn console_text(&self) -> String {
        std::fs::read_to_string(self.console_log()).unwrap_or_default()
    }

    pub fn game_pid_from_log(&self) -> Option<u32> {
        self.console_text().lines().find_map(|l| {
            l.split('\t')
                .nth(3)?
                .strip_prefix("ready pid=")?
                .parse()
                .ok()
        })
    }

    pub fn last_exit(&self) -> Option<LastExit> {
        let bytes = std::fs::read(
            self.server_dir
                .join(".gameweaver")
                .join(last_exit::FILE_NAME),
        )
        .ok()?;
        LastExit::parse(&bytes).ok()
    }

    pub fn stop_count(&self) -> Vec<String> {
        std::fs::read_to_string(self.server_dir.join("stop-count"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    pub fn stdin_eof(&self) -> bool {
        self.server_dir.join("stdin-eof").exists()
    }

    pub fn start_shim(&self) -> ShimProcess {
        ShimProcess::spawn(self)
    }

    pub fn start_woven(&self) -> Woven {
        Woven::start(self)
    }
}

pub fn stop_stdin(command: &str, secs: u32) -> StopSpec {
    StopSpec {
        before: Vec::new(),
        wait_secs: 0,
        method: StopMethod::Stdin,
        command: Some(command.to_owned()),
        signal: StopSignal::Sigterm,
        graceful_timeout_secs: secs,
    }
}

pub fn stop_signal(secs: u32) -> StopSpec {
    StopSpec {
        before: Vec::new(),
        wait_secs: 0,
        method: StopMethod::Signal,
        command: None,
        signal: StopSignal::Sigterm,
        graceful_timeout_secs: secs,
    }
}

/// The in-process Woven IPC server.
pub struct Woven {
    pub sink: Arc<RecordingSink>,
    pub handle: IpcHandle,
    pub started: Instant,
    stop: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

impl Woven {
    pub fn start(launch: &Launch) -> Self {
        let lookup: Arc<dyn PeerLookup> = if cfg!(windows) {
            Arc::new(gw_woven::runtime::ipc_auth::OsPeerLookup)
        } else {
            Arc::new(FixedUnit(unit_of(launch.server)))
        };
        Self::serve(&launch.endpoint, &launch.state, lookup, None)
    }

    pub fn serve(
        endpoint: &str,
        state: &StateStore,
        lookup: Arc<dyn PeerLookup>,
        socket_group: Option<u32>,
    ) -> Self {
        let mut config = IpcServerConfig::new(endpoint.to_owned());
        config.socket_group = socket_group;
        Self::serve_config(config, state, lookup)
    }

    pub fn serve_config(
        config: IpcServerConfig,
        state: &StateStore,
        lookup: Arc<dyn PeerLookup>,
    ) -> Self {
        let sink = Arc::new(RecordingSink::default());
        let started = Instant::now();
        let ipc = RuntimeIpc::bind(
            config,
            state.runtime.clone(),
            lookup,
            Arc::clone(&sink) as Arc<dyn ShimEventSink>,
        )
        .unwrap();
        let handle = ipc.handle();
        let stop = CancellationToken::new();
        let task = tokio::spawn(ipc.serve(stop.clone()));
        Self {
            sink,
            handle,
            started,
            stop,
            task,
        }
    }

    pub async fn stop(self) {
        self.stop.cancel();
        tokio::time::timeout(Duration::from_secs(10), self.task)
            .await
            .expect("the IPC server did not stop")
            .unwrap();
    }

    pub async fn wait_line(&self, text: &str, limit: Duration) -> bool {
        wait_until(limit, || self.sink.has_line(text)).await
    }
}

/// A shim process; killed with its game on drop.
pub struct ShimProcess {
    child: Child,
    pub game_pids: Vec<u32>,
    released: bool,
}

impl ShimProcess {
    fn spawn(launch: &Launch) -> Self {
        Self::spawn_from(launch, Path::new(SHIM))
    }

    /// Starts the shim binary at `program`, for example a versioned copy.
    pub fn spawn_from(launch: &Launch, program: &Path) -> Self {
        let log = std::fs::File::create(launch.dir.join("shim.log")).unwrap();
        let mut command = Command::new(program);
        command
            .arg("--server")
            .arg(launch.server.to_string())
            .arg("--spec")
            .arg(&launch.spec_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log))
            .env("GW_SHIM_LOG", "debug");
        #[cfg(unix)]
        {
            let creds = launch.dir.join("credentials");
            std::fs::create_dir_all(&creds).unwrap();
            std::fs::write(creds.join("ipc-secret"), launch.secret.as_slice()).unwrap();
            command.env("CREDENTIALS_DIRECTORY", &creds);
        }
        #[cfg(windows)]
        let secret_handle = {
            use std::os::windows::io::AsRawHandle;
            use std::os::windows::process::CommandExt;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            let handle = gw_shim::ffi_windows::inheritable_secret_pipe(&launch.secret).unwrap();
            command
                .arg("--secret-handle")
                .arg((handle.as_raw_handle() as usize).to_string())
                .creation_flags(CREATE_NEW_PROCESS_GROUP);
            handle
        };
        let child = command.spawn().unwrap();
        #[cfg(windows)]
        drop(secret_handle);
        Self {
            child,
            game_pids: Vec::new(),
            released: false,
        }
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }

    /// Waits up to `limit` for the shim to exit and returns its exit code.
    pub async fn wait_exit(&mut self, limit: Duration) -> Option<i32> {
        let deadline = Instant::now() + limit;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status.code();
            }
            if Instant::now() >= deadline {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// Leaves the shim and its game running after this process exits.
    pub fn release(mut self) {
        self.released = true;
    }

    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    /// Sends the OS shutdown request: SIGTERM on Linux, `CTRL_BREAK_EVENT` to the shim's
    /// process group on Windows (the same handler as a console close or shutdown event).
    pub fn shutdown_signal(&self) {
        #[cfg(unix)]
        {
            let pid = rustix::process::Pid::from_raw(i32::try_from(self.pid()).unwrap()).unwrap();
            rustix::process::kill_process(pid, rustix::process::Signal::TERM).unwrap();
        }
        #[cfg(windows)]
        gw_shim::ffi_windows::ctrl_break(self.pid()).expect(
            "CTRL_BREAK to the shim failed; run the test from a console (cmd or PowerShell)",
        );
    }
}

impl Drop for ShimProcess {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        self.kill();
        // Outside systemd nothing else kills the game on Linux.
        #[cfg(unix)]
        for pid in &self.game_pids {
            if let Some(pid) = i32::try_from(*pid)
                .ok()
                .and_then(rustix::process::Pid::from_raw)
            {
                let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
                let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
            }
        }
    }
}
