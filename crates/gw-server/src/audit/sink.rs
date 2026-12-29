//! Durable audit sink: a bounded queue in front of a batch writer.
//!
//! [`DbAuditSink::record`] never waits for the database. When the queue is full, events that
//! are not security-relevant are counted and dropped; security events (refusals and
//! account, role and grant changes) get a short bounded wait on a helper task instead, so a
//! burst cannot silently hide them. Every event is also written to the `gw_audit` log line.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use gw_db::Db;
use gw_db::repo::audit::{AuditRepo, AuditRow, SqlAuditRepo};
use serde_json::Value;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use super::{AuditEvent, AuditSink, current_request_id, diff};
use crate::auth::{now, timestamp};

/// Events the queue holds before overflow handling starts.
const QUEUE_CAPACITY: usize = 4096;
/// Most rows written in one transaction.
const BATCH_MAX: usize = 128;
/// How long a security event waits for queue space.
const SECURITY_WAIT: Duration = Duration::from_secs(2);
/// How long [`DbAuditSink::flush`] waits for the writer.
const FLUSH_WAIT: Duration = Duration::from_secs(15);
const WRITE_ATTEMPTS: u32 = 3;
const MAX_TEXT_CHARS: usize = 1024;
const MAX_NAME_CHARS: usize = 128;
const MAX_CHANGES_BYTES: usize = 64 * 1024;

enum Message {
    Row(Box<AuditRow>),
    Flush(oneshot::Sender<()>),
}

/// Stores audit events in the database.
#[derive(Debug)]
pub struct DbAuditSink {
    queue: mpsc::Sender<Message>,
    writer: Mutex<Option<JoinHandle<()>>>,
    dropped: AtomicU64,
}

impl DbAuditSink {
    /// Start the writer on the current Tokio runtime.
    pub fn spawn(db: Db) -> std::sync::Arc<Self> {
        Self::spawn_with_capacity(db, QUEUE_CAPACITY)
    }

    /// Like [`DbAuditSink::spawn`] with a custom queue size.
    pub fn spawn_with_capacity(db: Db, capacity: usize) -> std::sync::Arc<Self> {
        let (queue, receiver) = mpsc::channel(capacity.max(1));
        let writer = tokio::spawn(write_loop(SqlAuditRepo::new(db), receiver));
        std::sync::Arc::new(Self {
            queue,
            writer: Mutex::new(Some(writer)),
            dropped: AtomicU64::new(0),
        })
    }

    /// A sink without a writer, returning the queue's receiving end.
    #[cfg(test)]
    fn detached(capacity: usize) -> (Self, mpsc::Receiver<Message>) {
        let (queue, receiver) = mpsc::channel(capacity);
        let sink = Self {
            queue,
            writer: Mutex::new(None),
            dropped: AtomicU64::new(0),
        };
        (sink, receiver)
    }

    /// Events dropped because the queue was full.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Wait until every event recorded before this call is stored.
    pub async fn flush(&self) {
        let (ack, done) = oneshot::channel();
        if self.queue.send(Message::Flush(ack)).await.is_ok() {
            let _ = tokio::time::timeout(FLUSH_WAIT, done).await;
        }
    }

    /// Store everything queued and stop the writer; call before closing the database.
    pub async fn shutdown(&self) {
        self.flush().await;
        let handle = self.writer.lock().ok().and_then(|mut writer| writer.take());
        if let Some(handle) = handle {
            handle.abort();
        }
    }

    fn enqueue_security(&self, row: AuditRow) {
        let queue = self.queue.clone();
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            self.drop_row(&row);
            return;
        };
        runtime.spawn(async move {
            let action = row.action.clone();
            if queue
                .send_timeout(Message::Row(Box::new(row)), SECURITY_WAIT)
                .await
                .is_err()
            {
                tracing::error!(action, "audit event lost: the audit queue stayed full");
            }
        });
    }

    fn drop_row(&self, row: &AuditRow) {
        let total = self.dropped.fetch_add(1, Ordering::Relaxed) + 1;
        tracing::warn!(action = %row.action, total, "audit queue full; event dropped");
    }
}

impl AuditSink for DbAuditSink {
    fn record(&self, event: AuditEvent) {
        tracing::info!(target: "gw_audit", "{event}");
        let security = event.is_security();
        let row = to_row(event);
        match self.queue.try_send(Message::Row(Box::new(row))) {
            Ok(()) => {}
            Err(TrySendError::Full(Message::Row(row))) if security => self.enqueue_security(*row),
            Err(TrySendError::Full(Message::Row(row))) => self.drop_row(&row),
            Err(TrySendError::Full(Message::Flush(_)) | TrySendError::Closed(_)) => {
                tracing::error!("audit event lost: the audit writer is stopped");
            }
        }
    }
}

async fn write_loop(repo: SqlAuditRepo, mut receiver: mpsc::Receiver<Message>) {
    let mut rows: Vec<AuditRow> = Vec::new();
    let mut acks: Vec<oneshot::Sender<()>> = Vec::new();
    while let Some(first) = receiver.recv().await {
        let mut next = Some(first);
        while let Some(message) = next.take() {
            match message {
                Message::Row(row) => rows.push(*row),
                Message::Flush(ack) => acks.push(ack),
            }
            if rows.len() < BATCH_MAX {
                next = receiver.try_recv().ok();
            }
        }
        store(&repo, &rows).await;
        rows.clear();
        for ack in acks.drain(..) {
            let _ = ack.send(());
        }
    }
}

async fn store(repo: &SqlAuditRepo, rows: &[AuditRow]) {
    if rows.is_empty() {
        return;
    }
    for attempt in 1..=WRITE_ATTEMPTS {
        match repo.insert_batch(rows).await {
            Ok(()) => return,
            Err(error) if attempt < WRITE_ATTEMPTS => {
                tracing::warn!(%error, attempt, "cannot store audit events; retrying");
                tokio::time::sleep(Duration::from_millis(200 * u64::from(attempt))).await;
            }
            Err(error) => {
                tracing::error!(%error, count = rows.len(), "audit events lost: cannot store them");
            }
        }
    }
}

/// Escape control characters so free text cannot forge log lines or break a display, and cut
/// it to `max` characters.
pub fn escape_text(text: &str, max: usize) -> String {
    let mut out = String::with_capacity(text.len().min(max));
    for (count, c) in text.chars().enumerate() {
        if count >= max {
            out.push_str("...");
            break;
        }
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control()
                || gw_protocol::console::is_bidi_control(c)
                || matches!(c, '\u{2028}' | '\u{2029}') =>
            {
                let _ =
                    std::fmt::Write::write_fmt(&mut out, format_args!("\\u{{{:04x}}}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}

fn to_row(event: AuditEvent) -> AuditRow {
    let request_id = event.request_id.or_else(current_request_id);
    let (target_type, target_id) = match event.target {
        Some((kind, id)) => (
            Some(kind.to_owned()),
            Some(escape_text(&id, MAX_NAME_CHARS)),
        ),
        None => (None, None),
    };
    AuditRow {
        id: gw_db::new_id(),
        at: timestamp(now()),
        actor_type: event.actor.stored_type().to_owned(),
        actor_id: event.actor.id().map(|id| escape_text(id, MAX_NAME_CHARS)),
        actor_display: escape_text(&event.actor.display(), MAX_NAME_CHARS),
        action: event.action.to_owned(),
        target_type,
        target_id,
        outcome: event.outcome.as_str().to_owned(),
        ip: event.ip.map(|ip| ip.to_string()),
        request_id: request_id.map(|id| escape_text(&id, MAX_NAME_CHARS)),
        summary: escape_text(&event.summary, MAX_TEXT_CHARS),
        changes: event.changes.map(changes_text),
    }
}

/// Serialize `changes` after a last redaction pass; oversized values are replaced.
fn changes_text(mut changes: Value) -> String {
    diff::scrub(&mut changes);
    let text = changes.to_string();
    if text.len() > MAX_CHANGES_BYTES {
        serde_json::json!({ "truncated": true }).to_string()
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audit::{AuditActor, AuditOutcome};

    fn event(action: &'static str, outcome: AuditOutcome) -> AuditEvent {
        AuditEvent::new(action, AuditActor::Anonymous).outcome(outcome)
    }

    #[test]
    fn control_characters_are_escaped_in_stored_text() {
        let row = to_row(
            AuditEvent::new(
                "auth.login",
                AuditActor::User {
                    id: "1".into(),
                    username: "eve\nforged\u{1b}[0m".into(),
                },
            )
            .summary("a\r\nb"),
        );
        assert_eq!(row.actor_display, "eve\\nforged\\u{001b}[0m");
        assert_eq!(row.summary, "a\\r\\nb");
        assert!(!row.actor_display.contains('\n'));
    }

    #[test]
    fn changes_are_scrubbed_before_storage() {
        let row = to_row(
            event("user.password_change", AuditOutcome::Success)
                .changes(serde_json::json!({ "password_hash": { "after": "$argon2id$x" } })),
        );
        let changes = row.changes.unwrap_or_default();
        assert!(!changes.contains("argon2"), "{changes}");
    }

    #[tokio::test]
    async fn overflow_drops_routine_events_but_keeps_security_events() {
        let (sink, mut receiver) = DbAuditSink::detached(1);
        sink.record(event("server.start", AuditOutcome::Success));
        sink.record(event("server.stop", AuditOutcome::Success));
        sink.record(event("server.stop", AuditOutcome::Success));
        assert_eq!(sink.dropped(), 2);

        sink.record(event("role.create", AuditOutcome::Success));
        sink.record(event("server.edit", AuditOutcome::Denied));
        assert_eq!(sink.dropped(), 2, "security events are not dropped");

        let mut actions = Vec::new();
        while actions.len() < 3 {
            let message = tokio::time::timeout(Duration::from_secs(5), receiver.recv()).await;
            if let Ok(Some(Message::Row(row))) = message {
                actions.push(row.action);
            } else {
                break;
            }
        }
        actions.sort();
        assert_eq!(actions, ["role.create", "server.edit", "server.start"]);
    }
}
