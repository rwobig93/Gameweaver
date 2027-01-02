//! What Woven reports about servers, and pending deletions.
//!
//! - `server_state` events from a server's own host update its actual state and are
//!   published on `server:{id}` with the state that was stored, never a fixed one. Events
//!   from another host, or for unknown servers, are ignored here; the command queue audits
//!   them. Woven puts the reason (`user`, `reconcile`, `crash`, `boot`, `host_reboot`,
//!   `reattached`) in `detail`, stored as the state reason.
//! - A change into `crashed` or `failed` announces a `server_crashed`
//!   event to the server's owner, to the accounts watching it that can still view it and to
//!   the owner's personal channels, at most once per [`NOTICE_INTERVAL`] per server.
//! - When an install or update succeeds, the installed build is stored and a server that had
//!   no files yet is stopped, which makes it startable: Woven reports states only when it
//!   starts or stops a server. The inventory of a host, sent on every connection, repeats the
//!   installed builds, so a result missed here is caught up with.
//! - When the uninstall a deletion waits for succeeds, the server is removed; when it fails,
//!   the deletion is given up and the server stays.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use gw_db::DbError;
use gw_db::repo::commands::{self as states, CommandRepo};
use gw_db::repo::game_servers::{ACTUAL_STATES, GameServerRepo, GameServerRow};
use gw_protocol::browser::{EventPayload, NotificationLevel};
use gw_protocol::envelope::Body;
use gw_protocol::event::{Event, ResultData};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::service::ServerService;
use crate::auth::{now, timestamp};
use crate::events::{EventBus, Topic};
use crate::notifications::Notifier;
use crate::notifications::audience::Recipients;
use crate::notifications::dispatch::Dispatcher;
use crate::notifications::event::{EventKind, NotifyEvent};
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
    let mut inventories = service
        .woven
        .hub()
        .subscribe_inbound(InboundKind::Inventory);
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
                frame = inventories.recv() => {
                    let Some(frame) = frame else { break };
                    on_inventory(&service, &frame).await;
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
        degraded_steps,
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
    match service.repo.set_degraded_steps(&id, degraded_steps).await {
        Ok(()) | Err(DbError::NotFound) => {}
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

impl ServerService {
    /// The dispatcher announcing events of this service's servers.
    pub(super) fn dispatcher(&self) -> Dispatcher {
        Dispatcher::new(
            self.db.clone(),
            Notifier::new(self.db.clone(), Arc::clone(&self.events)),
            self.email.get().cloned(),
        )
    }

    /// Announce `event` about `row` to the owner and the accounts watching it that can still view
    /// it; the owner's personal channels get it too.
    pub(super) async fn announce(&self, row: &GameServerRow, event: &NotifyEvent) {
        match Recipients::new(self.db.clone()).server(row).await {
            Ok(audience) => {
                audience.announce(&self.dispatcher(), event).await;
            }
            Err(error) => {
                tracing::warn!(%error, server = %row.id, "cannot find whom to notify about a server");
            }
        }
    }
}

async fn notify_failure(service: &ServerService, row: &GameServerRow, exit_code: Option<i32>) {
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
    let event = NotifyEvent {
        kind: EventKind::ServerCrashed,
        level,
        title: format!("Server {} {what}", row.name),
        body,
        link: Some(format!("/servers/{}", row.id)),
    };
    service.announce(row, &event).await;
}

/// Store the builds a host lists for its own servers.
async fn on_inventory(service: &ServerService, inbound: &Inbound) {
    let Body::Event(Event::Inventory(inventory)) = &inbound.envelope.body else {
        return;
    };
    for installed in &inventory.servers {
        if let Some(build) = installed.version.as_deref() {
            let id = installed.server_id.to_string();
            note_installed(service, &id, &inbound.host_id, build).await;
        }
    }
}

/// The host `host_id` holds `build` of server `id`: store it, make a server that had no files
/// startable and publish the change.
async fn note_installed(service: &ServerService, id: &str, host_id: &str, build: &str) {
    match service.repo.get(id).await {
        Ok(row) if row.host_id == host_id => {}
        Ok(_) | Err(DbError::NotFound) => return,
        Err(error) => {
            tracing::warn!(%error, server = %id, "cannot read an installed server");
            return;
        }
    }
    match service
        .repo
        .set_installed(id, build, &timestamp(now()))
        .await
    {
        Ok(false) => {}
        Ok(true) => {
            if let Ok(row) = service.repo.get(id).await {
                publish(&service.events, &row);
            }
        }
        Err(error) => {
            tracing::warn!(%error, server = %id, "cannot record an installed server");
        }
    }
}

/// Store the build a finished install or update left on the host.
async fn settle_install(service: &ServerService, done: &Finished) {
    let Some(
        ResultData::ManualInstalled { build_version, .. }
        | ResultData::SteamInstalled { build_version, .. },
    ) = &done.data
    else {
        return;
    };
    match service.commands().repo().get(&done.command_id).await {
        Ok(Some(row)) => {
            if let Some(server) = &row.server_id {
                note_installed(service, server, &row.host_id, build_version).await;
            }
        }
        Ok(None) => {}
        Err(error) => {
            tracing::warn!(%error, command = %done.command_id, "cannot read a finished install");
        }
    }
}

/// A command finished: record what it installed and settle the deletion that waited for it, if
/// any.
async fn on_finished(service: &ServerService, done: &Finished) {
    if done.state == states::SUCCEEDED {
        settle_install(service, done).await;
    }
    match service.repo.profiles_in_transit().await {
        Ok(open) if open.contains(&done.command_id) => {
            settle_profile(service, &done.command_id).await;
        }
        Ok(_) if done.state != states::SUCCEEDED => {
            if let Err(error) = service.start_given_up(&done.command_id).await {
                tracing::warn!(%error, command = %done.command_id, "cannot read a command that did not succeed");
            }
        }
        Ok(_) => {}
        Err(error) => {
            tracing::warn!(%error, "cannot list the definitions on their way to hosts");
        }
    }
    if done.state == states::SUCCEEDED
        && let Err(error) = service.repo.note_configured(Some(&done.command_id)).await
    {
        tracing::warn!(%error, command = %done.command_id, "cannot record a configured server");
    }
    match service.repo.by_delete_command(&done.command_id).await {
        Ok(Some(row)) => settle(service, &row, done.state).await,
        Ok(None) => {}
        Err(error) => {
            tracing::warn!(%error, command = %done.command_id, "cannot look up a deletion");
        }
    }
}

/// Record what the host holds after `command`, which carries a definition, finished.
async fn settle_profile(service: &ServerService, command: &str) {
    if let Err(error) = service.settle_profile(command).await {
        tracing::warn!(%error, %command, "cannot record the definition a host holds");
    }
}

/// What [`on_finished`] records about profiles, for every command that finished unseen.
async fn sweep_profiles(service: &ServerService) {
    if let Err(error) = service.repo.note_configured(None).await {
        tracing::warn!(%error, "cannot record the configured servers");
    }
    let commands = match service.repo.profiles_in_transit().await {
        Ok(commands) => commands,
        Err(error) => {
            tracing::warn!(%error, "cannot list the definitions on their way to hosts");
            return;
        }
    };
    for command in commands {
        settle_profile(service, &command).await;
    }
}

/// Settle every deletion whose uninstall already finished and every definition whose install or
/// update did, for results missed while this task was behind or not running.
async fn sweep(service: &ServerService) {
    sweep_profiles(service).await;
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
                        crate::audit::summary::label(&row.name),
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
            crate::audit::summary::label(&row.name)
        ),
    );
    if let Ok(after) = service.repo.get(&row.id).await {
        publish(&service.events, &after);
    }
}
