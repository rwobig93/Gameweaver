//! Moves queued commands to Woven and feeds Woven's answers to the queue.
//!
//! Dispatch runs per host, in one task at a time per host: a wake-up while the host's task
//! is busy makes it run once more. A host is woken when a command is queued or requeued, when
//! a command finishes (the next mutating command of its server may go) and when its session
//! starts. Each queued command is claimed with one compare-and-set update; a claim refused by
//! the one-active-mutating-command index leaves the command queued.
//!
//! [`start`] subscribes to the hub's `ack`, `progress`, `result`, `heartbeat` and
//! `server_state` frames and to presence, and handles them in one task. The handlers only
//! write to the database, so they keep up with the hub's stall limit. A frame is receipted
//! to Woven when its handler is done with it; one whose handler failed is withheld so Woven
//! sends it again. While ingest is closed, `result` and `progress` frames are withheld
//! unhandled and the host is answered `busy`.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::PoisonError;
use std::time::Duration;

use gw_db::DbError;
use gw_db::repo::commands::{self as states, ClaimOutcome, CommandRepo, CommandRow, Finish};
use gw_protocol::command::{Command, CommandKind, Sensitive};
use gw_protocol::envelope::Body;
use gw_protocol::event::{Busy, BusyReason};
use gw_protocol::limits::MAX_LEASE_SECS;
use secrecy::ExposeSecret;
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use uuid::Uuid;

use super::commands::{CommandService, after, at_text, lease, policy, stored_kind};
use super::hub::{Inbound, InboundKind, Outbound, SendError};
use crate::auth::now;
use crate::crypto::SecretBinding;
use crate::servers::launch_values::drop_unknown_values;

/// Queued commands read per host and query.
const DISPATCH_BATCH: u32 = 64;
/// Seconds Woven waits before sending frames again that the closed ingest refused.
pub const INGEST_RETRY_SECS: u32 = 5;
/// A host is told `busy` at most this often while ingest is closed.
const BUSY_INTERVAL: Duration = Duration::from_secs(1);

/// What happened to one queued command.
enum Dispatched {
    /// Sent to Woven.
    Sent,
    /// Moved to a final state instead.
    Finished,
    /// Left queued: taken by another dispatcher or its server is busy.
    Skipped,
    /// The host went offline; the command is queued again.
    Offline,
}

fn simple_finish(state: &'static str, code: &str, message: &str) -> Finish {
    Finish {
        state,
        at: at_text(now()),
        error_code: Some(code.to_owned()),
        message: Some(message.to_owned()),
        result_json: None,
        completed_after_expiry: false,
    }
}

impl CommandService {
    /// Dispatch the queued commands of `host_id` in a background task. Several wake-ups
    /// while the task runs make it run once more, never concurrently.
    pub fn wake(self: &Arc<Self>, host_id: &str) {
        if self.shutdown.is_cancelled() {
            return;
        }
        {
            let mut pending = self
                .wakeups
                .pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(again) = pending.get_mut(host_id) {
                *again = true;
                return;
            }
            pending.insert(host_id.to_owned(), false);
        }
        let (service, host) = (Arc::clone(self), host_id.to_owned());
        self.tasks.spawn(async move {
            loop {
                if let Err(error) = service.dispatch_host(&host).await {
                    tracing::warn!(%error, host = %host, "cannot dispatch commands");
                }
                let mut pending = service
                    .wakeups
                    .pending
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                match pending.get_mut(&host) {
                    Some(again) if *again && !service.shutdown.is_cancelled() => *again = false,
                    _ => {
                        pending.remove(&host);
                        break;
                    }
                }
            }
        });
    }

    /// Send every queued command of `host_id` that may go now: commands that never wait,
    /// and the oldest queued mutating command of each server without an active one. Returns
    /// how many were sent.
    pub async fn dispatch_host(self: &Arc<Self>, host_id: &str) -> Result<u32, DbError> {
        let mut sent = 0;
        loop {
            if self.shutdown.is_cancelled() || !self.hub.is_online(host_id) {
                return Ok(sent);
            }
            let mut candidates = self
                .repo
                .queued_unserialized(host_id, DISPATCH_BATCH)
                .await?;
            candidates.extend(self.repo.queued_heads(host_id, DISPATCH_BATCH).await?);
            candidates.sort_by(|a, b| a.id.cmp(&b.id));
            let mut progressed = false;
            for row in candidates {
                match self.dispatch_one(&row).await? {
                    Dispatched::Sent => {
                        sent += 1;
                        progressed = true;
                    }
                    Dispatched::Finished => progressed = true,
                    Dispatched::Skipped => {}
                    Dispatched::Offline => return Ok(sent),
                }
            }
            if !progressed {
                return Ok(sent);
            }
        }
    }

    async fn dispatch_one(self: &Arc<Self>, row: &CommandRow) -> Result<Dispatched, DbError> {
        let at = now();
        let stamp = at_text(at);
        if row
            .expires_at
            .as_deref()
            .is_some_and(|e| e < stamp.as_str())
        {
            let expired = simple_finish(
                states::EXPIRED,
                "lease_expired",
                "the activity was not delivered before its deadline",
            );
            self.finish(row, &[states::QUEUED], expired, None).await?;
            return Ok(Dispatched::Finished);
        }
        let (Some(kind), Ok(command_id)) = (stored_kind(row), Uuid::parse_str(&row.id)) else {
            let broken = simple_finish(
                states::FAILED,
                "invalid_command",
                "the stored command is unreadable",
            );
            self.finish(row, &[states::QUEUED], broken, None).await?;
            return Ok(Dispatched::Finished);
        };
        let rules = policy(&kind);
        let deadline = rules.dispatch_deadline.map(|d| at_text(after(at, d)));
        let mut lease_until = deadline
            .clone()
            .unwrap_or_else(|| at_text(after(at, lease())));
        if let Some(expires) = &row.expires_at
            && *expires < lease_until
        {
            lease_until.clone_from(expires);
        }
        match self
            .repo
            .claim(&row.id, &stamp, &lease_until, deadline.as_deref())
            .await?
        {
            ClaimOutcome::Claimed => {}
            ClaimOutcome::Lost | ClaimOutcome::Busy => return Ok(Dispatched::Skipped),
        }
        if let Some(hook) = self.hooks.pre_dispatch(&row.kind)
            && let Err(refusal) = hook.authorize(row).await
        {
            let refused = simple_finish(states::FAILED, &refusal.code, &refusal.message);
            self.finish(row, &[states::DISPATCHED], refused, None)
                .await?;
            return Ok(Dispatched::Finished);
        }
        let Some(mut kind) = self.resolve(row, kind).await? else {
            let missing = simple_finish(
                states::FAILED,
                "payload_unavailable",
                "a secret of the command can no longer be read",
            );
            self.finish(row, &[states::DISPATCHED], missing, None)
                .await?;
            return Ok(Dispatched::Finished);
        };
        if let Some(presence) = self.hub.presence(&row.host_id) {
            drop_unknown_values(&mut kind, &presence.hello.woven_version);
        }
        // Both stamps are rounded the same way, so whole leases stay whole.
        let started = crate::auth::parse_timestamp(&stamp);
        let lease_secs = crate::auth::parse_timestamp(&lease_until)
            .zip(started)
            .map(|(end, start)| (end - start).whole_seconds())
            .and_then(|secs| u32::try_from(secs).ok())
            .unwrap_or(1)
            .clamp(1, MAX_LEASE_SECS);
        let attempt = u32::try_from(row.attempt + 1).unwrap_or(u32::MAX);
        let command = Command {
            command_id,
            lease_secs,
            attempt,
            kind,
        };
        match self
            .hub
            .send(&row.host_id, Outbound::new(Body::Command(command)))
            .await
        {
            Ok(()) => {
                let mut sent = row.clone();
                states::DISPATCHED.clone_into(&mut sent.state);
                sent.attempt += 1;
                sent.updated_at = stamp;
                self.publish(&sent);
                Ok(Dispatched::Sent)
            }
            Err(SendError::NotConnected | SendError::Backpressure) => {
                self.repo.release(&row.id, &at_text(now())).await?;
                Ok(Dispatched::Offline)
            }
            Err(SendError::NotServerMessage | SendError::Invalid(_)) => {
                let invalid = simple_finish(
                    states::FAILED,
                    "invalid_command",
                    "the command breaks a protocol limit",
                );
                self.finish(row, &[states::DISPATCHED], invalid, None)
                    .await?;
                Ok(Dispatched::Finished)
            }
        }
    }

    /// Put the sealed secret fields of `kind` back; `None` when one cannot be opened or the
    /// stored references do not match the command.
    async fn resolve(
        &self,
        row: &CommandRow,
        mut kind: CommandKind,
    ) -> Result<Option<CommandKind>, DbError> {
        let stored = self.repo.secret_ids(&row.id).await?;
        let mut fields = kind.sensitive_fields_mut();
        if fields.len() != stored.len() {
            return Ok(None);
        }
        for (index, field) in fields.iter_mut().enumerate() {
            let Some((position, secret_id)) = stored.get(index) else {
                return Ok(None);
            };
            let matches =
                usize::try_from(*position).is_ok_and(|p| p == index) && field.expose() == secret_id;
            if !matches {
                return Ok(None);
            }
            let column = format!("payload.{index}");
            match self
                .secrets
                .open(secret_id, &SecretBinding::new("commands", &row.id, &column))
                .await
            {
                Ok(value) => **field = Sensitive::new(value.expose_secret().to_owned()),
                Err(_) => return Ok(None),
            }
        }
        drop(fields);
        Ok(Some(kind))
    }
}

/// The running inbound handler task.
#[derive(Debug)]
pub struct DispatcherHandle {
    task: JoinHandle<()>,
    service: Arc<CommandService>,
}

impl DispatcherHandle {
    /// Wait for the handler task and the per-host dispatch tasks after shutdown fired.
    pub async fn join(self) {
        if let Err(error) = self.task.await {
            tracing::error!(%error, "woven command handler failed");
        }
        self.service.tasks.close();
        self.service.tasks.wait().await;
    }
}

async fn next(rx: &mut mpsc::Receiver<Arc<Inbound>>) -> Option<Arc<Inbound>> {
    rx.recv().await
}

/// Keeps `result` and `progress` frames out while ingest is closed: they are withheld, so
/// Woven keeps them, and their host is told `busy`.
#[derive(Debug, Default)]
struct IngestGate {
    told: HashMap<String, Instant>,
}

impl IngestGate {
    /// Whether `frame` may be handled now.
    fn admit(&mut self, service: &CommandService, kind: InboundKind, frame: &Inbound) -> bool {
        if service.ingest_open() {
            self.told.clear();
            return true;
        }
        if !matches!(kind, InboundKind::Result | InboundKind::Progress) {
            return true;
        }
        frame.withhold();
        let at = Instant::now();
        let due = self
            .told
            .get(&frame.host_id)
            .is_none_or(|last| at.duration_since(*last) >= BUSY_INTERVAL);
        if due {
            self.told.insert(frame.host_id.clone(), at);
            let busy = Outbound::new(Body::Busy(Busy {
                reason: BusyReason::Maintenance,
                retry_after_secs: INGEST_RETRY_SECS,
            }));
            if let Err(error) = service.hub.try_send(&frame.host_id, busy) {
                tracing::debug!(%error, host = %frame.host_id, "cannot tell Woven the ingest is closed");
            }
        }
        false
    }
}

/// Hand one Woven frame to its handler. A frame whose handler failed is withheld from the
/// receipt, so Woven sends it again.
async fn answer(
    service: &Arc<CommandService>,
    gate: &mut IngestGate,
    kind: InboundKind,
    frame: Arc<Inbound>,
) -> Result<(), DbError> {
    if !gate.admit(service, kind, &frame) {
        return Ok(());
    }
    let outcome = match kind {
        InboundKind::Result => service.on_result(&frame).await,
        InboundKind::Ack => service.on_ack(&frame).await,
        InboundKind::Progress => service.on_progress(&frame).await,
        InboundKind::Heartbeat => service.on_heartbeat(&frame).await,
        InboundKind::ServerState => service.on_server_state(&frame).await,
        _ => Ok(()),
    };
    if outcome.is_err() {
        frame.withhold();
    }
    outcome
}

/// Subscribe the queue to Woven's answers and presence and handle them until shutdown.
pub fn start(service: Arc<CommandService>) -> DispatcherHandle {
    let hub = Arc::clone(&service.hub);
    let mut acks = hub.subscribe_inbound(InboundKind::Ack);
    let mut progress = hub.subscribe_inbound(InboundKind::Progress);
    let mut results = hub.subscribe_inbound(InboundKind::Result);
    let mut heartbeats = hub.subscribe_inbound(InboundKind::Heartbeat);
    let mut server_states = hub.subscribe_inbound(InboundKind::ServerState);
    let mut presence = hub.subscribe_presence();
    let shutdown = service.shutdown.clone();
    let worker = Arc::clone(&service);
    let task = tokio::spawn(async move {
        let service = worker;
        for host in service.hub.online_hosts() {
            service.wake(&host);
        }
        let mut gate = IngestGate::default();
        loop {
            let outcome = tokio::select! {
                biased;
                () = shutdown.cancelled() => break,
                Some(frame) = next(&mut results) => answer(&service, &mut gate, InboundKind::Result, frame).await,
                Some(frame) = next(&mut acks) => answer(&service, &mut gate, InboundKind::Ack, frame).await,
                Some(frame) = next(&mut progress) => answer(&service, &mut gate, InboundKind::Progress, frame).await,
                Some(frame) = next(&mut heartbeats) => answer(&service, &mut gate, InboundKind::Heartbeat, frame).await,
                Some(frame) = next(&mut server_states) => answer(&service, &mut gate, InboundKind::ServerState, frame).await,
                change = presence.recv() => match change {
                    Ok(change) if change.online => service.on_connect(&change.host_id).await,
                    Ok(_) => Ok(()),
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        for host in service.hub.online_hosts() {
                            service.wake(&host);
                        }
                        Ok(())
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                },
                else => break,
            };
            if let Err(error) = outcome {
                tracing::warn!(%error, "cannot handle a Woven answer");
            }
        }
    });
    DispatcherHandle { task, service }
}
