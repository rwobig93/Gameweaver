//! Allow, deny and not-found rows for the authentication, session and health routes.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/auth.rs"]
mod auth_support;
#[path = "support/authz.rs"]
mod authz;
#[path = "../../gw-db/tests/harness.rs"]
mod harness;

use auth_support::password;
use authz::{Case, Ctx, Relation, Who, World, authz_cases, case};
use axum::http::{Method, StatusCode};
use harness::with_each_backend;
use serde_json::{Value, json};

const RESET: &str = "/api/v1/users/{user}/password-reset";

fn change_password(ctx: &Ctx) -> Value {
    let current = ctx
        .caller
        .as_ref()
        .map_or_else(String::new, |(_, pw)| pw.clone());
    json!({ "current_password": current, "new_password": password() })
}

fn late_setup(_: &Ctx) -> Value {
    json!({
        "token": "0".repeat(64),
        "username": "late",
        "email": "late@example.com",
        "password": password(),
    })
}

fn wrong_login(_: &Ctx) -> Value {
    json!({ "username": "w-unrelated", "password": password() })
}

fn bad_reset(_: &Ctx) -> Value {
    json!({ "token": "0".repeat(64), "password": password() })
}

fn empty(_: &Ctx) -> Value {
    json!({})
}

fn cases() -> Vec<Case> {
    use Relation::{Other, Own, Unknown};
    use Who::{Admin, Anonymous, Disabled, Operator, ServiceAccount, Unrelated, Woven};
    vec![
        case(Method::GET, "/healthz", Anonymous, Own, StatusCode::OK),
        case(Method::GET, "/readyz", Anonymous, Own, StatusCode::OK),
        case(
            Method::GET,
            "/api/v1/session",
            Anonymous,
            Own,
            StatusCode::UNAUTHORIZED,
        ),
        case(
            Method::GET,
            "/api/v1/session",
            Unrelated,
            Own,
            StatusCode::OK,
        ),
        case(
            Method::GET,
            "/api/v1/session",
            Disabled,
            Own,
            StatusCode::UNAUTHORIZED,
        ),
        // An API token authenticates but has no browser session to describe.
        case(
            Method::GET,
            "/api/v1/session",
            ServiceAccount,
            Own,
            StatusCode::FORBIDDEN,
        ),
        case(
            Method::GET,
            "/api/v1/session",
            Woven,
            Own,
            StatusCode::UNAUTHORIZED,
        ),
        case(
            Method::DELETE,
            "/api/v1/sessions",
            Anonymous,
            Own,
            StatusCode::UNAUTHORIZED,
        ),
        case(
            Method::DELETE,
            "/api/v1/sessions",
            Unrelated,
            Own,
            StatusCode::NO_CONTENT,
        ),
        case(
            Method::POST,
            "/api/v1/auth/logout",
            Anonymous,
            Own,
            StatusCode::NO_CONTENT,
        ),
        case(
            Method::POST,
            "/api/v1/auth/logout",
            Unrelated,
            Own,
            StatusCode::NO_CONTENT,
        ),
        case(
            Method::POST,
            "/api/v1/auth/login",
            Anonymous,
            Own,
            StatusCode::UNAUTHORIZED,
        )
        .with_body(wrong_login),
        case(
            Method::POST,
            "/api/v1/auth/reset",
            Anonymous,
            Own,
            StatusCode::BAD_REQUEST,
        )
        .with_body(bad_reset),
        case(
            Method::POST,
            "/api/v1/me/password",
            Anonymous,
            Own,
            StatusCode::UNAUTHORIZED,
        )
        .with_body(change_password),
        case(
            Method::POST,
            "/api/v1/me/password",
            Unrelated,
            Own,
            StatusCode::OK,
        )
        .with_body(change_password),
        case(
            Method::POST,
            "/api/v1/me/password",
            Disabled,
            Own,
            StatusCode::UNAUTHORIZED,
        )
        .with_body(change_password),
        case(
            Method::POST,
            RESET,
            Anonymous,
            Other,
            StatusCode::UNAUTHORIZED,
        ),
        case(Method::POST, RESET, Unrelated, Other, StatusCode::FORBIDDEN),
        case(
            Method::POST,
            RESET,
            Unrelated,
            Unknown,
            StatusCode::FORBIDDEN,
        ),
        case(Method::POST, RESET, Operator, Other, StatusCode::FORBIDDEN),
        case(
            Method::POST,
            RESET,
            Disabled,
            Other,
            StatusCode::UNAUTHORIZED,
        ),
        case(Method::POST, RESET, Admin, Other, StatusCode::OK),
        case(Method::POST, RESET, Admin, Unknown, StatusCode::NOT_FOUND),
        case(Method::GET, "/api/v1/setup", Anonymous, Own, StatusCode::OK),
        case(
            Method::POST,
            "/api/v1/setup",
            Anonymous,
            Own,
            StatusCode::CONFLICT,
        )
        .with_body(late_setup),
        case(
            Method::POST,
            "/api/v1/auth/register",
            Anonymous,
            Own,
            StatusCode::NOT_FOUND,
        )
        .with_body(empty),
    ]
}

#[tokio::test(flavor = "multi_thread")]
async fn auth_routes_allow_deny_and_hide() {
    with_each_backend(|db, _| async move {
        let world = World::new(db).await;
        authz_cases(&world, &cases()).await;
    })
    .await;
}
