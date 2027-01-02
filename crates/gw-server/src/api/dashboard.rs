//! Dashboard summary under `/api/v1/dashboard`: counts and attention items over the servers,
//! hosts and activities the caller can see.
//!
//! Every figure comes from the same visibility rules as the lists, so the summary never
//! reveals an entity the caller could not open.

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::State;
use gw_db::repo::commands::{self as states, CommandFilter, CommandSort};
use gw_db::repo::game_servers::GameServerQuery;
use gw_db::repo::hosts::{HostRepo, HostTelemetryRepo, HostTelemetryRow, SqlHostRepo};
use serde::Serialize;
use utoipa::{OpenApi, ToSchema};

use super::hosts::summarize;
use super::jobs_activity::{LOOKUP_KINDS, changed_within};
use super::openapi::Unauthorized;
use crate::app::AppState;
use crate::error::ApiError;
use crate::rbac::{Authz, Policy, Routes, Scope};
use crate::woven::commands::visibility;

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(summary))]
pub(super) struct Doc;

/// How far back failed activities are counted; the dashboard links to the list with the same
/// window.
const FAILED_WINDOW_HOURS: u32 = 24;
/// Most attention items returned.
const MAX_ATTENTION: usize = 50;

/// Routes of the dashboard.
pub fn routes() -> Routes {
    Routes::new().get("/v1/dashboard/summary", summary, Policy::Authenticated)
}

/// Visible servers by state.
#[derive(Debug, Default, Serialize, ToSchema)]
struct ServerCounts {
    /// All visible servers.
    total: u64,
    /// Running servers.
    running: u64,
    /// Stopped servers.
    stopped: u64,
    /// Crashed or failed servers.
    crashed: u64,
    /// Installing or updating servers.
    updating: u64,
}

/// Visible hosts by connection.
#[derive(Debug, Default, Serialize, ToSchema)]
struct HostCounts {
    /// All visible hosts.
    total: u64,
    /// Connected hosts.
    online: u64,
    /// Enabled hosts that are not connected.
    offline: u64,
    /// Hosts with a newer Woven available.
    update_available: u64,
}

/// One thing that needs a look.
#[derive(Debug, Serialize, ToSchema)]
struct AttentionItem {
    /// `server_crashed`, `host_offline`, `activity_failed` or `host_update`.
    kind: &'static str,
    /// `server` or `host`.
    entity_kind: &'static str,
    /// Id of the server or host.
    entity_id: String,
    /// Name of the server or host.
    name: String,
    /// The state to show as a badge, such as `crashed`, `offline` or `failed`.
    status: String,
    /// Why it is listed, in a sentence.
    reason: String,
    /// When it happened, when known.
    #[schema(required = true)]
    at: Option<String>,
}

/// The dashboard figures.
#[derive(Debug, Serialize, ToSchema)]
pub struct DashboardSummary {
    /// Servers by state.
    servers: ServerCounts,
    /// Hosts by connection.
    hosts: HostCounts,
    /// Activities that have not finished.
    running_activities: u64,
    /// Activities that failed in the last 24 hours.
    failed_activities_24h: u64,
    /// Things that need action, most urgent first, at most 50.
    attention: Vec<AttentionItem>,
}

/// Counts and attention items over what the caller can see: servers by state, hosts online
/// and offline, unfinished activities, and crashed servers, offline hosts, failed activities
/// of the last 24 hours and hosts with an update available. Activities that only read from a
/// host, such as file lists, are not counted.
#[utoipa::path(
    get,
    path = "/api/v1/dashboard/summary",
    operation_id = "dashboard_summary",
    tag = "dashboard",
    security(("session_cookie" = [])),
    responses((status = 200, description = "The summary", body = DashboardSummary), Unauthorized),
)]
async fn summary(
    State(state): State<AppState>,
    authz: Authz,
) -> Result<Json<DashboardSummary>, ApiError> {
    let mut servers = ServerCounts::default();
    let mut hosts = HostCounts::default();
    let mut attention = Vec::new();
    let mut names: BTreeMap<String, String> = BTreeMap::new();

    for row in state
        .servers()?
        .visible(&authz, &GameServerQuery::all())
        .await?
    {
        servers.total += 1;
        names.insert(row.id.clone(), row.name.clone());
        match row.actual_state.as_str() {
            "running" => servers.running += 1,
            "stopped" => servers.stopped += 1,
            "installing" | "updating" => servers.updating += 1,
            "crashed" | "failed" => {
                servers.crashed += 1;
                attention.push(AttentionItem {
                    kind: "server_crashed",
                    entity_kind: "server",
                    entity_id: row.id,
                    name: row.name,
                    reason: match row.state_reason.as_deref() {
                        Some(reason) => format!("The server {} ({reason})", row.actual_state),
                        None => format!("The server {}", row.actual_state),
                    },
                    status: row.actual_state,
                    at: row.state_changed_at,
                });
            }
            _ => {}
        }
    }

    let repo = SqlHostRepo::new(state.db()?.clone());
    let extras: BTreeMap<String, HostTelemetryRow> = repo
        .list_telemetry()
        .await
        .map_err(ApiError::internal)?
        .into_iter()
        .map(|e| (e.id.clone(), e))
        .collect();
    for row in repo.list().await.map_err(ApiError::internal)? {
        if !authz.can_view(&Scope::host(row.id.clone())) {
            continue;
        }
        let Some(extra) = extras.get(&row.id) else {
            continue;
        };
        let host = summarize(&state, row, extra)?;
        hosts.total += 1;
        names.insert(host.id.clone(), host.name.clone());
        match host.status {
            "online" => hosts.online += 1,
            "offline" => {
                hosts.offline += 1;
                attention.push(AttentionItem {
                    kind: "host_offline",
                    entity_kind: "host",
                    entity_id: host.id.clone(),
                    name: host.name.clone(),
                    status: "offline".into(),
                    reason: "The host is not connected".into(),
                    at: host.last_seen_at.clone(),
                });
            }
            _ => {}
        }
        if host.update_available {
            hosts.update_available += 1;
            attention.push(AttentionItem {
                kind: "host_update",
                entity_kind: "host",
                entity_id: host.id,
                name: host.name,
                status: host.status.into(),
                reason: "A Woven update is available".into(),
                at: None,
            });
        }
    }

    let commands = state.woven()?.commands();
    // The same filters as the activity list behind each tile.
    let matching = |states: &[&str], since: Option<String>, limit: u64| CommandFilter {
        visibility: visibility(&authz),
        server_id: None,
        host_id: None,
        states: states.iter().map(|s| (*s).to_owned()).collect(),
        since,
        kind: None,
        exclude_kinds: LOOKUP_KINDS.iter().map(|k| (*k).to_owned()).collect(),
        q: None,
        sort: CommandSort::Updated,
        descending: true,
        offset: 0,
        limit,
    };
    let (_, running_activities) = commands
        .list(&matching(states::OPEN, None, 1))
        .await
        .map_err(ApiError::internal)?;
    let (failed, failed_activities_24h) = commands
        .list(&matching(
            &[states::FAILED],
            Some(changed_within(FAILED_WINDOW_HOURS)),
            MAX_ATTENTION as u64,
        ))
        .await
        .map_err(ApiError::internal)?;
    for row in failed {
        let (entity_kind, entity_id) = match &row.server_id {
            Some(server) => ("server", server.clone()),
            None => ("host", row.host_id.clone()),
        };
        attention.push(AttentionItem {
            kind: "activity_failed",
            entity_kind,
            name: names.get(&entity_id).cloned().unwrap_or_default(),
            entity_id,
            status: "failed".into(),
            reason: row
                .message
                .unwrap_or_else(|| format!("{} failed", row.kind)),
            at: Some(row.updated_at),
        });
    }

    attention.truncate(MAX_ATTENTION);
    Ok(Json(DashboardSummary {
        servers,
        hosts,
        running_activities,
        failed_activities_24h,
        attention,
    }))
}
