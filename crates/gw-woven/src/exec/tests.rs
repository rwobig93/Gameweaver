#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::manual_assert,
    clippy::assert_is_empty
)]

use std::collections::HashSet;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use gw_protocol::command::{Command, CommandKind, Sensitive};
use gw_protocol::envelope::{Body, Envelope, Welcome};
use gw_protocol::event::{Busy, BusyReason, CommandResult, Outcome, Receipt};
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
    /// Frames from the outbox: session, frame id and body.
    outbox_frames: Mutex<Vec<(u64, Uuid, Body)>>,
    receipted: Mutex<HashSet<Uuid>>,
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
                let frame_id = Uuid::new_v4();
                if matches!(body, Body::Result(_) | Body::Progress(_) | Body::Event(_)) {
                    self.outbox_frames
                        .lock()
                        .unwrap()
                        .push((session, frame_id, body.clone()));
                }
                self.sent.lock().unwrap().push(body);
                Ok(Delivery { session, frame_id })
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

    /// Frame ids that carried the result of `id`, oldest first.
    fn result_frames(&self, id: Uuid) -> Vec<Uuid> {
        self.outbox_frames
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, _, b)| matches!(b, Body::Result(r) if r.command_id == id))
            .map(|(_, frame, _)| *frame)
            .collect()
    }

    /// Outbox frames sent on `session` that no receipt named yet; they count as receipted
    /// from now on.
    fn take_unreceipted(&self, session: u64) -> Vec<Uuid> {
        let mut receipted = self.receipted.lock().unwrap();
        self.outbox_frames
            .lock()
            .unwrap()
            .iter()
            .filter(|(s, frame, _)| *s == session && !receipted.contains(frame))
            .map(|(_, frame, _)| *frame)
            .collect::<Vec<_>>()
            .into_iter()
            .inspect(|frame| {
                receipted.insert(*frame);
            })
            .collect()
    }
}

fn fast() -> ExecConfig {
    ExecConfig {
        max_parallel_commands: 4,
        cancel_grace: Duration::from_millis(200),
        watchdog_tick: Duration::from_millis(20),
        // Longer than every test waits, so only receipts delete rows unless a test shortens it.
        resend_after: Duration::from_secs(30),
        max_in_flight: 256,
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
        Self::with_config(registry, fast()).await
    }

    async fn with_config(registry: HandlerRegistry, config: ExecConfig) -> Self {
        let dir = tempfile::tempdir().unwrap();
        Self::open_with(dir, registry, config).await
    }

    async fn open(dir: tempfile::TempDir, registry: HandlerRegistry) -> Self {
        Self::open_with(dir, registry, fast()).await
    }

    async fn open_with(
        dir: tempfile::TempDir,
        registry: HandlerRegistry,
        config: ExecConfig,
    ) -> Self {
        let state = StateStore::open(dir.path(), Principal::CurrentUser)
            .await
            .unwrap();
        Self::on_state(dir, state, registry, config).await
    }

    /// A rig over a state store the test opened itself, so handlers can share it.
    async fn on_state(
        dir: tempfile::TempDir,
        state: StateStore,
        registry: HandlerRegistry,
        config: ExecConfig,
    ) -> Self {
        let link = Arc::new(FakeLink::default());
        let exec = Exec::start(
            state.clone(),
            registry,
            Arc::clone(&link) as Arc<dyn Link>,
            config,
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
        self.frame_on(self.session, body).await;
    }

    async fn frame_on(&self, session: u64, body: Body) {
        self.exec
            .on_event(SessionEvent::Frame {
                session,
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

    /// Receipt `ids` on the current session.
    async fn receipt(&self, ids: Vec<Uuid>) {
        self.frame(Body::Receipt(Receipt { ids })).await;
    }

    /// Receipt every outbox frame sent on the current session so far, as a server that
    /// stored them would.
    async fn receipt_all(&self) {
        let ids = self.link.take_unreceipted(self.session);
        if !ids.is_empty() {
            self.receipt(ids).await;
        }
    }

    /// Receipt what was sent until the outbox is empty.
    async fn drain(&self) {
        until_async(|| async {
            self.receipt_all().await;
            self.outbox_len().await == 0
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
    CommandKind::ServerStart {
        server_id: server,
        profile: None,
        first_start: false,
    }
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

/// A handler that waits until canceled, then returns `canceled`.
fn waiting(registry: &mut HandlerRegistry, kind: &'static str) {
    registry.register_fn(kind, |ctx, _kind| async move {
        ctx.canceled().await;
        Err(CommandError::canceled())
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
    /// Handler events in the order they happened: (command, began or ended).
    type Events = Arc<Mutex<Vec<(Uuid, bool)>>>;
    type Gates = Arc<Mutex<std::collections::HashMap<Uuid, Arc<tokio::sync::Notify>>>>;
    fn gate(gates: &Gates, id: Uuid) -> Arc<tokio::sync::Notify> {
        Arc::clone(gates.lock().unwrap().entry(id).or_default())
    }
    let events: Events = Arc::default();
    let gates: Gates = Arc::default();
    let mut registry = HandlerRegistry::new();
    for kind in ["server_start", "server_stop"] {
        let (events, gates) = (Arc::clone(&events), Arc::clone(&gates));
        registry.register_fn(kind, move |ctx, _kind| {
            let (events, gates) = (Arc::clone(&events), Arc::clone(&gates));
            async move {
                let id = ctx.command_id();
                events.lock().unwrap().push((id, true));
                // Each command runs until the test releases it.
                gate(&gates, id).notified().await;
                events.lock().unwrap().push((id, false));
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

    let began = |id: Uuid| events.lock().unwrap().contains(&(id, true));
    // Both servers' first commands run at the same time: neither is released yet.
    until(|| began(first.command_id) && began(other.command_id)).await;
    gate(&gates, other.command_id).notify_one();
    assert_eq!(
        rig.result(other.command_id).await.outcome,
        Outcome::Succeeded
    );
    // The second command for server a waits for the first, which is still held.
    assert!(
        !began(second.command_id),
        "a second command for one server started before the first ended"
    );
    gate(&gates, first.command_id).notify_one();
    until(|| began(second.command_id)).await;
    gate(&gates, second.command_id).notify_one();
    for cmd in [&first, &second] {
        assert_eq!(rig.result(cmd.command_id).await.outcome, Outcome::Succeeded);
    }

    let log = events.lock().unwrap().clone();
    let at = |id: Uuid, began: bool| log.iter().position(|e| *e == (id, began)).unwrap();
    assert!(at(first.command_id, false) < at(second.command_id, true));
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
    // Rows are removed once the server receipted them, and the journal records the delivery.
    rig.drain().await;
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

    // The server answers busy before the row was receipted: it stays and is held.
    rig.busy(0).await;
    let held_at = Instant::now();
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

    // With no further busy, the row stays until the server receipts it.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(rig.outbox_len().await, 1);
    rig.drain().await;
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
    rig.drain().await;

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
    rig.drain().await;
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
        signature: String::new(),
        artifact_key: String::new(),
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
    rig.drain().await;
    let results = rig.link.results(cmd.command_id);
    assert_eq!(results.len(), 1, "{results:?}");
    assert_eq!(results[0].outcome, Outcome::Succeeded);
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn console_input_names_a_server_never_a_step_channel() {
    use crate::state::{RuntimeKind, RuntimeRecord, StepRef};

    let mut registry = HandlerRegistry::new();
    let runs = counting(&mut registry, "console_input");
    let mut rig = Rig::new(registry).await;
    rig.connect(false).await;
    let server = Uuid::new_v4();
    rig.add_server(server).await;
    // A recorded step of a managed server: its channel is the shim's local identity only.
    let channel = gw_protocol::launch::step_channel(server, "db");
    let mut record = RuntimeRecord::new(
        server.to_string(),
        Uuid::new_v4().to_string(),
        RuntimeKind::Systemd,
        1,
    );
    record.step = Some(StepRef {
        key: "db".to_owned(),
        index: 1,
        channel_id: channel.to_string(),
    });
    rig.state
        .runtime
        .register_launch(&record, b"0123456789abcdef0123456789abcdef")
        .await
        .unwrap();
    let input = |server_id, step: Option<&str>| {
        command(CommandKind::ConsoleInput {
            server_id,
            line: Sensitive::new("status".to_owned()),
            step: step.map(str::to_owned),
        })
    };

    let by_channel = input(channel, None);
    rig.send(&by_channel).await;
    assert_eq!(
        failed_code(&rig.result(by_channel.command_id).await),
        codes::UNKNOWN_SERVER
    );
    assert_eq!(runs.load(Ordering::SeqCst), 0);

    let by_key = input(server, Some("db"));
    rig.send(&by_key).await;
    assert_eq!(
        rig.result(by_key.command_id).await.outcome,
        Outcome::Succeeded
    );
    assert_eq!(runs.load(Ordering::SeqCst), 1);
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
        manual: None,
    });
    rig.send(&install).await;
    assert_eq!(
        rig.result(install.command_id).await.outcome,
        Outcome::Succeeded
    );
    assert_eq!(installs.load(Ordering::SeqCst), 1);

    // An uninstall repeated after the server was forgotten, and the archives of a deleted
    // server, still reach their handlers.
    let mut registry = HandlerRegistry::new();
    let uninstalls = counting(&mut registry, "server_uninstall");
    let backup_deletes = counting(&mut registry, "backup_delete");
    let backup_reads = counting(&mut registry, "backup_read");
    let mut rig = rig.restart(registry).await;
    rig.connect(false).await;
    let gone = Uuid::new_v4();
    for kind in [
        CommandKind::ServerUninstall {
            server_id: gone,
            delete_data: true,
        },
        CommandKind::BackupDelete {
            server_id: gone,
            backup_id: Uuid::new_v4(),
        },
        CommandKind::BackupRead {
            server_id: gone,
            backup_id: Uuid::new_v4(),
            offset: 0,
            max_bytes: 1,
        },
    ] {
        let sent = command(kind);
        rig.send(&sent).await;
        assert_eq!(
            rig.result(sent.command_id).await.outcome,
            Outcome::Succeeded
        );
    }
    for runs in [&uninstalls, &backup_deletes, &backup_reads] {
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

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
            manual: None,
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
            Outcome::Canceled
        );
        let order = rig.link.all_results();
        let at = |id| order.iter().position(|x| *x == id).unwrap();
        assert!(at(target.command_id) < at(cancel.command_id));
        assert_eq!(
            rig.journal_status(target.command_id).await,
            Some(JournalStatus::Canceled)
        );
    }

    // Canceling a finished or unknown command is ignored and still answered.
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
    // Keeps touching until the test has seen the stalled command fail, which cannot happen
    // before a full lease has passed, so the lease is outlived by construction.
    let release = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let handler_release = Arc::clone(&release);
    registry.register_fn("server_stop", move |ctx, _kind| {
        let release = Arc::clone(&handler_release);
        async move {
            ctx.progress("stopping", None, "waiting for the process")
                .await?;
            while !release.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(20)).await;
                ctx.touch();
            }
            Ok(None)
        }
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
    assert!(
        rig.link.results(alive.command_id).is_empty(),
        "a command that kept reporting was stopped"
    );
    release.store(true, Ordering::SeqCst);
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
        manual: None,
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

impl Rig {
    async fn acked(&self, id: Uuid) -> bool {
        self.state
            .journal
            .get(&id.to_string())
            .await
            .unwrap()
            .is_some_and(|e| e.acked_at.is_some())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn rows_are_deleted_in_order_once_receipted_and_in_flight_rows_are_capped() {
    let mut registry = HandlerRegistry::new();
    let runs = counting(&mut registry, "server_start");
    let config = ExecConfig {
        max_in_flight: 2,
        ..fast()
    };
    let mut rig = Rig::with_config(registry, config).await;
    let server = Uuid::new_v4();
    rig.add_server(server).await;
    rig.connect(false).await;
    rig.disconnect().await;
    let commands: Vec<Command> = (0..3).map(|_| command(start(server))).collect();
    for cmd in &commands {
        rig.send(cmd).await;
    }
    until(|| runs.load(Ordering::SeqCst) == 3).await;
    until_async(|| async { rig.outbox_len().await == 3 }).await;

    rig.connect(false).await;
    let link = Arc::clone(&rig.link);
    until(|| link.all_results().len() == 2).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        rig.link.all_results().len(),
        2,
        "more rows in flight than allowed"
    );
    assert_eq!(rig.outbox_len().await, 3, "deleted without a receipt");
    let frame = |i: usize| link.result_frames(commands[i].command_id)[0];

    // A receipt for the second row alone deletes nothing while the first still waits.
    rig.receipt(vec![frame(1)]).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(rig.outbox_len().await, 3);
    assert_eq!(rig.link.all_results().len(), 2);
    assert!(!rig.acked(commands[1].command_id).await);

    // Receipting the first deletes both and makes room for the third.
    rig.receipt(vec![frame(0)]).await;
    until_async(|| async { rig.outbox_len().await == 1 }).await;
    until(|| link.all_results().len() == 3).await;
    assert!(rig.acked(commands[0].command_id).await);
    assert!(rig.acked(commands[1].command_id).await);
    assert!(!rig.acked(commands[2].command_id).await);

    rig.receipt(vec![frame(2)]).await;
    until_async(|| async { rig.outbox_len().await == 0 }).await;
    assert!(rig.acked(commands[2].command_id).await);
    assert_eq!(rig.link.all_results().len(), 3, "delivered more than once");
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_row_without_a_receipt_is_sent_again_and_stale_receipts_are_ignored() {
    let mut registry = HandlerRegistry::new();
    counting(&mut registry, "server_start");
    let config = ExecConfig {
        resend_after: Duration::from_millis(300),
        ..fast()
    };
    let mut rig = Rig::with_config(registry, config).await;
    let server = Uuid::new_v4();
    rig.add_server(server).await;
    rig.connect(false).await;
    let cmd = command(start(server));
    rig.send(&cmd).await;
    let link = Arc::clone(&rig.link);

    // No receipt arrives: the row is sent again on the same session and kept.
    until(|| link.results(cmd.command_id).len() == 2).await;
    assert_eq!(rig.outbox_len().await, 1);
    assert!(!rig.acked(cmd.command_id).await);

    // The session drops before a receipt. A receipt that arrives for the old session's
    // frames changes nothing; the row is sent again on the new session.
    let old = link.result_frames(cmd.command_id);
    rig.disconnect().await;
    rig.connect(false).await;
    let sent = link.results(cmd.command_id).len();
    until(|| link.results(cmd.command_id).len() > sent).await;
    rig.frame_on(rig.session - 1, Body::Receipt(Receipt { ids: old }))
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(rig.outbox_len().await, 1);

    rig.drain().await;
    assert!(rig.acked(cmd.command_id).await);
    rig.stop().await;
}

mod port_commands {
    use std::net::{Ipv4Addr, TcpListener};

    use gw_protocol::event::ResultData;
    use gw_protocol::launch::LaunchValue;

    use super::*;
    use crate::runtime::launch_values::LaunchValueStore;

    fn free_port() -> u16 {
        TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    async fn add_game_server(rig: &Rig, id: Uuid) {
        let definition = serde_json::json!({
            "schema_version": gw_gamedef::SCHEMA_VERSION,
            "launch": [{"key": "server", "executable": "bin/game"}],
            "ports": {"ports": [{"role": "game", "protocol": "tcp"}]},
        });
        rig.state
            .servers
            .upsert(&ServerRecord {
                server_id: id.to_string(),
                game_id: "test".into(),
                install_dir: "/srv/test".into(),
                desired_state: "stopped".into(),
                actual_state: "stopped".into(),
                build_version: None,
                definition_json: definition.to_string(),
                config_hash: String::new(),
                updated_at: 0,
            })
            .await
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn values_are_stored_sealed_and_ports_are_reported() {
        let mut rig = Rig::new(HandlerRegistry::builtin()).await;
        rig.connect(false).await;
        let server = Uuid::new_v4();
        add_game_server(&rig, server).await;
        let port = free_port();

        let set = command(CommandKind::LaunchValuesSet {
            server_id: server,
            values: vec![
                LaunchValue::new("game_port", port.to_string()),
                LaunchValue::new("rcon_password", "sentinel-secret"),
            ],
        });
        rig.send(&set).await;
        let result = rig.result(set.command_id).await;
        assert_eq!(result.outcome, Outcome::Succeeded);
        let stored = LaunchValueStore::new(&rig.state)
            .get(&server.to_string())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.port(gw_gamedef::PortRole::Game), Some(port));
        for entry in std::fs::read_dir(rig.dir.path()).unwrap() {
            let path = entry.unwrap().path();
            if path.is_file() {
                let bytes = std::fs::read(&path).unwrap();
                assert!(
                    !bytes.windows(15).any(|w| w == b"sentinel-secret"),
                    "{} holds a value in plaintext",
                    path.display()
                );
            }
        }

        let status = |free: bool| {
            let ports = vec![gw_protocol::launch::PortState {
                role: "game".into(),
                port,
                transport: gw_protocol::launch::PortTransport::Tcp,
                listening: !free,
            }];
            Some(ResultData::PortStatus { ports })
        };
        let ask = command(CommandKind::PortStatus { server_id: server });
        rig.send(&ask).await;
        assert_eq!(rig.result(ask.command_id).await.data, status(true));

        let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).unwrap();
        let again = command(CommandKind::PortStatus { server_id: server });
        rig.send(&again).await;
        assert_eq!(rig.result(again.command_id).await.data, status(false));
        drop(listener);

        // Forgetting the server forgets its values.
        rig.state.servers.delete(&server.to_string()).await.unwrap();
        assert!(
            LaunchValueStore::new(&rig.state)
                .get(&server.to_string())
                .await
                .unwrap()
                .is_none()
        );
        rig.stop().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_server_without_pushed_values_reports_no_ports() {
        let mut rig = Rig::new(HandlerRegistry::builtin()).await;
        rig.connect(false).await;
        let server = Uuid::new_v4();
        add_game_server(&rig, server).await;
        let ask = command(CommandKind::PortStatus { server_id: server });
        rig.send(&ask).await;
        assert_eq!(
            rig.result(ask.command_id).await.data,
            Some(ResultData::PortStatus { ports: Vec::new() })
        );
        rig.stop().await;
    }
}

/// Starts with a profile, over the real lifecycle handlers and a fake runtime.
mod start_profile {
    use gw_protocol::command::{ConfigFile, StartProfile};
    use gw_protocol::launch::LaunchValue;

    use super::*;
    use crate::exec::handlers::lifecycle;
    use crate::runtime::Runtime;
    use crate::runtime::fake::FakeRuntime;

    fn profile(arg: &str) -> StartProfile {
        StartProfile {
            definition: serde_json::json!({
                "schema_version": 1,
                "launch": [{ "key": "server", "executable": "bin/game", "args": [arg] }]
            }),
            files: vec![ConfigFile {
                path: "server.cfg".into(),
                content: format!("{arg} sentinel-secret").into(),
                edit: None,
            }],
            values: vec![LaunchValue::new("rcon_password", "sentinel-secret")],
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_stopped_server_takes_the_profile_and_a_running_one_keeps_its_own() {
        let (dir, install) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let state = StateStore::open(dir.path(), crate::keystore::Principal::CurrentUser)
            .await
            .unwrap();
        let fake = Arc::new(FakeRuntime::new());
        let runtime = Arc::clone(&fake) as Arc<dyn Runtime>;
        let mut registry = HandlerRegistry::new();
        lifecycle::register(&mut registry, &state, &runtime, None);
        let mut rig = Rig::on_state(dir, state, registry, fast()).await;
        rig.connect(false).await;
        let id = Uuid::new_v4();
        rig.add_server(id).await;
        let mut server = rig
            .state
            .servers
            .get(&id.to_string())
            .await
            .unwrap()
            .unwrap();
        install
            .path()
            .to_str()
            .unwrap()
            .clone_into(&mut server.install_dir);
        rig.state.servers.upsert(&server).await.unwrap();
        let config = || std::fs::read_to_string(install.path().join("server.cfg")).unwrap();

        let run = async |rig: &Rig, kind: CommandKind| {
            let command = command(kind);
            rig.send(&command).await;
            rig.result(command.command_id).await
        };
        let start = |arg: &str| CommandKind::ServerStart {
            server_id: id,
            profile: Some(Box::new(profile(arg))),
            first_start: true,
        };
        let held = Some(ResultData::ProfileHeld);
        let result = run(&rig, start("-one")).await;
        assert_eq!(
            (result.outcome, result.data),
            (Outcome::Succeeded, held.clone())
        );
        assert_eq!((fake.starts(id), config().contains("-one")), (1, true));

        // It runs: the same profile is held, and another one waits for the next start.
        let result = run(&rig, start("-one")).await;
        assert_eq!(
            (result.outcome, result.data),
            (Outcome::Succeeded, held.clone())
        );
        let result = run(&rig, start("-two")).await;
        assert_eq!((result.outcome, result.data), (Outcome::Succeeded, None));
        assert_eq!((fake.starts(id), config().contains("-one")), (1, true));
        // The definition alone is not the profile: its files and values count as well.
        let (mut file, mut value) = (profile("-one"), profile("-one"));
        file.files[0].content = "-three".to_owned().into();
        value.values = vec![LaunchValue::new("rcon_password", "another")];
        for other in [file, value] {
            let kind = CommandKind::ServerStart {
                server_id: id,
                profile: Some(Box::new(other)),
                first_start: false,
            };
            let result = run(&rig, kind).await;
            assert_eq!((result.outcome, result.data), (Outcome::Succeeded, None));
            assert_eq!((fake.starts(id), config().contains("-one")), (1, true));
        }

        let restart = CommandKind::ServerRestart {
            server_id: id,
            graceful_timeout_secs: 1,
            profile: Some(Box::new(profile("-two"))),
            first_start: true,
        };
        let result = run(&rig, restart).await;
        assert_eq!((result.outcome, result.data), (Outcome::Succeeded, held));
        assert_eq!((fake.starts(id), config().contains("-two")), (2, true));
        // A start and a restart that somebody asked for may make the world of the game.
        assert_eq!(fake.first_starts(id), 2);

        for entry in std::fs::read_dir(rig.dir.path()).unwrap() {
            let path = entry.unwrap().path();
            if path.is_file() {
                let bytes = std::fs::read(&path).unwrap();
                assert!(
                    !bytes.windows(15).any(|w| w == b"sentinel-secret"),
                    "{} holds a value in plaintext",
                    path.display()
                );
            }
        }
        rig.stop().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn only_a_person_gets_a_new_world_and_a_refused_restart_stops_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let state = StateStore::open(dir.path(), Principal::CurrentUser)
            .await
            .unwrap();
        let fake = Arc::new(FakeRuntime::new());
        let runtime = Arc::clone(&fake) as Arc<dyn Runtime>;
        let mut registry = HandlerRegistry::new();
        lifecycle::register(&mut registry, &state, &runtime, None);
        let mut rig = Rig::on_state(dir, state, registry, fast()).await;
        rig.connect(false).await;
        let id = Uuid::new_v4();
        rig.add_server(id).await;
        let run = async |kind: CommandKind| {
            let command = command(kind);
            rig.send(&command).await;
            rig.result(command.command_id).await.outcome
        };
        let start = |first_start| CommandKind::ServerStart {
            server_id: id,
            profile: None,
            first_start,
        };
        let restart = |first_start| CommandKind::ServerRestart {
            server_id: id,
            graceful_timeout_secs: 1,
            profile: None,
            first_start,
        };
        let refused = |outcome: &Outcome| matches!(outcome, Outcome::Failed { code, .. } if code == codes::FIRST_START_NEEDED);

        fake.first_file_missing(id);
        let outcome = run(start(false)).await;
        assert!(refused(&outcome), "{outcome:?}");
        assert_eq!((fake.first_starts(id), fake.starts(id)), (0, 0));

        fake.already_running(id);
        let outcome = run(restart(false)).await;
        assert!(refused(&outcome), "{outcome:?}");
        assert!(fake.state(id).is_alive());
        assert!(fake.calls().is_empty(), "{:?}", fake.calls());

        assert_eq!(run(restart(true)).await, Outcome::Succeeded);
        assert_eq!((fake.first_starts(id), fake.starts(id)), (1, 1));
        // The file is there now, so anybody may restart the server.
        assert_eq!(run(restart(false)).await, Outcome::Succeeded);
        assert_eq!((fake.first_starts(id), fake.starts(id)), (1, 2));
        rig.stop().await;
    }
}

/// Backups over the real handlers, with a fake runtime and recorded consoles.
mod backups {
    use gw_protocol::backup::{BackupPlan, BackupUnsent, Quiesce};
    use gw_protocol::event::ResultData;
    use gw_protocol::launch::step_channel;

    use super::*;
    use crate::backup::{BackupLayout, InProcess, OwnerId};
    use crate::console::{StdinError, StdinLink};
    use crate::exec::handlers::backup::{self, BackupDeps};
    use crate::runtime::Runtime;
    use crate::runtime::fake::FakeRuntime;
    use crate::state::{RuntimeKind, RuntimeRecord, StepRef};

    /// Records which console got which line; `closed` ones take none.
    #[derive(Debug, Default)]
    struct Consoles {
        sent: Mutex<Vec<(Uuid, String)>>,
        closed: Mutex<HashSet<Uuid>>,
    }

    impl StdinLink for Consoles {
        fn send_stdin<'a>(
            &'a self,
            channel: Uuid,
            line: &'a str,
        ) -> BoxFuture<'a, Result<(), StdinError>> {
            let closed = self.closed.lock().unwrap().contains(&channel);
            if !closed {
                self.sent.lock().unwrap().push((channel, line.to_owned()));
            }
            Box::pin(std::future::ready(if closed {
                Err(StdinError::NotRunning)
            } else {
                Ok(())
            }))
        }
    }

    struct BackupRig {
        rig: Rig,
        consoles: Arc<Consoles>,
        id: Uuid,
        install: std::path::PathBuf,
    }

    impl BackupRig {
        /// A running server whose host holds `game` as the primary step, and `caves`, `extra`.
        /// `caves` runs, `extra` does not. The definition saves `saved`.
        async fn new(saved: &[&str]) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let state = StateStore::open(dir.path(), Principal::CurrentUser)
                .await
                .unwrap();
            let id = Uuid::new_v4();
            let install = dir.path().join("servers").join("one");
            std::fs::create_dir_all(install.join("saves")).unwrap();
            let runtime = Arc::new(FakeRuntime::new());
            runtime.already_running(id);
            let consoles = Arc::new(Consoles::default());
            let mut registry = HandlerRegistry::new();
            backup::register(
                &mut registry,
                BackupDeps {
                    state: state.clone(),
                    runtime: Some(Arc::clone(&runtime) as Arc<dyn Runtime>),
                    stdin: Some(Arc::clone(&consoles) as Arc<dyn StdinLink>),
                    rcon: None,
                    worker: Arc::new(InProcess),
                    layout: BackupLayout {
                        backups_root: dir.path().join("backups"),
                        staging_root: dir.path().join("staging"),
                    },
                    owners: OwnerId::for_host(None),
                    isolation: None,
                },
            );
            let definition = serde_json::json!({
                "schema_version": 1,
                "launch": [
                    {"key": "game", "executable": "bin/game", "primary": true},
                    {"key": "caves", "executable": "bin/game"},
                    {"key": "extra", "executable": "bin/game"},
                ],
                "backup": {"quiesce": {"before": ["old-save"], "steps": saved}},
            });
            state
                .servers
                .upsert(&ServerRecord {
                    server_id: id.to_string(),
                    game_id: "game".into(),
                    install_dir: install.to_str().unwrap().to_owned(),
                    desired_state: "running".into(),
                    actual_state: "running".into(),
                    build_version: None,
                    definition_json: definition.to_string(),
                    config_hash: String::new(),
                    updated_at: 0,
                })
                .await
                .unwrap();
            let mut record = RuntimeRecord::new(
                id.to_string(),
                Uuid::new_v4().to_string(),
                RuntimeKind::Systemd,
                1,
            );
            record.step = Some(StepRef {
                key: "caves".to_owned(),
                index: 1,
                channel_id: step_channel(id, "caves").to_string(),
            });
            state
                .runtime
                .register_launch(&record, b"secret-of-a-step-0123456789abcdef")
                .await
                .unwrap();
            let mut rig = Rig::on_state(dir, state, registry, fast()).await;
            rig.connect(false).await;
            Self {
                rig,
                consoles,
                id,
                install,
            }
        }

        async fn run(&self, kind: CommandKind) -> CommandResult {
            let command = command(kind);
            self.rig.send(&command).await;
            self.rig.result(command.command_id).await
        }

        /// Backs up with a save command for `steps`: the steps that got it, and the ones that
        /// did not.
        async fn saved(&self, steps: &[&str]) -> (Vec<Uuid>, Vec<BackupUnsent>) {
            let plan = BackupPlan {
                include: vec!["saves".to_owned()],
                exclude: Vec::new(),
                quiesce: Some(Quiesce {
                    before: vec!["save".to_owned()],
                    steps: steps.iter().map(|s| (*s).to_owned()).collect(),
                    ..Quiesce::default()
                }),
            };
            let result = self
                .run(CommandKind::BackupCreate {
                    server_id: self.id,
                    backup_id: Uuid::new_v4(),
                    plan: Box::new(plan),
                })
                .await;
            let Some(ResultData::Backup { unsent, .. }) = result.data else {
                panic!("{result:?}");
            };
            let sent = std::mem::take(&mut *self.consoles.sent.lock().unwrap());
            assert!(sent.iter().all(|(_, line)| line == "save"));
            (sent.into_iter().map(|(id, _)| id).collect(), unsent)
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn named_steps_become_the_consoles_that_run() {
        let rig = BackupRig::new(&[]).await;
        let (primary, caves) = (rig.id, step_channel(rig.id, "caves"));
        assert_eq!(rig.saved(&[]).await, (vec![primary], vec![]));
        assert_eq!(
            rig.saved(&["caves", "game"]).await,
            (vec![caves, primary], vec![])
        );
        // One that does not run has nothing to save.
        assert_eq!(rig.saved(&["game", "extra"]).await, (vec![primary], vec![]));

        rig.consoles.closed.lock().unwrap().insert(caves);
        let (sent, unsent) = rig.saved(&["game", "caves"]).await;
        assert_eq!(sent, [primary]);
        assert_eq!(unsent.len(), 1, "{unsent:?}");
        assert_eq!(
            (unsent[0].step.as_str(), unsent[0].command.as_str()),
            ("caves", "save")
        );
        rig.rig.stop().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_step_with_a_new_name_saves_under_the_one_the_host_holds() {
        for (held, expected) in [(&["caves"][..], "caves"), (&[], "")] {
            let rig = BackupRig::new(held).await;
            let channel = if expected.is_empty() {
                rig.id
            } else {
                step_channel(rig.id, expected)
            };
            assert_eq!(rig.saved(&["renamed"]).await, (vec![channel], vec![]));
            assert_eq!(
                rig.saved(&["game", "renamed"]).await,
                (vec![channel], vec![])
            );
            rig.rig.stop().await;
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_backup_leaves_out_the_library_that_every_start_writes() {
        let rig = BackupRig::new(&[]).await;
        let id = rig.id.to_string();
        let mut record = rig.rig.state.servers.get(&id).await.unwrap().unwrap();
        record.definition_json = serde_json::json!({
            "schema_version": 1,
            "steam_client": true,
            "profile_folder": {"linux": "saves/home"},
            "launch": [{"key": "game", "executable": "bin/game"}],
        })
        .to_string();
        rig.rig.state.servers.upsert(&record).await.unwrap();
        for path in [
            "world.zip",
            "home/.steam/registry.vdf",
            "home/.steam/sdk64/steamclient.so",
            "home/.steam/sdk32/steamclient.so",
        ] {
            let path = rig.install.join("saves").join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "content").unwrap();
        }
        let result = rig
            .run(CommandKind::BackupCreate {
                server_id: rig.id,
                backup_id: Uuid::new_v4(),
                plan: Box::new(BackupPlan {
                    include: vec!["saves".to_owned()],
                    ..BackupPlan::default()
                }),
            })
            .await;
        let Some(ResultData::Backup { files, skipped, .. }) = result.data else {
            panic!("{result:?}");
        };
        // The world and what the game itself keeps there.
        assert_eq!((files, skipped.len()), (2, 0));
        rig.rig.stop().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_restored_world_is_whole_and_one_the_archive_lacks_is_not() {
        for (archived, whole) in [("saves/world.zip", true), ("saves/other.zip", false)] {
            let rig = BackupRig::new(&[]).await;
            let write = |path: &str, text: &str| {
                let path = rig.install.join(path);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            };
            let marker = rig.install.join(".gameweaver/first-start");
            write(archived, "saved");
            let backup_id = Uuid::new_v4();
            let made = rig
                .run(CommandKind::BackupCreate {
                    server_id: rig.id,
                    backup_id,
                    plan: Box::new(BackupPlan {
                        include: vec![archived.to_owned()],
                        ..BackupPlan::default()
                    }),
                })
                .await;
            let Some(ResultData::Backup { sha256, .. }) = made.data else {
                panic!("{made:?}");
            };
            write("saves/world.zip", "half");
            write(".gameweaver/first-start", "saves/world.zip");
            let restored = rig
                .run(CommandKind::BackupRestore {
                    server_id: rig.id,
                    backup_id,
                    source_server_id: None,
                    sha256,
                    include: vec!["saves/world.zip".to_owned(), archived.to_owned()],
                })
                .await;
            assert_eq!(restored.outcome, Outcome::Succeeded);
            assert_eq!(marker.exists(), !whole, "{archived}");
            rig.rig.stop().await;
        }
    }
}

/// The bytes of one artifact, served whole from any offset.
struct ArtifactBytes(Vec<u8>);

struct OnePiece(Option<Vec<u8>>);

impl crate::install::download::Body for OnePiece {
    fn next(
        &mut self,
    ) -> BoxFuture<'_, Result<Option<Vec<u8>>, crate::install::download::FetchError>> {
        Box::pin(std::future::ready(Ok(self.0.take())))
    }
}

impl crate::install::ByteSource for ArtifactBytes {
    fn open(
        &self,
        from: u64,
    ) -> BoxFuture<'_, Result<crate::install::download::Opened, crate::install::download::FetchError>>
    {
        let start = usize::try_from(from).unwrap().min(self.0.len());
        Box::pin(std::future::ready(Ok(crate::install::download::Opened {
            offset: from,
            total: Some(self.0.len() as u64),
            body: Box::new(OnePiece(Some(self.0[start..].to_vec()))),
        })))
    }
}

impl crate::install::SourceFactory for ArtifactBytes {
    fn open(
        &self,
        _: &crate::install::ArtifactSource,
    ) -> Result<Box<dyn crate::install::ByteSource>, crate::install::InstallError> {
        Ok(Box::new(Self(self.0.clone())))
    }
}

/// Server directories in a plain directory; nothing to hand back.
struct DirEnv(std::path::PathBuf);

impl crate::install::InstallEnv for DirEnv {
    fn prepare_server_dir(
        &self,
        server_id: Uuid,
    ) -> Result<std::path::PathBuf, crate::install::InstallError> {
        let dir = self.0.join(server_id.to_string());
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    fn hand_back(&self, _: &std::path::Path) -> Result<(), crate::install::InstallError> {
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_command_with_a_manual_plan_reaches_the_manual_installer() {
    use gw_common::hash::{HashAlgorithm, digest_reader};
    use gw_protocol::event::ResultData;
    use gw_protocol::install::{Artifact, ArtifactSource, HashKind, Layout, ManualInstallPlan};

    use super::handlers::install_manual::{self, CommandPlans, PlanSource};
    use crate::install::manual::InstallerConfig;
    use crate::install::{Downloader, InstallEnv, ManualInstaller, SourceFactory};
    use crate::runtime::Runtime;
    use crate::runtime::fake::FakeRuntime;

    let dir = tempfile::tempdir().unwrap();
    let state = StateStore::open(dir.path(), Principal::CurrentUser)
        .await
        .unwrap();
    let data = b"a manual server jar".to_vec();
    let servers = dir.path().join("servers");
    let installer = ManualInstaller::new(
        Arc::new(FakeRuntime::new()) as Arc<dyn Runtime>,
        state.clone(),
        Arc::new(DirEnv(servers.clone())) as Arc<dyn InstallEnv>,
        Arc::new(ArtifactBytes(data.clone())) as Arc<dyn SourceFactory>,
        InstallerConfig {
            staging_root: dir.path().join("staging"),
            java: None,
            dotnet: None,
        },
    )
    .with_downloader(Downloader::new().retry_delay(Duration::ZERO));
    // The handler registered before the manual installer stands in for the Steam installer.
    let mut registry = HandlerRegistry::new();
    let steam = counting(&mut registry, "server_install");
    let plans: Arc<dyn PlanSource> = Arc::new(CommandPlans);
    install_manual::register(&mut registry, &Arc::new(installer), &plans);
    let mut rig = Rig::on_state(dir, state, registry, fast()).await;
    rig.connect(false).await;

    let server = Uuid::new_v4();
    let plan = |path: &str| ManualInstallPlan {
        version: "1.2.3".into(),
        artifact: Artifact {
            source: ArtifactSource::ServerFile {
                file_id: Uuid::new_v4(),
            },
            hash_kind: HashKind::Sha256,
            hash: digest_reader(&data[..], HashAlgorithm::Sha256)
                .unwrap()
                .to_hex(),
            max_bytes: data.len() as u64,
        },
        layout: Layout::Binary { path: path.into() },
        requires_acceptance: false,
        acceptance: None,
        discovery: None,
        stop_first: true,
        definition: serde_json::json!({ "schema_version": 1 }),
    };
    let install = |manual: Option<ManualInstallPlan>| {
        command(CommandKind::ServerInstall {
            server_id: server,
            game_id: "manual-game".into(),
            branch: None,
            manual: manual.map(Box::new),
        })
    };

    // A plan that escapes the server directory never reaches the installer.
    let escape = install(Some(plan("../server.jar")));
    rig.send(&escape).await;
    assert_eq!(
        failed_code(&rig.result(escape.command_id).await),
        "invalid_plan"
    );
    assert!(!servers.join(server.to_string()).exists());

    let first = install(Some(plan("server.jar")));
    rig.send(&first).await;
    let result = rig.result(first.command_id).await;
    assert_eq!(result.outcome, Outcome::Succeeded, "{result:?}");
    let Some(ResultData::ManualInstalled { build_version, .. }) = result.data else {
        panic!("not a manual install result: {result:?}");
    };
    assert_eq!(build_version, "1.2.3");
    let jar = servers.join(server.to_string()).join("server.jar");
    assert_eq!(std::fs::read(&jar).unwrap(), data);
    let record = rig
        .state
        .servers
        .get(&server.to_string())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record.game_id, "manual-game");
    assert_eq!(record.build_version.as_deref(), Some("1.2.3"));
    let stored: serde_json::Value = serde_json::from_str(&record.definition_json).unwrap();
    assert_eq!(
        stored["schema_version"], 1,
        "the definition is stored for the launch"
    );

    // Without a plan the command goes to the handler registered before.
    let steam_install = install(None);
    rig.send(&steam_install).await;
    assert_eq!(
        rig.result(steam_install.command_id).await.outcome,
        Outcome::Succeeded
    );
    assert_eq!(steam.load(Ordering::SeqCst), 1);

    // There is no version to go back to: a rollback of the first install would remove the game.
    let first_only = command(CommandKind::ServerRollback { server_id: server });
    rig.send(&first_only).await;
    assert_eq!(
        failed_code(&rig.result(first_only.command_id).await),
        "no_previous"
    );
    assert_eq!(std::fs::read(&jar).unwrap(), data);

    let second = install(Some(plan("other.jar")));
    rig.send(&second).await;
    let result = rig.result(second.command_id).await;
    assert_eq!(result.outcome, Outcome::Succeeded, "{result:?}");
    assert!(!jar.exists());

    let rollback = command(CommandKind::ServerRollback { server_id: server });
    rig.send(&rollback).await;
    let result = rig.result(rollback.command_id).await;
    assert_eq!(result.outcome, Outcome::Succeeded, "{result:?}");
    assert_eq!(std::fs::read(&jar).unwrap(), data);
    // The result names no version, so the inventory goes out before it.
    let listed = rig
        .link
        .outbox_frames
        .lock()
        .unwrap()
        .iter()
        .any(|(_, _, body)| match body {
            Body::Event(gw_protocol::event::Event::Inventory(inventory)) => {
                inventory.servers.iter().any(|s| s.server_id == server)
            }
            _ => false,
        });
    assert!(listed, "the rollback reports what the host now holds");
    let again = command(CommandKind::ServerRollback { server_id: server });
    rig.send(&again).await;
    assert_eq!(
        failed_code(&rig.result(again.command_id).await),
        "no_previous"
    );
    rig.stop().await;
}

/// A handler that runs until the test notifies `release`.
fn held(registry: &mut HandlerRegistry, kind: &'static str, release: &Arc<tokio::sync::Notify>) {
    let release = Arc::clone(release);
    registry.register_fn(kind, move |_ctx, _kind| {
        let release = Arc::clone(&release);
        async move {
            release.notified().await;
            Ok(None)
        }
    });
}

fn install() -> CommandKind {
    CommandKind::ServerInstall {
        server_id: Uuid::new_v4(),
        game_id: "valheim".into(),
        branch: None,
        manual: None,
    }
}

fn woven_update() -> CommandKind {
    CommandKind::WovenUpdate {
        manifest: "signed manifest".into(),
        artifact_url: "/woven/v1/updates/1.3.0/woven-deb-x86_64-unknown-linux-musl".into(),
        signature: String::new(),
        artifact_key: String::new(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_update_drain_waits_for_running_commands_and_holds_new_ones() {
    let install_done = Arc::new(tokio::sync::Notify::new());
    let update_done = Arc::new(tokio::sync::Notify::new());
    let drained = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut registry = HandlerRegistry::new();
    held(&mut registry, "server_install", &install_done);
    let runs = counting(&mut registry, "server_start");
    {
        let (update_done, drained) = (Arc::clone(&update_done), Arc::clone(&drained));
        registry.register_fn("woven_update", move |ctx, _kind| {
            let (update_done, drained) = (Arc::clone(&update_done), Arc::clone(&drained));
            async move {
                let guard = ctx.drain(Duration::from_secs(20)).await;
                assert!(guard.is_some(), "the drain timed out");
                drained.store(true, Ordering::SeqCst);
                update_done.notified().await;
                drop(guard);
                Ok(None)
            }
        });
    }
    let mut rig = Rig::new(registry).await;
    let server = Uuid::new_v4();
    rig.add_server(server).await;
    rig.connect(false).await;

    let install = command(install());
    rig.send(&install).await;
    until_async(|| async {
        rig.journal_status(install.command_id).await == Some(JournalStatus::Running)
    })
    .await;
    let update = command(woven_update());
    rig.send(&update).await;
    until_async(|| async {
        rig.journal_status(update.command_id).await == Some(JournalStatus::Running)
    })
    .await;
    // A command that arrives during the drain is accepted but held.
    let start = command(start(server));
    rig.send(&start).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !drained.load(Ordering::SeqCst),
        "the drain did not wait for the install"
    );
    assert_eq!(
        runs.load(Ordering::SeqCst),
        0,
        "a new command started during the drain"
    );

    install_done.notify_one();
    assert_eq!(
        rig.result(install.command_id).await.outcome,
        Outcome::Succeeded
    );
    let flag = Arc::clone(&drained);
    until(|| flag.load(Ordering::SeqCst)).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        runs.load(Ordering::SeqCst),
        0,
        "the hold ended before the update did"
    );

    update_done.notify_one();
    assert_eq!(
        rig.result(update.command_id).await.outcome,
        Outcome::Succeeded
    );
    assert_eq!(
        rig.result(start.command_id).await.outcome,
        Outcome::Succeeded
    );
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_update_drain_times_out_as_busy_and_lifts_the_hold() {
    let install_done = Arc::new(tokio::sync::Notify::new());
    let mut registry = HandlerRegistry::new();
    held(&mut registry, "server_install", &install_done);
    let runs = counting(&mut registry, "server_start");
    registry.register_fn("woven_update", |ctx, _kind| async move {
        match ctx.drain(Duration::from_millis(300)).await {
            Some(_) => Ok(None),
            None => Err(CommandError::new("busy", "commands were still running")),
        }
    });
    let mut rig = Rig::new(registry).await;
    let server = Uuid::new_v4();
    rig.add_server(server).await;
    rig.connect(false).await;

    let install = command(install());
    rig.send(&install).await;
    until_async(|| async {
        rig.journal_status(install.command_id).await == Some(JournalStatus::Running)
    })
    .await;
    let update = command(woven_update());
    rig.send(&update).await;
    let result = rig.result(update.command_id).await;
    assert_eq!(failed_code(&result), "busy");
    // The install was never interrupted and new commands run again.
    assert_eq!(
        rig.journal_status(install.command_id).await,
        Some(JournalStatus::Running)
    );
    let start = command(start(server));
    rig.send(&start).await;
    assert_eq!(
        rig.result(start.command_id).await.outcome,
        Outcome::Succeeded
    );
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    install_done.notify_one();
    assert_eq!(
        rig.result(install.command_id).await.outcome,
        Outcome::Succeeded
    );
    rig.stop().await;
}
