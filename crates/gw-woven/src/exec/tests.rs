#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::manual_assert,
    clippy::assert_is_empty
)]

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use gw_protocol::command::{Command, CommandKind, Sensitive};
use gw_protocol::envelope::{Body, Envelope, Welcome};
use gw_protocol::event::{Busy, BusyReason, CommandResult, Outcome};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::*;
use crate::conn::client::{Delivery, SendError, SessionEvent, SessionInfo};
use crate::keystore::Principal;
use crate::state::{JournalStatus, ServerRecord, StateStore};

const WAIT: Duration = Duration::from_secs(10);

/// Records frames instead of writing them; "connected" while it has a session.
#[derive(Default)]
struct FakeLink {
    session: Mutex<Option<u64>>,
    sent: Mutex<Vec<Body>>,
    running: Mutex<Vec<Uuid>>,
}

impl Link for FakeLink {
    fn send(
        &self,
        body: Body,
        _correlation_id: Option<Uuid>,
    ) -> BoxFuture<'_, Result<Delivery, SendError>> {
        let session = *self.session.lock().unwrap();
        let answer = match session {
            Some(session) => {
                self.sent.lock().unwrap().push(body);
                Ok(Delivery {
                    session,
                    frame_id: Uuid::new_v4(),
                })
            }
            None => Err(SendError::NotConnected),
        };
        Box::pin(std::future::ready(answer))
    }

    fn set_running(&self, ids: Vec<Uuid>) {
        *self.running.lock().unwrap() = ids;
    }
}

impl FakeLink {
    fn results(&self, id: Uuid) -> Vec<CommandResult> {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .filter_map(|b| match b {
                Body::Result(r) if r.command_id == id => Some(r.clone()),
                _ => None,
            })
            .collect()
    }

    fn all_results(&self) -> Vec<Uuid> {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .filter_map(|b| match b {
                Body::Result(r) => Some(r.command_id),
                _ => None,
            })
            .collect()
    }

    fn acks(&self, id: Uuid) -> usize {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .filter(|b| matches!(b, Body::Ack(a) if a.command_id == id))
            .count()
    }

    fn running(&self) -> Vec<Uuid> {
        self.running.lock().unwrap().clone()
    }
}

fn fast() -> ExecConfig {
    ExecConfig {
        max_parallel_commands: 4,
        cancel_grace: Duration::from_millis(200),
        watchdog_tick: Duration::from_millis(20),
        confirm_after: Duration::from_millis(400),
        busy_backoff_base: Duration::from_millis(100),
        busy_backoff_cap: Duration::from_millis(400),
        batch: 4,
    }
}

struct Rig {
    dir: tempfile::TempDir,
    state: StateStore,
    link: Arc<FakeLink>,
    exec: Exec,
    session: u64,
}

impl Rig {
    async fn new(registry: HandlerRegistry) -> Self {
        let dir = tempfile::tempdir().unwrap();
        Self::open(dir, registry).await
    }

    async fn open(dir: tempfile::TempDir, registry: HandlerRegistry) -> Self {
        let state = StateStore::open(dir.path(), Principal::CurrentUser)
            .await
            .unwrap();
        let link = Arc::new(FakeLink::default());
        let exec = Exec::start(
            state.clone(),
            registry,
            Arc::clone(&link) as Arc<dyn Link>,
            fast(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        Self {
            dir,
            state,
            link,
            exec,
            session: 0,
        }
    }

    /// Stop this Woven, keeping the state directory, as a process restart would.
    async fn restart(self, registry: HandlerRegistry) -> Self {
        self.exec.shutdown().await;
        self.state.close().await;
        Self::open(self.dir, registry).await
    }

    async fn connect(&mut self, restored: bool) {
        self.session += 1;
        *self.link.session.lock().unwrap() = Some(self.session);
        self.exec
            .on_event(SessionEvent::Connected(SessionInfo {
                session: self.session,
                welcome: Welcome {
                    protocol: 1,
                    server_version: "0.1.0".into(),
                    heartbeat_secs: 15,
                    host_id: Uuid::nil(),
                    db_restored_since_last_session: restored,
                },
            }))
            .await;
    }

    async fn disconnect(&self) {
        *self.link.session.lock().unwrap() = None;
        self.exec
            .on_event(SessionEvent::Disconnected {
                session: self.session,
                reason: "test".into(),
            })
            .await;
    }

    async fn busy(&self, retry_after_secs: u32) {
        self.frame(Body::Busy(Busy {
            reason: BusyReason::Maintenance,
            retry_after_secs,
        }))
        .await;
    }

    async fn frame(&self, body: Body) {
        self.exec
            .on_event(SessionEvent::Frame {
                session: self.session,
                envelope: Box::new(Envelope {
                    v: 1,
                    id: Uuid::new_v4(),
                    correlation_id: None,
                    seq: 2,
                    sent_at: 0,
                    body,
                }),
            })
            .await;
    }

    async fn send(&self, command: &Command) {
        self.frame(Body::Command(command.clone())).await;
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

    /// The single result of `id` once delivered.
    async fn result(&self, id: Uuid) -> CommandResult {
        let link = Arc::clone(&self.link);
        until(|| !link.results(id).is_empty()).await;
        let results = self.link.results(id);
        assert_eq!(results.len(), 1, "{results:?}");
        results[0].clone()
    }

    async fn journal_status(&self, id: Uuid) -> Option<JournalStatus> {
        self.state
            .journal
            .get(&id.to_string())
            .await
            .unwrap()
            .map(|e| e.status)
    }

    async fn outbox_len(&self) -> i64 {
        self.state.outbox.count().await.unwrap()
    }

    async fn stop(self) {
        self.exec.shutdown().await;
        self.state.close().await;
    }
}

async fn until(done: impl Fn() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < deadline, "condition not reached in time");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn until_async<F, Fut>(done: F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = bool>,
{
    let deadline = Instant::now() + WAIT;
    while !done().await {
        assert!(Instant::now() < deadline, "condition not reached in time");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn command(kind: CommandKind) -> Command {
    Command {
        command_id: Uuid::new_v4(),
        lease_secs: 60,
        attempt: 1,
        kind,
    }
}

fn start(server: Uuid) -> CommandKind {
    CommandKind::ServerStart { server_id: server }
}

fn stop(server: Uuid) -> CommandKind {
    CommandKind::ServerStop {
        server_id: server,
        graceful_timeout_secs: 5,
    }
}

fn failed_code(result: &CommandResult) -> &str {
    match &result.outcome {
        Outcome::Failed { code, .. } => code,
        other => panic!("not failed: {other:?}"),
    }
}

/// A handler that succeeds at once and counts its runs.
fn counting(registry: &mut HandlerRegistry, kind: &'static str) -> Arc<AtomicU32> {
    let runs = Arc::new(AtomicU32::new(0));
    let counter = Arc::clone(&runs);
    registry.register_fn(kind, move |_ctx, _kind| {
        counter.fetch_add(1, Ordering::SeqCst);
        async { Ok(None) }
    });
    runs
}

/// A handler that waits until cancelled, then returns `cancelled`.
fn waiting(registry: &mut HandlerRegistry, kind: &'static str) {
    registry.register_fn(kind, |ctx, _kind| async move {
        ctx.cancelled().await;
        Err(CommandError::cancelled())
    });
}

#[tokio::test(flavor = "multi_thread")]
async fn a_panicking_handler_yields_a_failed_result() {
    let mut registry = HandlerRegistry::new();
    registry.register_fn("server_start", |_ctx, _kind| async {
        if Uuid::new_v4() != Uuid::nil() {
            panic!("handler bug");
        }
        Ok(None)
    });
    let mut rig = Rig::new(registry).await;
    rig.connect(false).await;
    let server = Uuid::new_v4();
    rig.add_server(server).await;
    let cmd = command(start(server));
    rig.send(&cmd).await;

    let result = rig.result(cmd.command_id).await;
    assert_eq!(failed_code(&result), codes::WOVEN_TASK_CRASHED);
    assert_eq!(
        rig.journal_status(cmd.command_id).await,
        Some(JournalStatus::Failed)
    );
    assert_eq!(rig.link.acks(cmd.command_id), 1);
    until(|| rig.link.running().is_empty()).await;
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn commands_for_one_server_run_serially_and_different_servers_in_parallel() {
    type Spans = Arc<Mutex<Vec<(Uuid, Uuid, Instant, Instant)>>>;
    let spans: Spans = Arc::default();
    let mut registry = HandlerRegistry::new();
    for kind in ["server_start", "server_stop"] {
        let spans = Arc::clone(&spans);
        registry.register_fn(kind, move |ctx, kind| {
            let spans = Arc::clone(&spans);
            async move {
                let began = Instant::now();
                tokio::time::sleep(Duration::from_millis(400)).await;
                spans.lock().unwrap().push((
                    kind.server_id().unwrap(),
                    ctx.command_id(),
                    began,
                    Instant::now(),
                ));
                Ok(None)
            }
        });
    }
    let mut rig = Rig::new(registry).await;
    rig.connect(false).await;
    let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
    rig.add_server(a).await;
    rig.add_server(b).await;
    let first = command(start(a));
    let second = command(stop(a));
    let other = command(start(b));
    for cmd in [&first, &other, &second] {
        rig.send(cmd).await;
    }
    // While they wait or run, all three are listed in the heartbeat.
    let mut listed = rig.link.running();
    listed.sort_unstable();
    let mut expected = vec![first.command_id, second.command_id, other.command_id];
    expected.sort_unstable();
    assert_eq!(listed, expected);
    for cmd in [&first, &second, &other] {
        assert_eq!(rig.result(cmd.command_id).await.outcome, Outcome::Succeeded);
    }

    let spans = spans.lock().unwrap().clone();
    let span = |id: Uuid| *spans.iter().find(|s| s.1 == id).unwrap();
    let (_, _, first_start, first_end) = span(first.command_id);
    let (_, _, second_start, _) = span(second.command_id);
    let (_, _, other_start, other_end) = span(other.command_id);
    assert!(
        second_start >= first_end,
        "commands for one server overlapped"
    );
    assert!(
        other_start < first_end && first_start < other_end,
        "commands for different servers did not overlap"
    );
    until(|| rig.link.running().is_empty()).await;
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_duplicate_command_id_is_not_executed_twice() {
    let mut registry = HandlerRegistry::new();
    let runs = Arc::new(AtomicU32::new(0));
    let release = Arc::new(tokio::sync::Notify::new());
    {
        let (runs, release) = (Arc::clone(&runs), Arc::clone(&release));
        registry.register_fn("server_start", move |_ctx, _kind| {
            runs.fetch_add(1, Ordering::SeqCst);
            let release = Arc::clone(&release);
            async move {
                release.notified().await;
                Ok(None)
            }
        });
    }
    let mut rig = Rig::new(registry).await;
    rig.connect(false).await;
    let server = Uuid::new_v4();
    rig.add_server(server).await;
    let cmd = command(start(server));
    rig.send(&cmd).await;
    until(|| runs.load(Ordering::SeqCst) == 1).await;

    // Redelivered while running: acknowledged again, not run again.
    let again = Command {
        attempt: 2,
        ..cmd.clone()
    };
    rig.send(&again).await;
    until(|| rig.link.acks(cmd.command_id) == 2).await;
    release.notify_one();
    assert_eq!(rig.result(cmd.command_id).await.outcome, Outcome::Succeeded);

    // Redelivered after it finished: the stored result goes out again, nothing runs.
    let third = Command {
        attempt: 3,
        ..cmd.clone()
    };
    rig.send(&third).await;
    let link = Arc::clone(&rig.link);
    until(|| link.results(cmd.command_id).len() == 2).await;
    let results = rig.link.results(cmd.command_id);
    assert_eq!(results[0], results[1]);
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert_eq!(rig.link.acks(cmd.command_id), 2);
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn results_queued_while_offline_are_delivered_in_order_after_reconnect() {
    let mut registry = HandlerRegistry::new();
    let runs = counting(&mut registry, "server_start");
    let rig = Rig::new(registry).await;
    let mut rig = rig;
    let server = Uuid::new_v4();
    rig.add_server(server).await;
    // Commands arrive on a session that then drops before their results are sent.
    rig.connect(false).await;
    rig.disconnect().await;
    let commands: Vec<Command> = (0..5).map(|_| command(start(server))).collect();
    for cmd in &commands {
        rig.send(cmd).await;
    }
    until(|| runs.load(Ordering::SeqCst) == 5).await;
    let state = rig.state.clone();
    until_async(|| {
        let state = state.clone();
        async move { state.outbox.count().await.unwrap() == 5 }
    })
    .await;
    assert!(rig.link.all_results().is_empty());

    rig.connect(false).await;
    let link = Arc::clone(&rig.link);
    until(|| link.all_results().len() == 5).await;
    let order: Vec<Uuid> = commands.iter().map(|c| c.command_id).collect();
    assert_eq!(rig.link.all_results(), order);
    // Rows are removed once the session stayed up past the confirmation window, and the
    // journal records the delivery.
    until_async(|| async { rig.outbox_len().await == 0 }).await;
    for cmd in &commands {
        let entry = rig
            .state
            .journal
            .get(&cmd.command_id.to_string())
            .await
            .unwrap()
            .unwrap();
        assert!(entry.acked_at.is_some());
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(rig.link.all_results().len(), 5, "delivered more than once");
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn busy_holds_rows_retries_with_backoff_and_deletes_only_after_receipt() {
    let mut registry = HandlerRegistry::new();
    counting(&mut registry, "server_start");
    let mut rig = Rig::new(registry).await;
    let server = Uuid::new_v4();
    rig.add_server(server).await;
    rig.connect(false).await;
    let cmd = command(start(server));
    rig.send(&cmd).await;
    let link = Arc::clone(&rig.link);
    until(|| link.results(cmd.command_id).len() == 1).await;

    // The server answers busy before the row was confirmed: it stays and is held.
    rig.busy(0).await;
    let held_at = Instant::now();
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(rig.outbox_len().await, 1);
    assert_eq!(
        link.results(cmd.command_id).len(),
        1,
        "sent during the hold"
    );
    until(|| link.results(cmd.command_id).len() == 2).await;
    let first_gap = held_at.elapsed();
    assert!(first_gap >= Duration::from_millis(100), "{first_gap:?}");

    // Busy again: the wait doubles.
    rig.busy(0).await;
    let held_at = Instant::now();
    assert_eq!(rig.outbox_len().await, 1);
    until(|| link.results(cmd.command_id).len() == 3).await;
    let second_gap = held_at.elapsed();
    assert!(second_gap >= Duration::from_millis(200), "{second_gap:?}");

    // With no further busy, the row is deleted after the confirmation window.
    until_async(|| async { rig.outbox_len().await == 0 }).await;
    let entry = rig
        .state
        .journal
        .get(&cmd.command_id.to_string())
        .await
        .unwrap()
        .unwrap();
    assert!(entry.acked_at.is_some());
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn after_a_server_database_restore_journal_results_are_replayed() {
    let mut registry = HandlerRegistry::new();
    counting(&mut registry, "server_start");
    let mut rig = Rig::new(registry).await;
    let server = Uuid::new_v4();
    rig.add_server(server).await;
    rig.connect(false).await;
    let cmd = command(start(server));
    rig.send(&cmd).await;
    rig.result(cmd.command_id).await;
    until_async(|| async { rig.outbox_len().await == 0 }).await;

    // A plain reconnect sends nothing again.
    rig.disconnect().await;
    rig.connect(false).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(rig.link.results(cmd.command_id).len(), 1);

    // A reconnect to a restored server database replays the result once.
    rig.disconnect().await;
    rig.connect(true).await;
    let link = Arc::clone(&rig.link);
    until(|| link.results(cmd.command_id).len() == 2).await;
    until_async(|| async { rig.outbox_len().await == 0 }).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(rig.link.results(cmd.command_id).len(), 2);
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_reports_running_commands_but_never_a_woven_update() {
    let mut registry = HandlerRegistry::new();
    waiting(&mut registry, "server_start");
    waiting(&mut registry, "woven_update");
    let mut rig = Rig::new(registry).await;
    let server = Uuid::new_v4();
    rig.add_server(server).await;
    rig.connect(false).await;
    let running = command(start(server));
    let update = command(CommandKind::WovenUpdate {
        manifest: "signed manifest".into(),
        artifact_url: "https://example.invalid/gw-woven".into(),
    });
    rig.send(&running).await;
    rig.send(&update).await;
    until_async(|| async {
        rig.journal_status(running.command_id).await == Some(JournalStatus::Running)
            && rig.journal_status(update.command_id).await == Some(JournalStatus::Running)
    })
    .await;

    let mut registry = HandlerRegistry::new();
    let runs = counting(&mut registry, "server_start");
    let mut rig = rig.restart(registry).await;
    rig.connect(false).await;
    let result = rig.result(running.command_id).await;
    assert_eq!(failed_code(&result), codes::WOVEN_RESTARTED);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(rig.link.results(update.command_id).is_empty());
    assert_eq!(
        rig.journal_status(update.command_id).await,
        Some(JournalStatus::Running)
    );

    // The server retries the interrupted command under the same id; it runs this time.
    let retry = Command {
        attempt: 2,
        ..running.clone()
    };
    rig.send(&retry).await;
    let link = Arc::clone(&rig.link);
    until(|| link.results(running.command_id).len() == 2).await;
    assert_eq!(
        rig.link.results(running.command_id)[1].outcome,
        Outcome::Succeeded
    );
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stale_restart_result_is_not_sent_after_the_command_ran_again() {
    let mut registry = HandlerRegistry::new();
    waiting(&mut registry, "server_start");
    let mut rig = Rig::new(registry).await;
    let server = Uuid::new_v4();
    rig.add_server(server).await;
    rig.connect(false).await;
    let cmd = command(start(server));
    rig.send(&cmd).await;
    until_async(|| async {
        rig.journal_status(cmd.command_id).await == Some(JournalStatus::Running)
    })
    .await;

    // Restarted while offline: the woven_restarted result waits in the outbox when the retry
    // arrives, and only the new outcome is delivered.
    let mut registry = HandlerRegistry::new();
    counting(&mut registry, "server_start");
    let mut rig = rig.restart(registry).await;
    assert_eq!(rig.outbox_len().await, 1);
    rig.send(&Command {
        attempt: 2,
        ..cmd.clone()
    })
    .await;
    until_async(|| async {
        rig.journal_status(cmd.command_id).await == Some(JournalStatus::Succeeded)
    })
    .await;
    rig.connect(false).await;
    until_async(|| async { rig.outbox_len().await == 0 }).await;
    let results = rig.link.results(cmd.command_id);
    assert_eq!(results.len(), 1, "{results:?}");
    assert_eq!(results[0].outcome, Outcome::Succeeded);
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unknown_servers_and_unsupported_kinds_fail_with_stable_codes() {
    let mut registry = HandlerRegistry::new();
    let runs = counting(&mut registry, "server_start");
    let installs = counting(&mut registry, "server_install");
    let mut rig = Rig::new(registry).await;
    rig.connect(false).await;

    let unknown = command(start(Uuid::new_v4()));
    rig.send(&unknown).await;
    assert_eq!(
        failed_code(&rig.result(unknown.command_id).await),
        codes::UNKNOWN_SERVER
    );
    assert_eq!(runs.load(Ordering::SeqCst), 0);

    // Install is the one kind allowed for a server Woven does not know yet.
    let install = command(CommandKind::ServerInstall {
        server_id: Uuid::new_v4(),
        game_id: "minecraft".into(),
        branch: None,
    });
    rig.send(&install).await;
    assert_eq!(
        rig.result(install.command_id).await.outcome,
        Outcome::Succeeded
    );
    assert_eq!(installs.load(Ordering::SeqCst), 1);

    let unsupported = command(CommandKind::InventoryRefresh);
    rig.send(&unsupported).await;
    assert_eq!(
        failed_code(&rig.result(unsupported.command_id).await),
        codes::UNSUPPORTED_COMMAND
    );
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_answers_the_target_then_itself() {
    let mut registry = HandlerRegistry::new();
    waiting(&mut registry, "server_start");
    // A handler that ignores cancellation is aborted after the grace.
    registry.register_fn("server_update", |_ctx, _kind| async {
        tokio::time::sleep(Duration::from_secs(3600)).await;
        Ok(None)
    });
    let mut rig = Rig::new(registry).await;
    rig.connect(false).await;
    let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
    rig.add_server(a).await;
    rig.add_server(b).await;

    for target in [
        command(start(a)),
        command(CommandKind::ServerUpdate {
            server_id: b,
            branch: None,
            validate: false,
        }),
    ] {
        rig.send(&target).await;
        until_async(|| async {
            rig.journal_status(target.command_id).await == Some(JournalStatus::Running)
        })
        .await;
        let cancel = command(CommandKind::Cancel {
            command_id: target.command_id,
        });
        rig.send(&cancel).await;
        assert_eq!(
            rig.result(cancel.command_id).await.outcome,
            Outcome::Succeeded
        );
        assert_eq!(
            rig.result(target.command_id).await.outcome,
            Outcome::Cancelled
        );
        let order = rig.link.all_results();
        let at = |id| order.iter().position(|x| *x == id).unwrap();
        assert!(at(target.command_id) < at(cancel.command_id));
        assert_eq!(
            rig.journal_status(target.command_id).await,
            Some(JournalStatus::Cancelled)
        );
    }

    // Cancelling a finished or unknown command is ignored and still answered.
    let stray = command(CommandKind::Cancel {
        command_id: Uuid::new_v4(),
    });
    rig.send(&stray).await;
    assert_eq!(
        rig.result(stray.command_id).await.outcome,
        Outcome::Succeeded
    );
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_watchdog_fails_a_command_without_progress_past_its_lease() {
    let mut registry = HandlerRegistry::new();
    registry.register_fn("server_start", |_ctx, _kind| async {
        tokio::time::sleep(Duration::from_secs(3600)).await;
        Ok(None)
    });
    registry.register_fn("server_stop", |ctx, _kind| async move {
        for _ in 0..6 {
            tokio::time::sleep(Duration::from_millis(300)).await;
            ctx.progress("stopping", None, "waiting for the process")
                .await?;
        }
        Ok(None)
    });
    let mut rig = Rig::new(registry).await;
    rig.connect(false).await;
    let server = Uuid::new_v4();
    let other = Uuid::new_v4();
    rig.add_server(server).await;
    rig.add_server(other).await;
    let stuck = Command {
        lease_secs: 1,
        ..command(start(server))
    };
    let alive = Command {
        lease_secs: 1,
        ..command(stop(other))
    };
    rig.send(&stuck).await;
    rig.send(&alive).await;
    let result = rig.result(stuck.command_id).await;
    assert_eq!(failed_code(&result), codes::COMMAND_STALLED);
    // Progress keeps a command alive past its lease.
    assert_eq!(
        rig.result(alive.command_id).await.outcome,
        Outcome::Succeeded
    );
    let progress = rig
        .link
        .sent
        .lock()
        .unwrap()
        .iter()
        .filter(|b| matches!(b, Body::Progress(p) if p.command_id == alive.command_id))
        .count();
    assert!(progress >= 1);
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn steam_guard_codes_reach_the_running_install() {
    let mut registry = HandlerRegistry::new();
    registry.register_fn("server_install", |ctx, _kind| async move {
        match ctx.steam_guard_code().await {
            Some(code) if code.expose() == "zz11q" => Ok(None),
            _ => Err(CommandError::new("steam_guard_failed", "no code")),
        }
    });
    let mut rig = Rig::new(registry).await;
    rig.connect(false).await;
    let install = command(CommandKind::ServerInstall {
        server_id: Uuid::new_v4(),
        game_id: "valheim".into(),
        branch: None,
    });
    rig.send(&install).await;
    until_async(|| async {
        rig.journal_status(install.command_id).await == Some(JournalStatus::Running)
    })
    .await;
    let code = command(CommandKind::SteamGuardCode {
        command_id: install.command_id,
        code: Sensitive::new("zz11q".into()),
    });
    rig.send(&code).await;
    assert_eq!(
        rig.result(code.command_id).await.outcome,
        Outcome::Succeeded
    );
    assert_eq!(
        rig.result(install.command_id).await.outcome,
        Outcome::Succeeded
    );

    let late = command(CommandKind::SteamGuardCode {
        command_id: install.command_id,
        code: Sensitive::new("zz11q".into()),
    });
    rig.send(&late).await;
    assert_eq!(
        failed_code(&rig.result(late.command_id).await),
        codes::TARGET_NOT_RUNNING
    );
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_oversized_result_is_replaced_by_a_failure() {
    let mut registry = HandlerRegistry::new();
    registry.register_fn("server_start", |_ctx, _kind| async {
        Err(CommandError::new("bad\ncode", "x".repeat(10_000)))
    });
    registry.register_fn("server_stop", |_ctx, _kind| async {
        Ok(Some(Data::FileContent {
            data_base64: "A".repeat(2 * 1024 * 1024),
            eof: true,
        }))
    });
    let mut rig = Rig::new(registry).await;
    rig.connect(false).await;
    let server = Uuid::new_v4();
    rig.add_server(server).await;
    let bad_error = command(start(server));
    let bad_data = command(stop(server));
    rig.send(&bad_error).await;
    rig.send(&bad_data).await;
    let result = rig.result(bad_error.command_id).await;
    assert_eq!(failed_code(&result), "handler_error");
    assert_eq!(
        failed_code(&rig.result(bad_data.command_id).await),
        codes::INVALID_RESULT
    );
    rig.stop().await;
}
