//! Sign-in, sessions, first-run setup and password routes under `/api/v1`.

use axum::extract::rejection::JsonRejection;
use axum::extract::{FromRequest, Path, Query, Request, State};
use axum::http::header::SET_COOKIE;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use gw_db::repo::sessions::SessionRow;
use gw_db::repo::users::UserRow;
use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, OpenApi, ToSchema};

use super::openapi::{BadRequest, Conflict, Forbidden, NotFound, RateLimited, Unauthorized};
use crate::app::AppState;
use crate::audit::AuditEvent;
use crate::auth::accounts::{Accounts, actor};
use crate::auth::csrf::{CSRF_HEADER, CSRF_VALUE};
use crate::auth::mfa::MfaState;
use crate::auth::session::{ClientInfo, CurrentSession, IssuedSession, MaybeSession, Sessions};
use crate::auth::setup::{Setup, SetupRequest};
use crate::auth::stepup::{OperationGroup, require_fresh_mfa};
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::manage::{Rbac, audit_actor};
use crate::rbac::principal::RoleRef;
use crate::rbac::{Authorized, Authz, Policy, Routes, Verb, verb};
use crate::settings::ui::Banners;

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(
    setup_status,
    setup,
    login,
    logout,
    redeem_reset,
    session,
    logout_everywhere,
    change_password,
    issue_reset
))]
pub(super) struct Doc;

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
        .post("/v1/auth/reset", redeem_reset, Policy::Public)
        .get("/v1/session", session, Policy::Enrollment)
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
#[derive(Debug, Serialize, ToSchema)]
pub struct UserView {
    id: String,
    username: String,
    display_name: String,
    #[schema(required = true)]
    email: Option<String>,
    email_verified: bool,
    /// `user` or `service_account`.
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

pub(super) fn signed_in(
    state: &AppState,
    status: StatusCode,
    user: &UserRow,
    issued: &IssuedSession,
) -> Response {
    with_cookie(
        status,
        issued.cookie(state.auth.sessions.cookie),
        SignedIn::new(user, issued.mfa),
    )
}

/// The account a sign-in or password change applies to; the session cookie is set on the response.
#[derive(Debug, Serialize, ToSchema)]
pub(super) struct SignedIn {
    user: UserView,
    /// The session waits for a code: only `POST /api/v1/auth/mfa` and sign-out work until then.
    mfa_required: bool,
    /// The account must set up a second factor before anything but enrollment, session info
    /// and sign-out works.
    mfa_enrollment_required: bool,
}

impl SignedIn {
    fn new(user: &UserRow, mfa: MfaState) -> Self {
        Self {
            user: UserView::from(user),
            mfa_required: mfa == MfaState::VerificationRequired,
            mfa_enrollment_required: mfa == MfaState::EnrollmentRequired,
        }
    }
}

/// Whether first-run setup is still open.
#[derive(Debug, Serialize, ToSchema)]
struct SetupStatus {
    /// No account exists yet.
    required: bool,
    /// Changes and live updates are accepted from the `origin` in the query; `true` without one.
    origin_allowed: bool,
    /// The session cookie is `Secure`, so a browser keeps it only in a secure context.
    secure_cookie: bool,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct SetupStatusQuery {
    /// Origin of the page that asks, such as `https://gameweaver.example.com`.
    origin: Option<String>,
}

/// Whether first-run setup is still needed.
#[utoipa::path(
    get,
    path = "/api/v1/setup",
    operation_id = "auth_setup_status",
    tag = "auth",
    params(SetupStatusQuery),
    responses((status = 200, description = "Setup state", body = SetupStatus)),
)]
async fn setup_status(
    State(state): State<AppState>,
    Query(query): Query<SetupStatusQuery>,
    headers: HeaderMap,
) -> Result<Json<SetupStatus>, ApiError> {
    let required = Setup::new(state.db()?, &state.auth).required().await?;
    let origin_allowed = query
        .origin
        .is_none_or(|origin| state.auth.csrf.accepts_origin(&origin, &headers));
    Ok(Json(SetupStatus {
        required,
        origin_allowed,
        secure_cookie: state.auth.sessions.cookie.secure(),
    }))
}

/// Create the first Admin with the setup token and sign them in.
#[utoipa::path(
    post,
    path = "/api/v1/setup",
    operation_id = "auth_setup",
    tag = "auth",
    request_body = SetupRequest,
    responses(
        (status = 201, description = "The Admin was created and signed in", body = SignedIn),
        BadRequest,
        Forbidden,
        Conflict,
        RateLimited,
    ),
)]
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

/// Body of `POST /api/v1/auth/login`.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct LoginRequest {
    username: String,
    #[schema(value_type = String, format = Password)]
    password: SecretString,
    /// Sent by the local sign-in page opened as `/login?local=1`; needed while SSO-only mode
    /// is on. This keeps the form out of everyday use; it is not a security boundary.
    #[serde(default)]
    local: bool,
}

/// Sign in with a username and password; sets the session cookie.
#[utoipa::path(
    post,
    path = "/api/v1/auth/login",
    operation_id = "auth_login",
    tag = "auth",
    request_body = LoginRequest,
    responses(
        (status = 200, description = "Signed in", body = SignedIn),
        BadRequest,
        Unauthorized,
        (status = 403, description = "SSO-only mode is on and the request did not come from the local sign-in page (`sso_only`)", body = super::openapi::ApiErrorBody),
        RateLimited,
    ),
)]
async fn login(
    State(state): State<AppState>,
    ip: ClientIp,
    MaybeSession(previous): MaybeSession,
    headers: HeaderMap,
    JsonBody(request): JsonBody<LoginRequest>,
) -> Result<Response, ApiError> {
    if !request.local && crate::auth::oidc::sso_only(state.settings.as_deref()) {
        return Err(ApiError::Coded {
            status: StatusCode::FORBIDDEN,
            code: crate::auth::oidc::SSO_ONLY_CODE,
            message: "sign in with an identity provider".into(),
        });
    }
    let client = ClientInfo::new(ip, &headers);
    let result = Accounts::new(state.db()?, &state.auth)
        .login(
            &request.username,
            &request.password,
            &client,
            previous.as_ref(),
        )
        .await;
    if let Err(
        crate::auth::AuthError::InvalidCredentials | crate::auth::AuthError::Throttled { .. },
    ) = &result
    {
        state.ip_filter.record_failure(&state, &ip).await;
    }
    let (user, issued) = result?;
    Ok(signed_in(&state, StatusCode::OK, &user, &issued))
}

/// End the current session and clear the cookie; succeeds without a session.
#[utoipa::path(
    post,
    path = "/api/v1/auth/logout",
    operation_id = "auth_logout",
    tag = "auth",
    responses((status = 204, description = "Signed out")),
)]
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
                .ip(ip.addr)
                .summary("signed out"),
        );
    }
    let cookie = state.auth.sessions.cookie.clear();
    Ok((StatusCode::NO_CONTENT, [(SET_COOKIE, cookie)]).into_response())
}

/// End every session of the signed-in account, including this one.
#[utoipa::path(
    delete,
    path = "/api/v1/sessions",
    operation_id = "auth_logout_all",
    tag = "auth",
    security(("session_cookie" = [])),
    responses((status = 204, description = "Every session ended"), Unauthorized),
)]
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

/// The current session.
#[derive(Debug, Serialize, ToSchema)]
struct SessionInfo {
    created_at: String,
    absolute_expiry: String,
    /// Nothing is outstanding for the second factor.
    mfa_satisfied: bool,
    /// The account must set up a second factor before using anything else.
    mfa_enrollment_required: bool,
    /// Last second-factor verification, for step-up.
    #[schema(required = true)]
    mfa_verified_at: Option<String>,
}

impl SessionInfo {
    fn new(row: &SessionRow, mfa: MfaState) -> Self {
        Self {
            created_at: row.created_at.clone(),
            absolute_expiry: row.absolute_expiry.clone(),
            mfa_satisfied: mfa == MfaState::Satisfied,
            mfa_enrollment_required: mfa == MfaState::EnrollmentRequired,
            mfa_verified_at: row.mfa_verified_at.clone(),
        }
    }
}

/// Global permissions of the signed-in account.
#[derive(Debug, Serialize, ToSchema)]
struct SessionPermissions {
    /// Holds the built-in Admin role.
    admin: bool,
    /// Verbs held globally, such as `user.manage`.
    #[schema(value_type = Vec<String>)]
    verbs: crate::rbac::VerbSet,
    /// Roles held.
    roles: Vec<RoleRef>,
}

/// The header requests that change state must send.
#[derive(Debug, Serialize, ToSchema)]
struct CsrfHeader {
    /// Header name.
    header: &'static str,
    /// Header value.
    value: &'static str,
}

/// Setup the signed-in account still has to finish; only Admins see anything outstanding.
#[derive(Debug, Serialize, ToSchema)]
struct SetupHints {
    /// The SMTP settings are not verified yet, so invitations and registration stay off.
    smtp_required: bool,
    /// Forwarding headers arrived from a peer outside `trusted_proxies`, so client addresses
    /// are probably wrong; the reverse proxy needs adding to `trusted_proxies`.
    proxy_misconfigured: bool,
}

/// The signed-in account, its permissions and the session.
#[derive(Debug, Serialize, ToSchema)]
struct SessionResponse {
    user: UserView,
    permissions: SessionPermissions,
    session: SessionInfo,
    csrf: CsrfHeader,
    setup: SetupHints,
    /// The banners to show above and below the page content.
    banners: Banners,
    /// The session cookie is sent over plain HTTP.
    insecure_cookie: bool,
}

/// The signed-in account, its global permissions and roles, and the session.
#[utoipa::path(
    get,
    path = "/api/v1/session",
    operation_id = "auth_session",
    tag = "auth",
    security(("session_cookie" = [])),
    responses((status = 200, description = "The session", body = SessionResponse), Unauthorized, Forbidden),
)]
async fn session(
    State(state): State<AppState>,
    current: CurrentSession,
    authz: Authz,
    Extension(mfa): Extension<MfaState>,
) -> Json<SessionResponse> {
    let smtp_required = match state.email.as_deref() {
        Some(email) if authz.is_admin() => !email.is_ready().await,
        _ => false,
    };
    let proxy_misconfigured = authz.is_admin() && state.client_ip.proxy_misconfigured();
    Json(SessionResponse {
        user: UserView::from(&current.user),
        permissions: SessionPermissions {
            admin: authz.is_admin(),
            verbs: authz.grants.global().clone(),
            roles: authz.grants.roles.clone(),
        },
        session: SessionInfo::new(&current.session, mfa),
        csrf: CsrfHeader {
            header: CSRF_HEADER,
            value: CSRF_VALUE,
        },
        setup: SetupHints {
            smtp_required,
            proxy_misconfigured,
        },
        banners: Banners::current(state.settings.as_deref()),
        insecure_cookie: !state.auth.sessions.cookie.secure(),
    })
}

/// Body of `POST /api/v1/me/password`.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct ChangePasswordRequest {
    #[schema(value_type = String, format = Password)]
    current_password: SecretString,
    #[schema(value_type = String, format = Password)]
    new_password: SecretString,
}

/// Change the signed-in account's password; other sessions end and this one is renewed.
#[utoipa::path(
    post,
    path = "/api/v1/me/password",
    operation_id = "auth_change_password",
    tag = "auth",
    security(("session_cookie" = [])),
    request_body = ChangePasswordRequest,
    responses(
        (status = 200, description = "Password changed", body = SignedIn),
        BadRequest,
        Unauthorized,
        Forbidden,
        RateLimited,
    ),
)]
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
    Ok(signed_in(&state, StatusCode::OK, &current.user, &issued))
}

/// Body of `POST /api/v1/auth/reset`.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct RedeemResetRequest {
    /// The reset token from the link.
    #[schema(value_type = String, format = Password)]
    token: SecretString,
    /// The new password.
    #[schema(value_type = String, format = Password)]
    password: SecretString,
}

/// Set a new password with a reset token.
#[utoipa::path(
    post,
    path = "/api/v1/auth/reset",
    operation_id = "auth_redeem_reset",
    tag = "auth",
    request_body = RedeemResetRequest,
    responses(
        (status = 204, description = "The password was changed"),
        BadRequest,
        RateLimited,
    ),
)]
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

/// A password reset link, shown once.
#[derive(Debug, Serialize, ToSchema)]
struct ResetLinkView {
    /// The reset token.
    token: String,
    /// Full link when `http.public_url` is set.
    #[schema(required = true)]
    url: Option<String>,
    /// The token is refused from this time.
    expires_at: String,
}

/// Issue a reset link for another account. Needs `user.manage`, and the grant ceiling: an
/// Admin's password needs Admin, any other account's needs a superset of its permissions.
#[utoipa::path(
    post,
    path = "/api/v1/users/{id}/password-reset",
    operation_id = "auth_issue_reset",
    tag = "auth",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Account id")),
    responses(
        (status = 200, description = "The reset link", body = ResetLinkView),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn issue_reset(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::UserManage>,
    Path(id): Path<String>,
) -> Result<Json<ResetLinkView>, ApiError> {
    let target = Rbac::new(&state)?
        .target_account(&authz, &id, "user.password_reset_issued", Some(ip.addr))
        .await?;
    require_fresh_mfa(&state, &authz, OperationGroup::UsersRoles).await?;
    let link = Accounts::new(state.db()?, &state.auth)
        .issue_reset(&target, audit_actor(&authz), Some(ip.addr))
        .await?;
    Ok(Json(ResetLinkView {
        token: link.token.as_str().to_owned(),
        url: link.url.as_deref().cloned(),
        expires_at: link.expires_at,
    }))
}
