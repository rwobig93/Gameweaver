//! Woven's executor and outbox against a real in-process server: commands queued with the
//! server's `CommandService` run through the handler registry and end as the server records
//! them, a result produced while the server is down arrives once after the reconnect, a
//! result leaves Woven's outbox only once the server receipted it, and a command
//! interrupted by a Woven restart is retried and runs.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../../gw-server/tests/support/auth.rs"]
mod auth_support;
#[path = "../../gw-server/tests/support/authz.rs"]
mod authz;
#[path = "../../gw-db/tests/harness.rs"]
mod harness;
mod support;
#[path = "../../gw-server/tests/support/woven.rs"]
mod woven_support;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use authz::World;
use gw_db::repo::commands::{self as states, CommandRow};
use gw_protocol::command::CommandKind;
use gw_protocol::envelope::Body;
use gw_server::audit::AuditActor;
use gw_server::woven::commands::{CommandActor, CommandService, NewCommand};
use gw_server::woven::hub::{HubConfig, Inbound, InboundKind, WovenHub};
use gw_server::woven::session::CloseReason;
use gw_woven::conn::client::{self, ConnState};
use gw_woven::exec::{CommandError, Exec, ExecConfig, HandlerRegistry, Link};
use gw_woven::keystore::Principal;
use gw_woven::state::{ServerRecord, StateStore};
use harness::with_each_backend;
use support::{WAIT, enroll, fast, hub, keystore, serve, stop_server};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use woven_support::rig;

/// How long a test listens to be sure nothing more arrives.
const QUIET: Duration = Duration::from_millis(800);

fn commands(world: &World) -> Arc<CommandService> {
    Arc::clone(world.app.state.woven().unwrap().commands())
}

async fn enqueue(world: &World, host: &str, kind: CommandKind) -> CommandRow {
    let actor = CommandActor::User(AuditActor::User {
        id: world.admin.0.id.clone(),
        username: world.admin.0.username.clone(),
    });
    commands(world)
        .enqueue(NewCommand::new(host, kind, actor))
        .await
        .unwrap()
}

/// Wait until command `id` satisfies `done`.
async fn until(world: &World, id: &str, done: impl Fn(&CommandRow) -> bool) -> CommandRow {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let row = commands(world).get(id).await.unwrap().unwrap();
        if done(&row) {
            return row;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "command never reached the expected state: {row:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Delivery as in production: rows leave the outbox on the server's receipt, and the resend
/// timeout is longer than any test waits.
fn exec_config() -> ExecConfig {
    ExecConfig::default()
}

/// Count the `result` frames for command `id` the server receives. Each frame is dropped at
/// once, so this subscriber never holds up a receipt.
fn count_results(hub: &WovenHub, id: &str) -> (Arc<AtomicU32>, JoinHandle<()>) {
    let mut results = hub.subscribe_inbound(InboundKind::Result);
    let count = Arc::new(AtomicU32::new(0));
    let (counter, id) = (Arc::clone(&count), id.to_owned());
    let task = tokio::spawn(async move {
        while let Some(inbound) = results.recv().await {
            if result_of(&inbound) == Some(id.clone()) {
                counter.fetch_add(1, Ordering::SeqCst);
            }
        }
    });
    (count, task)
}

fn result_of(inbound: &Inbound) -> Option<String> {
    match &inbound.envelope.body {
        Body::Result(result) => Some(result.command_id.to_string()),
        _ => None,
    }
}

async fn next_frame(rx: &mut tokio::sync::mpsc::Receiver<Arc<Inbound>>) -> Arc<Inbound> {
    tokio::time::timeout(WAIT, rx.recv())
        .await
        .expect("a frame in time")
        .expect("the hub is up")
}

/// One Woven process: its state, connection and executor.
struct Woven {
    state: StateStore,
    conn_state: tokio::sync::watch::Receiver<ConnState>,
    sender: client::FrameSender,
    stop: CancellationToken,
    exec_task: JoinHandle<()>,
    conn_task: JoinHandle<client::ConnectionEnd>,
}

impl Woven {
    async fn start(dir: &Path, registry: HandlerRegistry) -> Self {
        let state = StateStore::open(&dir.join("state"), Principal::CurrentUser)
            .await
            .unwrap();
        let stop = CancellationToken::new();
        let connection = client::start(
            keystore(dir),
            fast(dir.join(client::STATUS_FILE_NAME)),
            stop.clone(),
        );
        let exec = Exec::start(
            state.clone(),
            registry,
            Arc::new(connection.sender.clone()) as Arc<dyn Link>,
            exec_config(),
            &stop,
        )
        .await
        .unwrap();
        let mut events = connection.events;
        let exec_stop = stop.clone();
        let exec_task = tokio::spawn(async move { exec.run(&mut events, &exec_stop).await });
        Self {
            state,
            conn_state: connection.state,
            sender: connection.sender.clone(),
            stop,
            exec_task,
            conn_task: connection.task,
        }
    }

    async fn add_server(&self, id: Uuid) {
        self.state
            .servers
            .upsert(&ServerRecord {
                server_id: id.to_string(),
                game_id: "minecraft".into(),
                install_dir: "/srv/test".into(),
                desired_state: "stopped".into(),
                actual_state: "stopped".into(),
                build_version: None,
                definition_json: "{}".into(),
                config_hash: String::new(),
                updated_at: 0,
            })
            .await
            .unwrap();
    }

    async fn wait_for(&mut self, state: impl Fn(&ConnState) -> bool) {
        tokio::time::timeout(WAIT, self.conn_state.wait_for(state))
            .await
            .unwrap()
            .unwrap();
    }

    async fn outbox_len(&self) -> i64 {
        self.state.outbox.count().await.unwrap()
    }

    async fn wait_outbox(&self, len: i64) {
        let deadline = tokio::time::Instant::now() + WAIT;
        while self.outbox_len().await != len {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the outbox never held {len} rows"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn acked(&self, id: &str) -> bool {
        self.state
            .journal
            .get(id)
            .await
            .unwrap()
            .is_some_and(|e| e.acked_at.is_some())
    }

    async fn stop(self) {
        self.stop.cancel();
        tokio::time::timeout(WAIT, self.exec_task)
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(WAIT, self.conn_task)
            .await
            .unwrap()
            .unwrap();
        self.state.close().await;
    }
}

fn finished(row: &CommandRow) -> bool {
    !states::OPEN.contains(&row.state.as_str())
}

fn is_connected(state: &ConnState) -> bool {
    matches!(state, ConnState::Connected { .. })
}

fn start(server: Uuid) -> CommandKind {
    CommandKind::ServerStart { server_id: server }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_queued_command_runs_through_the_registry_and_succeeds() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let (port, handle) = serve(&world).await;
        let dir = tempfile::tempdir().unwrap();
        let server = enroll(&world, port, &keystore(dir.path())).await;
        let mut progress = hub(&world).subscribe_inbound(InboundKind::Progress);

        let mut registry = HandlerRegistry::new();
        registry.register_fn("server_start", |ctx, _kind| async move {
            ctx.progress("starting", Some(50), "launching the process")
                .await?;
            Ok(None)
        });
        let mut woven = Woven::start(dir.path(), registry).await;
        let game = Uuid::new_v4();
        woven.add_server(game).await;
        woven.wait_for(is_connected).await;

        let row = enqueue(&world, &server.host_id, start(game)).await;
        let done = until(&world, &row.id, finished).await;
        assert_eq!(done.state, states::SUCCEEDED, "{done:?}");
        assert_eq!(done.attempt, 1);
        let seen = tokio::time::timeout(WAIT, progress.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(&seen.envelope.body, Body::Progress(p) if p.phase == "starting"));

        // A server this host does not manage fails with a stable code; nothing runs.
        let stray = enqueue(&world, &server.host_id, start(Uuid::new_v4())).await;
        let failed = until(&world, &stray.id, finished).await;
        assert_eq!(failed.state, states::FAILED);
        assert_eq!(failed.error_code.as_deref(), Some("unknown_server"));

        woven.stop().await;
        stop_server(&world, handle).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_result_produced_while_disconnected_arrives_once_after_the_reconnect() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let (port, handle) = serve(&world).await;
        let hub = hub(&world);
        let dir = tempfile::tempdir().unwrap();
        let server = enroll(&world, port, &keystore(dir.path())).await;

        let release = Arc::new(Notify::new());
        let mut registry = HandlerRegistry::new();
        {
            let release = Arc::clone(&release);
            registry.register_fn("server_start", move |ctx, _kind| {
                let release = Arc::clone(&release);
                async move {
                    tokio::select! {
                        () = release.notified() => Ok(None),
                        () = ctx.cancelled() => Err(CommandError::cancelled()),
                    }
                }
            });
        }
        let mut woven = Woven::start(dir.path(), registry).await;
        let game = Uuid::new_v4();
        woven.add_server(game).await;
        woven.wait_for(is_connected).await;

        let row = enqueue(&world, &server.host_id, start(game)).await;
        until(&world, &row.id, |r| r.state == states::ACKED).await;

        // The session drops and the server keeps refusing Woven (an update is required), so
        // the command finishes while Woven is offline and its result is kept.
        hub.set_config(HubConfig {
            min_woven_version: "999.0.0".into(),
            ..HubConfig::default()
        });
        hub.disconnect(&server.host_id, CloseReason::Disconnected);
        woven
            .wait_for(|s| matches!(s, ConnState::UpdateRequired { .. }))
            .await;
        release.notify_one();
        let deadline = tokio::time::Instant::now() + WAIT;
        while woven.outbox_len().await == 0 {
            assert!(tokio::time::Instant::now() < deadline, "no result queued");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            commands(&world).get(&row.id).await.unwrap().unwrap().state,
            states::ACKED
        );

        // Admitted again: the result is delivered, exactly once, and leaves the outbox.
        let (delivered, counter) = count_results(&hub, &row.id);
        hub.set_config(HubConfig::default());
        woven.sender.reconnect();
        let done = until(&world, &row.id, finished).await;
        assert_eq!(done.state, states::SUCCEEDED, "{done:?}");
        woven.wait_outbox(0).await;
        tokio::time::sleep(QUIET).await;
        assert_eq!(delivered.load(Ordering::SeqCst), 1);
        counter.abort();

        woven.stop().await;
        stop_server(&world, handle).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_command_interrupted_by_a_woven_restart_is_retried_and_runs() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let (port, handle) = serve(&world).await;
        let dir = tempfile::tempdir().unwrap();
        let server = enroll(&world, port, &keystore(dir.path())).await;

        let mut registry = HandlerRegistry::new();
        registry.register_fn("server_start", |ctx, _kind| async move {
            ctx.cancelled().await;
            Err(CommandError::cancelled())
        });
        let mut woven = Woven::start(dir.path(), registry).await;
        let game = Uuid::new_v4();
        woven.add_server(game).await;
        woven.wait_for(is_connected).await;
        let row = enqueue(&world, &server.host_id, start(game)).await;
        until(&world, &row.id, |r| r.state == states::ACKED).await;
        woven.stop().await;

        // The next run reports the command as woven_restarted; the server requeues it under
        // the same id and this run executes it.
        let runs = Arc::new(AtomicU32::new(0));
        let mut registry = HandlerRegistry::new();
        {
            let runs = Arc::clone(&runs);
            registry.register_fn("server_start", move |_ctx, _kind| {
                runs.fetch_add(1, Ordering::SeqCst);
                async { Ok(None) }
            });
        }
        let woven = Woven::start(dir.path(), registry).await;
        let done = until(&world, &row.id, finished).await;
        assert_eq!(done.state, states::SUCCEEDED, "{done:?}");
        assert_eq!(done.attempt, 2);
        assert_eq!(runs.load(Ordering::SeqCst), 1);

        woven.stop().await;
        stop_server(&world, handle).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_result_leaves_the_outbox_only_after_the_server_receipts_it() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let (port, handle) = serve(&world).await;
        let hub = hub(&world);
        let dir = tempfile::tempdir().unwrap();
        let server = enroll(&world, port, &keystore(dir.path())).await;
        // A second handler of results that holds each frame until the test lets go: the
        // server stores the result at once, but receipts it only once every handler is done.
        let mut held = hub.subscribe_inbound(InboundKind::Result);

        let mut registry = HandlerRegistry::new();
        registry.register_fn("server_start", |_ctx, _kind| async { Ok(None) });
        let mut woven = Woven::start(dir.path(), registry).await;
        let game = Uuid::new_v4();
        woven.add_server(game).await;
        woven.wait_for(is_connected).await;

        let row = enqueue(&world, &server.host_id, start(game)).await;
        let frame = next_frame(&mut held).await;
        assert_eq!(result_of(&frame), Some(row.id.clone()));
        let done = until(&world, &row.id, finished).await;
        assert_eq!(done.state, states::SUCCEEDED, "{done:?}");
        tokio::time::sleep(QUIET).await;
        assert_eq!(woven.outbox_len().await, 1, "deleted before the receipt");
        assert!(!woven.acked(&row.id).await);

        drop(frame);
        woven.wait_outbox(0).await;
        assert!(woven.acked(&row.id).await);

        woven.stop().await;
        stop_server(&world, handle).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_result_whose_session_drops_before_the_receipt_is_resent_and_recorded_once() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let (port, handle) = serve(&world).await;
        let hub = hub(&world);
        let dir = tempfile::tempdir().unwrap();
        let server = enroll(&world, port, &keystore(dir.path())).await;
        let mut held = hub.subscribe_inbound(InboundKind::Result);
        let mut finished_rx = commands(&world).subscribe_finished();

        let mut registry = HandlerRegistry::new();
        registry.register_fn("server_start", |_ctx, _kind| async { Ok(None) });
        let mut woven = Woven::start(dir.path(), registry).await;
        let game = Uuid::new_v4();
        woven.add_server(game).await;
        woven.wait_for(is_connected).await;

        let row = enqueue(&world, &server.host_id, start(game)).await;
        let first = next_frame(&mut held).await;
        until(&world, &row.id, finished).await;

        // The session ends while the receipt is still held: Woven sends the result again on
        // its next session, where the server ignores the repeat and receipts it.
        hub.disconnect(&server.host_id, CloseReason::Disconnected);
        let again = next_frame(&mut held).await;
        assert_eq!(result_of(&again), Some(row.id.clone()));
        assert_ne!(again.session_id, first.session_id);
        drop(first);
        drop(again);
        woven.wait_outbox(0).await;
        assert!(woven.acked(&row.id).await);

        let done = commands(&world).get(&row.id).await.unwrap().unwrap();
        assert_eq!(done.state, states::SUCCEEDED, "{done:?}");
        let mut recorded = 0;
        while let Ok(finished) = finished_rx.try_recv() {
            if finished.command_id == row.id {
                recorded += 1;
            }
        }
        assert_eq!(recorded, 1, "the repeated result was recorded again");

        woven.stop().await;
        stop_server(&world, handle).await;
    })
    .await;
}
