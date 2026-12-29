//! The `OpenAPI` document of the REST API and the route that serves it.
//!
//! Each feature module documents its handlers with `#[utoipa::path]` and exposes a `Doc`
//! type listing them; [`document`] merges one `Doc` per module. The route table in
//! [`crate::rbac::routes`] stays the source of truth for which routes exist: the tests
//! below fail when a route has no operation here or an operation has no route.

use std::sync::LazyLock;

use axum::extract::State;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use utoipa::openapi::security::{
    ApiKey, ApiKeyValue, Http, HttpAuthScheme, SecurityRequirement, SecurityScheme,
};
use utoipa::{IntoResponses, OpenApi, ToSchema};

use crate::app::AppState;
use crate::error::ApiError;
use crate::rbac::{Authz, Policy, Routes};

/// Name of the security scheme of signed-in browser sessions.
pub const SESSION_COOKIE: &str = "session_cookie";

/// Routes serving the document.
pub fn routes() -> Routes {
    Routes::new().get("/openapi.json", spec, Policy::Public)
}

/// Every operation of the API, merged from the feature modules; one line per module.
pub fn document() -> utoipa::openapi::OpenApi {
    let mut doc = Base::openapi();
    doc.merge(super::auth::Doc::openapi());
    doc.merge(super::mfa::Doc::openapi());
    doc.merge(super::roles::Doc::openapi());
    doc.merge(super::grants::Doc::openapi());
    doc.merge(super::jobs::Doc::openapi());
    doc.merge(super::audit::Doc::openapi());
    doc.merge(super::notifications::Doc::openapi());
    doc.merge(super::notification_channels::Doc::openapi());
    doc.merge(super::settings::Doc::openapi());
    doc.merge(super::smtp::Doc::openapi());
    doc.merge(super::oidc::Doc::openapi());
    doc.merge(super::account_email::Doc::openapi());
    doc.merge(super::tokens::Doc::openapi());
    doc.merge(super::service_accounts::Doc::openapi());
    doc.merge(super::health::Doc::openapi());
    doc.merge(crate::ws::browser::Doc::openapi());
    doc.merge(super::hosts_enroll::Doc::openapi());
    doc.merge(super::hosts::Doc::openapi());
    doc.merge(super::jobs_activity::Doc::openapi());
    doc.merge(super::games::Doc::openapi());
    doc.merge(super::game_images::Doc::openapi());
    doc.merge(super::discovery::Doc::openapi());
    doc.merge(super::game_files::Doc::openapi());
    doc.merge(super::profiles::Doc::openapi());
    doc.merge(super::steam::Doc::openapi());
    doc.merge(super::catalog_export::Doc::openapi());
    doc.merge(super::builtins::Doc::openapi());
    doc.merge(super::catalog_link::Doc::openapi());
    doc.merge(super::catalog_sync::Doc::openapi());
    doc.merge(super::portable::Doc::openapi());
    doc.merge(super::servers::Doc::openapi());
    doc.merge(super::server_create_options::Doc::openapi());
    doc.merge(super::console::Doc::openapi());
    doc.merge(super::ports::Doc::openapi());
    doc.merge(super::steam_accounts::Doc::openapi());
    doc.merge(super::dashboard::Doc::openapi());
    doc.merge(super::server_logs::Doc::openapi());
    doc.merge(super::server_metrics::Doc::openapi());
    doc.merge(super::backups::Doc::openapi());
    doc.merge(super::mods::Doc::openapi());
    doc.merge(super::files::Doc::openapi());
    doc.merge(super::schedules::Doc::openapi());
    doc.merge(super::currency::Doc::openapi());
    doc.merge(super::host_allotment::Doc::openapi());
    doc.merge(super::watches::Doc::openapi());
    doc.merge(super::me::Doc::openapi());
    doc.merge(super::users_admin::Doc::openapi());
    doc.merge(super::ipfilter::Doc::openapi());
    doc.merge(super::updates::Doc::openapi());
    doc.merge(super::woven_auto_rollout::Doc::openapi());
    doc.merge(super::woven_bundle::Doc::openapi());
    doc.merge(super::woven_installers::Doc::openapi());
    doc.merge(super::woven_updates::Doc::openapi());
    doc.merge(Doc::openapi());
    doc.components.get_or_insert_default().add_security_scheme(
        SESSION_COOKIE,
        SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::with_description(
            "gw_session",
            "The session cookie set by sign-in (`__Host-gw_session` when the server uses \
                 HTTPS). Requests that change state also send the CSRF header named by \
                 `csrf.header` of `GET /api/v1/session`.",
        ))),
    );
    accept_bearer(&mut doc);
    doc
}

/// Name of the security scheme of API tokens.
pub const BEARER: &str = "bearer";

/// Operations that need a browser session although their route admits any principal; a
/// bearer token gets 403 `session_required` there. Every other operation that accepts the
/// session cookie accepts a bearer token too.
pub const SESSION_ONLY: &[&str] = &[
    "auth_session",
    "auth_logout_all",
    "auth_change_password",
    "account_email_change",
    "mfa_status",
    "mfa_begin",
    "mfa_confirm",
    "mfa_verify",
    "mfa_disable",
    "mfa_recovery_codes",
    "realtime_connect",
    "oidc_reauth",
    "oidc_identities",
    "oidc_link",
    "oidc_unlink",
    "tokens_create",
    "tokens_revoke",
    "service_accounts_create_token",
];

/// Register the bearer scheme and list it next to the session cookie on every operation
/// outside [`SESSION_ONLY`].
fn accept_bearer(doc: &mut utoipa::openapi::OpenApi) {
    let mut http = Http::new(HttpAuthScheme::Bearer);
    http.bearer_format = Some("gw_<id>_<secret>".into());
    http.description = Some(
        "An API token in `Authorization: Bearer <token>`, created under `/api/v1/me/tokens` \
         or for a service account. Bearer requests need no CSRF header and must not also send \
         the session cookie."
            .into(),
    );
    doc.components
        .get_or_insert_default()
        .add_security_scheme(BEARER, SecurityScheme::Http(http));
    let cookie = SecurityRequirement::new(SESSION_COOKIE, Vec::<String>::new());
    let bearer = SecurityRequirement::new(BEARER, Vec::<String>::new());
    for item in doc.paths.paths.values_mut() {
        let operations = [
            &mut item.get,
            &mut item.put,
            &mut item.post,
            &mut item.delete,
            &mut item.patch,
        ];
        for operation in operations.into_iter().flatten() {
            let session_only = operation
                .operation_id
                .as_deref()
                .is_some_and(|id| SESSION_ONLY.contains(&id));
            if let Some(security) = &mut operation.security
                && !session_only
                && security.contains(&cookie)
                && !security.contains(&bearer)
            {
                security.push(bearer.clone());
            }
        }
    }
}

/// The document serialized once; `None` when serialization failed.
static SPEC: LazyLock<Option<String>> = LazyLock::new(|| serde_json::to_string(&document()).ok());

/// The document as pretty JSON with a trailing newline, the form committed for the web client.
pub fn pretty_json() -> serde_json::Result<String> {
    let mut text = serde_json::to_string_pretty(&document())?;
    text.push('\n');
    Ok(text)
}

#[derive(OpenApi)]
#[openapi(
    info(
        title = "Gameweaver API",
        description = "REST API of the Gameweaver server. Errors are JSON `{code, message, \
                       request_id}` with a stable `code`.",
        version = "1",
        license(name = "MIT"),
    ),
    components(schemas(ApiErrorBody)),
    tags(
        (name = "auth", description = "Setup, sign-in and sessions"),
        (name = "mfa", description = "Second factors and step-up verification"),
        (name = "roles", description = "Roles and role assignments"),
        (name = "grants", description = "Grants of verbs and levels"),
        (name = "jobs", description = "Background jobs"),
        (name = "audit", description = "The audit trail"),
        (name = "notifications", description = "The caller's notifications"),
        (name = "settings", description = "Runtime settings"),
        (name = "email", description = "SMTP settings checks and the outbound email queue"),
        (name = "tokens", description = "API tokens and service accounts"),
        (name = "invitations", description = "Invitations to create an account"),
        (name = "users", description = "Account list, detail and disabling"),
        (name = "realtime", description = "Live updates"),
        (name = "system", description = "Health and API documentation"),
        (name = "hosts", description = "Woven hosts: enrollment, disabling and removal"),
        (name = "updates", description = "Update check, self-update and rollback"),
    ),
)]
struct Base;

#[derive(OpenApi)]
#[openapi(paths(spec))]
struct Doc;

/// The JSON body of every error response.
#[derive(Debug, ToSchema)]
pub struct ApiErrorBody {
    /// Stable machine-readable code, such as `not_found`, `unauthorized`, `forbidden`,
    /// `validation`, `conflict`, `rate_limited`, `internal`, or a specific code such as
    /// `last_admin`, `grant_exceeds_actor`, `job_running` or `version_conflict`.
    pub code: String,
    /// Human-readable text; never contains internals.
    pub message: String,
    /// Id of the request, to quote when reporting a problem.
    pub request_id: String,
}

/// 400: the request is malformed or fails validation.
#[derive(Debug, IntoResponses)]
#[response(
    status = 400,
    description = "The request is malformed or fails validation (`validation`)"
)]
pub struct BadRequest(pub ApiErrorBody);

/// 401: no valid session.
#[derive(Debug, IntoResponses)]
#[response(
    status = 401,
    description = "Authentication is required (`unauthorized`)"
)]
pub struct Unauthorized(pub ApiErrorBody);

/// 403: the caller may not do this.
#[derive(Debug, IntoResponses)]
#[response(
    status = 403,
    description = "The caller lacks the permission (`forbidden`, or a specific code such as `grant_exceeds_actor`, `mfa_required`, `mfa_enrollment_required` or `mfa_stepup_required`)"
)]
pub struct Forbidden(pub ApiErrorBody);

/// 404: no such resource, or not visible to the caller.
#[derive(Debug, IntoResponses)]
#[response(
    status = 404,
    description = "No such resource, or not visible to the caller (`not_found`)"
)]
pub struct NotFound(pub ApiErrorBody);

/// 409: conflict with the current state.
#[derive(Debug, IntoResponses)]
#[response(
    status = 409,
    description = "The request conflicts with the current state (`conflict`, or a specific code such as `last_admin` or `job_running`)"
)]
pub struct Conflict(pub ApiErrorBody);

/// 429: rate limited.
#[derive(Debug, IntoResponses)]
#[response(
    status = 429,
    description = "Too many requests (`rate_limited`); see the `Retry-After` header"
)]
pub struct RateLimited(pub ApiErrorBody);

/// The `OpenAPI` document as JSON. Signed-in callers only, unless `api.public_spec` is set.
#[utoipa::path(
    get,
    path = "/api/openapi.json",
    operation_id = "system_openapi",
    tag = "system",
    security((), ("session_cookie" = [])),
    responses(
        (status = 200, description = "The OpenAPI 3.1 document", content_type = "application/json", body = Object),
        Unauthorized,
    ),
)]
async fn spec(State(state): State<AppState>, mut parts: Parts) -> Result<Response, ApiError> {
    if !state.config.api.public_spec {
        let authz = Authz::resolve(&mut parts, &state).await?;
        if authz.disabled {
            return Err(ApiError::Forbidden("the account is disabled".into()));
        }
        crate::auth::mfa::gate(&state, &authz, crate::auth::mfa::MfaAllowance::Complete).await?;
    }
    let body = SPEC.as_deref().ok_or_else(|| {
        ApiError::internal(anyhow::anyhow!("the OpenAPI document does not serialize"))
    })?;
    Ok((
        [
            (CONTENT_TYPE, "application/json"),
            (CACHE_CONTROL, "no-store"),
        ],
        body,
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use utoipa::openapi::PathItem;

    use super::*;
    use crate::api;

    fn operations(doc: &utoipa::openapi::OpenApi) -> BTreeMap<(String, String), String> {
        let mut found = BTreeMap::new();
        for (path, item) in &doc.paths.paths {
            let PathItem {
                get,
                put,
                post,
                delete,
                patch,
                ..
            } = item;
            for (method, operation) in [
                ("GET", get),
                ("PUT", put),
                ("POST", post),
                ("DELETE", delete),
                ("PATCH", patch),
            ] {
                if let Some(operation) = operation {
                    let id = operation.operation_id.clone().unwrap_or_default();
                    found.insert((method.to_owned(), path.clone()), id);
                }
            }
            assert!(
                item.head.is_none() && item.options.is_none() && item.trace.is_none(),
                "{path}: the route table has no HEAD, OPTIONS or TRACE routes"
            );
        }
        found
    }

    fn table() -> BTreeSet<(String, String)> {
        api::router()
            .table()
            .specs()
            .iter()
            .map(|spec| (spec.method.to_string(), spec.path.clone()))
            .collect()
    }

    #[test]
    fn every_route_is_documented_and_every_operation_has_a_route() {
        let documented: BTreeSet<_> = operations(&document()).into_keys().collect();
        let routed = table();
        let undocumented: Vec<_> = routed.difference(&documented).collect();
        let unrouted: Vec<_> = documented.difference(&routed).collect();
        assert!(
            undocumented.is_empty(),
            "routes without an OpenAPI operation: {undocumented:?}"
        );
        assert!(
            unrouted.is_empty(),
            "OpenAPI operations without a route: {unrouted:?}"
        );
    }

    #[test]
    fn operation_ids_are_unique_and_named() {
        let mut seen = BTreeSet::new();
        for ((method, path), id) in operations(&document()) {
            assert!(!id.is_empty(), "{method} {path} has no operation_id");
            assert!(seen.insert(id.clone()), "duplicate operation_id {id}");
        }
    }

    #[test]
    fn security_follows_the_route_policy() {
        let doc = document();
        let routes = api::router().table();
        let value = serde_json::to_value(&doc).unwrap();
        for spec in routes.specs() {
            let operation = &value["paths"][&spec.path][spec.method.as_str().to_lowercase()];
            let security = operation["security"].as_array();
            let requires = spec.policy.requires_principal();
            let lists_cookie = security.is_some_and(|s| {
                s.iter()
                    .any(|requirement| requirement.get(SESSION_COOKIE).is_some())
            });
            let may_be_anonymous = security.is_some_and(|s| {
                s.iter()
                    .any(|r| r.as_object().is_some_and(serde_json::Map::is_empty))
            });
            if requires {
                assert!(
                    lists_cookie && !may_be_anonymous,
                    "{} {}: policy {} needs a session, the operation says otherwise",
                    spec.method,
                    spec.path,
                    spec.policy.describe()
                );
            } else {
                assert!(
                    !lists_cookie || may_be_anonymous,
                    "{} {}: public route requires a session in the document",
                    spec.method,
                    spec.path
                );
            }
        }
    }

    #[test]
    fn authenticated_operations_document_the_401() {
        let value = serde_json::to_value(document()).unwrap();
        for spec in api::router().table().specs() {
            if !spec.policy.requires_principal() {
                continue;
            }
            let operation = &value["paths"][&spec.path][spec.method.as_str().to_lowercase()];
            assert!(
                operation["responses"].get("401").is_some(),
                "{} {} does not document 401",
                spec.method,
                spec.path
            );
        }
    }

    #[test]
    fn document_is_openapi_3_1_without_secrets() {
        let value = serde_json::to_value(document()).unwrap();
        assert!(value["openapi"].as_str().unwrap().starts_with("3.1"));
        let text = serde_json::to_string(&value).unwrap();
        assert!(!text.contains("\"example\""), "no examples in the document");
    }

    #[test]
    fn bearer_tokens_are_documented_outside_session_only_operations() {
        let value = serde_json::to_value(document()).unwrap();
        assert_eq!(
            value["components"]["securitySchemes"][BEARER]["scheme"],
            "bearer"
        );
        let mut seen = BTreeSet::new();
        for (path, item) in value["paths"].as_object().unwrap() {
            for (method, operation) in item.as_object().unwrap() {
                let id = operation["operationId"].as_str().unwrap_or_default();
                let names: Vec<&str> = operation["security"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|r| r.as_object())
                    .flat_map(|r| r.keys().map(String::as_str))
                    .collect();
                let cookie = names.contains(&SESSION_COOKIE);
                let bearer = names.contains(&BEARER);
                if SESSION_ONLY.contains(&id) {
                    seen.insert(id.to_owned());
                    assert!(cookie && !bearer, "{method} {path}");
                } else {
                    assert_eq!(cookie, bearer, "{method} {path}");
                }
            }
        }
        let listed: BTreeSet<String> = SESSION_ONLY.iter().map(|s| (*s).to_owned()).collect();
        assert_eq!(
            seen, listed,
            "SESSION_ONLY names operations that do not exist"
        );
    }

    async fn fetch(public_spec: bool) -> (axum::http::StatusCode, Vec<u8>) {
        use axum::body::Body;
        use axum::http::Request;
        use tower::ServiceExt;

        let mut config = crate::config::ServerConfig::default();
        config.api.public_spec = public_spec;
        let app = crate::app::build_router(AppState::new(config));
        let request = Request::builder()
            .uri("/api/openapi.json")
            .body(Body::empty())
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, body.to_vec())
    }

    #[tokio::test]
    async fn the_spec_needs_a_session_unless_it_is_public() {
        let (status, _) = fetch(false).await;
        assert_eq!(status, axum::http::StatusCode::UNAUTHORIZED);

        let (status, body) = fetch(true).await;
        assert_eq!(status, axum::http::StatusCode::OK);
        let served: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(served, serde_json::to_value(document()).unwrap());
    }
}
