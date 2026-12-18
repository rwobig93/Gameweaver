//! Delivery of the outbox: results, progress, events and metrics wait in `woven.db` until the
//! server has them.
//!
//! The pump sends rows in id order while a session is up, at most
//! [`ExecConfig::max_in_flight`] of them waiting for an answer, and deletes a row only once
//! the server sent a `receipt` naming the frame that carried it. The server receipts a frame
//! after storing what it carried, or after deciding to ignore it as a repeat. Rows are deleted
//! in order: a receipted row behind one still waiting stays until that one is receipted, so a
//! resend never replays an older state event after a newer one.
//!
//! A session that ends, a `busy`, or a row that waits longer than
//! [`ExecConfig::resend_after`] for its receipt sends every row not yet deleted again.
//! Delivery is therefore at least once; the server makes repeats harmless (a result for a
//! finished command is ignored, progress for it too).
//!
//! On `busy` the pump holds everything, waiting the longer of the server's `retry_after_secs`
//! and its own backoff (doubling from [`ExecConfig::busy_backoff_base`] up to
//! [`ExecConfig::busy_backoff_cap`]), then sends again. Nothing is dropped while held; only
//! the outbox cap drops metrics, then events, and never results.
//!
//! When `welcome` says the server restored its database, every retained journal result
//! counts as unacknowledged again and is queued once more, so the server can settle the
//! commands whose results it lost.

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use gw_protocol::envelope::Body;
use gw_protocol::event::{Busy, CommandResult};
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{ExecConfig, Link};
use crate::conn::client::{SendError, SessionInfo};
use crate::state::{Outbox, OutboxClass, StateError, StateStore, unix_now};

/// Rows read per scan when looking for queued results.
const SCAN_BATCH: i64 = 500;
/// Wait before sending again after the connection refused a frame.
const SEND_RETRY: Duration = Duration::from_secs(1);

/// Queues messages for the server and wakes the pump. Cheap to clone.
#[derive(Debug, Clone)]
pub struct OutboxWriter {
    outbox: Outbox,
    notify: Arc<Notify>,
}

impl OutboxWriter {
    pub(super) fn new(outbox: Outbox) -> Self {
        Self {
            outbox,
            notify: Arc::new(Notify::new()),
        }
    }

    /// Queue `body`; returns its row id, or `None` when the cap dropped it at once (an event
    /// or metric while the outbox holds only results).
    pub async fn push(&self, class: OutboxClass, body: &Body) -> Result<Option<i64>, StateError> {
        let json = serde_json::to_string(body)
            .map_err(|e| StateError::invalid("outbox message", e.to_string()))?;
        let id = self.outbox.push(class, &json, unix_now()).await?;
        self.notify.notify_one();
        Ok(id)
    }

    /// Queue a command result; results are never dropped.
    pub async fn push_result(&self, result: &CommandResult) -> Result<(), StateError> {
        self.push(OutboxClass::Result, &Body::Result(result.clone()))
            .await
            .map(|_| ())
    }

    /// Ids of the commands whose results are queued.
    async fn queued_results(&self) -> Result<HashSet<Uuid>, StateError> {
        let mut ids = HashSet::new();
        let mut after = 0;
        loop {
            let rows = self.outbox.peek_after(after, SCAN_BATCH).await?;
            let Some(last) = rows.last() else {
                return Ok(ids);
            };
            after = last.id;
            for row in rows.iter().filter(|r| r.class == OutboxClass::Result) {
                if let Ok(Body::Result(result)) = serde_json::from_str(&row.envelope_json) {
                    ids.insert(result.command_id);
                }
            }
        }
    }
}

/// Queue every finished journal result the server has not acknowledged and that is not
/// already in the outbox; returns how many were queued. Covers a crash between journaling a
/// result and queueing it, and an outbox restored from an older copy.
pub(super) async fn requeue_unacknowledged(
    state: &StateStore,
    outbox: &OutboxWriter,
) -> Result<usize, StateError> {
    let queued = outbox.queued_results().await?;
    let mut count = 0;
    for entry in state.journal.unacknowledged_results().await? {
        let Some(json) = entry.result_json.as_deref() else {
            continue;
        };
        let Ok(result) = serde_json::from_str::<CommandResult>(json) else {
            tracing::warn!(command = %entry.command_id, "a journaled result is unreadable; not replayed");
            continue;
        };
        if !queued.contains(&result.command_id) {
            outbox.push_result(&result).await?;
            count += 1;
        }
    }
    Ok(count)
}

#[derive(Debug)]
enum Signal {
    Connected(SessionInfo),
    Disconnected(u64),
    Busy(Duration),
    Receipt { session: u64, ids: Vec<Uuid> },
}

/// The running pump.
#[derive(Debug)]
pub struct OutboxPump {
    signals: mpsc::UnboundedSender<Signal>,
    stop: CancellationToken,
    task: JoinHandle<()>,
}

impl OutboxPump {
    /// Start delivering `outbox` over `link`; runs until `stop` is cancelled.
    pub fn start(
        state: StateStore,
        outbox: OutboxWriter,
        link: Arc<dyn Link>,
        config: ExecConfig,
        stop: CancellationToken,
    ) -> Self {
        let (signals, rx) = mpsc::unbounded_channel();
        let backoff = config.busy_backoff_base;
        let pump = Pump {
            state,
            outbox,
            link,
            config,
            signals: rx,
            stop: stop.clone(),
            session: None,
            held_until: None,
            retry_at: None,
            backoff,
            cursor: 0,
            pending: VecDeque::new(),
        };
        Self {
            signals,
            stop,
            task: tokio::spawn(pump.run()),
        }
    }

    /// A session started.
    pub fn connected(&self, info: SessionInfo) {
        let _ = self.signals.send(Signal::Connected(info));
    }

    /// Session `session` ended.
    pub fn disconnected(&self, session: u64) {
        let _ = self.signals.send(Signal::Disconnected(session));
    }

    /// The server answered `busy`.
    pub fn busy(&self, busy: &Busy) {
        let _ = self
            .signals
            .send(Signal::Busy(Duration::from_secs(u64::from(
                busy.retry_after_secs,
            ))));
    }

    /// The server receipted frames `ids` sent on `session`.
    pub fn receipt(&self, session: u64, ids: Vec<Uuid>) {
        let _ = self.signals.send(Signal::Receipt { session, ids });
    }

    /// Stop the pump; rows not receipted stay queued.
    pub async fn shutdown(self) {
        self.stop.cancel();
        if let Err(error) = self.task.await {
            tracing::error!(%error, "the outbox pump failed");
        }
    }
}

/// A row written to the socket on the current session and not yet deleted.
#[derive(Debug)]
struct Pending {
    id: i64,
    frame_id: Uuid,
    written_at: Instant,
    result_of: Option<Uuid>,
    receipted: bool,
}

struct Pump {
    state: StateStore,
    outbox: OutboxWriter,
    link: Arc<dyn Link>,
    config: ExecConfig,
    signals: mpsc::UnboundedReceiver<Signal>,
    stop: CancellationToken,
    session: Option<u64>,
    held_until: Option<Instant>,
    retry_at: Option<Instant>,
    backoff: Duration,
    /// Highest row id sent on the current session.
    cursor: i64,
    pending: VecDeque<Pending>,
}

impl Pump {
    async fn run(mut self) {
        let notify = Arc::clone(&self.outbox.notify);
        loop {
            if self.stop.is_cancelled() {
                return;
            }
            while let Ok(signal) = self.signals.try_recv() {
                self.apply(signal).await;
            }
            self.settle().await;
            self.resend_overdue().await;
            if self.can_send(Instant::now()) && self.send_batch().await {
                tokio::task::yield_now().await;
                continue;
            }
            let wake = self.next_wake();
            tokio::select! {
                biased;
                () = self.stop.cancelled() => return,
                signal = self.signals.recv() => match signal {
                    Some(signal) => self.apply(signal).await,
                    None => return,
                },
                () = notify.notified() => {}
                () = sleep_until(wake), if wake.is_some() => {}
            }
        }
    }

    fn can_send(&mut self, now: Instant) -> bool {
        if self.held_until.is_some_and(|t| now >= t) {
            self.held_until = None;
        }
        if self.retry_at.is_some_and(|t| now >= t) {
            self.retry_at = None;
        }
        self.session.is_some()
            && self.held_until.is_none()
            && self.retry_at.is_none()
            && self.has_room()
    }

    fn has_room(&self) -> bool {
        self.pending.len() < self.config.max_in_flight.max(1)
    }

    fn next_wake(&self) -> Option<Instant> {
        let resend = self
            .pending
            .front()
            .map(|p| p.written_at + self.config.resend_after);
        [resend, self.held_until, self.retry_at]
            .into_iter()
            .flatten()
            .min()
    }

    /// Forget what was sent on this session; the rows are sent again from the start. Rows
    /// written and not deleted count one more delivery attempt.
    async fn rewind(&mut self) {
        if let Some(last) = self.pending.back()
            && let Err(error) = self.outbox.outbox.record_attempt(last.id).await
        {
            tracing::warn!(%error, "cannot count outbox delivery attempts");
        }
        self.pending.clear();
        self.cursor = 0;
    }

    async fn apply(&mut self, signal: Signal) {
        match signal {
            Signal::Connected(info) => {
                self.rewind().await;
                self.session = Some(info.session);
                self.held_until = None;
                self.retry_at = None;
                if info.welcome.db_restored_since_last_session {
                    self.replay_after_restore().await;
                }
            }
            Signal::Disconnected(session) => {
                if self.session == Some(session) {
                    self.session = None;
                    self.rewind().await;
                }
            }
            Signal::Busy(retry_after) => {
                let delay = retry_after
                    .max(self.backoff)
                    .min(self.config.busy_backoff_cap);
                self.backoff = self
                    .backoff
                    .saturating_mul(2)
                    .min(self.config.busy_backoff_cap);
                self.held_until = Some(Instant::now() + delay);
                self.rewind().await;
                tracing::info!(
                    delay_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                    "the server is busy; holding the outbox"
                );
            }
            Signal::Receipt { session, ids } => {
                if self.session != Some(session) {
                    return;
                }
                let ids: HashSet<Uuid> = ids.into_iter().collect();
                for pending in &mut self.pending {
                    if ids.contains(&pending.frame_id) {
                        pending.receipted = true;
                    }
                }
            }
        }
    }

    async fn replay_after_restore(&self) {
        let replayed = match self.state.journal.reset_acknowledgements().await {
            Ok(_) => requeue_unacknowledged(&self.state, &self.outbox).await,
            Err(error) => Err(error),
        };
        match replayed {
            Ok(count) => tracing::info!(
                count,
                "the server restored its database; replaying journal results"
            ),
            Err(error) => {
                tracing::error!(%error, "cannot replay journal results after a server restore");
            }
        }
    }

    /// Delete the receipted rows at the front of the queue and record their results as
    /// delivered in the journal.
    async fn settle(&mut self) {
        let mut rows = Vec::new();
        let mut results = Vec::new();
        while let Some(front) = self.pending.pop_front() {
            if !front.receipted {
                self.pending.push_front(front);
                break;
            }
            rows.push(front.id);
            results.extend(front.result_of);
        }
        if rows.is_empty() {
            return;
        }
        if let Err(error) = self.outbox.outbox.remove(&rows).await {
            tracing::error!(%error, "cannot remove delivered outbox rows");
            // The rows stay queued and are sent again; the server treats them as repeats.
            self.rewind().await;
            self.retry_at = Some(Instant::now() + SEND_RETRY);
            return;
        }
        self.backoff = self.config.busy_backoff_base;
        let at = unix_now();
        for id in results {
            if let Err(error) = self.state.journal.acknowledge(&id.to_string(), at).await {
                tracing::warn!(%error, command = %id, "cannot record a delivered result");
            }
        }
    }

    /// Send everything again when the oldest row waiting for a receipt waited too long: the
    /// server withheld it (it could not store it) or the receipt was lost.
    async fn resend_overdue(&mut self) {
        let overdue = self
            .pending
            .front()
            .is_some_and(|p| Instant::now() >= p.written_at + self.config.resend_after);
        if overdue {
            tracing::debug!("no receipt from the server in time; sending the outbox again");
            self.rewind().await;
        }
    }

    /// Send the next batch; `true` when more rows may be waiting.
    async fn send_batch(&mut self) -> bool {
        let rows = match self
            .outbox
            .outbox
            .peek_after(self.cursor, self.config.batch)
            .await
        {
            Ok(rows) => rows,
            Err(error) => {
                tracing::error!(%error, "cannot read the outbox");
                self.retry_at = Some(Instant::now() + SEND_RETRY);
                return false;
            }
        };
        let full = i64::try_from(rows.len()).is_ok_and(|n| n >= self.config.batch);
        for row in rows {
            if !self.has_room() {
                return false;
            }
            let Ok(body) = serde_json::from_str::<Body>(&row.envelope_json) else {
                tracing::error!(row = row.id, "dropping an unreadable outbox row");
                self.discard(row.id).await;
                continue;
            };
            let result_of = match &body {
                Body::Result(result) => {
                    if self.superseded(result).await {
                        tracing::debug!(command = %result.command_id, "dropping a superseded result");
                        self.discard(row.id).await;
                        continue;
                    }
                    Some(result.command_id)
                }
                _ => None,
            };
            match self.link.send(body, None).await {
                Ok(delivery) if Some(delivery.session) == self.session => {
                    self.cursor = row.id;
                    self.pending.push_back(Pending {
                        id: row.id,
                        frame_id: delivery.frame_id,
                        written_at: Instant::now(),
                        result_of,
                        receipted: false,
                    });
                }
                // Written on a session the pump has not heard of yet: wait for its
                // `Connected`, which sends everything again on it.
                Ok(_) => {
                    self.rewind().await;
                    self.retry_at = Some(Instant::now() + SEND_RETRY);
                    return false;
                }
                Err(SendError::Invalid(reason)) => {
                    tracing::error!(row = row.id, %reason, "dropping an outbox row the protocol refuses");
                    self.discard(row.id).await;
                }
                Err(SendError::NotWovenMessage) => {
                    tracing::error!(
                        row = row.id,
                        "dropping an outbox row that is not a Woven message"
                    );
                    self.discard(row.id).await;
                }
                Err(SendError::NotConnected | SendError::SessionEnded) => {
                    self.retry_at = Some(Instant::now() + SEND_RETRY);
                    return false;
                }
            }
            // A `busy` or a session change that arrived meanwhile ends the batch at once; the
            // next one starts again from the rewound cursor.
            let mut changed = false;
            while let Ok(signal) = self.signals.try_recv() {
                changed |= !matches!(signal, Signal::Receipt { .. });
                self.apply(signal).await;
            }
            if changed {
                return true;
            }
        }
        full
    }

    /// Remove a row that will never be sent; the cursor moves past it.
    async fn discard(&mut self, id: i64) {
        if let Err(error) = self.outbox.outbox.delete(id).await {
            tracing::error!(%error, row = id, "cannot remove an outbox row");
        }
        self.cursor = self.cursor.max(id);
    }

    /// Whether the journal no longer stands behind `result`: the command was reopened and
    /// runs again, or its stored result changed. A pruned entry is still sent.
    async fn superseded(&self, result: &CommandResult) -> bool {
        match self.state.journal.get(&result.command_id.to_string()).await {
            Ok(Some(entry)) => match entry.result_json.as_deref() {
                None => true,
                Some(json) => serde_json::from_str::<CommandResult>(json)
                    .map_or(true, |stored| &stored != result),
            },
            Ok(None) | Err(_) => false,
        }
    }
}

async fn sleep_until(at: Option<Instant>) {
    if let Some(at) = at {
        tokio::time::sleep_until(at).await;
    }
}
