//! What Woven reports about servers, and pending deletions.
//!
//! - `server_state` events from a server's own host update its actual state and are
//!   published on `server:{id}` with the state that was stored, never a fixed one. Events
//!   from another host, or for unknown servers, are ignored here; the command queue audits
//!   them. Woven puts the reason (`user`, `reconcile`, `crash`, `boot`, `host_reboot`,
//!   `reattached`) in `detail`, stored as the state reason.
//! - A change into `crashed` or `failed` notifies the owner and every account granted
//!   `server.view` on the server or its host, at most once per [`NOTICE_INTERVAL`] per server.
//! - When the uninstall a deletion waits for succeeds, the server is removed; when it fails,
//!   the deletion is given up and the server stays.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use gw_db::DbError;
use gw_db::repo::commands::{self as states, CommandRepo};
use gw_db::repo::game_servers::{ACTUAL_STATES, GameServerRepo, GameServerRow};
use gw_db::repo::grants::{GrantPrincipal, GrantRepo, SqlGrantRepo};
use gw_protocol::browser::{EventPayload, NotificationLevel};
use gw_protocol::envelope::Body;
use gw_protocol::event::Event;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::service::ServerService;
use crate::auth::{now, timestamp};
use crate::events::{EventBus, Topic};
use crate::notifications::{NewNotification, Notifier};
use crate::rbac::{Permission, ScopeKind, Verb};
use crate::woven::commands::Finished;
use crate::woven::hub::{Inbound, InboundKind};

/// Shortest time between two failure notifications of one server.
pub const NOTICE_INTERVAL: Duration = Duration::from_mins(10);

/// Remembers when each server last caused a failure notification.
#[derive(Debug, Default)]
pub struct NoticeThrottle {
    last: Mutex<HashMap<String, Instant>>,
}

impl NoticeThrottle {
    /// Whether server `id` may notify now; records the time when it may.
    pub fn admit(&self, id: &str) -> bool {
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        let at = Instant::now();
        last.retain(|_, seen| at.duration_since(*seen) < NOTICE_INTERVAL);
        if last.contains_key(id) {
            return false;
        }
        last.insert(id.to_owned(), at);
        true
    }
}

/// Publish the stored state of `row` on its topic.
pub fn publish(events: &EventBus, row: &GameServerRow) {
    send(events, row, false);
}

fn send(events: &EventBus, row: &GameServerRow, removed: bool) {
    let payload = EventPayload::ServerState {
        state: row.actual_state.clone(),
        desired_state: row.desired_state.clone(),
        reason: row.state_reason.clone(),
        deleting: row.delete_requested_at.is_some(),
        removed,
        at: row
            .state_changed_at
            .clone()
            .unwrap_or_else(|| row.updated_at.clone()),
    };
    if let Err(error) = events.publish(&Topic::server(&row.id), payload) {
        tracing::debug!(%error, server = %row.id, "cannot publish server state");
    }
}

/// The wire name of a reported state, when the table accepts it.
fn state_name(state: gw_protocol::event::ServerRunState) -> Option<&'static str> {
    let value = serde_json::to_value(state).ok()?;
    let name = value.as_str()?;
    ACTUAL_STATES.iter().copied().find(|known| *known == name)
}

/// Handle Woven's reports until `shutdown` fires.
pub fn start(service: Arc<ServerService>, shutdown: CancellationToken) -> JoinHandle<()> {
    let mut reports = service
        .woven
        .hub()
        .subscribe_inbound(InboundKind::ServerState);
    let mut finished = service.commands().subscribe_finished();
    tokio::spawn(async move {
        sweep(&service).await;
        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                frame = reports.recv() => {
                    let Some(frame) = frame else { break };
                    if let Err(error) = on_state(&service, &frame).await {
                        frame.withhold();
                        tracing::warn!(%error, host = %frame.host_id, "cannot store a server state");
                    }
                }
                done = finished.recv() => match done {
                    Ok(done) => on_finished(&service, &done).await,
                    Err(broadcast::error::RecvError::Lagged(_)) => sweep(&service).await,
                    Err(broadcast::error::RecvError::Closed) => break,
                },
            }
        }
    })
}

/// Store a state report of a server from its own host and publish what was stored.
pub async fn on_state(service: &ServerService, inbound: &Inbound) -> Result<(), DbError> {
    let Body::Event(Event::ServerState {
        server_id,
        state,
        detail,
        exit_code,
        ..
    }) = &inbound.envelope.body
    else {
        return Ok(());
    };
    let id = server_id.to_string();
    let before = match service.repo.get(&id).await {
        Ok(row) => row,
        Err(DbError::NotFound) => return Ok(()),
        Err(other) => return Err(other),
    };
    if before.host_id != inbound.host_id {
        return Ok(());
    }
    let Some(name) = state_name(*state) else {
        return Ok(());
    };
    match service
        .repo
        .set_actual(&id, name, detail.as_deref(), &timestamp(now()))
        .await
    {
        Ok(()) => {}
        Err(DbError::NotFound) => return Ok(()),
        Err(other) => return Err(other),
    }
    let after = match service.repo.get(&id).await {
        Ok(row) => row,
        Err(DbError::NotFound) => return Ok(()),
        Err(other) => return Err(other),
    };
    publish(&service.events, &after);
    let failed = matches!(after.actual_state.as_str(), "crashed" | "failed");
    if failed
        && before.actual_state != after.actual_state
        && after.delete_requested_at.is_none()
        && service.notices.admit(&id)
    {
        notify_failure(service, &after, *exit_code).await;
    }
    Ok(())
}

/// The owner and every account granted `server.view` on the server or its host.
async fn recipients(
    service: &ServerService,
    row: &GameServerRow,
) -> Result<BTreeSet<String>, DbError> {
    let grants = SqlGrantRepo::new(service.db.clone());
    let mut users: BTreeSet<String> = row.owner_id.iter().cloned().collect();
    for (kind, id) in [
        (ScopeKind::Server, &row.id),
        (ScopeKind::Host, &row.host_id),
    ] {
        for grant in grants.for_scope(kind.as_str(), id).await? {
            let GrantPrincipal::User(user) = &grant.principal else {
                continue;
            };
            let views = Permission::parse(&grant.permission)
                .is_some_and(|p| p.verbs_at(Some(kind)).contains(&Verb::ServerView));
            if views {
                users.insert(user.clone());
            }
        }
    }
    Ok(users)
}

async fn notify_failure(service: &ServerService, row: &GameServerRow, exit_code: Option<i32>) {
    let users = match recipients(service, row).await {
        Ok(users) => users,
        Err(error) => {
            tracing::warn!(%error, server = %row.id, "cannot find whom to notify about a server");
            return;
        }
    };
    let (level, what) = if row.actual_state == "failed" {
        (NotificationLevel::Error, "failed")
    } else {
        (NotificationLevel::Warning, "crashed")
    };
    let mut body = match row.state_reason.as_deref() {
        Some(reason) if !reason.is_empty() => format!("Reason: {reason}"),
        _ => String::new(),
    };
    if let Some(code) = exit_code {
        if !body.is_empty() {
            body.push_str(". ");
        }
        body.push_str("Exit code ");
        body.push_str(&code.to_string());
    }
    let notifier = Notifier::new(service.db.clone(), Arc::clone(&service.events));
    for user in users {
        let note = NewNotification::new(user, level, format!("Server {} {what}", row.name))
            .body(body.clone())
            .link(format!("/servers/{}", row.id));
        if let Err(error) = notifier.notify(note).await {
            tracing::warn!(%error, server = %row.id, "cannot notify about a server");
        }
    }
}

/// A command finished: settle the deletion that waited for it, if any.
async fn on_finished(service: &ServerService, done: &Finished) {
    match service.repo.by_delete_command(&done.command_id).await {
        Ok(Some(row)) => settle(service, &row, done.state).await,
        Ok(None) => {}
        Err(error) => {
            tracing::warn!(%error, command = %done.command_id, "cannot look up a deletion");
        }
    }
}

/// Settle every deletion whose uninstall already finished, for results missed while this
/// task was behind or not running.
async fn sweep(service: &ServerService) {
    let pending = match service.repo.deleting().await {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "cannot list pending server deletions");
            return;
        }
    };
    for row in pending {
        let Some(command) = &row.delete_command_id else {
            continue;
        };
        match service.commands().repo().get(command).await {
            Ok(Some(found)) if !states::OPEN.contains(&found.state.as_str()) => {
                let state = states::STATES
                    .iter()
                    .copied()
                    .find(|s| *s == found.state)
                    .unwrap_or(states::FAILED);
                settle(service, &row, state).await;
            }
            Ok(Some(_)) => {}
            Ok(None) => settle(service, &row, states::EXPIRED).await,
            Err(error) => {
                tracing::warn!(%error, server = %row.id, "cannot read a deletion's uninstall");
            }
        }
    }
}

async fn settle(service: &ServerService, row: &GameServerRow, state: &str) {
    if state == states::SUCCEEDED {
        match service.remove(row, row.delete_backups).await {
            Ok(()) => {
                send(&service.events, row, true);
                service.audit_system(
                    "server.removed",
                    &row.id,
                    format!(
                        "removed server {}{}",
                        row.name,
                        if row.delete_backups {
                            " and its backups"
                        } else {
                            ", backups kept"
                        }
                    ),
                );
            }
            Err(error) => {
                tracing::warn!(%error, server = %row.id, "cannot remove an uninstalled server");
            }
        }
        return;
    }
    let reason = format!("uninstall {state}");
    if let Err(error) = service
        .repo
        .clear_deleting(&row.id, &reason, &timestamp(now()))
        .await
    {
        tracing::warn!(%error, server = %row.id, "cannot give up a deletion");
        return;
    }
    service.audit_system(
        "server.delete_failed",
        &row.id,
        format!(
            "the uninstall of server {} ended {state}; the server stays",
            row.name
        ),
    );
    if let Ok(after) = service.repo.get(&row.id).await {
        publish(&service.events, &after);
    }
}
