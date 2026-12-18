//! The caller's own API tokens under `/api/v1/me/tokens`.
//!
//! Listing works with a session or a token. Creating and revoking need a browser session, so
//! a leaked token can neither extend itself nor revoke its owner's other tokens.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::http::header::CACHE_CONTROL;
use axum::response::{IntoResponse, Response};
use utoipa::OpenApi;

use super::auth::JsonBody;
use super::openapi::{BadRequest, Conflict, Forbidden, NotFound, Unauthorized};
use crate::app::AppState;
use crate::auth::tokens::{ApiTokens, CreatedToken, NewToken, TokenView, require_session};
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::{Authz, Policy, Routes};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(list, create, revoke))]
pub(super) struct Doc;

/// Routes for the caller's tokens.
pub fn routes() -> Routes {
    Routes::new()
        .get("/v1/me/tokens", list, Policy::Authenticated)
        .post("/v1/me/tokens", create, Policy::Authenticated)
        .delete("/v1/me/tokens/{id}", revoke, Policy::Authenticated)
}

fn caller(authz: &Authz) -> Result<&str, ApiError> {
    authz
        .account_id()
        .ok_or_else(|| ApiError::Forbidden("only accounts hold API tokens".into()))
}

/// A created token with `Cache-Control: no-store`, since the body holds the token text.
pub(super) fn created(token: CreatedToken) -> Response {
    (
        StatusCode::CREATED,
        [(CACHE_CONTROL, "no-store")],
        Json(token),
    )
        .into_response()
}

/// The caller's tokens, newest first, including revoked and expired ones.
#[utoipa::path(
    get,
    path = "/api/v1/me/tokens",
    operation_id = "tokens_list",
    tag = "tokens",
    security(("session_cookie" = [])),
    responses((status = 200, description = "The tokens", body = Vec<TokenView>), Unauthorized, Forbidden),
)]
async fn list(
    State(state): State<AppState>,
    authz: Authz,
) -> Result<Json<Vec<TokenView>>, ApiError> {
    Ok(Json(ApiTokens::new(&state)?.list(caller(&authz)?).await?))
}

/// Create a token acting as the caller with the given scopes. The token text is in this
/// response only. Needs a browser session and, for accounts with a second factor, a fresh
/// verification (`auth.stepup.tokens`).
#[utoipa::path(
    post,
    path = "/api/v1/me/tokens",
    operation_id = "tokens_create",
    tag = "tokens",
    security(("session_cookie" = [])),
    request_body = NewToken,
    responses(
        (status = 201, description = "The token, with its text shown once", body = CreatedToken),
        BadRequest,
        Unauthorized,
        Forbidden,
        Conflict,
    ),
)]
async fn create(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    JsonBody(request): JsonBody<NewToken>,
) -> Result<Response, ApiError> {
    let owner = require_session(&authz)?.user.id.clone();
    let token = ApiTokens::new(&state)?
        .mint(&authz, &owner, request, ip.addr)
        .await?;
    Ok(created(token))
}

/// Revoke one of the caller's tokens. Needs a browser session and, for accounts with a
/// second factor, a fresh verification (`auth.stepup.tokens`).
#[utoipa::path(
    delete,
    path = "/api/v1/me/tokens/{id}",
    operation_id = "tokens_revoke",
    tag = "tokens",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Token id")),
    responses(
        (status = 204, description = "The token is revoked"),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn revoke(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let owner = require_session(&authz)?.user.id.clone();
    ApiTokens::new(&state)?
        .revoke(&authz, &owner, &id, ip.addr)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
