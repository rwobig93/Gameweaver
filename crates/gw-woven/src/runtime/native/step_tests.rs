//! Servers with several launch steps: start order, readiness from the primary, reverse stop,
//! degraded steps, primary crashes and re-attach. Every wait is bounded by a deadline.

#![allow(clippy::unwrap_used, clippy::assert_is_empty)]

use std::collections::HashSet;

use gw_shim::protocol::{ConsoleLine as ShimLine, ExitReason, ExitReport, Stream};
use tempfile::TempDir;

use super::*;
use crate::keystore::Principal;
use crate::runtime::ipc_server::{ShimEvent, ShimEventSink};
use crate::runtime::supervisor::Supervisor;
use crate::state::RuntimeKind;

const SERVER: &str = "22222222-2222-4222-8222-000000000002";

fn id() -> Uuid {
    Uuid::parse_str(SERVER).unwrap()
}

fn channel(key: &str) -> Uuid {
    gw_protocol::launch::step_channel(id(), key)
}

/// The step key a launch spec belongs to, `game` for the primary.
fn key_of(spec: &LaunchSpec) -> String {
    spec.step
        .as_ref()
        .map_or_else(|| "game".to_owned(), |s| s.key.clone())
}

#[derive(Debug, Default)]
struct StepHost {
    /// Host operations in order, as `verb:key`.
    calls: Mutex<Vec<String>>,
    /// Identity by observed id (server id or channel).
    identities: Mutex<HashMap<String, Identity>>,
    /// Keys whose process is gone right after its launch.
    dies: Mutex<HashSet<String>>,
    specs: Mutex<Vec<LaunchSpec>>,
    keys: Mutex<HashMap<String, String>>,
}

impl StepHost {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn call(&self, verb: &str, record: &RuntimeRecord) {
        let key = self
            .keys
            .lock()
            .unwrap()
            .get(record.channel())
            .cloned()
            .unwrap_or_default();
        self.calls.lock().unwrap().push(format!("{verb}:{key}"));
    }

    fn set(&self, channel: &str, identity: Identity) {
        self.identities
            .lock()
            .unwrap()
            .insert(channel.to_owned(), identity);
    }
}

impl ServerHost for StepHost {
    fn launch<'a>(
        &'a self,
        launch: ServerLaunch,
        repo: &'a RuntimeRepo,
    ) -> BoxFuture<'a, Result<RuntimeRecord, RuntimeError>> {
        Box::pin(async move {
            let key = key_of(&launch.spec);
            let mut record = Instance::new_record(&launch.spec, RuntimeKind::Systemd);
            record.unit_name = Some(Instance::of_spec(&launch.spec).unit_name());
            repo.register_launch(&record, &launch.secret).await?;
            self.keys
                .lock()
                .unwrap()
                .insert(record.channel().to_owned(), key.clone());
            self.call("launch", &record);
            let identity = if self.dies.lock().unwrap().contains(&key) {
                Identity::Gone
            } else {
                Identity::Alive
            };
            self.set(record.channel(), identity);
            self.specs.lock().unwrap().push(launch.spec);
            Ok(record)
        })
    }

    fn identity<'a>(&'a self, record: &'a RuntimeRecord) -> BoxFuture<'a, Identity> {
        let identity = self
            .identities
            .lock()
            .unwrap()
            .get(record.channel())
            .cloned()
            .unwrap_or(Identity::Gone);
        Box::pin(std::future::ready(identity))
    }

    fn stop<'a>(&'a self, record: &'a RuntimeRecord) -> BoxFuture<'a, Result<bool, RuntimeError>> {
        self.call("stop", record);
        Box::pin(std::future::ready(Ok(false)))
    }

    fn kill<'a>(&'a self, record: &'a RuntimeRecord) -> BoxFuture<'a, Result<(), RuntimeError>> {
        self.call("kill", record);
        self.set(record.channel(), Identity::Gone);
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

/// Shims that attach while their process lives and obey every graceful stop.
#[derive(Debug)]
struct StepLink {
    supervisor: Arc<Supervisor>,
    host: Arc<StepHost>,
    /// Graceful stop requests in order, by observed id.
    stops: Mutex<Vec<Uuid>>,
}

impl StepLink {
    fn alive(&self, id: Uuid) -> bool {
        self.host.identities.lock().unwrap().get(&id.to_string()) == Some(&Identity::Alive)
    }
}

impl ShimLink for StepLink {
    fn is_attached(&self, id: Uuid) -> bool {
        self.alive(id)
    }

    fn wait_attached(&self, id: Uuid, _limit: Duration) -> BoxFuture<'_, bool> {
        Box::pin(std::future::ready(self.alive(id)))
    }

    fn request_stop(&self, id: Uuid, mode: StopMode) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            if mode == StopMode::Graceful {
                self.stops.lock().unwrap().push(id);
            }
            self.host.set(&id.to_string(), Identity::Gone);
            self.supervisor
                .deliver(id, ShimEvent::Exited(exit(ExitReason::Stop, Some(0))))
                .await;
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
    host: Arc<StepHost>,
    link: Arc<StepLink>,
    supervisor: Arc<Supervisor>,
    runtime: NativeRuntime,
}

impl Rig {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let state = StateStore::open(&dir.path().join("state"), Principal::CurrentUser)
            .await
            .unwrap();
        let observed = Observed::default();
        let supervisor = Arc::new(Supervisor::new(observed.clone(), state.clone()));
        let host = Arc::new(StepHost::default());
        let link = Arc::new(StepLink {
            supervisor: Arc::clone(&supervisor),
            host: Arc::clone(&host),
            stops: Mutex::new(Vec::new()),
        });
        let mut config = NativeConfig::new("endpoint", Interpreters::default());
        config.os = Os::Linux;
        config.stop_margin = Duration::from_millis(100);
        config.shim_kill_wait = Duration::from_millis(100);
        config.kill_wait = Duration::from_secs(2);
        config.attach_wait = Duration::from_millis(50);
        config.step_start_gap = Duration::from_millis(20);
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

    async fn server(&self, launch: serde_json::Value) -> ServerRecord {
        let dir = self.dir.path().join("servers").join("two");
        std::fs::create_dir_all(&dir).unwrap();
        let definition = serde_json::json!({
            "schema_version": gw_gamedef::SCHEMA_VERSION,
            "launch": launch,
            "stop": {"method": "stdin", "command": "stop", "graceful_timeout_secs": 1},
            "readiness": {"checks": [{"type": "log_regex", "pattern": "^Done"}]},
        });
        let record = ServerRecord {
            server_id: SERVER.to_owned(),
            game_id: "test".to_owned(),
            install_dir: dir.to_string_lossy().into_owned(),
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

    /// Two helpers before the game: `db` (priority 1), `proxy` (priority 2), `game` (9).
    async fn three_steps(&self) -> ServerRecord {
        self.server(serde_json::json!([
            {"key": "game", "executable": "bin/game", "priority": 9},
            {"key": "proxy", "executable": "bin/proxy", "priority": 2},
            {"key": "db", "executable": "bin/db", "priority": 1},
        ]))
        .await
    }

    async fn console(&self, id: Uuid, text: &str) {
        self.supervisor
            .deliver(
                id,
                ShimEvent::Console(vec![ShimLine {
                    seq: 1,
                    stream: Stream::Out,
                    at_ms: 0,
                    text: text.to_owned(),
                }]),
            )
            .await;
    }

    fn launched(&self) -> Vec<String> {
        self.host.specs.lock().unwrap().iter().map(key_of).collect()
    }

    fn stop_order(&self) -> Vec<String> {
        let keys = self.host.keys.lock().unwrap().clone();
        self.link
            .stops
            .lock()
            .unwrap()
            .iter()
            .map(|id| keys.get(&id.to_string()).cloned().unwrap_or_default())
            .collect()
    }

    async fn step_records(&self) -> Vec<RuntimeRecord> {
        self.state.runtime.steps_of(SERVER).await.unwrap()
    }

    async fn wait_until<F, Fut>(&self, what: &str, mut done: F)
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !done().await {
            assert!(std::time::Instant::now() < deadline, "timed out: {what}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn wait_for(&self, server: &ServerRecord, want: ActualState) {
        self.wait_until(&format!("{want:?}"), || async {
            self.runtime.status(server).await.unwrap() == want
        })
        .await;
    }
}

#[tokio::test]
async fn helpers_start_in_priority_order_the_game_reports_ready_and_they_stop_in_reverse() {
    let rig = Rig::new().await;
    let server = rig.three_steps().await;
    rig.runtime.start(&server).await.unwrap();
    assert_eq!(rig.launched(), ["db", "proxy", "game"]);

    // Each step is its own instance; the game keeps the single-step names.
    let primary = rig.state.runtime.get(SERVER).await.unwrap().unwrap();
    assert_eq!(primary.step, None);
    assert_eq!(
        primary.unit_name.as_deref(),
        Some(format!("gw-game@{SERVER}.service").as_str())
    );
    let steps = rig.step_records().await;
    let names: Vec<(String, u8, Option<String>)> = steps
        .iter()
        .map(|r| {
            let step = r.step.as_ref().unwrap();
            (step.key.clone(), step.index, r.unit_name.clone())
        })
        .collect();
    assert_eq!(
        names,
        [
            (
                "db".to_owned(),
                1,
                Some(format!("gw-game@{SERVER}-s1.service"))
            ),
            (
                "proxy".to_owned(),
                2,
                Some(format!("gw-game@{SERVER}-s2.service"))
            ),
        ]
    );
    assert_eq!(steps[0].channel(), channel("db").to_string());
    let specs = rig.host.specs.lock().unwrap().clone();
    assert_eq!(specs[0].step.as_ref().unwrap().channel_id, channel("db"));
    assert_eq!(specs[0].ipc_id(), channel("db"));
    assert_eq!(specs[0].stop.method, gw_shim::spec::StopMethod::Signal);
    assert_eq!(specs[2].step, None);
    assert_eq!(specs[2].stop.method, gw_shim::spec::StopMethod::Stdin);
    // Every step of one start shares its launch id.
    assert!(specs.iter().all(|s| s.launch_id == specs[0].launch_id));

    // Readiness comes from the game step only.
    assert_eq!(
        rig.runtime.status(&server).await.unwrap(),
        ActualState::Starting
    );
    rig.console(channel("db"), "Done").await;
    assert_eq!(
        rig.runtime.status(&server).await.unwrap(),
        ActualState::Starting
    );
    rig.console(id(), "Done (1.2s)").await;
    rig.wait_for(&server, ActualState::Running).await;
    assert_eq!(rig.runtime.condition(id()), None);

    rig.runtime
        .stop(&server, Duration::from_secs(1))
        .await
        .unwrap();
    assert_eq!(rig.stop_order(), ["game", "proxy", "db"]);
    assert_eq!(
        rig.runtime.status(&server).await.unwrap(),
        ActualState::Stopped
    );
    assert!(rig.state.runtime.get(SERVER).await.unwrap().is_none());
    assert!(rig.step_records().await.is_empty());
    assert!(rig.host.calls().iter().all(|c| c.starts_with("launch:")));
}

#[tokio::test]
async fn a_marked_primary_between_steps_stops_in_reverse_start_order() {
    let rig = Rig::new().await;
    let server = rig
        .server(serde_json::json!([
            {"key": "before", "executable": "bin/a", "priority": 1},
            {"key": "game", "executable": "bin/game", "priority": 2, "primary": true},
            {"key": "after", "executable": "bin/c", "priority": 3},
        ]))
        .await;
    rig.runtime.start(&server).await.unwrap();
    assert_eq!(rig.launched(), ["before", "game", "after"]);
    let indices: Vec<u8> = rig
        .step_records()
        .await
        .iter()
        .map(|r| r.step.as_ref().unwrap().index)
        .collect();
    assert_eq!(indices, [1, 2]);
    rig.runtime.kill(&server).await.unwrap();
    assert!(rig.step_records().await.is_empty());

    rig.runtime.start(&server).await.unwrap();
    rig.link.stops.lock().unwrap().clear();
    rig.runtime
        .stop(&server, Duration::from_secs(1))
        .await
        .unwrap();
    assert_eq!(rig.stop_order(), ["after", "game", "before"]);
}

#[tokio::test]
async fn a_step_that_dies_during_the_start_fails_it_and_stops_what_started() {
    let rig = Rig::new().await;
    let server = rig.three_steps().await;
    rig.host.dies.lock().unwrap().insert("proxy".to_owned());
    let err = rig.runtime.start(&server).await.unwrap_err();
    assert!(err.to_string().contains("step_failed"), "{err}");
    assert!(err.to_string().contains("proxy"), "{err}");
    // The game never launched; the started db got a graceful stop.
    assert_eq!(rig.launched(), ["db", "proxy"]);
    assert_eq!(rig.stop_order(), ["db"]);
    assert_eq!(
        rig.runtime.status(&server).await.unwrap(),
        ActualState::Stopped
    );
    assert!(rig.state.runtime.get(SERVER).await.unwrap().is_none());
    assert!(rig.step_records().await.is_empty());
}

#[tokio::test]
async fn a_down_helper_marks_the_server_degraded_and_a_start_relaunches_only_it() {
    let rig = Rig::new().await;
    let server = rig.three_steps().await;
    rig.runtime.start(&server).await.unwrap();
    rig.console(id(), "Done").await;
    rig.wait_for(&server, ActualState::Running).await;

    rig.host.set(&channel("db").to_string(), Identity::Gone);
    rig.supervisor
        .deliver(
            channel("db"),
            ShimEvent::Exited(exit(ExitReason::Exited, Some(1))),
        )
        .await;
    assert_eq!(rig.runtime.condition(id()), Some(Condition::Degraded));
    assert_eq!(rig.runtime.degraded_steps(id()), ["db"]);
    assert_eq!(
        rig.runtime.status(&server).await.unwrap(),
        ActualState::Running
    );
    assert_eq!(rig.step_records().await.len(), 1);

    rig.runtime.start(&server).await.unwrap();
    assert_eq!(rig.launched(), ["db", "proxy", "game", "db"]);
    assert_eq!(rig.runtime.condition(id()), None);
    assert_eq!(rig.step_records().await.len(), 2);
    // A start with every step running is a no-op.
    rig.runtime.start(&server).await.unwrap();
    assert_eq!(rig.launched().len(), 4);
}

#[tokio::test]
async fn a_primary_crash_stops_the_other_steps() {
    let rig = Rig::new().await;
    let server = rig.three_steps().await;
    rig.runtime.start(&server).await.unwrap();
    rig.host.set(SERVER, Identity::Gone);
    rig.supervisor
        .deliver(id(), ShimEvent::Exited(exit(ExitReason::Exited, Some(2))))
        .await;
    rig.wait_until("the helpers stopped", || async {
        rig.step_records().await.is_empty()
    })
    .await;
    assert_eq!(rig.stop_order(), ["proxy", "db"]);
    assert_eq!(
        rig.runtime.status(&server).await.unwrap(),
        ActualState::Crashed { exit_code: Some(2) }
    );
}

#[tokio::test]
async fn a_single_step_server_runs_exactly_as_before() {
    let rig = Rig::new().await;
    let server = rig
        .server(serde_json::json!([{"key": "game", "executable": "bin/game"}]))
        .await;
    rig.runtime.start(&server).await.unwrap();
    let spec = rig.host.specs.lock().unwrap()[0].clone();
    assert_eq!(spec.step, None);
    assert_eq!(spec.ipc_id(), id());
    assert!(serde_json::to_value(&spec).unwrap().get("step").is_none());
    let record = rig.state.runtime.get(SERVER).await.unwrap().unwrap();
    assert_eq!(record.step, None);
    assert_eq!(record.channel(), SERVER);
    assert_eq!(
        record.unit_name.as_deref(),
        Some(format!("gw-game@{SERVER}.service").as_str())
    );
    assert!(
        record
            .console_log_path
            .as_deref()
            .unwrap()
            .ends_with(&format!(
                ".gameweaver{}console.log",
                std::path::MAIN_SEPARATOR
            ))
    );
    assert!(rig.step_records().await.is_empty());
    assert!(rig.runtime.observed().steps(id()).is_empty());
    assert_eq!(rig.runtime.condition(id()), None);
}

/// A record as the launcher would have stored it for step `key` (index `index`).
async fn stored_step(rig: &Rig, key: &str, index: u8, launch_id: Uuid) -> RuntimeRecord {
    let mut record = RuntimeRecord::new(
        SERVER.to_owned(),
        launch_id.to_string(),
        RuntimeKind::Systemd,
        1,
    );
    record.step = Some(crate::state::StepRef {
        key: key.to_owned(),
        index,
        channel_id: channel(key).to_string(),
    });
    rig.state
        .runtime
        .register_launch(&record, b"secret-of-a-step-0123456789abcdef")
        .await
        .unwrap();
    rig.host
        .keys
        .lock()
        .unwrap()
        .insert(channel(key).to_string(), key.to_owned());
    record
}

#[tokio::test]
async fn attach_rejoins_steps_to_their_primary_and_never_signals_a_changed_process() {
    let rig = Rig::new().await;
    let mut server = rig.three_steps().await;
    server.actual_state = "running".to_owned();
    rig.state.servers.upsert(&server).await.unwrap();
    let launch_id = Uuid::new_v4();
    let primary = RuntimeRecord::new(
        SERVER.to_owned(),
        launch_id.to_string(),
        RuntimeKind::Systemd,
        1,
    );
    rig.state
        .runtime
        .register_launch(&primary, b"secret-of-the-primary-0123456789ab")
        .await
        .unwrap();
    rig.host.set(SERVER, Identity::Alive);
    stored_step(&rig, "db", 1, launch_id).await;
    rig.host.set(&channel("db").to_string(), Identity::Alive);
    stored_step(&rig, "proxy", 2, launch_id).await;
    rig.host.set(
        &channel("proxy").to_string(),
        Identity::Different("another process".to_owned()),
    );

    let outcomes = rig.runtime.attach_all().await.unwrap();
    assert_eq!(outcomes, [AttachOutcome::Attached { server_id: id() }]);
    assert_eq!(
        rig.runtime.status(&server).await.unwrap(),
        ActualState::Running
    );
    // The changed proxy process is left alone; its record goes and the server is degraded.
    assert!(rig.host.calls().is_empty());
    assert!(rig.link.stops.lock().unwrap().is_empty());
    let left: Vec<String> = rig
        .step_records()
        .await
        .iter()
        .map(|r| r.step.as_ref().unwrap().key.clone())
        .collect();
    assert_eq!(left, ["db"]);
    assert_eq!(rig.runtime.condition(id()), Some(Condition::Degraded));
    assert_eq!(rig.runtime.degraded_steps(id()), ["proxy"]);
}

#[tokio::test]
async fn a_step_left_without_its_primary_is_stopped_on_attach() {
    let rig = Rig::new().await;
    rig.three_steps().await;
    let launch_id = Uuid::new_v4();
    stored_step(&rig, "db", 1, launch_id).await;
    rig.host.set(&channel("db").to_string(), Identity::Alive);
    stored_step(&rig, "proxy", 2, launch_id).await;
    rig.host.set(
        &channel("proxy").to_string(),
        Identity::Different("another process".to_owned()),
    );
    let outcomes = rig.runtime.attach_all().await.unwrap();
    assert!(outcomes.is_empty());
    assert_eq!(rig.stop_order(), ["db"]);
    assert!(rig.host.calls().iter().all(|c| !c.ends_with(":proxy")));
    assert!(rig.step_records().await.is_empty());
}

/// A server with a step that makes its world, and the end of that step: what it leaves at the
/// path, its exit code, and whether Woven asked for the end.
async fn first_start(
    rig: &Rig,
    server: &ServerRecord,
    leaves: Option<&str>,
    end: (ExitReason, Option<i32>),
) -> Result<(), RuntimeError> {
    let created = channel("create");
    let cancel = CancellationToken::new();
    let before = rig.launched().len();
    let ending = async {
        rig.wait_until("the step to start", || async {
            rig.launched().len() > before && rig.runtime.inner.parts.observed.get(created).is_some()
        })
        .await;
        if let Some(text) = leaves {
            std::fs::write(world(server), text).unwrap();
        }
        rig.host.set(&created.to_string(), Identity::Gone);
        let report = exit(end.0, end.1);
        rig.supervisor
            .deliver(created, ShimEvent::Exited(report))
            .await;
    };
    let (ran, ()) = tokio::join!(rig.runtime.first_start(server, &cancel), ending);
    ran
}

fn world(server: &ServerRecord) -> PathBuf {
    Path::new(&server.install_dir).join("saves/world.zip")
}

async fn server_with_world(rig: &Rig) -> ServerRecord {
    rig.server(serde_json::json!([
        {"key": "game", "executable": "bin/game", "args": ["--start", "saves/world.zip"]},
        {"key": "create", "executable": "bin/game", "args": ["--create", "saves/world.zip"],
         "priority": 9, "first_start": {"creates": "saves/world.zip", "timeout_secs": 1}},
    ]))
    .await
}

#[tokio::test]
async fn the_step_before_the_first_start_runs_once_and_only_for_a_person() {
    let rig = Rig::new().await;
    let server = server_with_world(&rig).await;
    // What restarts a server by itself never makes a new world.
    let refused = rig.runtime.start(&server).await.unwrap_err();
    assert!(
        matches!(&refused, RuntimeError::FirstStartNeeded(why) if why.contains("is missing")),
        "{refused}"
    );
    assert!(rig.runtime.check_first_start(&server, None).is_err());
    // The definition a start brings counts, not the one the host holds.
    let other: Definition = serde_json::from_value(serde_json::json!({
        "schema_version": 1, "launch": [{"key": "game", "executable": "bin/game"}]
    }))
    .unwrap();
    assert!(rig.runtime.check_first_start(&server, Some(&other)).is_ok());
    assert!(rig.launched().is_empty());

    let done = (ExitReason::Exited, Some(0));
    first_start(&rig, &server, Some("world"), done)
        .await
        .unwrap();
    let spec = rig.host.specs.lock().unwrap()[0].clone();
    assert_eq!(spec.args, ["--create", "saves/world.zip"]);
    assert_eq!(spec.step.unwrap().index, 3);
    assert!(rig.step_records().await.is_empty());
    assert_eq!(
        rig.runtime.status(&server).await.unwrap(),
        ActualState::Stopped
    );

    rig.runtime.check_first_start(&server, None).unwrap();
    rig.runtime.start(&server).await.unwrap();
    // The game is the primary step although the other one comes last.
    assert_eq!(rig.launched(), ["create", "game"]);
    rig.runtime
        .first_start(&server, &CancellationToken::new())
        .await
        .unwrap();
    rig.runtime.kill(&server).await.unwrap();
    rig.runtime
        .first_start(&server, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(rig.launched(), ["create", "game"]);
}

#[tokio::test]
async fn another_save_makes_the_step_before_the_first_start_unnecessary() {
    let rig = Rig::new().await;
    let server = rig
        .server(serde_json::json!([
            {"key": "game", "executable": "bin/game", "args": ["--load-latest"]},
            {"key": "create", "executable": "bin/game", "args": ["--create", "saves/world.zip"],
             "priority": 9, "first_start": {
                "creates": "saves/world.zip", "unless": "saves/*.zip", "timeout_secs": 1}},
        ]))
        .await;
    let cancel = CancellationToken::new();
    let saves = Path::new(&server.install_dir).join("saves");
    std::fs::create_dir_all(saves.join("folder.zip")).unwrap();
    std::fs::write(saves.join("notes.txt"), "no save").unwrap();
    let refused = rig.runtime.start(&server).await.unwrap_err();
    assert!(
        matches!(&refused, RuntimeError::FirstStartNeeded(why) if why.contains("saves/*.zip")),
        "{refused}"
    );
    assert!(rig.runtime.check_first_start(&server, None).is_err());

    // Next to the save of a user lies what a run left that Woven did not see the end of.
    let state = Path::new(&server.install_dir).join(".gameweaver");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(state.join("first-start"), "saves/world.zip").unwrap();
    std::fs::write(world(&server), "half").unwrap();
    assert!(rig.runtime.check_first_start(&server, None).is_err());
    std::fs::write(saves.join("mine.zip"), "mine").unwrap();
    rig.runtime.check_first_start(&server, None).unwrap();
    rig.runtime.first_start(&server, &cancel).await.unwrap();
    rig.runtime.start(&server).await.unwrap();
    assert_eq!(rig.launched(), ["game"]);
    // The game loads the newest save, which must not be the half one.
    assert!(!world(&server).exists());
    assert_eq!(
        std::fs::read(saves.join("world.zip.unfinished")).unwrap(),
        b"half"
    );
    assert!(!state.join("first-start").exists());
    assert_eq!(std::fs::read(saves.join("mine.zip")).unwrap(), b"mine");
}

#[tokio::test]
async fn a_failed_step_before_the_first_start_stops_the_start_and_leaves_no_half_world() {
    let rig = Rig::new().await;
    let server = server_with_world(&rig).await;
    for (leaves, end, reason) in [
        (Some("half"), (ExitReason::Exited, Some(3)), "exit code 3"),
        (
            Some("half"),
            (ExitReason::Killed, Some(0)),
            "it was stopped",
        ),
        (None, (ExitReason::Exited, Some(0)), "did not create"),
        (Some(""), (ExitReason::Exited, Some(0)), "is empty"),
        (
            None,
            (ExitReason::SpawnFailed, None),
            "without an exit code",
        ),
    ] {
        let failed = first_start(&rig, &server, leaves, end).await.unwrap_err();
        let text = failed.to_string();
        assert!(
            text.contains("first_start_failed") && text.contains(reason),
            "{text}"
        );
        assert!(!world(&server).exists(), "{reason}");
        assert!(rig.runtime.start(&server).await.is_err());
        assert!(rig.step_records().await.is_empty());
    }
    // One that never ends is killed.
    let text = rig
        .runtime
        .first_start(&server, &CancellationToken::new())
        .await
        .unwrap_err()
        .to_string();
    assert!(text.contains("did not end within 1 s"), "{text}");
    assert!(rig.step_records().await.is_empty());
    assert!(rig.runtime.inner.parts.observed.steps(id()).is_empty());
}

#[tokio::test]
async fn a_canceled_first_step_ends_and_leaves_no_half_world() {
    let rig = Rig::new().await;
    let server = server_with_world(&rig).await;
    let created = channel("create");
    let cancel = CancellationToken::new();
    let canceling = async {
        rig.wait_until("the step to start", || async {
            rig.runtime.inner.parts.observed.get(created).is_some()
        })
        .await;
        std::fs::write(world(&server), "half").unwrap();
        cancel.cancel();
    };
    let (ran, ()) = tokio::join!(rig.runtime.first_start(&server, &cancel), canceling);
    assert!(matches!(ran, Err(RuntimeError::Canceled)), "{ran:?}");
    assert!(!world(&server).exists());
    assert!(rig.step_records().await.is_empty());
    assert!(!rig.runtime.inner.step_alive(created));

    // One that was canceled before leaves the files alone.
    let world = world(&server);
    std::fs::write(&world, "mine").unwrap();
    let marker = Path::new(&server.install_dir).join(".gameweaver/first-start");
    std::fs::write(&marker, "saves/world.zip").unwrap();
    let ran = rig.runtime.first_start(&server, &cancel).await;
    assert!(matches!(ran, Err(RuntimeError::Canceled)), "{ran:?}");
    assert_eq!(std::fs::read(&world).unwrap(), b"mine");
    assert_eq!(rig.launched(), ["create"]);
}
