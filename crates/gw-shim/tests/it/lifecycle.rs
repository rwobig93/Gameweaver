//! End-to-end lifecycle through Woven's native runtime: the real shim and test game, the
//! runtime endpoint and the shim event sink, with a test host that starts the shim as a child
//! process instead of through systemd or a Windows job.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::missing_panics_doc)]

use crate::support;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use gw_common::fs_meta::FileOwner;
use gw_woven::keystore::Principal;
use gw_woven::runtime::attach::Identity;
use gw_woven::runtime::ipc_auth::PeerLookup;
use gw_woven::runtime::ipc_server::{IpcHandle, IpcServerConfig, RuntimeIpc, ShimEventSink};
use gw_woven::runtime::isolation::ServerLaunch;
use gw_woven::runtime::launch::Interpreters;
use gw_woven::runtime::native::{NativeConfig, NativeParts, NativeRuntime, ServerHost};
use gw_woven::runtime::state::Observed;
use gw_woven::runtime::supervisor::Supervisor;
use gw_woven::runtime::{ActualState, AttachOutcome, Orphan, Runtime, RuntimeError};
use gw_woven::state::{
    RuntimeKind, RuntimeRecord, RuntimeRepo, ServerRecord, StateStore, unix_now,
};
use support::{GAME, SHIM, alive, wait_until};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const WAIT: Duration = Duration::from_secs(30);

/// Starts shims as children of the test, outside any service manager.
#[derive(Debug)]
struct ChildHost {
    dir: PathBuf,
    children: Mutex<HashMap<String, Child>>,
}

impl ChildHost {
    fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_owned(),
            children: Mutex::new(HashMap::new()),
        }
    }

    fn spawn(&self, launch: &ServerLaunch) -> Child {
        let spec_path = self.dir.join(format!("{}.json", launch.spec.launch_id));
        std::fs::write(&spec_path, launch.spec.to_json().unwrap()).unwrap();
        let log = std::fs::File::create(self.dir.join("shim.log")).unwrap();
        let mut command = Command::new(SHIM);
        command
            .arg("--server")
            .arg(launch.spec.server_id.to_string())
            .arg("--spec")
            .arg(&spec_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log))
            .env("GW_SHIM_LOG", "debug");
        #[cfg(unix)]
        {
            let creds = self
                .dir
                .join(format!("credentials-{}", launch.spec.launch_id));
            std::fs::create_dir_all(&creds).unwrap();
            std::fs::write(creds.join("ipc-secret"), launch.secret.as_slice()).unwrap();
            command.env("CREDENTIALS_DIRECTORY", &creds);
            command.spawn().unwrap()
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use std::os::windows::process::CommandExt;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            let handle = gw_shim::ffi_windows::inheritable_secret_pipe(&launch.secret).unwrap();
            command
                .arg("--secret-handle")
                .arg((handle.as_raw_handle() as usize).to_string())
                .creation_flags(CREATE_NEW_PROCESS_GROUP);
            let child = command.spawn().unwrap();
            drop(handle);
            child
        }
    }
}

impl Drop for ChildHost {
    fn drop(&mut self) {
        for child in self.children.lock().unwrap().values_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl ServerHost for ChildHost {
    fn launch<'a>(
        &'a self,
        launch: ServerLaunch,
        repo: &'a RuntimeRepo,
    ) -> BoxFuture<'a, Result<RuntimeRecord, RuntimeError>> {
        Box::pin(async move {
            let child = self.spawn(&launch);
            let server_id = launch.spec.server_id;
            let pid = i64::from(child.id());
            let mut record = if cfg!(windows) {
                let mut record = RuntimeRecord::new(
                    server_id.to_string(),
                    launch.spec.launch_id.to_string(),
                    RuntimeKind::WindowsJob,
                    unix_now(),
                );
                record.shim_pid = Some(pid);
                #[cfg(windows)]
                {
                    record.shim_created_at =
                        Some(gw_woven::runtime::ipc_auth::process_created_at(child.id()).unwrap());
                }
                record
            } else {
                let mut record = RuntimeRecord::new(
                    server_id.to_string(),
                    launch.spec.launch_id.to_string(),
                    RuntimeKind::Systemd,
                    unix_now(),
                );
                record.unit_name = Some(support::unit_of(server_id));
                record.main_pid = Some(pid);
                record
            };
            record.console_log_path = Some(
                launch
                    .spec
                    .server_dir
                    .join(".gameweaver")
                    .join("console.log")
                    .to_string_lossy()
                    .into_owned(),
            );
            // Tracked before the record is stored, so the host's drop always reaps it.
            self.children
                .lock()
                .unwrap()
                .insert(server_id.to_string(), child);
            repo.register_launch(&record, &launch.secret).await?;
            Ok(record)
        })
    }

    fn identity<'a>(&'a self, record: &'a RuntimeRecord) -> BoxFuture<'a, Identity> {
        let mut children = self.children.lock().unwrap();
        let running = children
            .get_mut(&record.server_id)
            .is_some_and(|child| child.try_wait().unwrap().is_none());
        let identity = if running {
            Identity::Alive
        } else {
            Identity::Gone
        };
        Box::pin(std::future::ready(identity))
    }

    fn stop<'a>(&'a self, _record: &'a RuntimeRecord) -> BoxFuture<'a, Result<bool, RuntimeError>> {
        Box::pin(std::future::ready(Ok(false)))
    }

    fn kill<'a>(&'a self, record: &'a RuntimeRecord) -> BoxFuture<'a, Result<(), RuntimeError>> {
        if let Some(child) = self.children.lock().unwrap().get_mut(&record.server_id) {
            let _ = child.kill();
        }
        Box::pin(std::future::ready(Ok(())))
    }

    fn orphans<'a>(
        &'a self,
        _records: &'a [RuntimeRecord],
        _managed: &'a [Uuid],
    ) -> BoxFuture<'a, Result<Vec<Orphan>, RuntimeError>> {
        Box::pin(std::future::ready(Ok(Vec::new())))
    }

    fn shim_owner(&self) -> Option<FileOwner> {
        None
    }
}

/// One Woven: endpoint, sink and runtime over shared state and host.
struct WovenSide {
    runtime: NativeRuntime,
    handle: IpcHandle,
    stop: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

impl WovenSide {
    fn start(endpoint: &str, state: &StateStore, host: &Arc<ChildHost>, server: Uuid) -> Self {
        let observed = Observed::default();
        let supervisor = Arc::new(Supervisor::new(observed.clone(), state.clone()));
        let lookup: Arc<dyn PeerLookup> = if cfg!(windows) {
            Arc::new(gw_woven::runtime::ipc_auth::OsPeerLookup)
        } else {
            Arc::new(support::FixedUnit(support::unit_of(server)))
        };
        let ipc = RuntimeIpc::bind(
            IpcServerConfig::new(endpoint.to_owned()),
            state.runtime.clone(),
            lookup,
            supervisor as Arc<dyn ShimEventSink>,
        )
        .unwrap();
        let handle = ipc.handle();
        let stop = CancellationToken::new();
        let task = tokio::spawn(ipc.serve(stop.clone()));
        let mut config = NativeConfig::new(endpoint, Interpreters::default());
        config.stop_margin = Duration::from_secs(5);
        let runtime = NativeRuntime::new(NativeParts::new(
            state.clone(),
            Arc::clone(host) as Arc<dyn ServerHost>,
            Arc::new(handle.clone()),
            observed,
            config,
        ));
        Self {
            runtime,
            handle,
            stop,
            task,
        }
    }

    /// Woven stops: the endpoint closes, game servers keep running.
    async fn stop(self) {
        self.stop.cancel();
        tokio::time::timeout(Duration::from_secs(10), self.task)
            .await
            .expect("the IPC server did not stop")
            .unwrap();
    }

    async fn wait_state(&self, server: &ServerRecord, want: ActualState) {
        let mut last = None;
        let reached = wait_until_async(WAIT, async || {
            let actual = self.runtime.status(server).await.unwrap();
            last = Some(actual);
            actual == want
        })
        .await;
        assert!(reached, "server is {last:?}, want {want:?}");
    }

    fn line(&self, server: Uuid, prefix: &str) -> Option<String> {
        self.runtime
            .last_lines(server)
            .iter()
            .find_map(|l| l.text.strip_prefix(prefix).map(str::to_owned))
    }
}

async fn wait_until_async(limit: Duration, mut check: impl AsyncFnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + limit;
    loop {
        if check().await {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

struct Rig {
    _temp: tempfile::TempDir,
    dir: PathBuf,
    state: StateStore,
    host: Arc<ChildHost>,
    endpoint: String,
    server: Uuid,
}

impl Rig {
    async fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().to_owned();
        let state = StateStore::open(&dir.join("state"), Principal::CurrentUser)
            .await
            .unwrap();
        let endpoint = if cfg!(windows) {
            format!(r"\\.\pipe\gw-lifecycle-test-{}", Uuid::new_v4())
        } else {
            let run = dir.join("run");
            std::fs::create_dir(&run).unwrap();
            run.join("runtime.sock").to_string_lossy().into_owned()
        };
        Self {
            host: Arc::new(ChildHost::new(&dir)),
            _temp: temp,
            dir,
            state,
            endpoint,
            server: Uuid::new_v4(),
        }
    }

    fn woven(&self) -> WovenSide {
        WovenSide::start(&self.endpoint, &self.state, &self.host, self.server)
    }

    /// Stores a server whose install dir holds a copy of the test game.
    async fn server(&self, args: &[&str], stop: serde_json::Value) -> ServerRecord {
        let install = self.dir.join("servers").join("one");
        let bin = install.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let name = Path::new(GAME).file_name().unwrap();
        std::fs::copy(GAME, bin.join(name)).unwrap();
        let definition = serde_json::json!({
            "schema_version": gw_gamedef::SCHEMA_VERSION,
            "launch": [{
                "key": "server",
                "executable": format!("bin/{}", name.to_string_lossy()),
                "args": args,
            }],
            "stop": stop,
            "readiness": {"checks": [{"type": "log_regex", "pattern": "^ready pid=\\d+$"}]},
        });
        let record = ServerRecord {
            server_id: self.server.to_string(),
            game_id: "test".to_owned(),
            install_dir: install.to_string_lossy().into_owned(),
            desired_state: "running".to_owned(),
            actual_state: "stopped".to_owned(),
            build_version: None,
            definition_json: definition.to_string(),
            config_hash: String::new(),
            updated_at: 1,
        };
        self.state.servers.upsert(&record).await.unwrap();
        record
    }

    fn stop_count(server: &ServerRecord) -> String {
        std::fs::read_to_string(Path::new(&server.install_dir).join("stop-count"))
            .unwrap_or_default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_survives_a_woven_restart_and_stops_gracefully_through_its_stdin() {
    let rig = Rig::new().await;
    let server = rig
        .server(
            &["--tick-ms", "200", "--name", "My Server"],
            serde_json::json!({"method": "stdin", "command": "stop", "graceful_timeout_secs": 10}),
        )
        .await;
    let first = rig.woven();
    first.runtime.start(&server).await.unwrap();
    first.wait_state(&server, ActualState::Running).await;
    let game: u32 = first
        .line(rig.server, "ready pid=")
        .unwrap()
        .parse()
        .unwrap();
    rig.state
        .servers
        .set_actual_state(&server.server_id, "running", unix_now())
        .await
        .unwrap();

    first.stop().await;
    let second = rig.woven();
    let outcomes = second.runtime.attach_all().await.unwrap();
    assert_eq!(
        outcomes,
        [AttachOutcome::Attached {
            server_id: rig.server
        }]
    );
    assert!(second.handle.is_attached(rig.server));
    assert_eq!(
        second.runtime.status(&server).await.unwrap(),
        ActualState::Running
    );
    assert!(alive(game), "the game kept running across the restart");

    second
        .runtime
        .stop(&server, Duration::from_secs(10))
        .await
        .unwrap();
    assert_eq!(
        second.runtime.status(&server).await.unwrap(),
        ActualState::Stopped
    );
    assert_eq!(Rig::stop_count(&server).trim(), "stdin");
    assert!(wait_until(Duration::from_secs(10), || !alive(game)).await);
    assert!(
        rig.state
            .runtime
            .get(&server.server_id)
            .await
            .unwrap()
            .is_none()
    );
    second.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_game_that_ignores_its_stop_is_killed_with_its_children() {
    let rig = Rig::new().await;
    let server = rig
        .server(
            &["--ignore-stop"],
            serde_json::json!({"method": "signal", "graceful_timeout_secs": 1}),
        )
        .await;
    let woven = rig.woven();
    woven.runtime.start(&server).await.unwrap();
    woven.wait_state(&server, ActualState::Running).await;
    let game: u32 = woven
        .line(rig.server, "ready pid=")
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        wait_until(Duration::from_secs(10), || woven
            .handle
            .is_attached(rig.server))
        .await
    );
    woven
        .handle
        .send_stdin(rig.server, "spawn-child")
        .await
        .unwrap();
    let mut child = None;
    assert!(
        wait_until_async(WAIT, async || {
            child = woven.line(rig.server, "child pid=");
            child.is_some()
        })
        .await
    );
    let child: u32 = child.unwrap().parse().unwrap();
    assert!(alive(child));

    woven
        .runtime
        .stop(&server, Duration::from_secs(1))
        .await
        .unwrap();
    let gone = wait_until(Duration::from_secs(10), || !alive(game) && !alive(child)).await;
    assert!(
        gone,
        "game alive: {}, child alive: {}, log: {}",
        alive(game),
        alive(child),
        std::fs::read_to_string(rig.dir.join("shim.log")).unwrap_or_default()
    );
    assert_eq!(
        woven.runtime.status(&server).await.unwrap(),
        ActualState::Stopped
    );
    woven.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_crash_reports_its_exit_code_and_last_console_lines() {
    let rig = Rig::new().await;
    let server = rig
        .server(
            &["--exit-after-ms", "500", "--exit-code", "7"],
            serde_json::json!({"method": "signal", "graceful_timeout_secs": 5}),
        )
        .await;
    let woven = rig.woven();
    woven.runtime.start(&server).await.unwrap();
    woven
        .wait_state(&server, ActualState::Crashed { exit_code: Some(7) })
        .await;
    assert!(woven.line(rig.server, "exiting with 7").is_some());
    assert!(
        rig.state
            .runtime
            .get(&server.server_id)
            .await
            .unwrap()
            .is_none()
    );
    // Starting again after a crash launches a new process.
    woven.runtime.start(&server).await.unwrap();
    woven.wait_state(&server, ActualState::Running).await;
    woven.runtime.kill(&server).await.unwrap();
    assert_eq!(
        woven.runtime.status(&server).await.unwrap(),
        ActualState::Stopped
    );
    woven.stop().await;
}
