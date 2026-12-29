//! Service accounts and their API tokens under `/api/v1/service-accounts`, for holders of
//! `user.manage`.
//!
//! A service account is an account of kind `service`: it has no password or email, cannot
//! sign in, and acts only through API tokens. Its roles and grants are managed like any
//! account's. Minting or revoking its tokens is an action on the account, so it passes the
//! grant ceiling: an actor whose verbs are not a superset of the account's gets 403
//! `grant_exceeds_actor`.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use gw_db::DbError;
use gw_db::repo::api_tokens::{ApiTokenRepo, SqlApiTokenRepo};
use gw_db::repo::users::{SqlUserRepo, UserKind, UserRepo, UserRow};
use serde::{Deserialize, Serialize};
use utoipa::{OpenApi, ToSchema};

use super::auth::JsonBody;
use super::openapi::{BadRequest, Conflict, Forbidden, NotFound, Unauthorized};
use super::tokens::created;
use crate::app::AppState;
use crate::audit::AuditEvent;
use crate::auth::accounts::normalize_username;
use crate::auth::stepup::{OperationGroup, require_fresh_mfa};
use crate::auth::tokens::{ApiTokens, CreatedToken, NewToken, TokenView, require_session};
use crate::auth::{now, timestamp};
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::catalog::Verb;
use crate::rbac::manage::{Rbac, audit_actor};
use crate::rbac::{Authorized, Policy, Routes, verb};

const MAX_DISPLAY_NAME: usize = 64;

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(list, create, list_tokens, create_token, revoke_token))]
pub(super) struct Doc;

/// Routes for service accounts and their tokens.
pub fn routes() -> Routes {
    Routes::new()
        .get(
            "/v1/service-accounts",
            list,
            Policy::Global(Verb::UserManage),
        )
        .post(
            "/v1/service-accounts",
            create,
            Policy::Global(Verb::UserManage),
        )
        .get(
            "/v1/service-accounts/{id}/tokens",
            list_tokens,
            Policy::Global(Verb::UserManage),
        )
        .post(
            "/v1/service-accounts/{id}/tokens",
            create_token,
            Policy::Global(Verb::UserManage),
        )
        .delete(
            "/v1/service-accounts/{id}/tokens/{token_id}",
            revoke_token,
            Policy::Global(Verb::UserManage),
        )
}

/// A service account.
#[derive(Debug, Serialize, ToSchema)]
struct ServiceAccountView {
    /// Account id; roles and grants are managed through it like any account's.
    id: String,
    /// Case-folded name, unique among all accounts.
    username: String,
    /// Name shown in the UI.
    display_name: String,
    /// Disabled accounts' tokens are refused.
    disabled: bool,
    /// Creation time.
    created_at: String,
}

impl From<UserRow> for ServiceAccountView {
    fn from(row: UserRow) -> Self {
        Self {
            id: row.id,
            username: row.username,
            display_name: row.display_name,
            disabled: row.disabled,
            created_at: row.created_at,
        }
    }
}

/// Body of `POST /api/v1/service-accounts`.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct NewServiceAccount {
    /// 2 to 64 of `a-z 0-9 . _ -`, starting with a letter or digit; stored lowercase.
    username: String,
    /// Name shown in the UI; the username when omitted.
    #[serde(default)]
    display_name: Option<String>,
}

/// The service account `id`; 404 for unknown ids and for accounts of people.
async fn service_account(state: &AppState, id: &str) -> Result<UserRow, ApiError> {
    match SqlUserRepo::new(state.db()?.clone()).get(id).await {
        Ok(row) if row.kind == UserKind::Service => Ok(row),
        Ok(_) | Err(DbError::NotFound) => Err(ApiError::not_found("not found")),
        Err(other) => Err(ApiError::internal(other)),
    }
}

/// Every service account.
#[utoipa::path(
    get,
    path = "/api/v1/service-accounts",
    operation_id = "service_accounts_list",
    tag = "tokens",
    security(("session_cookie" = [])),
    responses(
        (status = 200, description = "The service accounts", body = Vec<ServiceAccountView>),
        Unauthorized,
        Forbidden,
    ),
)]
async fn list(State(state): State<AppState>) -> Result<Json<Vec<ServiceAccountView>>, ApiError> {
    let rows = SqlApiTokenRepo::new(state.db()?.clone())
        .service_accounts()
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

/// Create a service account without roles; give it roles and grants as for any account.
/// Asks for a fresh second factor (`auth.stepup.users_roles`).
#[utoipa::path(
    post,
    path = "/api/v1/service-accounts",
    operation_id = "service_accounts_create",
    tag = "tokens",
    security(("session_cookie" = [])),
    request_body = NewServiceAccount,
    responses(
        (status = 201, description = "The service account", body = ServiceAccountView),
        BadRequest,
        Unauthorized,
        Forbidden,
        Conflict,
    ),
)]
async fn create(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::UserManage>,
    JsonBody(request): JsonBody<NewServiceAccount>,
) -> Result<(StatusCode, Json<ServiceAccountView>), ApiError> {
    require_fresh_mfa(&state, &authz, OperationGroup::UsersRoles).await?;
    let username = normalize_username(&request.username)?;
    let display_name = match request.display_name.as_deref().map(str::trim) {
        None | Some("") => username.clone(),
        Some(name)
            if name.chars().count() <= MAX_DISPLAY_NAME && !name.chars().any(char::is_control) =>
        {
            name.to_owned()
        }
        Some(_) => {
            return Err(ApiError::Validation(format!(
                "the display name must be at most {MAX_DISPLAY_NAME} characters without control characters"
            )));
        }
    };
    let at = timestamp(now());
    let row = UserRow {
        id: gw_db::new_id(),
        username,
        email: None,
        email_verified_at: None,
        display_name,
        kind: UserKind::Service,
        disabled: false,
        password_hash: None,
        created_at: at.clone(),
        updated_at: at,
    };
    let (repo, insert) = (SqlUserRepo::new(state.db()?.clone()), row.clone());
    state
        .db()?
        .tx(move |tx| Box::pin(async move { repo.create_in(tx, &insert).await }))
        .await
        .map_err(|e| match e {
            DbError::Conflict => ApiError::Conflict("the username is taken".into()),
            other => ApiError::internal(other),
        })?;
    state.auth.audit(
        AuditEvent::new("user.create", audit_actor(&authz))
            .target("user", &row.id)
            .ip(ip.addr)
            .summary(format!(
                "created service account {}",
                crate::audit::summary::label(&row.username)
            )),
    );
    Ok((StatusCode::CREATED, Json(row.into())))
}

/// The tokens of a service account, newest first.
#[utoipa::path(
    get,
    path = "/api/v1/service-accounts/{id}/tokens",
    operation_id = "service_accounts_list_tokens",
    tag = "tokens",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Service account id")),
    responses(
        (status = 200, description = "The tokens", body = Vec<TokenView>),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn list_tokens(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Vec<TokenView>>, ApiError> {
    let account = service_account(&state, &id).await?;
    Ok(Json(ApiTokens::new(&state)?.list(&account.id).await?))
}

/// Create a token for a service account; the token text is in this response only. Needs a
/// browser session, the grant ceiling (a superset of the account's permissions, or Admin)
/// and, for actors with a second factor, a fresh verification (`auth.stepup.tokens`).
#[utoipa::path(
    post,
    path = "/api/v1/service-accounts/{id}/tokens",
    operation_id = "service_accounts_create_token",
    tag = "tokens",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Service account id")),
    request_body = NewToken,
    responses(
        (status = 201, description = "The token, with its text shown once", body = CreatedToken),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn create_token(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::UserManage>,
    Path(id): Path<String>,
    JsonBody(request): JsonBody<NewToken>,
) -> Result<Response, ApiError> {
    require_session(&authz)?;
    let account = service_account(&state, &id).await?;
    let token = ApiTokens::new(&state)?
        .mint(&authz, &account.id, request, ip.addr)
        .await?;
    Ok(created(token))
}

/// Revoke a token of a service account. Needs the grant ceiling and, for actors with a
/// second factor, a fresh verification (`auth.stepup.tokens`).
#[utoipa::path(
    delete,
    path = "/api/v1/service-accounts/{id}/tokens/{token_id}",
    operation_id = "service_accounts_revoke_token",
    tag = "tokens",
    security(("session_cookie" = [])),
    params(
        ("id" = String, Path, description = "Service account id"),
        ("token_id" = String, Path, description = "Token id"),
    ),
    responses(
        (status = 204, description = "The token is revoked"),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn revoke_token(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::UserManage>,
    Path((id, token_id)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let account = service_account(&state, &id).await?;
    Rbac::new(&state)?
        .target_account(&authz, &account.id, "token.revoke", Some(ip.addr))
        .await?;
    ApiTokens::new(&state)?
        .revoke(&authz, &account.id, &token_id, ip.addr)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
