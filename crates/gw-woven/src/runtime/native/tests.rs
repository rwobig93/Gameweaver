#![allow(clippy::unwrap_used)]

use std::collections::HashSet;
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use gw_shim::protocol::{ConsoleLine as ShimLine, ExitReason, ExitReport, Stream};
use tempfile::TempDir;

use super::*;
use crate::keystore::Principal;
use crate::runtime::ipc_server::{ShimEvent, ShimEventSink};
use crate::runtime::supervisor::Supervisor;
use crate::state::RuntimeKind;

#[derive(Debug, Default)]
struct FakeHost {
    calls: Mutex<Vec<&'static str>>,
    identities: Mutex<HashMap<String, Identity>>,
    fail_launch: AtomicBool,
    service_stop: AtomicBool,
    argv: Mutex<Vec<Vec<String>>>,
    folders: Mutex<Vec<PathBuf>>,
}

impl FakeHost {
    fn calls(&self) -> Vec<&'static str> {
        self.calls.lock().unwrap().clone()
    }

    fn launched_args(&self) -> Vec<Vec<String>> {
        self.argv.lock().unwrap().clone()
    }

    fn call(&self, name: &'static str) {
        self.calls.lock().unwrap().push(name);
    }

    fn set(&self, server_id: &str, identity: Identity) {
        self.identities
            .lock()
            .unwrap()
            .insert(server_id.to_owned(), identity);
    }
}

impl ServerHost for FakeHost {
    fn launch<'a>(
        &'a self,
        launch: ServerLaunch,
        repo: &'a RuntimeRepo,
    ) -> BoxFuture<'a, Result<RuntimeRecord, RuntimeError>> {
        Box::pin(async move {
            self.call("launch");
            self.argv.lock().unwrap().push(launch.spec.args.clone());
            self.folders.lock().unwrap().push(launch.spec.cwd.clone());
            if self.fail_launch.load(Ordering::SeqCst) {
                return Err(RuntimeError::Failed("launch refused".to_owned()));
            }
            let record = RuntimeRecord::new(
                launch.spec.server_id.to_string(),
                launch.spec.launch_id.to_string(),
                RuntimeKind::Systemd,
                1,
            );
            repo.register_launch(&record, &launch.secret).await?;
            self.set(&record.server_id, Identity::Alive);
            Ok(record)
        })
    }

    fn identity<'a>(&'a self, record: &'a RuntimeRecord) -> BoxFuture<'a, Identity> {
        let identity = self
            .identities
            .lock()
            .unwrap()
            .get(&record.server_id)
            .cloned()
            .unwrap_or(Identity::Gone);
        Box::pin(std::future::ready(identity))
    }

    fn stop<'a>(&'a self, record: &'a RuntimeRecord) -> BoxFuture<'a, Result<bool, RuntimeError>> {
        self.call("stop");
        let supported = self.service_stop.load(Ordering::SeqCst);
        if supported {
            self.set(&record.server_id, Identity::Gone);
        }
        Box::pin(std::future::ready(Ok(supported)))
    }

    fn kill<'a>(&'a self, record: &'a RuntimeRecord) -> BoxFuture<'a, Result<(), RuntimeError>> {
        self.call("kill");
        self.set(&record.server_id, Identity::Gone);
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

/// A shim link whose shims obey the stop modes in `obeys` by reporting their exit.
#[derive(Debug)]
struct FakeLink {
    supervisor: Arc<Supervisor>,
    host: Arc<FakeHost>,
    attached: Mutex<HashSet<Uuid>>,
    obeys: Mutex<HashSet<&'static str>>,
    requests: Mutex<Vec<StopMode>>,
}

impl FakeLink {
    fn obey(&self, mode: &'static str) {
        self.obeys.lock().unwrap().insert(mode);
    }
}

impl ShimLink for FakeLink {
    fn is_attached(&self, server_id: Uuid) -> bool {
        self.attached.lock().unwrap().contains(&server_id)
    }

    fn wait_attached(&self, server_id: Uuid, _limit: Duration) -> BoxFuture<'_, bool> {
        Box::pin(std::future::ready(self.is_attached(server_id)))
    }

    fn request_stop(&self, server_id: Uuid, mode: StopMode) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            self.requests.lock().unwrap().push(mode);
            let (name, reason) = match mode {
                StopMode::Graceful => ("graceful", ExitReason::Stop),
                StopMode::Kill => ("kill", ExitReason::Killed),
            };
            if self.obeys.lock().unwrap().contains(name) {
                self.host.set(&server_id.to_string(), Identity::Gone);
                self.supervisor
                    .deliver(server_id, ShimEvent::Exited(exit(reason, Some(0))))
                    .await;
            }
            Ok(())
        })
    }
}

fn exit(reason: ExitReason, code: Option<i32>) -> ExitReport {
    ExitReport {
        code,
        signal: None,
        at: 1_700_000_000,
        reason,
        last_seq: 1,
    }
}

struct Rig {
    dir: TempDir,
    state: StateStore,
    host: Arc<FakeHost>,
    link: Arc<FakeLink>,
    supervisor: Arc<Supervisor>,
    runtime: NativeRuntime,
}

const SERVER: &str = "11111111-1111-4111-8111-000000000001";

fn id() -> Uuid {
    Uuid::parse_str(SERVER).unwrap()
}

impl Rig {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let state = StateStore::open(&dir.path().join("state"), Principal::CurrentUser)
            .await
            .unwrap();
        let observed = Observed::default();
        let supervisor = Arc::new(Supervisor::new(observed.clone(), state.clone()));
        let host = Arc::new(FakeHost::default());
        let link = Arc::new(FakeLink {
            supervisor: Arc::clone(&supervisor),
            host: Arc::clone(&host),
            attached: Mutex::new(HashSet::new()),
            obeys: Mutex::new(HashSet::new()),
            requests: Mutex::new(Vec::new()),
        });
        let mut config = NativeConfig::new("endpoint", Interpreters::default());
        config.os = Os::Linux;
        config.stop_margin = Duration::from_millis(100);
        config.shim_kill_wait = Duration::from_millis(100);
        config.kill_wait = Duration::from_secs(2);
        config.hand_back = GameOwnerHandBack::default();
        config.steam_client = dir.path().join("client");
        config.attach_wait = Duration::from_millis(50);
        let parts = NativeParts::new(
            state.clone(),
            Arc::clone(&host) as Arc<dyn ServerHost>,
            Arc::clone(&link) as Arc<dyn ShimLink>,
            observed,
            config,
        );
        Self {
            dir,
            state,
            host,
            link,
            supervisor,
            runtime: NativeRuntime::new(parts),
        }
    }

    fn install_dir(&self) -> String {
        let dir = self.dir.path().join("servers").join("one");
        std::fs::create_dir_all(&dir).unwrap();
        dir.to_string_lossy().into_owned()
    }

    async fn server(&self, extra: serde_json::Value, actual: &str) -> ServerRecord {
        let mut definition = serde_json::json!({
            "schema_version": gw_gamedef::SCHEMA_VERSION,
            "launch": [{"key": "server", "executable": "bin/game", "args": ["--name", "A B"]}],
            "stop": {"method": "stdin", "command": "stop", "graceful_timeout_secs": 1},
        });
        if let (Some(def), Some(extra)) = (definition.as_object_mut(), extra.as_object()) {
            def.extend(extra.clone());
        }
        let record = ServerRecord {
            server_id: SERVER.to_owned(),
            game_id: "test".to_owned(),
            install_dir: self.install_dir(),
            desired_state: "running".to_owned(),
            actual_state: actual.to_owned(),
            build_version: None,
            definition_json: definition.to_string(),
            config_hash: String::new(),
            updated_at: 1,
        };
        self.state.servers.upsert(&record).await.unwrap();
        record
    }

    fn attach(&self) {
        self.link.attached.lock().unwrap().insert(id());
    }

    async fn console(&self, text: &str) {
        self.supervisor
            .deliver(
                id(),
                ShimEvent::Console(vec![ShimLine {
                    seq: 1,
                    stream: Stream::Out,
                    at_ms: 0,
                    text: text.to_owned(),
                }]),
            )
            .await;
    }

    async fn record(&self) -> Option<RuntimeRecord> {
        self.state.runtime.get(SERVER).await.unwrap()
    }

    async fn wait_for(&self, server: &ServerRecord, want: ActualState) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let actual = self.runtime.status(server).await.unwrap();
            if actual == want {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "still {actual:?}, want {want:?}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

#[tokio::test]
async fn a_start_launches_once_and_a_console_match_makes_it_ready() {
    let rig = Rig::new().await;
    let server = rig
        .server(
            serde_json::json!({"readiness": {"checks": [{"type": "log_regex", "pattern": "^Done"}]}}),
            "stopped",
        )
        .await;
    rig.runtime.start(&server).await.unwrap();
    assert!(rig.record().await.is_some());
    assert_eq!(
        rig.runtime.status(&server).await.unwrap(),
        ActualState::Starting
    );
    // Starting a server that runs is a no-op.
    rig.runtime.start(&server).await.unwrap();
    assert_eq!(rig.host.calls(), ["launch"]);

    rig.console("Loading world").await;
    rig.console("Done (2.1s)").await;
    rig.wait_for(&server, ActualState::Running).await;
    assert_eq!(rig.runtime.last_lines(id()).len(), 2);
}

#[tokio::test]
async fn a_failed_launch_leaves_the_server_stopped() {
    let rig = Rig::new().await;
    let server = rig.server(serde_json::json!({}), "stopped").await;
    rig.host.fail_launch.store(true, Ordering::SeqCst);
    let err = rig.runtime.start(&server).await.unwrap_err();
    assert!(err.to_string().contains("launch refused"), "{err}");
    assert_eq!(
        rig.runtime.status(&server).await.unwrap(),
        ActualState::Stopped
    );
    assert!(rig.record().await.is_none());
}

#[tokio::test]
async fn a_step_starts_in_its_folder_and_never_through_a_link() {
    let rig = Rig::new().await;
    let launch = serde_json::json!({ "launch": [
        { "key": "helper", "executable": "bin/helper", "priority": 0 },
        { "key": "game", "executable": "bin/game", "working_dir": "bin/x64", "priority": 1 },
    ] });
    let server = rig.server(launch, "stopped").await;
    let install = PathBuf::from(&server.install_dir);
    let refused = async |what: &str| {
        let error = rig.runtime.start(&server).await.unwrap_err().to_string();
        assert!(
            error.contains("`bin/x64`") && error.contains(what),
            "{error}"
        );
        // The helper that was up already does not stay behind.
        assert_eq!(rig.record().await.map(|r| r.server_id), None);
    };
    refused("`bin` does not exist").await;
    std::fs::create_dir(install.join("bin")).unwrap();
    std::fs::write(install.join("bin/x64"), "").unwrap();
    refused("`bin/x64` is not a folder").await;
    std::fs::remove_file(install.join("bin/x64")).unwrap();
    let outside = rig.dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    crate::test_support::dir_link(&outside, &install.join("bin").join("x64"));
    refused("`bin/x64` is a link").await;
    assert!(!rig.host.folders.lock().unwrap().contains(&outside));

    std::fs::remove_dir(install.join("bin/x64"))
        .or_else(|_| std::fs::remove_file(install.join("bin/x64")))
        .unwrap();
    std::fs::create_dir(install.join("bin/x64")).unwrap();
    rig.host.folders.lock().unwrap().clear();
    rig.runtime.start(&server).await.unwrap();
    assert_eq!(
        *rig.host.folders.lock().unwrap(),
        [install.clone(), install.join("bin").join("x64")]
    );
}

#[tokio::test]
async fn the_profile_of_the_game_is_made_before_a_start_and_never_through_a_link() {
    let rig = Rig::new().await;
    let folder = "data/profile";
    let definition = serde_json::json!({
        "profile_folder": { "windows": folder, "linux": folder }
    });
    let server = rig.server(definition, "stopped").await;
    let install = PathBuf::from(&server.install_dir);
    let data = install.join("data");
    let outside = rig.dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    crate::test_support::dir_link(&outside, &data);
    let error = rig.runtime.start(&server).await.unwrap_err().to_string();
    assert!(error.contains("`data` is a link"), "{error}");
    assert_eq!(rig.host.calls(), Vec::<&str>::new());
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);

    std::fs::remove_dir(&data)
        .or_else(|_| std::fs::remove_file(&data))
        .unwrap();
    rig.runtime.start(&server).await.unwrap();
    assert!(install.join(folder).is_dir());
}

#[tokio::test]
async fn the_steam_client_library_goes_to_the_home_folder_the_game_gets() {
    let rig = Rig::new().await;
    let library = b"\x7fELF\x02library";
    let published = rig.dir.path().join("client/linux64");
    std::fs::create_dir_all(&published).unwrap();
    std::fs::write(published.join("steamclient.so"), library).unwrap();
    let definition = serde_json::json!({
        "steam_client": true,
        "profile_folder": { "windows": "home", "linux": "home" }
    });
    let server = rig.server(definition, "stopped").await;
    rig.runtime.start(&server).await.unwrap();
    // `profile_folder` is the `HOME` of the game.
    let copy = ".steam/sdk64/steamclient.so";
    let home = PathBuf::from(&server.install_dir).join("home");
    assert_eq!(std::fs::read(home.join(copy)).unwrap(), library);
    assert!(!PathBuf::from(&server.install_dir).join(".steam").exists());

    // Without the setting nothing is placed.
    let rig = Rig::new().await;
    std::fs::create_dir_all(rig.dir.path().join("client/linux64")).unwrap();
    let server = rig.server(serde_json::json!({}), "stopped").await;
    rig.runtime.start(&server).await.unwrap();
    assert!(!PathBuf::from(&server.install_dir).join(".steam").exists());
}

#[tokio::test]
async fn an_invalid_definition_or_five_launch_steps_never_launch() {
    let rig = Rig::new().await;
    let server = rig
        .server(
            serde_json::json!({"launch": [
                {"key": "a", "executable": "a"},
                {"key": "b", "executable": "b", "priority": 1},
                {"key": "c", "executable": "c", "priority": 2},
                {"key": "d", "executable": "d", "priority": 3},
                {"key": "e", "executable": "e", "priority": 4},
            ]}),
            "stopped",
        )
        .await;
    let err = rig.runtime.start(&server).await.unwrap_err();
    assert!(err.to_string().contains("at most 4"), "{err}");
    let mut broken = server.clone();
    broken.definition_json = r#"{"schema_version": 1, "launch": "nope"}"#.to_owned();
    assert!(rig.runtime.start(&broken).await.is_err());
    assert_eq!(rig.host.calls(), Vec::<&str>::new());
}

#[tokio::test]
async fn a_stall_is_reported_and_the_server_keeps_running() {
    let rig = Rig::new().await;
    let server = rig
        .server(
            serde_json::json!({
                "ports": {"ports": [{"role": "game", "protocol": "tcp"}]},
                "readiness": {"checks": [{"type": "log_regex", "pattern": "^never$"}], "stall_timeout_secs": 10},
            }),
            "stopped",
        )
        .await;
    rig.runtime.start(&server).await.unwrap();
    // Let the readiness monitor start waiting before the clock is frozen.
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(11)).await;
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    tokio::time::resume();
    assert_eq!(rig.runtime.condition(id()), Some(Condition::Stalled));
    assert_eq!(
        rig.runtime.status(&server).await.unwrap(),
        ActualState::Starting
    );
    assert_eq!(rig.host.calls(), ["launch"]);
    // Readiness after a stall clears it.
    rig.console("never").await;
    rig.wait_for(&server, ActualState::Running).await;
    assert_eq!(rig.runtime.condition(id()), None);
}

#[tokio::test]
async fn a_graceful_stop_goes_through_the_shim() {
    let rig = Rig::new().await;
    let server = rig.server(serde_json::json!({}), "stopped").await;
    rig.runtime.start(&server).await.unwrap();
    rig.attach();
    rig.link.obey("graceful");
    rig.runtime
        .stop(&server, Duration::from_secs(1))
        .await
        .unwrap();
    assert_eq!(
        rig.runtime.status(&server).await.unwrap(),
        ActualState::Stopped
    );
    assert_eq!(*rig.link.requests.lock().unwrap(), [StopMode::Graceful]);
    assert_eq!(rig.host.calls(), ["launch"]);
    assert!(rig.record().await.is_none());
    // Stopping a stopped server is a no-op.
    rig.runtime
        .stop(&server, Duration::from_secs(1))
        .await
        .unwrap();
    rig.runtime.kill(&server).await.unwrap();
    assert_eq!(rig.host.calls(), ["launch"]);
}

#[tokio::test]
async fn a_server_that_ignores_its_stop_is_killed() {
    let rig = Rig::new().await;
    let server = rig.server(serde_json::json!({}), "stopped").await;
    rig.runtime.start(&server).await.unwrap();
    rig.attach();
    rig.runtime
        .stop(&server, Duration::from_millis(200))
        .await
        .unwrap();
    assert_eq!(
        *rig.link.requests.lock().unwrap(),
        [StopMode::Graceful, StopMode::Kill]
    );
    // The shim took the stop request, so the service manager's stop is not used.
    assert_eq!(rig.host.calls(), ["launch", "kill"]);
    assert_eq!(
        rig.runtime.status(&server).await.unwrap(),
        ActualState::Stopped
    );
    assert!(rig.record().await.is_none());
}

#[tokio::test]
async fn without_a_shim_the_service_manager_stops_the_server() {
    let rig = Rig::new().await;
    let server = rig.server(serde_json::json!({}), "stopped").await;
    rig.runtime.start(&server).await.unwrap();
    rig.host.service_stop.store(true, Ordering::SeqCst);
    rig.runtime
        .stop(&server, Duration::from_secs(1))
        .await
        .unwrap();
    assert_eq!(rig.host.calls(), ["launch", "stop"]);
    assert!(rig.link.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_crash_keeps_its_exit_code_and_console_tail_until_the_next_start() {
    let rig = Rig::new().await;
    let server = rig.server(serde_json::json!({}), "stopped").await;
    rig.runtime.start(&server).await.unwrap();
    rig.console("fatal: out of cheese").await;
    rig.host.set(SERVER, Identity::Gone);
    rig.supervisor
        .deliver(id(), ShimEvent::Exited(exit(ExitReason::Exited, Some(3))))
        .await;
    assert_eq!(
        rig.runtime.status(&server).await.unwrap(),
        ActualState::Crashed { exit_code: Some(3) }
    );
    assert!(rig.record().await.is_none());
    let tail = rig.runtime.last_lines(id());
    assert_eq!(tail.last().unwrap().text, "fatal: out of cheese");
    // A user stop of a crashed server settles it as stopped without touching anything.
    rig.runtime
        .stop(&server, Duration::from_secs(1))
        .await
        .unwrap();
    assert_eq!(
        rig.runtime.status(&server).await.unwrap(),
        ActualState::Stopped
    );
    assert_eq!(rig.host.calls(), ["launch"]);
}

#[tokio::test]
async fn a_shim_that_died_silently_is_found_by_its_identity() {
    let rig = Rig::new().await;
    let server = rig.server(serde_json::json!({}), "stopped").await;
    rig.runtime.start(&server).await.unwrap();
    rig.host.set(SERVER, Identity::Gone);
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(
        rig.runtime.status(&server).await.unwrap(),
        ActualState::Crashed { exit_code: None }
    );
    assert!(rig.record().await.is_none());
}

async fn stored(rig: &Rig, launch: Uuid) {
    let record = RuntimeRecord::new(SERVER, launch.to_string(), RuntimeKind::Systemd, 1);
    rig.state
        .runtime
        .register_launch(&record, &[7_u8; 32])
        .await
        .unwrap();
}

#[tokio::test]
async fn attach_adopts_a_running_server_without_starting_it() {
    let rig = Rig::new().await;
    let server = rig.server(serde_json::json!({}), "running").await;
    stored(&rig, Uuid::new_v4()).await;
    rig.host.set(SERVER, Identity::Alive);
    rig.attach();
    let outcomes = rig.runtime.attach_all().await.unwrap();
    assert_eq!(outcomes, [AttachOutcome::Attached { server_id: id() }]);
    assert_eq!(
        rig.runtime.status(&server).await.unwrap(),
        ActualState::Running
    );
    rig.runtime.start(&server).await.unwrap();
    assert_eq!(rig.host.calls(), Vec::<&str>::new());
}

#[tokio::test]
async fn attach_reads_how_a_gone_server_ended() {
    let rig = Rig::new().await;
    let server = rig.server(serde_json::json!({}), "running").await;
    let launch = Uuid::new_v4();
    stored(&rig, launch).await;
    let state_dir = Path::new(&server.install_dir).join(gw_shim::spec::STATE_DIR);
    std::fs::create_dir_all(&state_dir).unwrap();
    let last = gw_shim::last_exit::LastExit::new(id(), launch, &exit(ExitReason::Stop, Some(0)));
    std::fs::write(
        state_dir.join(gw_shim::last_exit::FILE_NAME),
        last.to_json(),
    )
    .unwrap();
    let outcomes = rig.runtime.attach_all().await.unwrap();
    assert_eq!(
        outcomes,
        [AttachOutcome::Exited {
            server_id: id(),
            exit_code: Some(0),
            requested: true,
            exited_at: Some(1_700_000_000),
        }]
    );
    assert!(rig.record().await.is_none());
}

#[tokio::test]
async fn attach_never_signals_a_mismatched_identity() {
    let rig = Rig::new().await;
    rig.server(serde_json::json!({}), "running").await;
    stored(&rig, Uuid::new_v4()).await;
    rig.host
        .set(SERVER, Identity::Different("pid reused".to_owned()));
    let outcomes = rig.runtime.attach_all().await.unwrap();
    assert_eq!(
        outcomes,
        [AttachOutcome::Mismatch {
            server_id: id(),
            detail: "pid reused".to_owned(),
        }]
    );
    assert_eq!(rig.host.calls(), Vec::<&str>::new());
    assert!(rig.link.requests.lock().unwrap().is_empty());
    assert!(rig.record().await.is_none());
}

/// Drives the real native runtime (isolation launcher, shim, runtime endpoint) on a host set up
/// by the owner-check scripts, one action per process so every run is a Woven restart.
///
/// - `GW_NATIVE_CONFIG`, `GW_NATIVE_STATE`: the config file and state dir
/// - `GW_NATIVE_INSTALL`: the install dir (below `servers_root`); `GW_NATIVE_EXE`: the test game
///   in it (relative)
/// - `GW_NATIVE_ACTION`: `prepare` (creates the server directory), `start`, `status`, `stop`,
///   `kill`, `orphans`, `forget` (drops the runtime record of a running server) or `inert`
///   (prepares a launch and exits without starting or recording it)
/// - `GW_NATIVE_IGNORE_STOP=1`: the game ignores its stop; `GW_NATIVE_EXIT_AFTER_MS`: it exits
///   with code 7 after that long; `GW_NATIVE_GRACEFUL`: the graceful timeout in seconds
#[tokio::test(flavor = "multi_thread")]
#[ignore = "owner check: needs the game account and root or Administrator rights"]
async fn owner_check_native() {
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"));
    let server_id = Uuid::parse_str(&var("GW_NATIVE_SERVER")).unwrap();
    let action = var("GW_NATIVE_ACTION");
    let graceful = std::env::var("GW_NATIVE_GRACEFUL").map_or(5, |v| v.parse::<u32>().unwrap());
    let paths = crate::paths::WovenPaths::resolve(
        std::env::var_os("GW_NATIVE_CONFIG").map(std::path::PathBuf::from),
        Some(std::path::PathBuf::from(var("GW_NATIVE_STATE"))),
    )
    .unwrap();
    let config = crate::config::WovenConfig::load(&paths, false).unwrap();
    let state = StateStore::open(&paths.state_dir, Principal::CurrentUser)
        .await
        .unwrap();
    let ipc_stop = tokio_util::sync::CancellationToken::new();
    let stack = crate::runtime::boot::start(&paths, &config, &state, ipc_stop.clone())
        .await
        .unwrap();
    let runtime = Arc::clone(&stack.runtime);

    let mut args = vec!["--tick-ms".to_owned(), "1000".to_owned()];
    if std::env::var("GW_NATIVE_IGNORE_STOP").is_ok_and(|v| v == "1") {
        args.push("--ignore-stop".to_owned());
    }
    if let Ok(ms) = std::env::var("GW_NATIVE_EXIT_AFTER_MS") {
        args.extend([
            "--exit-after-ms".to_owned(),
            ms,
            "--exit-code".to_owned(),
            "7".to_owned(),
        ]);
    }
    let definition = serde_json::json!({
        "schema_version": gw_gamedef::SCHEMA_VERSION,
        "launch": [{"key": "server", "executable": var("GW_NATIVE_EXE"), "args": args}],
        "stop": {"method": "signal", "graceful_timeout_secs": graceful},
        "readiness": {"checks": [{"type": "log_regex", "pattern": "^ready pid="}], "stall_timeout_secs": 60},
    });
    let previous = state.servers.get(&server_id.to_string()).await.unwrap();
    let server = ServerRecord {
        server_id: server_id.to_string(),
        game_id: "owner-check".to_owned(),
        install_dir: var("GW_NATIVE_INSTALL"),
        desired_state: "running".to_owned(),
        actual_state: previous.map_or_else(|| "stopped".to_owned(), |p| p.actual_state),
        build_version: None,
        definition_json: definition.to_string(),
        config_hash: String::new(),
        updated_at: crate::state::unix_now(),
    };
    state.servers.upsert(&server).await.unwrap();

    for outcome in runtime.attach_all().await.unwrap() {
        println!("ATTACH {outcome:?}");
    }
    match action.as_str() {
        "start" => {
            let started = runtime.start(&server).await;
            println!("START {started:?}");
            let actual = owner_wait(&runtime, &server, ActualState::Running).await;
            println!("STATUS {actual:?}");
            owner_report(&state, &server, actual).await;
        }
        "status" => {
            let actual = owner_wait(&runtime, &server, ActualState::Running).await;
            println!("STATUS {actual:?}");
            println!(
                "ATTACHED {}",
                stack.runtime.observed().get(server_id).is_some()
            );
            owner_report(&state, &server, actual).await;
        }
        "stop" | "kill" => {
            let began = std::time::Instant::now();
            let result = if action == "stop" {
                runtime
                    .stop(&server, Duration::from_secs(u64::from(graceful)))
                    .await
            } else {
                runtime.kill(&server).await
            };
            println!(
                "{} {result:?} after {} ms",
                action.to_uppercase(),
                began.elapsed().as_millis()
            );
            let actual = owner_wait(&runtime, &server, ActualState::Stopped).await;
            println!("STATUS {actual:?}");
            owner_report(&state, &server, actual).await;
        }
        "orphans" => {
            for orphan in runtime.orphans().await.unwrap() {
                println!("ORPHAN {orphan:?}");
            }
        }
        "forget" => {
            let removed = state.runtime.remove(&server_id.to_string()).await.unwrap();
            println!("FORGOT {removed}");
        }
        "inert" => owner_inert(&paths, &config, &server).await,
        "prepare" => {
            let isolation = crate::runtime::isolation::IsolationConfig::from_woven(&paths, &config);
            let dir = crate::runtime::isolation::prepare_server_dir(&isolation, server_id).unwrap();
            println!("PREPARED {}", dir.display());
        }
        other => panic!("unknown action {other}"),
    }
    println!(
        "RECORD {}",
        state
            .runtime
            .get(&server_id.to_string())
            .await
            .unwrap()
            .is_some()
    );
    ipc_stop.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(5), stack.ipc).await;
}

async fn owner_wait(
    runtime: &NativeRuntime,
    server: &ServerRecord,
    want: ActualState,
) -> ActualState {
    let deadline = std::time::Instant::now() + Duration::from_secs(40);
    loop {
        let actual = runtime.status(server).await.unwrap();
        if actual == want || !actual.is_alive() || std::time::Instant::now() > deadline {
            return actual;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn owner_report(state: &StateStore, server: &ServerRecord, actual: ActualState) {
    let mut stored = server.clone();
    stored.actual_state = serde_json::to_value(actual.run_state())
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned();
    state.servers.upsert(&stored).await.unwrap();
}

/// Leaves what a Woven crash between prepare and start leaves: on Windows a suspended shim in
/// the server's named job, with no runtime record.
async fn owner_inert(
    paths: &crate::paths::WovenPaths,
    config: &crate::config::WovenConfig,
    server: &ServerRecord,
) {
    let isolation = crate::runtime::isolation::IsolationConfig::from_woven(paths, config);
    let launcher = crate::runtime::isolation::IsolationLauncher::new(isolation).unwrap();
    let install = std::path::PathBuf::from(&server.install_dir);
    let spec = LaunchSpec {
        version: SPEC_VERSION,
        server_id: Uuid::parse_str(&server.server_id).unwrap(),
        launch_id: Uuid::new_v4(),
        program: install.join(std::env::var("GW_NATIVE_EXE").unwrap()),
        args: Vec::new(),
        cwd: install.clone(),
        server_dir: install,
        env: std::collections::BTreeMap::new(),
        inherit_env: Vec::new(),
        stop: gw_shim::spec::StopSpec {
            before: Vec::new(),
            wait_secs: 0,
            method: gw_shim::spec::StopMethod::Signal,
            command: None,
            signal: gw_shim::spec::StopSignal::Sigterm,
            graceful_timeout_secs: 5,
        },
        log: LogLimits::default(),
        ipc_endpoint: crate::runtime::ipc_server::IpcServerConfig::platform_default().endpoint,
        step: None,
    };
    let pending = launcher
        .prepare_server(ServerLaunch {
            spec,
            secret: generate_secret().unwrap(),
            limits: ResourceLimits::default(),
        })
        .await
        .unwrap();
    std::mem::forget(pending);
    println!("INERT prepared");
}

mod stored_values {
    use std::net::{Ipv4Addr, TcpListener};

    use gw_protocol::launch::LaunchValue;

    use super::*;
    use crate::runtime::launch_values::{LaunchValueStore, StoredLaunchValues, StoredValues};

    async fn rig_with_stored_values() -> (Rig, NativeRuntime, ServerRecord) {
        let rig = Rig::new().await;
        let mut config = NativeConfig::new("endpoint", Interpreters::default());
        config.os = Os::Linux;
        let mut parts = NativeParts::new(
            rig.state.clone(),
            Arc::clone(&rig.host) as Arc<dyn ServerHost>,
            Arc::clone(&rig.link) as Arc<dyn ShimLink>,
            Observed::default(),
            config,
        );
        parts.values = Arc::new(StoredLaunchValues::new(&rig.state));
        let server = rig
            .server(
                serde_json::json!({
                    "launch": [{
                        "key": "server",
                        "executable": "bin/game",
                        "args": ["--port={{gw.game_port}}", "--name", "{{gw.server_name}}"],
                    }],
                    "ports": {"ports": [{"role": "game", "protocol": "both"}]},
                }),
                "stopped",
            )
            .await;
        (rig, NativeRuntime::new(parts), server)
    }

    fn free_port() -> u16 {
        TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    async fn push(rig: &Rig, port: u16) {
        let values = StoredValues::from_wire(&[
            LaunchValue::new("game_port", port.to_string()),
            LaunchValue::new("server_name", "Home"),
        ]);
        LaunchValueStore::new(&rig.state)
            .put(SERVER, &values)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_start_without_pushed_values_names_the_missing_one() {
        let (rig, runtime, server) = rig_with_stored_values().await;
        let err = runtime.start(&server).await.unwrap_err();
        assert!(err.to_string().contains("game_port"), "{err}");
        assert!(err.to_string().contains("push pending"), "{err}");
        assert_eq!(rig.host.calls(), Vec::<&str>::new());
    }

    #[tokio::test]
    async fn a_start_with_a_pushed_set_that_lacks_a_value_does_not_claim_a_pending_push() {
        let (rig, runtime, server) = rig_with_stored_values().await;
        let values = StoredValues::from_wire(&[LaunchValue::new("server_name", "Home")]);
        LaunchValueStore::new(&rig.state)
            .put(SERVER, &values)
            .await
            .unwrap();
        let err = runtime.start(&server).await.unwrap_err();
        assert!(err.to_string().contains("game_port"), "{err}");
        assert!(!err.to_string().contains("push pending"), "{err}");
    }

    #[tokio::test]
    async fn limits_render_into_the_argv_after_a_restart_with_the_server_offline() {
        let rig = Rig::new().await;
        let server = rig
            .server(
                serde_json::json!({
                    "launch": [{
                        "key": "server",
                        "executable": "java",
                        "args": [
                            "-Xms{{gw.memory_min}}", "-Xmx{{gw.memory_max}}",
                            "--players", "{{gw.max_players}}",
                        ],
                    }],
                }),
                "stopped",
            )
            .await;
        let values = StoredValues::from_wire(&[
            LaunchValue::new("max_players", "20"),
            LaunchValue::new("memory_min", "1024M"),
            LaunchValue::new("memory_max", "2048M"),
        ]);
        LaunchValueStore::new(&rig.state)
            .put(SERVER, &values)
            .await
            .unwrap();
        // A runtime built after the push has no connection to the server, as after a restart.
        let mut config = NativeConfig::new("endpoint", Interpreters::default());
        config.os = Os::Linux;
        let mut parts = NativeParts::new(
            rig.state.clone(),
            Arc::clone(&rig.host) as Arc<dyn ServerHost>,
            Arc::clone(&rig.link) as Arc<dyn ShimLink>,
            Observed::default(),
            config,
        );
        parts.values = Arc::new(StoredLaunchValues::new(&rig.state));
        NativeRuntime::new(parts).start(&server).await.unwrap();
        assert_eq!(
            rig.host.launched_args(),
            [["-Xms1024M", "-Xmx2048M", "--players", "20"]]
        );
    }

    #[tokio::test]
    async fn stored_values_start_the_server_without_the_server_online() {
        let (rig, runtime, server) = rig_with_stored_values().await;
        push(&rig, free_port()).await;
        runtime.start(&server).await.unwrap();
        assert_eq!(rig.host.calls(), ["launch"]);
    }

    #[tokio::test]
    async fn a_port_held_by_another_program_fails_the_start() {
        let (rig, runtime, server) = rig_with_stored_values().await;
        let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        push(&rig, port).await;
        let err = runtime.start(&server).await.unwrap_err();
        assert!(err.to_string().contains("port_in_use"), "{err}");
        assert!(err.to_string().contains(&port.to_string()), "{err}");
        assert_eq!(rig.host.calls(), Vec::<&str>::new());
        drop(listener);
        runtime.start(&server).await.unwrap();
        assert_eq!(rig.host.calls(), ["launch"]);
    }
}
