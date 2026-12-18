//! Grants of verbs and levels under `/api/v1/grants`.
//!
//! Entity grants are managed by holders of the entity's permissions verb (the Permission
//! level, the owner, or a global holder); global grants by `user.manage` (for accounts) or
//! `role.manage` (for roles). Callers who cannot see the entity get 404.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;

use utoipa::OpenApi;

use super::auth::JsonBody;
use super::openapi::{BadRequest, Conflict, Forbidden, NotFound, Unauthorized};
use crate::app::AppState;
use crate::auth::stepup::{OperationGroup, require_fresh_mfa};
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

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(list_grants, create_grant, delete_grant))]
pub(super) struct Doc;

/// Routes for grants.
pub fn routes() -> Routes {
    Routes::new()
        .get("/v1/grants", list_grants, Policy::Scoped(GRANT_VERBS))
        .post("/v1/grants", create_grant, Policy::Scoped(GRANT_VERBS))
        .delete("/v1/grants/{id}", delete_grant, Policy::Scoped(GRANT_VERBS))
}

/// Grants on an entity, or of a principal.
#[utoipa::path(
    get,
    path = "/api/v1/grants",
    operation_id = "grants_list",
    tag = "grants",
    security(("session_cookie" = [])),
    params(GrantQuery),
    responses((status = 200, description = "The grants", body = Vec<GrantView>), BadRequest, Unauthorized, Forbidden, NotFound),
)]
async fn list_grants(
    State(state): State<AppState>,
    authz: Authz,
    query: Result<Query<GrantQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Vec<GrantView>>, ApiError> {
    let Query(query) = query.map_err(|e| ApiError::Validation(e.body_text()))?;
    Ok(Json(Rbac::new(&state)?.list_grants(&authz, &query).await?))
}

/// Grant a verb or level to an account or role.
#[utoipa::path(
    post,
    path = "/api/v1/grants",
    operation_id = "grants_create",
    tag = "grants",
    security(("session_cookie" = [])),
    request_body = NewGrant,
    responses(
        (status = 201, description = "The new grant", body = GrantView),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn create_grant(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    JsonBody(request): JsonBody<NewGrant>,
) -> Result<(StatusCode, Json<GrantView>), ApiError> {
    require_fresh_mfa(&state, &authz, OperationGroup::UsersRoles).await?;
    let grant = Rbac::new(&state)?
        .create_grant(&authz, request, ip.addr)
        .await?;
    Ok((StatusCode::CREATED, Json(grant)))
}

/// Remove a grant.
#[utoipa::path(
    delete,
    path = "/api/v1/grants/{id}",
    operation_id = "grants_delete",
    tag = "grants",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Grant id")),
    responses((status = 204, description = "The grant was removed"), Unauthorized, Forbidden, NotFound, Conflict),
)]
async fn delete_grant(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    require_fresh_mfa(&state, &authz, OperationGroup::UsersRoles).await?;
    Rbac::new(&state)?
        .delete_grant(&authz, &id, ip.addr)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
