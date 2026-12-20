//! `GET`, `PUT` and `DELETE` on `/api/v1/servers/{id}/watch` and `/api/v1/hosts/{id}/watch`:
//! whether the caller hears about a server's or a host's events.
//!
//! The caller needs to see the entity (`server.view` or `host.view`), else 404. An owner is
//! always told and cannot opt out; the responses say so with `owner`.

use axum::Json;
use axum::extract::{Path, State};
use gw_db::repo::watches::{SqlWatchRepo, WatchKind, WatchRepo};
use serde::Serialize;
use utoipa::{OpenApi, ToSchema};

use super::openapi::{Forbidden, NotFound, Unauthorized};
use crate::app::AppState;
use crate::auth::{now, timestamp};
use crate::error::ApiError;
use crate::rbac::{Authz, Policy, Routes, Verb};
use crate::woven::hosts::Hosts;

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(
    get_server_watch,
    put_server_watch,
    delete_server_watch,
    get_host_watch,
    put_host_watch,
    delete_host_watch
))]
pub(super) struct Doc;

const SERVER_VIEW: &[Verb] = &[Verb::ServerView];
const HOST_VIEW: &[Verb] = &[Verb::HostView];

/// Routes of the watch toggles.
pub fn routes() -> Routes {
    Routes::new()
        .get(
            "/v1/servers/{id}/watch",
            get_server_watch,
            Policy::Scoped(SERVER_VIEW),
        )
        .put(
            "/v1/servers/{id}/watch",
            put_server_watch,
            Policy::Scoped(SERVER_VIEW),
        )
        .delete(
            "/v1/servers/{id}/watch",
            delete_server_watch,
            Policy::Scoped(SERVER_VIEW),
        )
        .get(
            "/v1/hosts/{id}/watch",
            get_host_watch,
            Policy::Scoped(HOST_VIEW),
        )
        .put(
            "/v1/hosts/{id}/watch",
            put_host_watch,
            Policy::Scoped(HOST_VIEW),
        )
        .delete(
            "/v1/hosts/{id}/watch",
            delete_host_watch,
            Policy::Scoped(HOST_VIEW),
        )
}

/// Whether the caller is told about an entity's events.
#[derive(Debug, Serialize, ToSchema)]
pub struct WatchView {
    /// The caller watches the entity. An owner is told regardless.
    watching: bool,
    /// The caller owns the entity and is always told; the watch cannot be changed.
    owner: bool,
}

async fn state_of(
    state: &AppState,
    authz: &Authz,
    kind: WatchKind,
    id: &str,
    owner: Option<&str>,
    change: Option<bool>,
) -> Result<Json<WatchView>, ApiError> {
    let Some(user) = authz.account_id() else {
        return Err(ApiError::Forbidden("only accounts can watch".into()));
    };
    let repo = SqlWatchRepo::new(state.db()?.clone());
    match change {
        Some(true) => repo
            .add(kind, id, user, &timestamp(now()))
            .await
            .map_err(ApiError::internal)?,
        Some(false) => {
            repo.remove(kind, id, user)
                .await
                .map_err(ApiError::internal)?;
        }
        None => {}
    }
    let watching = repo
        .watching(kind, id, user)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(WatchView {
        watching,
        owner: owner == Some(user),
    }))
}

async fn server_watch(
    state: AppState,
    authz: Authz,
    id: String,
    change: Option<bool>,
) -> Result<Json<WatchView>, ApiError> {
    let row = state
        .servers()?
        .authorized(&authz, &id, SERVER_VIEW)
        .await?;
    state_of(
        &state,
        &authz,
        WatchKind::Server,
        &row.id,
        row.owner_id.as_deref(),
        change,
    )
    .await
}

async fn host_watch(
    state: AppState,
    authz: Authz,
    id: String,
    change: Option<bool>,
) -> Result<Json<WatchView>, ApiError> {
    let row = Hosts::new(&state)?
        .authorized(&authz, &id, Verb::HostView)
        .await?;
    state_of(
        &state,
        &authz,
        WatchKind::Host,
        &row.id,
        row.owner_id.as_deref(),
        change,
    )
    .await
}

/// Whether the caller watches the server. Needs `server.view`.
#[utoipa::path(
    get,
    path = "/api/v1/servers/{id}/watch",
    operation_id = "servers_get_watch",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    responses(
        (status = 200, description = "The watch state", body = WatchView),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn get_server_watch(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Json<WatchView>, ApiError> {
    server_watch(state, authz, id, None).await
}

/// Watch the server: its crashes and failed backups notify the caller. Needs `server.view`.
#[utoipa::path(
    put,
    path = "/api/v1/servers/{id}/watch",
    operation_id = "servers_watch",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    responses(
        (status = 200, description = "Watching", body = WatchView),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn put_server_watch(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Json<WatchView>, ApiError> {
    server_watch(state, authz, id, Some(true)).await
}

/// Stop watching the server. Owners are still told. Needs `server.view`.
#[utoipa::path(
    delete,
    path = "/api/v1/servers/{id}/watch",
    operation_id = "servers_unwatch",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    responses(
        (status = 200, description = "Not watching", body = WatchView),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn delete_server_watch(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Json<WatchView>, ApiError> {
    server_watch(state, authz, id, Some(false)).await
}

/// Whether the caller watches the host. Needs `host.view`.
#[utoipa::path(
    get,
    path = "/api/v1/hosts/{id}/watch",
    operation_id = "hosts_get_watch",
    tag = "hosts",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Host id")),
    responses(
        (status = 200, description = "The watch state", body = WatchView),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn get_host_watch(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Json<WatchView>, ApiError> {
    host_watch(state, authz, id, None).await
}

/// Watch the host: the caller is told when it goes offline. Needs `host.view`.
#[utoipa::path(
    put,
    path = "/api/v1/hosts/{id}/watch",
    operation_id = "hosts_watch",
    tag = "hosts",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Host id")),
    responses(
        (status = 200, description = "Watching", body = WatchView),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn put_host_watch(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Json<WatchView>, ApiError> {
    host_watch(state, authz, id, Some(true)).await
}

/// Stop watching the host. Owners are still told. Needs `host.view`.
#[utoipa::path(
    delete,
    path = "/api/v1/hosts/{id}/watch",
    operation_id = "hosts_unwatch",
    tag = "hosts",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Host id")),
    responses(
        (status = 200, description = "Not watching", body = WatchView),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn delete_host_watch(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Json<WatchView>, ApiError> {
    host_watch(state, authz, id, Some(false)).await
}
