//! Account emails under `/api/v1`: password reset requests, self-registration, email
//! confirmation and change, and invitations.
//!
//! The request routes (`forgot`, `register`, `verify-email/resend`) answer 202 with the same body for
//! every well-formed request, whether or not an account matches. Redeeming a password reset
//! link is `POST /api/v1/auth/reset`.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use utoipa::{OpenApi, ToSchema};

use super::auth::{JsonBody, UserView};
use super::openapi::{BadRequest, Conflict, Forbidden, NotFound, RateLimited, Unauthorized};
use crate::app::AppState;
use crate::auth::email_verification::EmailVerification;
use crate::auth::invitations::{InvitationView, Invitations};
use crate::auth::password_reset::PasswordResets;
use crate::auth::registration::Registrations;
use crate::auth::session::{ClientInfo, CurrentSession, MaybeSession};
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::{Authorized, Policy, Routes, Verb, verb};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(
    forgot,
    register,
    verify_email,
    resend_verification,
    change_email,
    list_invitations,
    create_invitation,
    accept_invitation,
    resend_invitation,
    revoke_invitation
))]
pub(super) struct Doc;

/// Routes for account emails and invitations.
pub fn routes() -> Routes {
    Routes::new()
        .post("/v1/auth/forgot", forgot, Policy::Public)
        .post("/v1/auth/register", register, Policy::Public)
        .post("/v1/auth/verify-email", verify_email, Policy::Public)
        .post(
            "/v1/auth/verify-email/resend",
            resend_verification,
            Policy::Public,
        )
        .post("/v1/me/email", change_email, Policy::Authenticated)
        .get(
            "/v1/invitations",
            list_invitations,
            Policy::Global(Verb::UserManage),
        )
        .post(
            "/v1/invitations",
            create_invitation,
            Policy::Global(Verb::UserManage),
        )
        .post("/v1/invitations/accept", accept_invitation, Policy::Public)
        .post(
            "/v1/invitations/{id}/resend",
            resend_invitation,
            Policy::Global(Verb::UserManage),
        )
        .delete(
            "/v1/invitations/{id}",
            revoke_invitation,
            Policy::Global(Verb::UserManage),
        )
}

/// The answer to a request that may or may not send an email.
#[derive(Debug, Serialize, ToSchema)]
struct Accepted {
    /// Says nothing about whether an email was sent.
    message: &'static str,
}

impl Accepted {
    const fn new() -> Self {
        Self {
            message: "if the request can be fulfilled, an email is on its way",
        }
    }
}

/// Body of `POST /api/v1/auth/forgot` and `POST /api/v1/auth/verify-email/resend`.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct EmailRequest {
    /// The email address of the account.
    email: String,
}

/// Ask for a password reset link by email.
///
/// Always answers 202 with the same body, whether or not the address belongs to an account.
/// An email is sent only to an enabled account with a confirmed address while SMTP is
/// verified. The link works for 30 minutes and is redeemed with `POST /api/v1/auth/reset`.
#[utoipa::path(
    post,
    path = "/api/v1/auth/forgot",
    operation_id = "account_email_forgot",
    tag = "auth",
    request_body = EmailRequest,
    responses((status = 202, description = "The request was accepted", body = Accepted), BadRequest, RateLimited),
)]
async fn forgot(
    State(state): State<AppState>,
    ip: ClientIp,
    JsonBody(request): JsonBody<EmailRequest>,
) -> Result<(StatusCode, Json<Accepted>), ApiError> {
    PasswordResets::new(&state).request(&request.email, ip.addr)?;
    Ok((StatusCode::ACCEPTED, Json(Accepted::new())))
}

/// Body of `POST /api/v1/auth/register`.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct RegisterRequest {
    /// Login name of the new account.
    username: String,
    /// The email address to confirm.
    email: String,
    /// Password of the new account.
    #[schema(value_type = String, format = Password)]
    password: SecretString,
}

/// Create an account for yourself while registration is open.
///
/// Answers 404 while `auth.registration_enabled` is off or SSO-only mode is on. Otherwise it
/// answers 202 with the same body whether or not the username or address is taken: the
/// account is created in the background only when both are free and SMTP is verified, and an
/// email with a confirmation link goes to the address. The account has no roles and cannot
/// sign in until the link is opened (`POST /api/v1/auth/verify-email`); unconfirmed accounts
/// are removed after 24 hours.
#[utoipa::path(
    post,
    path = "/api/v1/auth/register",
    operation_id = "auth_register",
    tag = "auth",
    request_body = RegisterRequest,
    responses((status = 202, description = "The request was accepted", body = Accepted), BadRequest, NotFound, RateLimited),
)]
async fn register(
    State(state): State<AppState>,
    ip: ClientIp,
    body: Bytes,
) -> Result<(StatusCode, Json<Accepted>), ApiError> {
    // The body is read only once registration is open, so a closed route answers 404 whatever
    // it is sent.
    let registrations = Registrations::new(&state);
    registrations.ensure_open()?;
    let result = serde_json::from_slice::<RegisterRequest>(&body)
        .map_err(|error| ApiError::Validation(format!("invalid request body: {error}")))
        .and_then(|request| {
            registrations.request(
                &request.username,
                &request.email,
                &request.password,
                ip.addr,
            )
        });
    if let Err(ApiError::Validation(_) | ApiError::RateLimited { .. }) = &result {
        state.ip_filter.record_failure(&state, &ip).await;
    }
    result?;
    Ok((StatusCode::ACCEPTED, Json(Accepted::new())))
}

/// Body of `POST /api/v1/auth/verify-email`.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct TokenRequest {
    /// The token from the link.
    #[schema(value_type = String, format = Password)]
    token: SecretString,
}

/// What a confirmation link did.
#[derive(Debug, Serialize, ToSchema)]
struct Confirmation {
    /// `verify` when the account's address is now confirmed, `change_email` when the
    /// account's address was replaced by the confirmed one.
    purpose: &'static str,
}

/// Confirm an email address or an email change with the token from the link.
///
/// A confirmed change ends the account's other sessions; the session that sends this
/// request survives when it belongs to the account.
#[utoipa::path(
    post,
    path = "/api/v1/auth/verify-email",
    operation_id = "account_email_verify",
    tag = "auth",
    request_body = TokenRequest,
    responses((status = 200, description = "The address is confirmed", body = Confirmation), BadRequest, RateLimited),
)]
async fn verify_email(
    State(state): State<AppState>,
    ip: ClientIp,
    MaybeSession(session): MaybeSession,
    headers: HeaderMap,
    JsonBody(request): JsonBody<TokenRequest>,
) -> Result<Json<Confirmation>, ApiError> {
    let client = ClientInfo::new(ip, &headers);
    let confirmed = EmailVerification::new(&state)
        .confirm(request.token.expose_secret(), session.as_ref(), &client)
        .await?;
    Ok(Json(Confirmation {
        purpose: confirmed.purpose,
    }))
}

/// Ask for the confirmation link of an unconfirmed address again.
///
/// Always answers 202 with the same body, whether or not the address belongs to an account
/// that still needs to confirm it.
#[utoipa::path(
    post,
    path = "/api/v1/auth/verify-email/resend",
    operation_id = "account_email_resend",
    tag = "auth",
    request_body = EmailRequest,
    responses((status = 202, description = "The request was accepted", body = Accepted), BadRequest, RateLimited),
)]
async fn resend_verification(
    State(state): State<AppState>,
    ip: ClientIp,
    JsonBody(request): JsonBody<EmailRequest>,
) -> Result<(StatusCode, Json<Accepted>), ApiError> {
    EmailVerification::new(&state).request_resend(&request.email, ip.addr)?;
    Ok((StatusCode::ACCEPTED, Json(Accepted::new())))
}

/// Body of `POST /api/v1/me/email`.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct ChangeEmailRequest {
    /// The new address.
    email: String,
    /// The account's current password.
    #[schema(value_type = String, format = Password)]
    current_password: SecretString,
}

/// Ask to change the signed-in account's email address.
///
/// The link goes to the new address and the account keeps its current address until the
/// link is used. Answers 409 `smtp_not_ready` until SMTP is verified, and 202 whether or not
/// another account already has the address.
#[utoipa::path(
    post,
    path = "/api/v1/me/email",
    operation_id = "account_email_change",
    tag = "auth",
    security(("session_cookie" = [])),
    request_body = ChangeEmailRequest,
    responses(
        (status = 202, description = "The request was accepted", body = Accepted),
        BadRequest,
        Unauthorized,
        Conflict,
        RateLimited,
    ),
)]
async fn change_email(
    State(state): State<AppState>,
    ip: ClientIp,
    current: CurrentSession,
    JsonBody(request): JsonBody<ChangeEmailRequest>,
) -> Result<(StatusCode, Json<Accepted>), ApiError> {
    EmailVerification::new(&state)
        .request_change(&current, &request.email, &request.current_password, ip.addr)
        .await?;
    Ok((StatusCode::ACCEPTED, Json(Accepted::new())))
}

/// The pending invitations. Needs `user.manage`.
#[utoipa::path(
    get,
    path = "/api/v1/invitations",
    operation_id = "invitations_list",
    tag = "invitations",
    security(("session_cookie" = [])),
    responses((status = 200, description = "The pending invitations, newest first", body = Vec<InvitationView>), Unauthorized, Forbidden),
)]
async fn list_invitations(
    State(state): State<AppState>,
    Authorized(_, _): Authorized<verb::UserManage>,
) -> Result<Json<Vec<InvitationView>>, ApiError> {
    Ok(Json(Invitations::new(&state).list().await?))
}

/// Body of `POST /api/v1/invitations`.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct CreateInvitationRequest {
    /// The address to invite.
    email: String,
    /// Ids of the global roles the new account receives.
    #[serde(default)]
    roles: Vec<String>,
}

/// Invite an address to create an account. Needs `user.manage`.
///
/// Every verb of every role must be one the inviter holds, and only an Admin can invite
/// with the Admin role (403 `grant_exceeds_actor`). Answers 409 `smtp_not_ready` until SMTP
/// is verified, and asks for a fresh second factor like other changes to roles.
#[utoipa::path(
    post,
    path = "/api/v1/invitations",
    operation_id = "invitations_create",
    tag = "invitations",
    security(("session_cookie" = [])),
    request_body = CreateInvitationRequest,
    responses(
        (status = 201, description = "The invitation was created and the email queued", body = InvitationView),
        BadRequest,
        Unauthorized,
        Forbidden,
        Conflict,
    ),
)]
async fn create_invitation(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::UserManage>,
    JsonBody(request): JsonBody<CreateInvitationRequest>,
) -> Result<(StatusCode, Json<InvitationView>), ApiError> {
    let view = Invitations::new(&state)
        .create(&authz, &request.email, &request.roles, ip.addr)
        .await?;
    Ok((StatusCode::CREATED, Json(view)))
}

/// Body of `POST /api/v1/invitations/accept`.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct AcceptInvitationRequest {
    /// The token from the invitation link.
    #[schema(value_type = String, format = Password)]
    token: SecretString,
    /// Login name of the new account.
    username: String,
    /// Password of the new account.
    #[schema(value_type = String, format = Password)]
    password: SecretString,
}

/// The account an accepted invitation created.
#[derive(Debug, Serialize, ToSchema)]
struct AcceptedInvitation {
    /// The new account; it signs in with the password it just chose.
    user: UserView,
}

/// Accept an invitation: create the account with a confirmed address and the invited roles.
///
/// The inviter's current permissions are checked again. Answers 409 `smtp_not_ready` until
/// SMTP is verified.
#[utoipa::path(
    post,
    path = "/api/v1/invitations/accept",
    operation_id = "invitations_accept",
    tag = "invitations",
    request_body = AcceptInvitationRequest,
    responses(
        (status = 201, description = "The account was created", body = AcceptedInvitation),
        BadRequest,
        Forbidden,
        Conflict,
        RateLimited,
    ),
)]
async fn accept_invitation(
    State(state): State<AppState>,
    ip: ClientIp,
    headers: HeaderMap,
    JsonBody(request): JsonBody<AcceptInvitationRequest>,
) -> Result<(StatusCode, Json<AcceptedInvitation>), ApiError> {
    let client = ClientInfo::new(ip, &headers);
    let user = Invitations::new(&state)
        .accept(
            request.token.expose_secret(),
            &request.username,
            &request.password,
            &client,
        )
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(AcceptedInvitation {
            user: UserView::from(&user),
        }),
    ))
}

/// Send an invitation again with a new link. Needs `user.manage`.
///
/// The roles are checked against the actor's permissions again, and the old link stops
/// working. An expired invitation is renewed.
#[utoipa::path(
    post,
    path = "/api/v1/invitations/{id}/resend",
    operation_id = "invitations_resend",
    tag = "invitations",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Invitation id")),
    responses(
        (status = 200, description = "The invitation was sent again", body = InvitationView),
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn resend_invitation(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::UserManage>,
    Path(id): Path<String>,
) -> Result<Json<InvitationView>, ApiError> {
    Ok(Json(
        Invitations::new(&state)
            .resend(&authz, &id, ip.addr)
            .await?,
    ))
}

/// Revoke an invitation; its link stops working. Needs `user.manage`.
#[utoipa::path(
    delete,
    path = "/api/v1/invitations/{id}",
    operation_id = "invitations_revoke",
    tag = "invitations",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Invitation id")),
    responses((status = 204, description = "The invitation was revoked"), Unauthorized, Forbidden, NotFound),
)]
async fn revoke_invitation(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::UserManage>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    Invitations::new(&state)
        .revoke(&authz, &id, ip.addr)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
