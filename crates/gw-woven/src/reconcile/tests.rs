#![allow(clippy::unwrap_used)]

use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use futures_util::future::BoxFuture;
use gw_protocol::command::Command;
use gw_protocol::envelope::Envelope;
use gw_protocol::event::Outcome;
use gw_protocol::version::PROTOCOL_VERSION;
use tempfile::TempDir;

use super::*;
use crate::conn::client::{Delivery, SendError, SessionEvent};
use crate::exec::executor::Schedule;
use crate::exec::{Exec, ExecConfig, Link};
use crate::keystore::Principal;
use crate::runtime::fake::{Call, FakeRuntime};
use crate::runtime::{Condition, Orphan};
use crate::state::{ReconcileRecord, RuntimeKind, RuntimeRecord};

const START: i64 = 1_000_000;
const WAIT: Duration = Duration::from_secs(10);
const NEWEST: u64 = 1_800_000_000_000;

#[derive(Debug)]
struct ManualClock(AtomicI64);

impl Clock for ManualClock {
    fn now(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

/// A link with no session: acks and deliveries fail, so everything stays in the outbox.
#[derive(Debug)]
struct Offline;

impl Link for Offline {
    fn send(&self, _body: Body, _id: Option<Uuid>) -> BoxFuture<'_, Result<Delivery, SendError>> {
        Box::pin(std::future::ready(Err(SendError::NotConnected)))
    }

    fn set_running(&self, _ids: Vec<Uuid>) {}
}

struct Rig {
    dir: TempDir,
    state: StateStore,
    runtime: Arc<FakeRuntime>,
    clock: Arc<ManualClock>,
    reconciler: Reconciler,
}

fn server_id(n: u128) -> Uuid {
    Uuid::from_u128(0x1111_1111_1111_4111_8111_0000_0000_0000 + n)
}

fn config() -> ReconcileConfig {
    ReconcileConfig {
        interval: Duration::from_millis(20),
        ..ReconcileConfig::default()
    }
}

impl Rig {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Arc::new(FakeRuntime::new());
        let clock = Arc::new(ManualClock(AtomicI64::new(START)));
        Self::open(dir, runtime, clock).await
    }

    async fn open(dir: TempDir, runtime: Arc<FakeRuntime>, clock: Arc<ManualClock>) -> Self {
        let state = StateStore::open(dir.path(), Principal::CurrentUser)
            .await
            .unwrap();
        let reconciler = Reconciler::with_clock(
            state.clone(),
            Arc::clone(&runtime) as Arc<dyn Runtime>,
            config(),
            Arc::clone(&clock) as Arc<dyn Clock>,
        );
        Self {
            dir,
            state,
            runtime,
            clock,
            reconciler,
        }
    }

    /// Woven stops and starts again; the game servers in the fake runtime keep running.
    async fn restart_woven(self) -> Self {
        self.state.close().await;
        Self::open(self.dir, self.runtime, self.clock).await
    }

    async fn server(&self, id: Uuid, desired: &str, actual: &str) {
        self.state
            .servers
            .upsert(&ServerRecord {
                server_id: id.to_string(),
                game_id: "minecraft".to_owned(),
                install_dir: "/srv/one".to_owned(),
                desired_state: desired.to_owned(),
                actual_state: actual.to_owned(),
                build_version: None,
                definition_json: r#"{"id":"minecraft"}"#.to_owned(),
                config_hash: "abc".to_owned(),
                updated_at: 1,
            })
            .await
            .unwrap();
    }

    async fn record(&self, id: Uuid) -> ServerRecord {
        self.state
            .servers
            .get(&id.to_string())
            .await
            .unwrap()
            .unwrap()
    }

    async fn counters(&self, id: Uuid) -> ReconcileRecord {
        self.state
            .reconcile
            .get_or_new(&id.to_string(), 0)
            .await
            .unwrap()
    }

    fn advance(&self, secs: i64) {
        self.clock.0.fetch_add(secs, Ordering::SeqCst);
    }

    async fn bodies(&self) -> Vec<Body> {
        self.state
            .outbox
            .peek(10_000)
            .await
            .unwrap()
            .iter()
            .map(|row| serde_json::from_str(&row.envelope_json).unwrap())
            .collect()
    }

    /// Every `server_state` event of `id`: state, reason and exit code.
    async fn states(&self, id: Uuid) -> Vec<(ServerRunState, String, Option<i32>)> {
        self.bodies()
            .await
            .into_iter()
            .filter_map(|body| match body {
                Body::Event(Event::ServerState {
                    server_id,
                    state,
                    detail,
                    exit_code,
                    ..
                }) if server_id == id => Some((state, detail.unwrap_or_default(), exit_code)),
                _ => None,
            })
            .collect()
    }

    async fn logs(&self) -> Vec<String> {
        self.bodies()
            .await
            .into_iter()
            .filter_map(|body| match body {
                Body::Event(Event::Log { message, .. }) => Some(message),
                _ => None,
            })
            .collect()
    }

    async fn exec(&self, registry: HandlerRegistry, stop: &CancellationToken) -> Exec {
        Exec::start(
            self.state.clone(),
            registry,
            Arc::new(Offline),
            ExecConfig::default(),
            stop,
        )
        .await
        .unwrap()
    }
}

fn command(kind: CommandKind) -> (Uuid, SessionEvent) {
    let command_id = Uuid::new_v4();
    let event = SessionEvent::Frame {
        session: 1,
        envelope: Box::new(Envelope {
            v: PROTOCOL_VERSION,
            id: Uuid::new_v4(),
            correlation_id: None,
            seq: 1,
            sent_at: 0,
            body: Body::Command(Command {
                command_id,
                lease_secs: 60,
                attempt: 1,
                kind,
            }),
        }),
    };
    (command_id, event)
}

async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while !done().await {
        assert!(tokio::time::Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn reason(state: ServerRunState, reason: Reason) -> (ServerRunState, String, Option<i32>) {
    (state, reason.as_str().to_owned(), None)
}

#[tokio::test]
async fn boot_with_desired_running_starts_the_server_without_a_connection() {
    let rig = Rig::new().await;
    let id = server_id(1);
    rig.server(id, DESIRED_RUNNING, "stopped").await;

    let report = rig.reconciler.boot(Some("boot-a")).await.unwrap();

    assert!(!report.host_rebooted);
    assert_eq!(
        rig.runtime.calls(),
        [Call::AttachAll, Call::Orphans, Call::Start(id)]
    );
    assert_eq!(rig.record(id).await.actual_state, "starting");
    assert_eq!(
        rig.states(id).await,
        [reason(ServerRunState::Starting, Reason::Boot)]
    );
    // The next pass sees it running and does not start it again.
    rig.reconciler.pass().await.unwrap();
    assert_eq!(rig.runtime.starts(id), 1);
    assert_eq!(rig.record(id).await.actual_state, "running");
}

#[tokio::test]
async fn boot_adopts_a_running_server_without_starting_or_stopping_it() {
    let rig = Rig::new().await;
    let running = server_id(1);
    let unwanted = server_id(2);
    rig.server(running, DESIRED_RUNNING, "running").await;
    rig.server(unwanted, DESIRED_STOPPED, "running").await;
    rig.runtime.already_running(running);
    rig.runtime.already_running(unwanted);

    let report = rig.reconciler.boot(Some("boot-a")).await.unwrap();

    assert_eq!(report.attached, 2);
    assert_eq!(rig.runtime.starts(running), 0);
    assert!(
        rig.runtime
            .calls()
            .iter()
            .all(|c| matches!(c, Call::AttachAll | Call::Orphans)),
        "{:?}",
        rig.runtime.calls()
    );
    assert_eq!(
        rig.states(running).await,
        [reason(ServerRunState::Running, Reason::Reattached)]
    );
    // A server running against a stopped desired state is reported once, never stopped.
    rig.advance(DRIFT_GRACE_SECS);
    rig.reconciler.pass().await.unwrap();
    rig.advance(DRIFT_GRACE_SECS);
    rig.reconciler.pass().await.unwrap();
    assert_eq!(rig.runtime.state(unwanted), ActualState::Running);
    let drift: Vec<String> = rig
        .logs()
        .await
        .into_iter()
        .filter(|m| m.contains("should be stopped"))
        .collect();
    assert_eq!(drift.len(), 1, "{drift:?}");
}

#[tokio::test]
async fn a_crash_is_restarted_within_the_policy_and_the_loop_is_stopped_at_its_limit() {
    let rig = Rig::new().await;
    let id = server_id(1);
    rig.server(id, DESIRED_RUNNING, "stopped").await;
    rig.reconciler.boot(Some("boot-a")).await.unwrap();
    rig.reconciler.pass().await.unwrap();
    assert_eq!(rig.runtime.starts(id), 1);

    rig.runtime.crash(id, Some(3));
    rig.reconciler.pass().await.unwrap();
    assert_eq!(rig.runtime.starts(id), 1, "the first restart waits 5 s");
    assert_eq!(rig.runtime.first_starts(id), 0, "nobody asked for a start");
    assert_eq!(
        rig.states(id).await.last(),
        Some(&(ServerRunState::Crashed, "crash".to_owned(), Some(3)))
    );
    rig.advance(5);
    rig.reconciler.pass().await.unwrap();
    assert_eq!(rig.runtime.starts(id), 2);
    assert_eq!(
        rig.states(id).await.last(),
        Some(&reason(ServerRunState::Starting, Reason::Crash))
    );

    // Four more crashes are restarted after the growing backoff; the sixth in the window is
    // not.
    for (n, wait) in [(2, 15), (3, 45), (4, 120), (5, 300)] {
        rig.reconciler.pass().await.unwrap();
        rig.runtime.crash(id, Some(1));
        rig.reconciler.pass().await.unwrap();
        rig.advance(wait - 1);
        rig.reconciler.pass().await.unwrap();
        assert_eq!(rig.runtime.starts(id), n, "crash {n} waits {wait} s");
        rig.advance(1);
        rig.reconciler.pass().await.unwrap();
        assert_eq!(rig.runtime.starts(id), n + 1);
    }
    assert_eq!(rig.counters(id).await.restart_count, 5);
    rig.reconciler.pass().await.unwrap();
    rig.runtime.crash(id, Some(1));
    rig.reconciler.pass().await.unwrap();
    rig.advance(3600);
    rig.reconciler.pass().await.unwrap();
    assert_eq!(rig.runtime.starts(id), 6);
    assert!(rig.counters(id).await.gave_up_at.is_some());
    assert!(
        rig.logs()
            .await
            .iter()
            .any(|m| m.contains("stopped restarting"))
    );

    // A user start lifts the stop.
    assert!(rig.reconciler.record_intent(id, true).await.unwrap());
    rig.reconciler.pass().await.unwrap();
    assert_eq!(rig.runtime.starts(id), 7);
}

#[tokio::test]
async fn a_crash_report_carries_the_console_tail_and_the_config_hash() {
    let rig = Rig::new().await;
    let id = server_id(1);
    rig.server(id, DESIRED_RUNNING, "stopped").await;
    let hash = "ab".repeat(32);
    rig.state
        .servers
        .set_config_hash(&id.to_string(), &hash, START)
        .await
        .unwrap();
    rig.reconciler.boot(Some("boot-a")).await.unwrap();
    let line = gw_protocol::event::ConsoleLine {
        at: 1,
        stream: gw_protocol::event::ConsoleStream::Stderr,
        text: "panic: out of memory".to_owned(),
    };
    rig.runtime.set_tail(id, vec![line.clone()]);
    rig.runtime.crash(id, Some(137));
    rig.reconciler.pass().await.unwrap();
    let crash = rig
        .bodies()
        .await
        .into_iter()
        .find_map(|body| match body {
            Body::Event(Event::ServerState {
                state: ServerRunState::Crashed,
                exit_code,
                config_hash,
                console_tail,
                ..
            }) => Some((exit_code, config_hash, console_tail)),
            _ => None,
        })
        .unwrap();
    assert_eq!(crash, (Some(137), Some(hash), vec![line]));
}

#[tokio::test]
async fn a_condition_is_reported_once_when_it_appears_and_when_it_clears() {
    let rig = Rig::new().await;
    let id = server_id(1);
    rig.server(id, DESIRED_RUNNING, "stopped").await;
    rig.runtime.already_running(id);
    rig.reconciler.boot(Some("boot-a")).await.unwrap();
    let reported = rig.states(id).await.len();

    rig.runtime.set_condition(id, Some(Condition::Unresponsive));
    rig.reconciler.pass().await.unwrap();
    rig.reconciler.pass().await.unwrap();
    let states = rig.states(id).await;
    assert_eq!(states.len(), reported + 1, "{states:?}");
    assert_eq!(
        states.last(),
        Some(&(ServerRunState::Running, "unresponsive".to_owned(), None))
    );

    rig.runtime.set_condition(id, None);
    rig.reconciler.pass().await.unwrap();
    rig.reconciler.pass().await.unwrap();
    let states = rig.states(id).await;
    assert_eq!(states.len(), reported + 2, "{states:?}");
    assert_eq!(
        states.last(),
        Some(&(ServerRunState::Running, "reconcile".to_owned(), None))
    );
    assert_eq!(rig.runtime.starts(id), 0);
}

#[tokio::test]
async fn degraded_steps_travel_as_a_list_and_a_new_set_is_reported_again() {
    let rig = Rig::new().await;
    let id = server_id(1);
    rig.server(id, DESIRED_RUNNING, "stopped").await;
    rig.runtime.already_running(id);
    rig.reconciler.boot(Some("boot-a")).await.unwrap();
    let degraded = |rig_bodies: Vec<Body>| -> Vec<(Option<String>, Vec<String>)> {
        rig_bodies
            .into_iter()
            .filter_map(|body| match body {
                Body::Event(Event::ServerState {
                    server_id,
                    detail,
                    degraded_steps,
                    ..
                }) if server_id == id => Some((detail, degraded_steps)),
                _ => None,
            })
            .collect()
    };
    let before = degraded(rig.bodies().await).len();

    rig.runtime.set_condition(id, Some(Condition::Degraded));
    rig.runtime.set_degraded(id, &["db"]);
    rig.reconciler.pass().await.unwrap();
    rig.reconciler.pass().await.unwrap();
    rig.runtime.set_degraded(id, &["db", "proxy"]);
    rig.reconciler.pass().await.unwrap();
    rig.runtime.set_condition(id, None);
    rig.runtime.set_degraded(id, &[]);
    rig.reconciler.pass().await.unwrap();

    let reports = degraded(rig.bodies().await);
    assert_eq!(
        reports[before..],
        [
            (Some("degraded: db".to_owned()), vec!["db".to_owned()]),
            (
                Some("degraded: db, proxy".to_owned()),
                vec!["db".to_owned(), "proxy".to_owned()]
            ),
            (Some("reconcile".to_owned()), Vec::new()),
        ]
    );
}

#[tokio::test]
async fn a_failed_start_backs_off_like_a_crash() {
    let rig = Rig::new().await;
    let id = server_id(1);
    rig.server(id, DESIRED_RUNNING, "stopped").await;
    rig.runtime.fail_starts(id, true);
    rig.reconciler.boot(Some("boot-a")).await.unwrap();
    rig.reconciler.pass().await.unwrap();
    assert_eq!(rig.runtime.starts(id), 1);
    rig.runtime.fail_starts(id, false);
    rig.advance(5);
    rig.reconciler.pass().await.unwrap();
    assert_eq!(rig.runtime.starts(id), 2);
    assert_eq!(rig.runtime.state(id), ActualState::Running);
}

#[tokio::test]
async fn an_in_progress_command_suppresses_reconciliation() {
    let rig = Rig::new().await;
    let id = server_id(1);
    rig.server(id, DESIRED_RUNNING, "stopped").await;
    let guard = rig.reconciler.gate().lock(id).await;
    rig.reconciler.boot(Some("boot-a")).await.unwrap();
    rig.reconciler.pass().await.unwrap();
    assert_eq!(rig.runtime.starts(id), 0);
    drop(guard);
    rig.reconciler.pass().await.unwrap();
    assert_eq!(rig.runtime.starts(id), 1);
}

#[tokio::test]
async fn a_running_command_holds_the_server_and_records_the_users_intent() {
    let rig = Rig::new().await;
    let id = server_id(1);
    rig.server(id, DESIRED_RUNNING, "running").await;
    rig.runtime.already_running(id);
    rig.reconciler.boot(Some("boot-a")).await.unwrap();

    let release = Arc::new(Notify::new());
    let entered = Arc::new(Notify::new());
    let mut registry = HandlerRegistry::new();
    let (r, e) = (Arc::clone(&release), Arc::clone(&entered));
    let runtime = Arc::clone(&rig.runtime);
    registry.register_fn("server_stop", move |ctx, _kind| {
        let (release, entered, runtime) = (Arc::clone(&r), Arc::clone(&e), Arc::clone(&runtime));
        async move {
            let server = ctx
                .state()
                .servers
                .get(&id.to_string())
                .await
                .unwrap()
                .unwrap();
            runtime.stop(&server, Duration::ZERO).await.unwrap();
            entered.notify_one();
            release.notified().await;
            Ok(None)
        }
    });
    rig.reconciler.install(&mut registry);
    let stop = CancellationToken::new();
    let exec = rig.exec(registry, &stop).await;

    let (_, frame) = command(CommandKind::ServerStop {
        server_id: id,
        graceful_timeout_secs: 5,
    });
    exec.on_event(frame).await;
    tokio::time::timeout(WAIT, entered.notified())
        .await
        .unwrap();
    assert_eq!(rig.record(id).await.desired_state, DESIRED_STOPPED);
    // The server is stopped but the command still runs, so nothing restarts it.
    rig.reconciler.pass().await.unwrap();
    assert_eq!(rig.runtime.starts(id), 0);
    assert_eq!(rig.record(id).await.actual_state, "running");

    release.notify_one();
    until("the stop to be reported", async || {
        rig.reconciler.pass().await.unwrap();
        rig.record(id).await.actual_state == "stopped"
    })
    .await;
    assert_eq!(rig.runtime.starts(id), 0);
    assert_eq!(
        rig.states(id).await.last(),
        Some(&reason(ServerRunState::Stopped, Reason::User))
    );
    stop.cancel();
    exec.shutdown().await;
}

#[tokio::test]
async fn a_desired_state_change_from_the_server_applies_within_one_loop() {
    let rig = Rig::new().await;
    let id = server_id(1);
    rig.server(id, DESIRED_STOPPED, "stopped").await;
    rig.reconciler.boot(Some("boot-a")).await.unwrap();
    let mut registry = HandlerRegistry::new();
    rig.reconciler.install(&mut registry);
    let stop = CancellationToken::new();
    let exec = rig.exec(registry, &stop).await;
    let reconcile = tokio::spawn(rig.reconciler.clone().run(stop.clone()));

    let (sync_id, frame) = command(CommandKind::DesiredStateSync {
        servers: vec![DesiredServer {
            server_id: id,
            running: true,
            config_revision: 1,
            start_pending: false,
            start_command: None,
        }],
        generation: 10,
    });
    exec.on_event(frame).await;
    until("the server to start", async || rig.runtime.starts(id) == 1).await;
    let record = rig.record(id).await;
    assert_eq!(record.desired_state, DESIRED_RUNNING);
    let results = async || -> Vec<Outcome> {
        rig.bodies()
            .await
            .into_iter()
            .filter_map(|b| match b {
                Body::Result(r) if r.command_id == sync_id => Some(r.outcome),
                _ => None,
            })
            .collect()
    };
    // The sync wakes the loop before its handler returns, so the start can come before the
    // executor records the result.
    until("the sync result", async || !results().await.is_empty()).await;
    assert_eq!(results().await, [Outcome::Succeeded]);
    assert_eq!(rig.runtime.starts(id), 1);

    stop.cancel();
    reconcile.await.unwrap();
    exec.shutdown().await;
}

#[tokio::test]
async fn a_start_the_server_announced_is_waited_for_and_not_for_ever() {
    let rig = Rig::new().await;
    let id = server_id(1);
    rig.server(id, DESIRED_STOPPED, "stopped").await;
    rig.reconciler.boot(Some("boot-a")).await.unwrap();
    let wanted = |start_pending| {
        [DesiredServer {
            server_id: id,
            running: true,
            config_revision: 1,
            start_pending,
            start_command: None,
        }]
    };
    let sync = async |generation, start_pending| {
        rig.reconciler
            .apply_desired(&wanted(start_pending), generation)
            .await
            .unwrap();
        rig.reconciler.pass().await.unwrap();
        rig.runtime.starts(id)
    };
    assert_eq!(sync(10, true).await, 0, "the start brings a new profile");
    rig.advance(START_EXPECTED_SECS - 1);
    // Being told again does not make the wait longer.
    assert_eq!(sync(11, true).await, 0);
    rig.advance(1);
    rig.reconciler.pass().await.unwrap();
    assert_eq!(rig.runtime.starts(id), 1);

    let other = server_id(2);
    rig.server(other, DESIRED_RUNNING, "stopped").await;
    let wanted = |start_pending| {
        [DesiredServer {
            server_id: other,
            running: true,
            config_revision: 1,
            start_pending,
            start_command: None,
        }]
    };
    rig.reconciler
        .apply_desired(&wanted(true), 12)
        .await
        .unwrap();
    rig.reconciler.pass().await.unwrap();
    assert_eq!(rig.runtime.starts(other), 0);
    rig.reconciler
        .apply_desired(&wanted(false), 13)
        .await
        .unwrap();
    rig.reconciler.pass().await.unwrap();
    assert_eq!(rig.runtime.starts(other), 1, "the start does not come");
}

/// The commands of the server in order, over the real gate.
struct Commands {
    exec: Exec,
    stop: CancellationToken,
}

impl Commands {
    /// An update stops the game and takes `update_secs`; a start starts it.
    async fn new(rig: &Rig, update_secs: i64) -> Self {
        let mut registry = HandlerRegistry::new();
        for kind in ["server_update", "server_start"] {
            let (runtime, clock) = (Arc::clone(&rig.runtime), Arc::clone(&rig.clock));
            registry.register_fn(kind, move |ctx, command: CommandKind| {
                let (runtime, clock) = (Arc::clone(&runtime), Arc::clone(&clock));
                async move {
                    let id = command.server_id().unwrap().to_string();
                    let server = ctx.state().servers.get(&id).await.unwrap().unwrap();
                    if kind == "server_start" {
                        runtime.start(&server).await.unwrap();
                    } else {
                        runtime.stop(&server, Duration::ZERO).await.unwrap();
                        clock.0.fetch_add(update_secs, Ordering::SeqCst);
                    }
                    Ok(None)
                }
            });
        }
        rig.reconciler.install(&mut registry);
        let stop = CancellationToken::new();
        let exec = rig.exec(registry, &stop).await;
        Self { exec, stop }
    }

    /// Run `kind` as the command `id` to its end.
    async fn run(&self, rig: &Rig, id: Uuid, kind: CommandKind) {
        let (_, mut frame) = command(kind);
        if let SessionEvent::Frame { envelope, .. } = &mut frame
            && let Body::Command(command) = &mut envelope.body
        {
            command.command_id = id;
        }
        self.exec.on_event(frame).await;
        until("the result", async || {
            rig.bodies()
                .await
                .iter()
                .any(|b| matches!(b, Body::Result(r) if r.command_id == id))
        })
        .await;
    }

    async fn close(self) {
        self.stop.cancel();
        self.exec.shutdown().await;
    }
}

fn update_of(server_id: Uuid) -> CommandKind {
    CommandKind::ServerUpdate {
        server_id,
        branch: None,
        validate: false,
        manual: None,
    }
}

fn start_of(server_id: Uuid) -> CommandKind {
    CommandKind::ServerStart {
        server_id,
        profile: None,
        first_start: false,
    }
}

/// Tell the host that `server_id` should run and that the start `command` is on its way.
async fn announce(rig: &Rig, server_id: Uuid, command: Uuid, generation: u64) {
    let wanted = DesiredServer {
        server_id,
        running: true,
        config_revision: 1,
        start_pending: true,
        start_command: Some(command),
    };
    rig.reconciler
        .apply_desired(&[wanted], generation)
        .await
        .unwrap();
}

#[tokio::test]
async fn an_update_longer_than_the_wait_does_not_use_it_up() {
    let rig = Rig::new().await;
    let id = server_id(1);
    let (update, start) = (Uuid::from_u128(10), Uuid::from_u128(11));
    rig.server(id, DESIRED_RUNNING, "running").await;
    rig.runtime.already_running(id);
    rig.reconciler.boot(Some("boot-a")).await.unwrap();
    let commands = Commands::new(&rig, START_EXPECTED_SECS + 1).await;

    announce(&rig, id, start, 10).await;
    rig.reconciler.pass().await.unwrap();
    commands.run(&rig, update, update_of(id)).await;
    rig.reconciler.pass().await.unwrap();
    assert_eq!(rig.runtime.starts(id), 0, "the start comes right after it");
    rig.advance(START_EXPECTED_SECS - 1);
    announce(&rig, id, start, 11).await;
    rig.reconciler.pass().await.unwrap();
    assert_eq!(rig.runtime.starts(id), 0);
    // It does not come, so the server runs with what the host has.
    rig.advance(1);
    rig.reconciler.pass().await.unwrap();
    assert_eq!(rig.runtime.starts(id), 1);
    commands.close().await;
}

#[tokio::test]
async fn a_late_word_of_a_start_that_has_ended_holds_no_restart_back() {
    let rig = Rig::new().await;
    let id = server_id(1);
    let (start, next) = (Uuid::from_u128(11), Uuid::from_u128(12));
    rig.server(id, DESIRED_STOPPED, "stopped").await;
    rig.reconciler.boot(Some("boot-a")).await.unwrap();
    let commands = Commands::new(&rig, 0).await;
    announce(&rig, id, start, 10).await;
    commands.run(&rig, start, start_of(id)).await;
    rig.reconciler.pass().await.unwrap();
    assert_eq!(rig.runtime.starts(id), 1);

    // The word comes while the server runs, then after its crash.
    announce(&rig, id, start, 11).await;
    rig.runtime.crash(id, None);
    rig.reconciler.pass().await.unwrap();
    rig.advance(5);
    rig.reconciler.pass().await.unwrap();
    assert_eq!(rig.runtime.starts(id), 2);
    rig.reconciler.pass().await.unwrap();
    rig.runtime.crash(id, None);
    rig.reconciler.pass().await.unwrap();
    announce(&rig, id, start, 12).await;
    rig.advance(15);
    rig.reconciler.pass().await.unwrap();
    assert_eq!(rig.runtime.starts(id), 3);
    commands.close().await;

    // Woven remembers it after its own restart, and the next start is another one.
    let rig = rig.restart_woven().await;
    let record = rig.record(id).await;
    let stopped = async || {
        rig.runtime.stop(&record, Duration::ZERO).await.unwrap();
        rig.reconciler.pass().await.unwrap();
        rig.runtime.starts(id)
    };
    announce(&rig, id, start, 13).await;
    assert_eq!(stopped().await, 4);
    announce(&rig, id, next, 14).await;
    assert_eq!(stopped().await, 4);
}

#[tokio::test]
async fn a_crash_before_the_announced_update_is_restarted_as_ever() {
    let rig = Rig::new().await;
    let id = server_id(1);
    rig.server(id, DESIRED_RUNNING, "running").await;
    rig.runtime.already_running(id);
    rig.reconciler.boot(Some("boot-a")).await.unwrap();
    announce(&rig, id, Uuid::from_u128(11), 10).await;
    rig.reconciler.pass().await.unwrap();
    rig.runtime.crash(id, None);
    rig.reconciler.pass().await.unwrap();
    rig.advance(5);
    rig.reconciler.pass().await.unwrap();
    assert_eq!(rig.runtime.starts(id), 1);
}

#[tokio::test]
async fn an_older_sync_is_ignored_and_unknown_servers_are_skipped() {
    let rig = Rig::new().await;
    let id = server_id(1);
    rig.server(id, DESIRED_STOPPED, "stopped").await;
    let desired = |running| DesiredServer {
        server_id: id,
        running,
        config_revision: 1,
        start_pending: false,
        start_command: None,
    };
    let stranger = DesiredServer {
        server_id: server_id(9),
        ..desired(true)
    };
    let applied = rig
        .reconciler
        .apply_desired(&[desired(true), stranger], NEWEST)
        .await
        .unwrap();
    assert_eq!((applied.applied, applied.unknown), (1, 1));
    let stale = rig
        .reconciler
        .apply_desired(&[desired(false)], NEWEST - 1)
        .await
        .unwrap();
    assert!(stale.stale);
    assert_eq!(rig.record(id).await.desired_state, DESIRED_RUNNING);
    assert!(
        rig.state
            .servers
            .get(&server_id(9).to_string())
            .await
            .unwrap()
            .is_none()
    );
    // A server whose clock went far back is not stuck behind its own old syncs.
    let behind = rig
        .reconciler
        .apply_desired(&[desired(false)], NEWEST - STALE_SYNC_WINDOW_MS - 1)
        .await;
    assert!(!behind.unwrap().stale);
}

#[tokio::test]
async fn reconciliation_continues_while_the_server_is_unreachable() {
    let rig = Rig::new().await;
    let id = server_id(1);
    rig.server(id, DESIRED_RUNNING, "stopped").await;
    rig.reconciler.boot(Some("boot-a")).await.unwrap();
    let stop = CancellationToken::new();
    let reconcile = tokio::spawn(rig.reconciler.clone().run(stop.clone()));
    until("the server to run", async || {
        rig.record(id).await.actual_state == "running"
    })
    .await;

    rig.runtime.crash(id, None);
    until("the crash to be seen", async || {
        rig.record(id).await.actual_state == "crashed"
    })
    .await;
    rig.advance(5);
    until("the restart", async || rig.runtime.starts(id) == 2).await;
    stop.cancel();
    reconcile.await.unwrap();
}

#[tokio::test]
async fn a_host_reboot_is_not_a_crash_and_starts_the_servers_that_should_run() {
    let rig = Rig::new().await;
    let wanted = server_id(1);
    let unwanted = server_id(2);
    rig.server(wanted, DESIRED_RUNNING, "running").await;
    rig.server(unwanted, DESIRED_STOPPED, "stopped").await;
    rig.state.host_boot.record("boot-a", 1).await.unwrap();
    rig.runtime.exited_while_down(wanted, Some(0), true);

    let report = rig.reconciler.boot(Some("boot-b")).await.unwrap();

    assert!(report.host_rebooted);
    assert_eq!(rig.runtime.starts(wanted), 1);
    assert_eq!(rig.runtime.starts(unwanted), 0);
    assert_eq!(rig.counters(wanted).await.restart_count, 0);
    assert_eq!(
        rig.states(wanted).await,
        [
            reason(ServerRunState::Stopped, Reason::HostReboot),
            reason(ServerRunState::Starting, Reason::HostReboot)
        ]
    );
}

#[tokio::test]
async fn a_user_start_gives_the_server_the_full_restart_allowance_again() {
    let rig = Rig::new().await;
    let id = server_id(1);
    rig.server(id, DESIRED_RUNNING, "stopped").await;
    rig.runtime.fail_starts(id, true);
    rig.reconciler.boot(Some("boot-a")).await.unwrap();
    for wait in [5, 15, 45, 120, 300] {
        rig.advance(wait);
        rig.reconciler.pass().await.unwrap();
    }
    assert_eq!(rig.runtime.starts(id), 6);
    assert!(rig.counters(id).await.gave_up_at.is_some());

    // Still inside the old window: the user start clears the counter along with the stop.
    rig.reconciler.record_intent(id, true).await.unwrap();
    let cleared = rig.counters(id).await;
    assert_eq!(cleared.restart_count, 0);
    assert_eq!(cleared.window_started_at, None);
    assert_eq!(cleared.gave_up_at, None);

    rig.reconciler.pass().await.unwrap();
    assert_eq!(rig.runtime.starts(id), 7);
    for (n, wait) in [(8, 5), (9, 15), (10, 45), (11, 120), (12, 300)] {
        rig.advance(wait - 1);
        rig.reconciler.pass().await.unwrap();
        assert_eq!(rig.runtime.starts(id), n - 1, "retry {n} waits {wait} s");
        rig.advance(1);
        rig.reconciler.pass().await.unwrap();
        assert_eq!(rig.runtime.starts(id), n);
    }
    rig.advance(3600);
    rig.reconciler.pass().await.unwrap();
    assert_eq!(rig.runtime.starts(id), 12);
    assert!(rig.counters(id).await.gave_up_at.is_some());
}

#[tokio::test]
async fn a_host_reboot_does_not_restart_a_server_the_restart_limit_stopped() {
    let rig = Rig::new().await;
    let id = server_id(1);
    rig.server(id, DESIRED_RUNNING, "stopped").await;
    rig.state.host_boot.record("boot-a", 1).await.unwrap();
    rig.runtime.fail_starts(id, true);
    rig.reconciler.boot(Some("boot-a")).await.unwrap();
    for wait in [5, 15, 45, 120, 300] {
        rig.advance(wait);
        rig.reconciler.pass().await.unwrap();
    }
    assert_eq!(
        rig.runtime.starts(id),
        6,
        "five retries after the first try"
    );
    assert!(rig.counters(id).await.gave_up_at.is_some());

    // The limit holds through a reboot, a Woven restart and a long wait.
    rig.advance(3600);
    rig.runtime.exited_while_down(id, None, false);
    let rig = rig.restart_woven().await;
    let report = rig.reconciler.boot(Some("boot-b")).await.unwrap();
    assert!(report.host_rebooted);
    rig.reconciler.pass().await.unwrap();
    assert_eq!(rig.runtime.starts(id), 6);

    // An unchanged desired state does not reset it; a user start does.
    rig.reconciler
        .apply_desired(
            &[DesiredServer {
                server_id: id,
                running: true,
                config_revision: 1,
                start_pending: false,
                start_command: None,
            }],
            0,
        )
        .await
        .unwrap();
    rig.reconciler.pass().await.unwrap();
    assert_eq!(rig.runtime.starts(id), 6);
    rig.runtime.fail_starts(id, false);
    rig.reconciler.record_intent(id, true).await.unwrap();
    rig.reconciler.pass().await.unwrap();
    assert_eq!(rig.runtime.starts(id), 7);
    assert_eq!(rig.runtime.state(id), ActualState::Running);
}

#[tokio::test]
async fn a_server_gone_on_the_same_boot_counts_as_a_crash_and_starts_once() {
    let rig = Rig::new().await;
    let id = server_id(1);
    let requested = server_id(2);
    rig.server(id, DESIRED_RUNNING, "running").await;
    rig.server(requested, DESIRED_RUNNING, "running").await;
    rig.state.host_boot.record("boot-a", 1).await.unwrap();
    rig.runtime.exited_while_down(id, Some(137), false);
    rig.runtime.exited_while_down(requested, Some(0), true);

    let report = rig.reconciler.boot(Some("boot-a")).await.unwrap();

    assert!(!report.host_rebooted);
    assert_eq!(report.exited, 2);
    assert_eq!(rig.counters(id).await.restart_count, 1);
    assert_eq!(
        rig.states(id).await,
        [
            (ServerRunState::Crashed, "crash".to_owned(), Some(137)),
            reason(ServerRunState::Starting, Reason::Crash)
        ]
    );
    // A stop requested while Woven was down is not a crash; the server should run, so it
    // starts.
    assert_eq!(rig.counters(requested).await.restart_count, 0);
    assert_eq!(rig.runtime.starts(requested), 1);
    rig.reconciler.pass().await.unwrap();
    rig.reconciler.pass().await.unwrap();
    assert_eq!(rig.runtime.starts(id), 1);
}

#[tokio::test]
async fn a_mismatched_record_is_left_alone_and_orphans_are_reported_not_killed() {
    let rig = Rig::new().await;
    let id = server_id(1);
    rig.server(id, DESIRED_RUNNING, "running").await;
    rig.runtime.mismatched(id);
    rig.runtime.add_orphan(Orphan {
        server_id: Some(server_id(7)),
        pid: Some(4242),
        detail: "gw-game unit without a record".to_owned(),
    });
    let report = rig.reconciler.boot(Some("boot-a")).await.unwrap();
    assert_eq!((report.mismatched, report.orphans), (1, 1));
    assert!(
        !rig.runtime
            .calls()
            .iter()
            .any(|c| matches!(c, Call::Kill(_) | Call::Stop(_)))
    );
    let logs = rig.logs().await;
    assert!(logs.iter().any(|m| m.contains("no longer matches")));
    assert!(logs.iter().any(|m| m.contains("pid 4242")));
    // Without an exit time the crash counts from now, so the restart waits its backoff.
    assert_eq!(rig.counters(id).await.restart_count, 1);
    assert_eq!(rig.runtime.starts(id), 0);
    rig.advance(5);
    rig.reconciler.pass().await.unwrap();
    assert_eq!(rig.runtime.starts(id), 1);
}

#[tokio::test]
async fn a_restart_interrupted_by_a_woven_restart_restarts_the_game_once() {
    let rig = Rig::new().await;
    let id = server_id(1);
    rig.server(id, DESIRED_RUNNING, "stopping").await;
    let launch = RuntimeRecord::new(id.to_string(), "l1", RuntimeKind::Systemd, 1);
    rig.state
        .runtime
        .register_launch(&launch, b"s")
        .await
        .unwrap();
    // The restart stopped the game, then Woven died before starting it again.
    let restart = Uuid::new_v4();
    rig.state
        .journal
        .begin(&restart.to_string(), "server_restart", 1)
        .await
        .unwrap();
    rig.state
        .journal
        .start_attempt(&restart.to_string())
        .await
        .unwrap();
    let rig = rig.restart_woven().await;
    rig.state.host_boot.record("boot-a", 1).await.unwrap();

    rig.reconciler.boot(Some("boot-a")).await.unwrap();
    assert_eq!(rig.runtime.starts(id), 1);
    let stop = CancellationToken::new();
    let mut registry = HandlerRegistry::new();
    rig.reconciler.install(&mut registry);
    let exec = rig.exec(registry, &stop).await;
    // The executor answers the interrupted restart; `server_restart` is not retried.
    let answered = rig.bodies().await.into_iter().any(|b| {
        matches!(b, Body::Result(r) if r.command_id == restart
            && matches!(&r.outcome, Outcome::Failed { code, .. } if code == codes::WOVEN_RESTARTED))
    });
    assert!(answered);
    for _ in 0..3 {
        rig.reconciler.pass().await.unwrap();
    }
    assert_eq!(rig.runtime.starts(id), 1);
    assert_eq!(rig.runtime.state(id), ActualState::Running);
    stop.cancel();
    exec.shutdown().await;
}

#[test]
fn restart_policy_counts_inside_its_window() {
    let policy = RestartPolicy::default();
    let mut record = ReconcileRecord::new("s", 0);
    assert!(policy.count(&mut record, 100, 100));
    assert_eq!(record.next_start_at, Some(105));
    assert!(policy.count(&mut record, 200, 200));
    assert_eq!(record.next_start_at, Some(215));
    // A crash after the window starts a new one.
    assert!(policy.count(&mut record, 800, 800));
    assert_eq!((record.restart_count, record.next_start_at), (1, Some(805)));
}

#[test]
fn boot_ids_compare_exactly_and_boot_times_within_a_tolerance() {
    assert!(same_boot("a1", "a1"));
    assert!(!same_boot("a1", "a2"));
    assert!(same_boot("boot_time:1000", "boot_time:1030"));
    assert!(!same_boot("boot_time:1000", "boot_time:2000"));
    assert!(!same_boot("boot_time:1000", "a1"));
    assert!(current_boot_id().is_some());
}

/// One value of every command kind; a new kind fails to compile here until it is added.
fn every_kind() -> Vec<CommandKind> {
    let s = Uuid::nil();
    let all = vec![
        CommandKind::ServerInstall {
            server_id: s,
            game_id: "g".into(),
            branch: None,
            manual: None,
        },
        CommandKind::ServerUpdate {
            server_id: s,
            branch: None,
            manual: None,
            validate: false,
        },
        CommandKind::ServerUninstall {
            server_id: s,
            delete_data: false,
        },
        CommandKind::ServerStart {
            server_id: s,
            profile: None,
            first_start: false,
        },
        CommandKind::ServerStop {
            server_id: s,
            graceful_timeout_secs: 1,
        },
        CommandKind::ServerRestart {
            server_id: s,
            graceful_timeout_secs: 1,
            profile: None,
            first_start: false,
        },
        CommandKind::ServerKill { server_id: s },
        CommandKind::ConfigApply {
            server_id: s,
            scope: gw_protocol::command::ConfigScope::Full,
            revision: 0,
            files: Vec::new(),
        },
        CommandKind::ConsoleInput {
            server_id: s,
            line: "x".into(),
            step: None,
        },
        CommandKind::RconCommand {
            server_id: s,
            command: "x".into(),
        },
        CommandKind::BackupCreate {
            server_id: s,
            backup_id: s,
            plan: Box::default(),
        },
        CommandKind::BackupRestore {
            server_id: s,
            backup_id: s,
            source_server_id: None,
            sha256: String::new(),
            include: Vec::new(),
        },
        CommandKind::BackupDelete {
            server_id: s,
            backup_id: s,
        },
        CommandKind::BackupRead {
            server_id: s,
            backup_id: s,
            offset: 0,
            max_bytes: 1,
        },
        CommandKind::FileList {
            server_id: s,
            path: "x".into(),
        },
        CommandKind::FileRead {
            server_id: s,
            path: "x".into(),
            transfer_id: s,
            max_bytes: 1,
        },
        CommandKind::FileWrite {
            server_id: s,
            path: "x".into(),
            transfer_id: s,
            size_bytes: 0,
            sha256: "0".repeat(64),
            expected_modified_at: None,
            overwrite: false,
        },
        CommandKind::FileRename {
            server_id: s,
            from: "x".into(),
            to: "y".into(),
        },
        CommandKind::FileMkdir {
            server_id: s,
            path: "x".into(),
        },
        CommandKind::RepairPermissions { server_id: s },
        CommandKind::FileDelete {
            server_id: s,
            path: "x".into(),
            recursive: false,
        },
        CommandKind::LogFetch {
            server_id: s,
            source: gw_protocol::command::LogSource::Console,
            tail_lines: 1,
        },
        CommandKind::WovenUpdate {
            manifest: "m".into(),
            artifact_url: "u".into(),
            signature: String::new(),
            artifact_key: String::new(),
        },
        CommandKind::InventoryRefresh,
        CommandKind::SteamGuardCode {
            command_id: s,
            code: "x".into(),
        },
        CommandKind::DesiredStateSync {
            servers: Vec::new(),
            generation: 0,
        },
        CommandKind::Cancel { command_id: s },
        CommandKind::LaunchValuesSet {
            server_id: s,
            values: Vec::new(),
        },
        CommandKind::PortStatus { server_id: s },
        CommandKind::ServerRollback { server_id: s },
        CommandKind::ModInstall {
            server_id: s,
            plan: Box::new(gw_protocol::mods::ModInstallPlan {
                mod_id: s,
                source: gw_protocol::mods::ModSource::Workshop {
                    app_id: 1,
                    item_id: 1,
                },
                target_dir: "mods".into(),
                stop_first: true,
            }),
        },
        CommandKind::ModUninstall {
            server_id: s,
            mod_id: s,
            stop_first: true,
        },
    ];
    for kind in &all {
        match kind {
            CommandKind::ServerInstall { .. }
            | CommandKind::ServerUpdate { .. }
            | CommandKind::ServerUninstall { .. }
            | CommandKind::ServerStart { .. }
            | CommandKind::ServerStop { .. }
            | CommandKind::ServerRestart { .. }
            | CommandKind::ServerKill { .. }
            | CommandKind::ConfigApply { .. }
            | CommandKind::ConsoleInput { .. }
            | CommandKind::RconCommand { .. }
            | CommandKind::BackupCreate { .. }
            | CommandKind::BackupRestore { .. }
            | CommandKind::BackupDelete { .. }
            | CommandKind::BackupRead { .. }
            | CommandKind::FileList { .. }
            | CommandKind::FileRead { .. }
            | CommandKind::FileWrite { .. }
            | CommandKind::FileDelete { .. }
            | CommandKind::LogFetch { .. }
            | CommandKind::WovenUpdate { .. }
            | CommandKind::InventoryRefresh
            | CommandKind::SteamGuardCode { .. }
            | CommandKind::DesiredStateSync { .. }
            | CommandKind::Cancel { .. }
            | CommandKind::LaunchValuesSet { .. }
            | CommandKind::PortStatus { .. }
            | CommandKind::ServerRollback { .. }
            | CommandKind::ModInstall { .. }
            | CommandKind::ModUninstall { .. }
            | CommandKind::FileRename { .. }
            | CommandKind::FileMkdir { .. }
            | CommandKind::RepairPermissions { .. }
            | CommandKind::DiscoveryScan { .. } => {}
        }
    }
    all
}

#[test]
fn exclusive_kinds_are_the_kinds_serialized_per_server() {
    let mut serialized: Vec<&str> = every_kind()
        .iter()
        .filter(|k| Schedule::of(k) == Schedule::Mutating && k.server_id().is_some())
        .map(CommandKind::name)
        .collect();
    serialized.sort_unstable();
    let mut exclusive = EXCLUSIVE_KINDS.to_vec();
    exclusive.sort_unstable();
    assert_eq!(serialized, exclusive);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_canceled_start_keeps_the_server_to_itself_until_its_step_has_ended() {
    let rig = Rig::new().await;
    let id = server_id(1);
    rig.server(id, DESIRED_STOPPED, "stopped").await;
    rig.runtime.slow_first_start(id);
    let mut registry = HandlerRegistry::new();
    let runtime = Arc::clone(&rig.runtime) as Arc<dyn Runtime>;
    crate::exec::handlers::lifecycle::register(&mut registry, &rig.state, &runtime, None);
    rig.reconciler.install(&mut registry);
    let stop = CancellationToken::new();
    let config = ExecConfig {
        cancel_grace: Duration::from_millis(20),
        watchdog_tick: Duration::from_millis(10),
        ..ExecConfig::default()
    };
    let exec = Exec::start(
        rig.state.clone(),
        registry,
        Arc::new(Offline),
        config,
        &stop,
    )
    .await
    .unwrap();

    let (start, frame) = command(CommandKind::ServerStart {
        server_id: id,
        profile: None,
        first_start: true,
    });
    exec.on_event(frame).await;
    until("the step", async || rig.runtime.first_starts(id) == 1).await;
    let (_, frame) = command(CommandKind::Cancel { command_id: start });
    exec.on_event(frame).await;
    until("the end of the command", async || {
        rig.bodies().await.iter().any(
            |b| matches!(b, Body::Result(r) if r.command_id == start && r.outcome == Outcome::Canceled),
        )
    })
    .await;
    // Another command, such as a restore, waits for the step.
    assert!(rig.runtime.is_slow(id));
    let _lock = tokio::time::timeout(WAIT, rig.reconciler.gate().lock(id))
        .await
        .unwrap();
    assert!(!rig.runtime.is_slow(id));
    assert_eq!(rig.runtime.starts(id), 0);
    stop.cancel();
    exec.shutdown().await;
}
