//! Ports of game servers: change them and test whether they are reachable.
//!
//! Both routes need `server.edit` on the server; callers who cannot see it get 404. Ports come
//! from the host's port ranges (`PATCH /api/v1/hosts/{id}`), are never below 1024 and are
//! unique per host and transport. `PATCH` takes the server's version like the other settings
//! of a server. The reachability test asks the host which ports are in use and, when the
//! `ports.reachability_probe` setting is on, probes the host's own public addresses from the
//! panel; it lists firewall commands for the host's operating system and changes nothing.

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::Response;
use gw_gamedef::PortRole;
use serde::Deserialize;
use utoipa::{OpenApi, ToSchema};

use super::auth::JsonBody;
use super::openapi::{
    ApiErrorBody, BadRequest, Conflict, Forbidden, NotFound, RateLimited, Unauthorized,
};
use super::servers::{EDIT, ServerConflict, ServerView, expected_version, stale, with_etag};
use crate::app::AppState;
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::{Authz, Policy, Routes};
use crate::servers::ports::Reachability;
use crate::servers::service::PatchOutcome;

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(patch_ports, reachability))]
pub(super) struct Doc;

/// Routes of the port management.
pub fn routes() -> Routes {
    Routes::new()
        .patch("/v1/servers/{id}/ports", patch_ports, Policy::Scoped(EDIT))
        .post(
            "/v1/servers/{id}/reachability",
            reachability,
            Policy::Scoped(EDIT),
        )
}

/// Ports to change, by role; a role left out keeps its port.
#[derive(Debug, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct PortsPatch {
    /// Game port.
    #[serde(default)]
    game: Option<u16>,
    /// Peer port.
    #[serde(default)]
    peer: Option<u16>,
    /// Query port.
    #[serde(default)]
    query: Option<u16>,
    /// RCON port.
    #[serde(default)]
    rcon: Option<u16>,
}

impl PortsPatch {
    fn roles(&self) -> BTreeMap<PortRole, u16> {
        [
            (PortRole::Game, self.game),
            (PortRole::Peer, self.peer),
            (PortRole::Query, self.query),
            (PortRole::Rcon, self.rcon),
        ]
        .into_iter()
        .filter_map(|(role, port)| Some((role, port?)))
        .collect()
    }
}

/// A port change.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct PatchPorts {
    /// The ports to set.
    ports: PortsPatch,
    /// The version the change is based on, when no `If-Match` header is sent.
    #[serde(default)]
    expected_version: Option<i64>,
}

/// Move a server to other ports. Send the version you read as `If-Match` or
/// `expected_version`. Roles fixed to another role in the game definition (query = game + 1)
/// follow it. Every port must lie in the host's port ranges, be 1024 or higher and be free on
/// the host. An installed server gets the new configuration and launch values at once; a
/// running server uses them after its next restart. Needs `server.edit`.
#[utoipa::path(
    patch,
    path = "/api/v1/servers/{id}/ports",
    operation_id = "servers_patch_ports",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    request_body = PatchPorts,
    responses(
        (status = 200, description = "The server after the change", body = ServerView),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
        (status = 412, description = "The server changed since the given version (`version_conflict`)", body = ServerConflict),
        (status = 428, description = "Neither `If-Match` nor `expected_version` was sent (`precondition_required`)", body = ApiErrorBody),
    ),
)]
async fn patch_ports(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
    headers: HeaderMap,
    JsonBody(body): JsonBody<PatchPorts>,
) -> Result<Response, ApiError> {
    let servers = state.servers()?;
    let row = servers.authorized(&authz, &id, EDIT).await?;
    let expected = expected_version(&headers, body.expected_version)?;
    match servers
        .change_ports(&authz, &row, body.ports.roles(), expected, ip.addr)
        .await?
    {
        PatchOutcome::Saved(row) => {
            with_etag(&state, &authz, axum::http::StatusCode::OK, row).await
        }
        PatchOutcome::Stale(current) => stale(&state, &authz, current).await,
    }
}

/// Test whether a server's ports are reachable. The host reports which of the ports it holds
/// for the server are in use and where they differ from the allocated ones; when the
/// `ports.reachability_probe` setting is on, the panel also probes the host's public
/// addresses (TCP connect, A2S for UDP query ports; other UDP ports stay `unverified`). The
/// answer lists the firewall commands for the host's operating system; nothing is changed.
/// Needs `server.edit`. With the probe on, a server is probed at most once every ten seconds.
#[utoipa::path(
    post,
    path = "/api/v1/servers/{id}/reachability",
    operation_id = "servers_reachability",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    responses(
        (status = 200, description = "What was found", body = Reachability),
        Unauthorized,
        Forbidden,
        NotFound,
        RateLimited,
    ),
)]
async fn reachability(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Json<Reachability>, ApiError> {
    let servers = state.servers()?;
    let row = servers.authorized(&authz, &id, EDIT).await?;
    Ok(Json(servers.reachability(&authz, &row).await?))
}
