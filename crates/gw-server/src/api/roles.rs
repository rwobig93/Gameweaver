//! Roles, role assignments and the permission catalogue under `/api/v1`.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::Serialize;
use utoipa::{OpenApi, ToSchema};

use super::auth::JsonBody;
use super::openapi::{BadRequest, Conflict, Forbidden, NotFound, Unauthorized};
use crate::app::AppState;
use crate::auth::stepup::{OperationGroup, require_fresh_mfa};
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::catalog::{Level, Verb};
use crate::rbac::manage::{NewRole, Rbac, RolePatch, RoleView};
use crate::rbac::scope::ScopeKind;
use crate::rbac::{Authorized, Policy, Routes, verb};

const ROLE_READERS: &[Verb] = &[Verb::RoleManage, Verb::UserManage];

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(
    catalog,
    list_roles,
    create_role,
    get_role,
    update_role,
    delete_role,
    user_roles,
    assign_role,
    unassign_role
))]
pub(super) struct Doc;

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

/// One verb of the catalogue.
#[derive(Debug, Serialize, ToSchema)]
struct CatalogVerb {
    /// The stored form, such as `server.start`.
    #[schema(value_type = String)]
    verb: Verb,
    group: &'static str,
    description: &'static str,
    /// Entity kinds the verb can be granted on, besides globally.
    scopes: &'static [ScopeKind],
}

/// What a share level stands for on each entity kind.
#[derive(Debug, Serialize, ToSchema)]
struct CatalogLevel {
    level: Level,
    #[schema(value_type = Vec<String>)]
    host: Vec<Verb>,
    #[schema(value_type = Vec<String>)]
    server: Vec<Verb>,
    #[schema(value_type = Vec<String>)]
    profile: Vec<Verb>,
}

/// The permission catalogue.
#[derive(Debug, Serialize, ToSchema)]
struct Catalog {
    verbs: Vec<CatalogVerb>,
    levels: Vec<CatalogLevel>,
}

/// Every verb and what each level stands for, for permission editors.
#[utoipa::path(
    get,
    path = "/api/v1/permissions/catalog",
    operation_id = "roles_catalog",
    tag = "roles",
    security(("session_cookie" = [])),
    responses((status = 200, description = "The catalogue", body = Catalog), Unauthorized, Forbidden),
)]
async fn catalog() -> Json<Catalog> {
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
    Json(Catalog { verbs, levels })
}

/// Every role.
#[utoipa::path(
    get,
    path = "/api/v1/roles",
    operation_id = "roles_list",
    tag = "roles",
    security(("session_cookie" = [])),
    responses((status = 200, description = "The roles", body = Vec<RoleView>), Unauthorized, Forbidden),
)]
async fn list_roles(State(state): State<AppState>) -> Result<Json<Vec<RoleView>>, ApiError> {
    Ok(Json(Rbac::new(&state)?.list_roles().await?))
}

/// One role.
#[utoipa::path(
    get,
    path = "/api/v1/roles/{id}",
    operation_id = "roles_get",
    tag = "roles",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Role id")),
    responses((status = 200, description = "The role", body = RoleView), Unauthorized, Forbidden, NotFound),
)]
async fn get_role(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<RoleView>, ApiError> {
    Ok(Json(Rbac::new(&state)?.get_role(&id).await?))
}

/// Create a role.
#[utoipa::path(
    post,
    path = "/api/v1/roles",
    operation_id = "roles_create",
    tag = "roles",
    security(("session_cookie" = [])),
    request_body = NewRole,
    responses(
        (status = 201, description = "The new role", body = RoleView),
        BadRequest,
        Unauthorized,
        Forbidden,
        Conflict,
    ),
)]
async fn create_role(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::RoleManage>,
    JsonBody(request): JsonBody<NewRole>,
) -> Result<(StatusCode, Json<RoleView>), ApiError> {
    require_fresh_mfa(&state, &authz, OperationGroup::UsersRoles).await?;
    let role = Rbac::new(&state)?
        .create_role(&authz, request, ip.addr)
        .await?;
    Ok((StatusCode::CREATED, Json(role)))
}

/// Change a role; refused with 412 `version_conflict` when `expected_version` is stale.
#[utoipa::path(
    patch,
    path = "/api/v1/roles/{id}",
    operation_id = "roles_update",
    tag = "roles",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Role id")),
    request_body = RolePatch,
    responses(
        (status = 200, description = "The role after the change", body = RoleView),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
        (status = 412, description = "The role changed since `expected_version` (`version_conflict`)", body = super::openapi::ApiErrorBody),
    ),
)]
async fn update_role(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::RoleManage>,
    Path(id): Path<String>,
    JsonBody(patch): JsonBody<RolePatch>,
) -> Result<Json<RoleView>, ApiError> {
    require_fresh_mfa(&state, &authz, OperationGroup::UsersRoles).await?;
    Ok(Json(
        Rbac::new(&state)?
            .update_role(&authz, &id, patch, ip.addr)
            .await?,
    ))
}

/// Delete a role.
#[utoipa::path(
    delete,
    path = "/api/v1/roles/{id}",
    operation_id = "roles_delete",
    tag = "roles",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Role id")),
    responses((status = 204, description = "The role was deleted"), Unauthorized, Forbidden, NotFound, Conflict),
)]
async fn delete_role(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::RoleManage>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    require_fresh_mfa(&state, &authz, OperationGroup::UsersRoles).await?;
    Rbac::new(&state)?.delete_role(&authz, &id, ip.addr).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The roles an account holds.
#[utoipa::path(
    get,
    path = "/api/v1/users/{id}/roles",
    operation_id = "roles_of_user",
    tag = "roles",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Account id")),
    responses((status = 200, description = "The roles", body = Vec<RoleView>), Unauthorized, Forbidden, NotFound),
)]
async fn user_roles(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Vec<RoleView>>, ApiError> {
    Ok(Json(Rbac::new(&state)?.roles_of(&id).await?))
}

/// Give an account a role.
#[utoipa::path(
    put,
    path = "/api/v1/users/{id}/roles/{role_id}",
    operation_id = "roles_assign",
    tag = "roles",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Account id"), ("role_id" = String, Path, description = "Role id")),
    responses((status = 204, description = "The role is assigned"), Unauthorized, Forbidden, NotFound),
)]
async fn assign_role(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::UserManage>,
    Path((id, role_id)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    require_fresh_mfa(&state, &authz, OperationGroup::UsersRoles).await?;
    Rbac::new(&state)?
        .assign_role(&authz, &id, &role_id, ip.addr)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Take a role from an account.
#[utoipa::path(
    delete,
    path = "/api/v1/users/{id}/roles/{role_id}",
    operation_id = "roles_unassign",
    tag = "roles",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Account id"), ("role_id" = String, Path, description = "Role id")),
    responses((status = 204, description = "The role is removed"), Unauthorized, Forbidden, NotFound, Conflict),
)]
async fn unassign_role(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::UserManage>,
    Path((id, role_id)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    require_fresh_mfa(&state, &authz, OperationGroup::UsersRoles).await?;
    Rbac::new(&state)?
        .unassign_role(&authz, &id, &role_id, ip.addr)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
