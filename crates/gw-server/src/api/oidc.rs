//! Sign-in through identity providers, linked identities and provider administration.
//!
//! The start and callback routes are public: the browser reaches them before it has a
//! session. They carry no account data; the callback acts only through the single-use
//! state bound to the browser cookie set by the start route.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::header::{LOCATION, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use gw_common::net::encode_component;
use gw_db::repo::identity_links::{IdentityLinkRepo, PreauthPurpose, SqlIdentityLinkRepo, Unlink};
use gw_db::repo::identity_providers::{ProviderRepo, SqlProviderRepo};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, OpenApi, ToSchema};

use super::auth::JsonBody;
use super::openapi::{BadRequest, Conflict, Forbidden, NotFound, RateLimited, Unauthorized};
use crate::app::AppState;
use crate::audit::AuditEvent;
use crate::auth::accounts::actor;
use crate::auth::oidc::flow::{self, CallbackQuery, SSO_PAGE};
use crate::auth::oidc::providers::{
    NewProvider, ProviderAdmin, ProviderKind, ProviderUpdate, ProviderView, PublicProvider,
    public_list,
};
use crate::auth::oidc::{OidcError, sso_only};
use crate::auth::session::{ClientInfo, CurrentSession, MaybeSession};
use crate::auth::stepup::{OperationGroup, require_fresh_mfa};
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::catalog::Verb;
use crate::rbac::{Authorized, Authz, Policy, Routes, verb};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(
    providers,
    start,
    callback,
    reauth,
    identities,
    link,
    unlink,
    admin_list,
    admin_create,
    admin_get,
    admin_update,
    admin_delete
))]
pub(super) struct Doc;

/// Routes for provider sign-in, linked identities and provider administration.
pub fn routes() -> Routes {
    Routes::new()
        .get("/v1/auth/providers", providers, Policy::Public)
        .get("/v1/auth/oidc/{provider}/start", start, Policy::Public)
        .get(
            "/v1/auth/oidc/{provider}/callback",
            callback,
            Policy::Public,
        )
        .post(
            "/v1/auth/oidc/{provider}/reauth",
            reauth,
            Policy::Enrollment,
        )
        .get("/v1/me/identities", identities, Policy::Authenticated)
        .post(
            "/v1/me/identities/{provider}/link",
            link,
            Policy::Authenticated,
        )
        .delete("/v1/me/identities/{id}", unlink, Policy::Authenticated)
        .get(
            "/v1/identity-providers",
            admin_list,
            Policy::Global(Verb::SettingsManage),
        )
        .post(
            "/v1/identity-providers",
            admin_create,
            Policy::Global(Verb::SettingsManage),
        )
        .get(
            "/v1/identity-providers/{id}",
            admin_get,
            Policy::Global(Verb::SettingsManage),
        )
        .put(
            "/v1/identity-providers/{id}",
            admin_update,
            Policy::Global(Verb::SettingsManage),
        )
        .delete(
            "/v1/identity-providers/{id}",
            admin_delete,
            Policy::Global(Verb::SettingsManage),
        )
}

/// Providers on the sign-in page.
#[derive(Debug, Serialize, ToSchema)]
struct ProviderList {
    /// The local sign-in form is hidden; it stays reachable at `/login?local=1`.
    sso_only: bool,
    /// Self-registration is open: `POST /api/v1/auth/register` does not answer 404.
    registration_enabled: bool,
    providers: Vec<PublicProvider>,
}

/// The enabled sign-in providers and whether SSO-only mode is on.
#[utoipa::path(
    get,
    path = "/api/v1/auth/providers",
    operation_id = "oidc_providers",
    tag = "auth",
    responses((status = 200, description = "The providers", body = ProviderList)),
)]
async fn providers(State(state): State<AppState>) -> Result<Json<ProviderList>, ApiError> {
    Ok(Json(ProviderList {
        sso_only: sso_only(state.settings.as_deref()),
        registration_enabled: crate::auth::registration::enabled(&state),
        providers: public_list(&state).await?,
    }))
}

/// Query of the start routes.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct StartQuery {
    /// Same-origin path to continue at afterwards; anything else becomes `/`.
    #[serde(default)]
    return_to: Option<String>,
}

fn see_other(location: &str, cookies: &[HeaderValue]) -> Response {
    let mut response = StatusCode::SEE_OTHER.into_response();
    let headers = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(location) {
        headers.insert(LOCATION, value);
    }
    for cookie in cookies {
        headers.append(SET_COOKIE, cookie.clone());
    }
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    response
}

/// Start signing in with a provider: sets the binding cookie and redirects to the provider.
#[utoipa::path(
    get,
    path = "/api/v1/auth/oidc/{provider}/start",
    operation_id = "oidc_start",
    tag = "auth",
    params(("provider" = String, Path, description = "Provider name"), StartQuery),
    responses(
        (status = 303, description = "Redirect to the provider"),
        NotFound,
        (status = 409, description = "`http.public_url` is not set (`public_url_missing`)", body = super::openapi::ApiErrorBody),
        RateLimited,
    ),
)]
async fn start(
    State(state): State<AppState>,
    ip: ClientIp,
    Path(slug): Path<String>,
    Query(query): Query<StartQuery>,
) -> Result<Response, ApiError> {
    flow::throttle_start(&state, ip.addr)?;
    let started = flow::start(
        &state,
        &slug,
        PreauthPurpose::Login,
        query.return_to.as_deref(),
        None,
    )
    .await?;
    Ok(see_other(&started.redirect_url, &[started.cookie]))
}

fn result_location(purpose: PreauthPurpose, outcome: Result<&str, &str>) -> String {
    let mut location = format!("{SSO_PAGE}?flow={}", purpose.as_str());
    match outcome {
        Ok(return_to) => {
            location.push_str("&result=ok&return_to=");
            encode_component(&mut location, return_to);
        }
        Err(reason) => {
            location.push_str("&result=error&reason=");
            location.push_str(reason);
        }
    }
    location
}

/// Where the provider sends the browser back. Validates the state and binding cookie (400
/// `oidc_state_invalid` when they do not match), then redirects to the sign-in page with
/// `result=ok` or `result=error&reason=...`.
#[utoipa::path(
    get,
    path = "/api/v1/auth/oidc/{provider}/callback",
    operation_id = "oidc_callback",
    tag = "auth",
    params(
        ("provider" = String, Path, description = "Provider name"),
        ("code" = Option<String>, Query, description = "Authorization code"),
        ("state" = Option<String>, Query, description = "State from the start route"),
        ("error" = Option<String>, Query, description = "The provider's error code"),
    ),
    responses(
        (status = 303, description = "Redirect to the sign-in page with the result"),
        (status = 400, description = "Unknown, used, expired or foreign state (`oidc_state_invalid`)", body = super::openapi::ApiErrorBody),
    ),
)]
async fn callback(
    State(state): State<AppState>,
    ip: ClientIp,
    Path(slug): Path<String>,
    uri: Uri,
    headers: HeaderMap,
    MaybeSession(current): MaybeSession,
) -> Result<Response, ApiError> {
    let query: CallbackQuery = Query::try_from_uri(&uri)
        .map(|Query(q)| q)
        .map_err(|_| ApiError::from(OidcError::StateInvalid))?;
    let secure = state.auth.sessions.cookie.secure();
    let clear = flow::clear_cookie(secure);
    let taken = match flow::take_state(&state, &slug, &query, &headers).await {
        Ok(taken) => taken,
        Err(error) => {
            tracing::warn!(provider = %slug, reason = error.reason(), "sign-in callback refused");
            let mut response = ApiError::from(error).into_response();
            response.headers_mut().append(SET_COOKIE, clear);
            return Ok(response);
        }
    };
    let purpose = PreauthPurpose::parse(&taken.0.purpose).unwrap_or(PreauthPurpose::Login);
    let client = ClientInfo::new(ip, &headers);
    match flow::finish(&state, &slug, taken, &query, &client, current).await {
        Ok(done) => {
            let mut cookies = vec![clear];
            if let Some(session) = &done.session {
                cookies.push(session.cookie(state.auth.sessions.cookie));
            }
            Ok(see_other(
                &result_location(done.purpose, Ok(&done.return_to)),
                &cookies,
            ))
        }
        Err(error) => {
            if let OidcError::Internal(inner) = &error {
                tracing::error!(provider = %slug, error = ?inner, "sign-in callback failed");
            } else {
                tracing::warn!(provider = %slug, reason = error.reason(), detail = %error, "sign-in through a provider failed");
            }
            Ok(see_other(
                &result_location(purpose, Err(error.reason())),
                &[clear],
            ))
        }
    }
}

/// Where to send the browser for a provider round trip.
#[derive(Debug, Serialize, ToSchema)]
struct Redirect {
    /// The provider's authorization URL; navigate the browser there.
    redirect_url: String,
}

fn redirect_response(started: flow::Started) -> Response {
    let mut response = Json(Redirect {
        redirect_url: started.redirect_url,
    })
    .into_response();
    response.headers_mut().append(SET_COOKIE, started.cookie);
    response
}

/// Confirm the signed-in account at its provider again (`prompt=login`, `max_age=0`). This
/// lets an account without a password start second-factor setup. When the provider is
/// trusted for MFA and vouches for a second factor, the session's second factor also counts
/// as fresh for step-up. Discord and Spotify cannot do this.
#[utoipa::path(
    post,
    path = "/api/v1/auth/oidc/{provider}/reauth",
    operation_id = "oidc_reauth",
    tag = "auth",
    security(("session_cookie" = [])),
    params(("provider" = String, Path, description = "Provider name"), StartQuery),
    responses(
        (status = 200, description = "Navigate to `redirect_url`", body = Redirect),
        (status = 400, description = "The provider cannot confirm a sign-in again (`reauth_unsupported`)", body = super::openapi::ApiErrorBody),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn reauth(
    State(state): State<AppState>,
    current: CurrentSession,
    Path(slug): Path<String>,
    Query(query): Query<StartQuery>,
) -> Result<Response, ApiError> {
    let started = flow::start(
        &state,
        &slug,
        PreauthPurpose::Reauth,
        query.return_to.as_deref(),
        Some(&current),
    )
    .await?;
    Ok(redirect_response(started))
}

/// An identity linked to the signed-in account.
#[derive(Debug, Serialize, ToSchema)]
struct IdentityView {
    id: String,
    /// Provider name.
    provider: String,
    /// Provider display name.
    provider_name: String,
    kind: ProviderKind,
    /// Email address the provider reported when the link was made.
    #[schema(required = true)]
    email_at_link: Option<String>,
    created_at: String,
    #[schema(required = true)]
    last_used_at: Option<String>,
    /// The provider can confirm the account again (`POST .../reauth`).
    reauth_supported: bool,
}

/// Identities linked to the signed-in account.
#[utoipa::path(
    get,
    path = "/api/v1/me/identities",
    operation_id = "oidc_identities",
    tag = "auth",
    security(("session_cookie" = [])),
    responses((status = 200, description = "The linked identities", body = Vec<IdentityView>), Unauthorized, Forbidden),
)]
async fn identities(
    State(state): State<AppState>,
    current: CurrentSession,
) -> Result<Json<Vec<IdentityView>>, ApiError> {
    let db = state.db()?;
    let providers = SqlProviderRepo::new(db.clone())
        .list()
        .await
        .map_err(ApiError::internal)?;
    let links = SqlIdentityLinkRepo::new(db.clone())
        .list_for_user(&current.user.id)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(
        links
            .into_iter()
            .filter_map(|link| {
                let provider = providers.iter().find(|p| p.id == link.provider_id)?;
                let kind = ProviderKind::parse(&provider.kind)?;
                Some(IdentityView {
                    id: link.id,
                    provider: provider.slug.clone(),
                    provider_name: provider.display_name.clone(),
                    kind,
                    email_at_link: link.email_at_link,
                    created_at: link.created_at,
                    last_used_at: link.last_used_at,
                    reauth_supported: provider.enabled && kind.has_id_token(),
                })
            })
            .collect(),
    ))
}

/// Link an identity at a provider to the signed-in account. Needs a fresh second factor
/// when the account has one (`auth.stepup.secrets`).
#[utoipa::path(
    post,
    path = "/api/v1/me/identities/{provider}/link",
    operation_id = "oidc_link",
    tag = "auth",
    security(("session_cookie" = [])),
    params(("provider" = String, Path, description = "Provider name"), StartQuery),
    responses(
        (status = 200, description = "Navigate to `redirect_url`", body = Redirect),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn link(
    State(state): State<AppState>,
    authz: Authz,
    current: CurrentSession,
    Path(slug): Path<String>,
    Query(query): Query<StartQuery>,
) -> Result<Response, ApiError> {
    require_fresh_mfa(&state, &authz, OperationGroup::Secrets).await?;
    let started = flow::start(
        &state,
        &slug,
        PreauthPurpose::Link,
        query.return_to.as_deref(),
        Some(&current),
    )
    .await?;
    Ok(redirect_response(started))
}

/// Remove a linked identity. Refused with 409 `last_sign_in_method` when the account has no
/// password and no other linked identity.
#[utoipa::path(
    delete,
    path = "/api/v1/me/identities/{id}",
    operation_id = "oidc_unlink",
    tag = "auth",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Linked identity id")),
    responses(
        (status = 204, description = "The identity was unlinked"),
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn unlink(
    State(state): State<AppState>,
    ip: ClientIp,
    current: CurrentSession,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let repo = SqlIdentityLinkRepo::new(state.db()?.clone());
    match repo
        .unlink_keeping_sign_in(&id, &current.user.id)
        .await
        .map_err(ApiError::internal)?
    {
        Unlink::Removed => {}
        Unlink::NotFound => return Err(ApiError::not_found("no such linked identity")),
        Unlink::LastSignIn => {
            return Err(ApiError::Coded {
                status: StatusCode::CONFLICT,
                code: "last_sign_in_method",
                message: "this is the account's only way to sign in; set a password or link another identity first".into(),
            });
        }
    }
    state.auth.audit(
        AuditEvent::new("auth.identity_unlink", actor(&current.user))
            .target("user", &current.user.id)
            .ip(ip.addr)
            .summary(format!("identity {id} unlinked")),
    );
    Ok(StatusCode::NO_CONTENT)
}

/// Every identity provider. Admins only.
#[utoipa::path(
    get,
    path = "/api/v1/identity-providers",
    operation_id = "oidc_admin_list",
    tag = "auth",
    security(("session_cookie" = [])),
    responses((status = 200, description = "The providers", body = Vec<ProviderView>), Unauthorized, Forbidden),
)]
async fn admin_list(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::SettingsManage>,
) -> Result<Json<Vec<ProviderView>>, ApiError> {
    Ok(Json(
        ProviderAdmin::new(&state)?.list(&authz, ip.addr).await?,
    ))
}

/// Add an identity provider. Admins only; needs a fresh second factor
/// (`auth.stepup.secrets`, and `auth.stepup.users_roles` with role mappings).
#[utoipa::path(
    post,
    path = "/api/v1/identity-providers",
    operation_id = "oidc_admin_create",
    tag = "auth",
    security(("session_cookie" = [])),
    request_body = NewProvider,
    responses(
        (status = 201, description = "The provider", body = ProviderView),
        BadRequest,
        Unauthorized,
        Forbidden,
        Conflict,
    ),
)]
async fn admin_create(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::SettingsManage>,
    JsonBody(input): JsonBody<NewProvider>,
) -> Result<(StatusCode, Json<ProviderView>), ApiError> {
    let view = ProviderAdmin::new(&state)?
        .create(&authz, input, ip.addr)
        .await?;
    Ok((StatusCode::CREATED, Json(view)))
}

/// One identity provider. Admins only.
#[utoipa::path(
    get,
    path = "/api/v1/identity-providers/{id}",
    operation_id = "oidc_admin_get",
    tag = "auth",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Provider id")),
    responses((status = 200, description = "The provider", body = ProviderView), Unauthorized, Forbidden, NotFound),
)]
async fn admin_get(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::SettingsManage>,
    Path(id): Path<String>,
) -> Result<Json<ProviderView>, ApiError> {
    Ok(Json(
        ProviderAdmin::new(&state)?
            .get(&authz, &id, ip.addr)
            .await?,
    ))
}

/// Replace an identity provider's settings. Admins only; credential changes need a fresh
/// second factor (`auth.stepup.secrets`), mapping changes `auth.stepup.users_roles`.
#[utoipa::path(
    put,
    path = "/api/v1/identity-providers/{id}",
    operation_id = "oidc_admin_update",
    tag = "auth",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Provider id")),
    request_body = ProviderUpdate,
    responses(
        (status = 200, description = "The provider", body = ProviderView),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        (status = 412, description = "The provider changed since it was read (`version_conflict`)", body = super::openapi::ApiErrorBody),
    ),
)]
async fn admin_update(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::SettingsManage>,
    Path(id): Path<String>,
    JsonBody(input): JsonBody<ProviderUpdate>,
) -> Result<Json<ProviderView>, ApiError> {
    Ok(Json(
        ProviderAdmin::new(&state)?
            .update(&authz, &id, input, ip.addr)
            .await?,
    ))
}

/// Delete an identity provider with its linked identities. Admins only; needs a fresh
/// second factor (`auth.stepup.secrets`).
#[utoipa::path(
    delete,
    path = "/api/v1/identity-providers/{id}",
    operation_id = "oidc_admin_delete",
    tag = "auth",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Provider id")),
    responses((status = 204, description = "The provider was deleted"), Unauthorized, Forbidden, NotFound),
)]
async fn admin_delete(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::SettingsManage>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    ProviderAdmin::new(&state)?
        .delete(&authz, &id, ip.addr)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
