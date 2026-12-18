//! Sign-in, sessions, first-run setup and password routes under `/api/v1`.

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{FromRequest, Path, Request, State};
use axum::http::header::SET_COOKIE;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use gw_db::repo::sessions::SessionRow;
use gw_db::repo::users::UserRow;
use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::app::AppState;
use crate::audit::AuditEvent;
use crate::auth::accounts::{Accounts, actor};
use crate::auth::csrf::{CSRF_HEADER, CSRF_VALUE};
use crate::auth::session::{ClientInfo, CurrentSession, IssuedSession, MaybeSession, Sessions};
use crate::auth::setup::{Setup, SetupRequest};
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::manage::{Rbac, audit_actor};
use crate::rbac::{Authorized, Authz, Policy, Routes, Verb, verb};

/// Routes for authentication and sessions.
///
/// The public routes either need no account (setup, sign-in, reset redemption) or act only
/// on the session the request carries (`MaybeSession` on sign-in and sign-out).
pub fn routes() -> Routes {
    Routes::new()
        .get("/v1/setup", setup_status, Policy::Public)
        .post("/v1/setup", setup, Policy::Public)
        .post("/v1/auth/login", login, Policy::Public)
        .post("/v1/auth/logout", logout, Policy::Public)
        .post("/v1/auth/register", register, Policy::Public)
        .post("/v1/auth/reset", redeem_reset, Policy::Public)
        .get("/v1/session", session, Policy::Authenticated)
        .delete("/v1/sessions", logout_everywhere, Policy::Authenticated)
        .post("/v1/me/password", change_password, Policy::Authenticated)
        .post(
            "/v1/users/{id}/password-reset",
            issue_reset,
            Policy::Global(Verb::UserManage),
        )
}

/// JSON body whose parse errors become a 400 API error.
#[derive(Debug)]
pub struct JsonBody<T>(pub T);

impl<T, S> FromRequest<S> for JsonBody<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Self, ApiError> {
        match Json::<T>::from_request(request, state).await {
            Ok(Json(value)) => Ok(Self(value)),
            Err(rejection) => Err(ApiError::Validation(rejection_message(&rejection))),
        }
    }
}

fn rejection_message(rejection: &JsonRejection) -> String {
    match rejection {
        JsonRejection::MissingJsonContentType(_) => "expected application/json".into(),
        JsonRejection::JsonDataError(e) => format!("invalid request body: {}", e.body_text()),
        _ => "invalid JSON body".into(),
    }
}

/// An account as shown to its owner and to admins.
#[derive(Debug, Serialize)]
pub struct UserView {
    id: String,
    username: String,
    display_name: String,
    email: Option<String>,
    email_verified: bool,
    kind: &'static str,
}

impl From<&UserRow> for UserView {
    fn from(user: &UserRow) -> Self {
        Self {
            id: user.id.clone(),
            username: user.username.clone(),
            display_name: user.display_name.clone(),
            email: user.email.clone(),
            email_verified: user.email_verified_at.is_some(),
            kind: user.kind.as_str(),
        }
    }
}

fn with_cookie(status: StatusCode, cookie: HeaderValue, body: impl Serialize) -> Response {
    (status, [(SET_COOKIE, cookie)], Json(body)).into_response()
}

fn signed_in(
    state: &AppState,
    status: StatusCode,
    user: &UserRow,
    issued: &IssuedSession,
) -> Response {
    with_cookie(
        status,
        issued.cookie(state.auth.sessions.cookie),
        serde_json::json!({ "user": UserView::from(user) }),
    )
}

#[derive(Debug, Serialize)]
struct SetupStatus {
    required: bool,
}

async fn setup_status(State(state): State<AppState>) -> Result<Json<SetupStatus>, ApiError> {
    let required = Setup::new(state.db()?, &state.auth).required().await?;
    Ok(Json(SetupStatus { required }))
}

async fn setup(
    State(state): State<AppState>,
    ip: ClientIp,
    headers: HeaderMap,
    JsonBody(request): JsonBody<SetupRequest>,
) -> Result<Response, ApiError> {
    let client = ClientInfo::new(ip, &headers);
    let (user, issued) = Setup::new(state.db()?, &state.auth)
        .complete(request, &client)
        .await?;
    Ok(signed_in(&state, StatusCode::CREATED, &user, &issued))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LoginRequest {
    username: String,
    password: SecretString,
}

async fn login(
    State(state): State<AppState>,
    ip: ClientIp,
    MaybeSession(previous): MaybeSession,
    headers: HeaderMap,
    JsonBody(request): JsonBody<LoginRequest>,
) -> Result<Response, ApiError> {
    let client = ClientInfo::new(ip, &headers);
    let (user, issued) = Accounts::new(state.db()?, &state.auth)
        .login(
            &request.username,
            &request.password,
            &client,
            previous.as_ref(),
        )
        .await?;
    Ok(signed_in(&state, StatusCode::OK, &user, &issued))
}

async fn logout(
    State(state): State<AppState>,
    ip: ClientIp,
    MaybeSession(current): MaybeSession,
) -> Result<Response, ApiError> {
    if let Some(current) = current {
        Sessions::new(state.db()?, &state.auth)
            .revoke(&current.user.id, current.key)
            .await?;
        state.auth.audit(
            AuditEvent::new("auth.logout", actor(&current.user))
                .target("user", &current.user.id)
                .ip(ip.addr),
        );
    }
    let cookie = state.auth.sessions.cookie.clear();
    Ok((StatusCode::NO_CONTENT, [(SET_COOKIE, cookie)]).into_response())
}

async fn logout_everywhere(
    State(state): State<AppState>,
    ip: ClientIp,
    current: CurrentSession,
) -> Result<Response, ApiError> {
    let count = Sessions::new(state.db()?, &state.auth)
        .revoke_user(&current.user.id, None)
        .await?;
    state.auth.audit(
        AuditEvent::new("auth.logout_all", actor(&current.user))
            .target("user", &current.user.id)
            .ip(ip.addr)
            .summary(format!("{count} sessions revoked")),
    );
    let cookie = state.auth.sessions.cookie.clear();
    Ok((StatusCode::NO_CONTENT, [(SET_COOKIE, cookie)]).into_response())
}

/// Self-registration stays unavailable until the runtime setting that enables it exists.
async fn register() -> ApiError {
    ApiError::not_found("not found")
}

#[derive(Debug, Serialize)]
struct SessionInfo {
    created_at: String,
    absolute_expiry: String,
    mfa_satisfied: bool,
    mfa_enrolment_required: bool,
}

impl From<&SessionRow> for SessionInfo {
    fn from(row: &SessionRow) -> Self {
        Self {
            created_at: row.created_at.clone(),
            absolute_expiry: row.absolute_expiry.clone(),
            mfa_satisfied: row.mfa_satisfied,
            mfa_enrolment_required: row.mfa_enrolment_required,
        }
    }
}

/// The signed-in account, its global permissions and roles, and the session.
async fn session(
    State(state): State<AppState>,
    current: CurrentSession,
    authz: Authz,
) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "user": UserView::from(&current.user),
        "permissions": {
            "admin": authz.is_admin(),
            "verbs": authz.grants.global(),
            "roles": authz.grants.roles,
        },
        "session": SessionInfo::from(&current.session),
        "csrf": { "header": CSRF_HEADER, "value": CSRF_VALUE },
        "insecure_cookie": !state.auth.sessions.cookie.secure(),
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangePasswordRequest {
    current_password: SecretString,
    new_password: SecretString,
}

async fn change_password(
    State(state): State<AppState>,
    ip: ClientIp,
    current: CurrentSession,
    JsonBody(request): JsonBody<ChangePasswordRequest>,
) -> Result<Response, ApiError> {
    let issued = Accounts::new(state.db()?, &state.auth)
        .change_password(
            &current,
            &request.current_password,
            &request.new_password,
            ip.addr,
        )
        .await?;
    Ok(with_cookie(
        StatusCode::OK,
        issued.cookie(state.auth.sessions.cookie),
        serde_json::json!({ "user": UserView::from(&current.user) }),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RedeemResetRequest {
    token: SecretString,
    password: SecretString,
}

async fn redeem_reset(
    State(state): State<AppState>,
    ip: ClientIp,
    headers: HeaderMap,
    JsonBody(request): JsonBody<RedeemResetRequest>,
) -> Result<StatusCode, ApiError> {
    let client = ClientInfo::new(ip, &headers);
    Accounts::new(state.db()?, &state.auth)
        .redeem_reset(request.token.expose_secret(), &request.password, &client)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Issue a reset link for another account. Needs `user.manage`, and the grant ceiling: an
/// Admin's password needs Admin, any other account's needs a superset of its permissions.
async fn issue_reset(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::UserManage>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let target = Rbac::new(&state)?
        .target_account(&authz, &id, "user.password_reset_issued", Some(ip.addr))
        .await?;
    let link = Accounts::new(state.db()?, &state.auth)
        .issue_reset(&target, audit_actor(&authz), Some(ip.addr))
        .await?;
    Ok(Json(serde_json::json!({
        "token": link.token.as_str(),
        "url": link.url.as_deref().map(String::as_str),
        "expires_at": link.expires_at,
    })))
}
