//! Grants of verbs and levels under `/api/v1/grants`.
//!
//! Entity grants are managed by holders of the entity's permissions verb (the Permission
//! level, the owner, or a global holder); global grants by `user.manage` (for accounts) or
//! `role.manage` (for roles). Callers who cannot see the entity get 404.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::Response;

use super::auth::JsonBody;
use super::roles::changed;
use crate::app::AppState;
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::catalog::Verb;
use crate::rbac::manage::{GrantQuery, GrantView, NewGrant, Rbac};
use crate::rbac::{Authz, Policy, Routes};

/// Verbs the grant handlers check, depending on the scope and principal.
const GRANT_VERBS: &[Verb] = &[
    Verb::ServerPermissions,
    Verb::HostPermissions,
    Verb::ProfilePermissions,
    Verb::UserManage,
    Verb::RoleManage,
];

/// Routes for grants.
pub fn routes() -> Routes {
    Routes::new()
        .get("/v1/grants", list_grants, Policy::Scoped(GRANT_VERBS))
        .post("/v1/grants", create_grant, Policy::Scoped(GRANT_VERBS))
        .delete("/v1/grants/{id}", delete_grant, Policy::Scoped(GRANT_VERBS))
}

async fn list_grants(
    State(state): State<AppState>,
    authz: Authz,
    query: Result<Query<GrantQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Vec<GrantView>>, ApiError> {
    let Query(query) = query.map_err(|e| ApiError::Validation(e.body_text()))?;
    Ok(Json(Rbac::new(&state)?.list_grants(&authz, &query).await?))
}

async fn create_grant(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    JsonBody(request): JsonBody<NewGrant>,
) -> Result<Response, ApiError> {
    let change = Rbac::new(&state)?
        .create_grant(&authz, request, ip.addr)
        .await?;
    Ok(changed(&state, StatusCode::CREATED, change, |grant| {
        serde_json::to_value(grant).ok()
    }))
}

async fn delete_grant(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let change = Rbac::new(&state)?
        .delete_grant(&authz, &id, ip.addr)
        .await?;
    Ok(changed(&state, StatusCode::NO_CONTENT, change, |()| None))
}
