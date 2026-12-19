//! Every route declares an authorization policy, and the guard refuses routes that do not.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/auth.rs"]
mod auth_support;
#[path = "support/authz.rs"]
mod authz;
#[path = "../../gw-db/tests/harness.rs"]
mod harness;

use std::collections::BTreeSet;

use auth_support::{Call, TestApp};
use axum::http::{Method, StatusCode};
use axum::routing::get;
use gw_server::app::AppState;
use gw_server::config::ServerConfig;
use gw_server::rbac::routes::guarded;
use gw_server::rbac::{Policy, Routes};
use harness::with_each_backend;
use tower::ServiceExt;

/// Routes anyone may call. Adding to this list needs a reason: these run without a principal.
const PUBLIC: &[(&str, &str)] = &[
    ("GET", "/healthz"),
    ("GET", "/readyz"),
    ("GET", "/api/v1/setup"),
    ("POST", "/api/v1/setup"),
    ("POST", "/api/v1/auth/login"),
    ("POST", "/api/v1/auth/logout"),
    ("POST", "/api/v1/auth/register"),
    ("POST", "/api/v1/auth/reset"),
    ("POST", "/api/v1/auth/forgot"),
    ("POST", "/api/v1/auth/verify-email"),
    ("POST", "/api/v1/auth/verify-email/resend"),
    ("POST", "/api/v1/invitations/accept"),
    ("GET", "/api/v1/auth/providers"),
    ("GET", "/api/v1/auth/oidc/{provider}/start"),
    ("GET", "/api/v1/auth/oidc/{provider}/callback"),
    // Public only when `api.public_spec` is set; the handler requires a session otherwise.
    ("GET", "/api/openapi.json"),
    // Public only when `catalogue.public_export` is set; the handlers require `game.view` otherwise.
    ("GET", "/api/v1/catalogue/changes"),
    ("GET", "/api/v1/catalogue/export"),
];

#[test]
fn every_router_path_is_in_the_route_table() {
    let (router, table) = gw_server::api::router().into_parts();
    let served = authz::router_paths(&router);
    let declared: BTreeSet<String> = table.specs().iter().map(|s| s.path.clone()).collect();
    assert!(
        served.len() >= 10 && served.contains("/api/v1/session"),
        "could not read the router's paths: {served:?}"
    );
    let undeclared: Vec<_> = served.difference(&declared).collect();
    assert!(
        undeclared.is_empty(),
        "routes without a policy: {undeclared:?}"
    );
    let stale: Vec<_> = declared.difference(&served).collect();
    assert!(stale.is_empty(), "policies for missing routes: {stale:?}");
}

#[test]
fn only_the_listed_routes_are_public() {
    let (_, table) = gw_server::api::router().into_parts();
    let public: BTreeSet<(String, String)> = table
        .specs()
        .iter()
        .filter(|s| s.policy == Policy::Public)
        .map(|s| (s.method.to_string(), s.path.clone()))
        .collect();
    let expected: BTreeSet<(String, String)> = PUBLIC
        .iter()
        .map(|(m, p)| ((*m).to_owned(), (*p).to_owned()))
        .collect();
    assert_eq!(public, expected);
    let mut seen = BTreeSet::new();
    for spec in table.specs() {
        assert!(
            seen.insert((spec.method.to_string(), spec.path.clone())),
            "{} {} registered twice",
            spec.method,
            spec.path
        );
    }
}

#[tokio::test]
async fn the_guard_refuses_routes_without_a_policy() {
    let declared = Routes::new()
        .get("/declared", || async { "ok" }, Policy::Public)
        .post("/needs-session", || async { "ok" }, Policy::Authenticated);
    let (router, table) = declared.into_parts();
    // A route added around the builder, as a bypass would be.
    let router = router.route("/undeclared", get(|| async { "leaked" }));
    let state = AppState::new(ServerConfig::default());
    let app = guarded(router, state.clone(), table).with_state(state);

    let status = |method: Method, uri: &'static str| {
        let app = app.clone();
        async move {
            let request = axum::http::Request::builder()
                .method(method)
                .uri(uri)
                .body(axum::body::Body::empty())
                .unwrap();
            app.oneshot(request).await.unwrap().status()
        }
    };
    assert_eq!(status(Method::GET, "/declared").await, StatusCode::OK);
    assert_eq!(
        status(Method::GET, "/undeclared").await,
        StatusCode::FORBIDDEN
    );
    // A method the table does not list on a declared path is not served.
    assert_eq!(
        status(Method::DELETE, "/declared").await,
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(
        status(Method::POST, "/needs-session").await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn unmatched_api_paths_are_404_without_authorization() {
    with_each_backend(|db, _| async move {
        let app = TestApp::new(db);
        let reply = app.send(Call::get("/api/v1/nothing-here").build()).await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        assert_eq!(reply.body["code"], "not_found");
    })
    .await;
}
