//! Roles, role assignments and the permission catalogue under `/api/v1`.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::http::header::SET_COOKIE;
use axum::response::{IntoResponse, Response};
use serde::Serialize;

use super::auth::JsonBody;
use crate::app::AppState;
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::catalog::{Level, Verb};
use crate::rbac::manage::{Changed, NewRole, Rbac, RolePatch, RoleView};
use crate::rbac::scope::ScopeKind;
use crate::rbac::{Authorized, Policy, Routes, verb};

const ROLE_READERS: &[Verb] = &[Verb::RoleManage, Verb::UserManage];

/// Routes for roles, role assignments and the catalogue.
pub fn routes() -> Routes {
    Routes::new()
        .get("/v1/permissions/catalog", catalog, Policy::Authenticated)
        .get("/v1/roles", list_roles, Policy::AnyGlobal(ROLE_READERS))
        .post("/v1/roles", create_role, Policy::Global(Verb::RoleManage))
        .get("/v1/roles/{id}", get_role, Policy::AnyGlobal(ROLE_READERS))
        .patch(
            "/v1/roles/{id}",
            update_role,
            Policy::Global(Verb::RoleManage),
        )
        .delete(
            "/v1/roles/{id}",
            delete_role,
            Policy::Global(Verb::RoleManage),
        )
        .get(
            "/v1/users/{id}/roles",
            user_roles,
            Policy::Global(Verb::UserManage),
        )
        .put(
            "/v1/users/{id}/roles/{role_id}",
            assign_role,
            Policy::Global(Verb::UserManage),
        )
        .delete(
            "/v1/users/{id}/roles/{role_id}",
            unassign_role,
            Policy::Global(Verb::UserManage),
        )
}

/// Respond with `body`, setting the rotated session cookie when the actor's session changed.
pub(crate) fn changed<T>(
    state: &AppState,
    status: StatusCode,
    change: Changed<T>,
    body: impl FnOnce(T) -> Option<serde_json::Value>,
) -> Response {
    let cookie = change
        .rotated
        .as_ref()
        .map(|issued| issued.cookie(state.auth.sessions.cookie));
    let mut response = match body(change.value) {
        Some(json) => (status, Json(json)).into_response(),
        None => status.into_response(),
    };
    if let Some(cookie) = cookie {
        response.headers_mut().insert(SET_COOKIE, cookie);
    }
    response
}

#[derive(Debug, Serialize)]
struct CatalogVerb {
    verb: Verb,
    group: &'static str,
    description: &'static str,
    scopes: &'static [ScopeKind],
}

#[derive(Debug, Serialize)]
struct CatalogLevel {
    level: Level,
    host: Vec<Verb>,
    server: Vec<Verb>,
    profile: Vec<Verb>,
}

/// Every verb and what each level stands for, for permission editors.
async fn catalog() -> Json<serde_json::Value> {
    let verbs: Vec<_> = Verb::ALL
        .iter()
        .map(|v| CatalogVerb {
            verb: *v,
            group: v.group(),
            description: v.description(),
            scopes: v.scopes(),
        })
        .collect();
    let levels: Vec<_> = Level::ALL
        .iter()
        .map(|l| CatalogLevel {
            level: *l,
            host: l.verbs_at(ScopeKind::Host).into_iter().collect(),
            server: l.verbs_at(ScopeKind::Server).into_iter().collect(),
            profile: l.verbs_at(ScopeKind::Profile).into_iter().collect(),
        })
        .collect();
    Json(serde_json::json!({ "verbs": verbs, "levels": levels }))
}

async fn list_roles(State(state): State<AppState>) -> Result<Json<Vec<RoleView>>, ApiError> {
    Ok(Json(Rbac::new(&state)?.list_roles().await?))
}

async fn get_role(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<RoleView>, ApiError> {
    Ok(Json(Rbac::new(&state)?.get_role(&id).await?))
}

async fn create_role(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::RoleManage>,
    JsonBody(request): JsonBody<NewRole>,
) -> Result<(StatusCode, Json<RoleView>), ApiError> {
    let role = Rbac::new(&state)?
        .create_role(&authz, request, ip.addr)
        .await?;
    Ok((StatusCode::CREATED, Json(role)))
}

async fn update_role(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::RoleManage>,
    Path(id): Path<String>,
    JsonBody(patch): JsonBody<RolePatch>,
) -> Result<Json<RoleView>, ApiError> {
    Ok(Json(
        Rbac::new(&state)?
            .update_role(&authz, &id, patch, ip.addr)
            .await?,
    ))
}

async fn delete_role(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::RoleManage>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let change = Rbac::new(&state)?.delete_role(&authz, &id, ip.addr).await?;
    Ok(changed(&state, StatusCode::NO_CONTENT, change, |()| None))
}

async fn user_roles(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Vec<RoleView>>, ApiError> {
    Ok(Json(Rbac::new(&state)?.roles_of(&id).await?))
}

async fn assign_role(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::UserManage>,
    Path((id, role_id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let change = Rbac::new(&state)?
        .assign_role(&authz, &id, &role_id, ip.addr)
        .await?;
    Ok(changed(&state, StatusCode::NO_CONTENT, change, |_| None))
}

async fn unassign_role(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::UserManage>,
    Path((id, role_id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let change = Rbac::new(&state)?
        .unassign_role(&authz, &id, &role_id, ip.addr)
        .await?;
    Ok(changed(&state, StatusCode::NO_CONTENT, change, |_| None))
}
