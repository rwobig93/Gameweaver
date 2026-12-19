//! Steam accounts under `/api/v1/steam-accounts`, and the account a server installs with
//! under `/api/v1/servers/{id}/steam-account`.
//!
//! An account belongs to the user who stored it: only the owner reads or changes it, and
//! administrators list and delete. The password is write-only and never returned. Storing or
//! changing an account needs a browser session and, with a second factor, a fresh
//! verification (`auth.stepup.secrets`).

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use utoipa::OpenApi;

use super::auth::JsonBody;
use super::openapi::{BadRequest, Forbidden, NotFound, Unauthorized};
use crate::app::AppState;
use crate::auth::stepup::{OperationGroup, require_fresh_mfa};
use crate::auth::tokens::require_session;
use crate::error::ApiError;
use crate::rbac::{Authz, Policy, Routes};
use crate::servers::steam_accounts::{
    NewSteamAccount, ServerSteamAccount, SteamAccountPatch, SteamAccountView, SteamAccounts,
};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(list, create, get, update, delete, server_get, server_set))]
pub(super) struct Doc;

/// Routes for Steam accounts.
pub fn routes() -> Routes {
    Routes::new()
        .get("/v1/steam-accounts", list, Policy::Authenticated)
        .post("/v1/steam-accounts", create, Policy::Authenticated)
        .get("/v1/steam-accounts/{id}", get, Policy::Authenticated)
        .patch("/v1/steam-accounts/{id}", update, Policy::Authenticated)
        .delete("/v1/steam-accounts/{id}", delete, Policy::Authenticated)
        .get(
            "/v1/servers/{id}/steam-account",
            server_get,
            Policy::Authenticated,
        )
        .put(
            "/v1/servers/{id}/steam-account",
            server_set,
            Policy::Authenticated,
        )
}

/// The caller's Steam accounts; every account for an Admin. Passwords never appear.
#[utoipa::path(
    get,
    path = "/api/v1/steam-accounts",
    operation_id = "steam_accounts_list",
    tag = "steam-accounts",
    security(("session_cookie" = [])),
    responses((status = 200, description = "The accounts", body = Vec<SteamAccountView>), Unauthorized, Forbidden),
)]
async fn list(
    State(state): State<AppState>,
    authz: Authz,
) -> Result<Json<Vec<SteamAccountView>>, ApiError> {
    Ok(Json(SteamAccounts::new(&state)?.list(&authz).await?))
}

/// Store a Steam account owned by the caller. Needs a browser session and, with a second
/// factor, a fresh verification (`auth.stepup.secrets`).
#[utoipa::path(
    post,
    path = "/api/v1/steam-accounts",
    operation_id = "steam_accounts_create",
    tag = "steam-accounts",
    security(("session_cookie" = [])),
    request_body = NewSteamAccount,
    responses(
        (status = 201, description = "The account", body = SteamAccountView),
        BadRequest,
        Unauthorized,
        Forbidden,
    ),
)]
async fn create(
    State(state): State<AppState>,
    authz: Authz,
    JsonBody(request): JsonBody<NewSteamAccount>,
) -> Result<(StatusCode, Json<SteamAccountView>), ApiError> {
    require_session(&authz)?;
    require_fresh_mfa(&state, &authz, OperationGroup::Secrets).await?;
    let view = SteamAccounts::new(&state)?.create(&authz, request).await?;
    Ok((StatusCode::CREATED, Json(view)))
}

/// One Steam account of the caller (or any, for an Admin).
#[utoipa::path(
    get,
    path = "/api/v1/steam-accounts/{id}",
    operation_id = "steam_accounts_get",
    tag = "steam-accounts",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Steam account id")),
    responses((status = 200, description = "The account", body = SteamAccountView), Unauthorized, Forbidden, NotFound),
)]
async fn get(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Json<SteamAccountView>, ApiError> {
    Ok(Json(SteamAccounts::new(&state)?.get(&authz, &id).await?))
}

/// Change the label, account name, password or guard mode of the caller's account. Needs a
/// browser session and, with a second factor, a fresh verification (`auth.stepup.secrets`).
#[utoipa::path(
    patch,
    path = "/api/v1/steam-accounts/{id}",
    operation_id = "steam_accounts_update",
    tag = "steam-accounts",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Steam account id")),
    request_body = SteamAccountPatch,
    responses(
        (status = 200, description = "The account", body = SteamAccountView),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn update(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
    JsonBody(patch): JsonBody<SteamAccountPatch>,
) -> Result<Json<SteamAccountView>, ApiError> {
    require_session(&authz)?;
    require_fresh_mfa(&state, &authz, OperationGroup::Secrets).await?;
    Ok(Json(
        SteamAccounts::new(&state)?
            .update(&authz, &id, patch)
            .await?,
    ))
}

/// Delete a Steam account (its owner or an Admin); servers that used it install anonymously.
#[utoipa::path(
    delete,
    path = "/api/v1/steam-accounts/{id}",
    operation_id = "steam_accounts_delete",
    tag = "steam-accounts",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Steam account id")),
    responses((status = 204, description = "Deleted"), Unauthorized, Forbidden, NotFound),
)]
async fn delete(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    SteamAccounts::new(&state)?.delete(&authz, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The Steam account the server installs with; `null` is an anonymous login. Needs
/// `server.view`.
#[utoipa::path(
    get,
    path = "/api/v1/servers/{id}/steam-account",
    operation_id = "servers_steam_account_get",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    responses((status = 200, description = "The selection", body = ServerSteamAccount), Unauthorized, Forbidden, NotFound),
)]
async fn server_get(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Json<ServerSteamAccount>, ApiError> {
    Ok(Json(
        SteamAccounts::new(&state)?.for_server(&authz, &id).await?,
    ))
}

/// Select the Steam account the server installs with, or `null` for an anonymous login.
/// Needs `server.edit`; the account must belong to the server's owner (422
/// `steam_account_forbidden`) and the game must install through Steam (422 `not_steam`).
#[utoipa::path(
    put,
    path = "/api/v1/servers/{id}/steam-account",
    operation_id = "servers_steam_account_set",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    request_body = ServerSteamAccount,
    responses(
        (status = 200, description = "The selection", body = ServerSteamAccount),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        (status = 422, description = "The account is not the server owner's, or the game is not a Steam game"),
    ),
)]
async fn server_set(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
    JsonBody(request): JsonBody<ServerSteamAccount>,
) -> Result<Json<ServerSteamAccount>, ApiError> {
    Ok(Json(
        SteamAccounts::new(&state)?
            .select(&authz, &id, request)
            .await?,
    ))
}
