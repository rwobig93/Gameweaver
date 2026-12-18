//! Allow, deny and not-found rows for the authentication routes.
//!
//! Rows use the `Case { route, principal, relation, expect }` shape of the shared authorization
//! helper so they can move into it unchanged.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/auth.rs"]
mod auth_support;
#[path = "../../gw-db/tests/harness.rs"]
mod harness;

use auth_support::{Call, TestApp, password};
use axum::http::{Method, StatusCode};
use harness::with_each_backend;
use serde_json::json;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Principal {
    Anonymous,
    User,
    Admin,
}

/// Whose resource the route addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Relation {
    /// No addressed resource, or the caller's own.
    Own,
    /// Another existing account.
    Other,
    /// An id that does not exist.
    Unknown,
}

#[derive(Debug)]
struct Case {
    route: (Method, &'static str),
    principal: Principal,
    relation: Relation,
    expect: StatusCode,
}

const fn case(
    method: Method,
    path: &'static str,
    principal: Principal,
    relation: Relation,
    expect: StatusCode,
) -> Case {
    Case {
        route: (method, path),
        principal,
        relation,
        expect,
    }
}

fn cases() -> Vec<Case> {
    use Principal::{Admin, Anonymous, User};
    use Relation::{Other, Own, Unknown};
    const RESET: &str = "/api/v1/users/{id}/password-reset";
    vec![
        case(
            Method::GET,
            "/api/v1/session",
            Anonymous,
            Own,
            StatusCode::UNAUTHORIZED,
        ),
        case(Method::GET, "/api/v1/session", User, Own, StatusCode::OK),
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
            User,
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
            User,
            Own,
            StatusCode::NO_CONTENT,
        ),
        case(
            Method::POST,
            "/api/v1/me/password",
            Anonymous,
            Own,
            StatusCode::UNAUTHORIZED,
        ),
        case(
            Method::POST,
            "/api/v1/me/password",
            User,
            Own,
            StatusCode::OK,
        ),
        case(
            Method::POST,
            RESET,
            Anonymous,
            Other,
            StatusCode::UNAUTHORIZED,
        ),
        case(Method::POST, RESET, User, Other, StatusCode::FORBIDDEN),
        case(Method::POST, RESET, User, Unknown, StatusCode::FORBIDDEN),
        case(Method::POST, RESET, Admin, Other, StatusCode::OK),
        case(Method::POST, RESET, Admin, Unknown, StatusCode::NOT_FOUND),
        case(Method::GET, "/api/v1/setup", Anonymous, Own, StatusCode::OK),
        case(
            Method::POST,
            "/api/v1/setup",
            Anonymous,
            Own,
            StatusCode::CONFLICT,
        ),
        case(
            Method::POST,
            "/api/v1/auth/register",
            Anonymous,
            Own,
            StatusCode::NOT_FOUND,
        ),
    ]
}

#[tokio::test(flavor = "multi_thread")]
async fn auth_routes_allow_deny_and_hide() {
    with_each_backend(|db, _| async move {
        let app = TestApp::new(db.clone());
        let (user, user_pw) = app.user("member", false).await;
        let (admin, admin_pw) = app.user("root", true).await;
        let (other, _) = app.user("other", false).await;
        // Setup counts as done once an admin exists through it.
        let repo = gw_db::repo::users::SqlUserRepo::new(db.clone());
        let admin_id = admin.id.clone();
        db.tx(move |tx| {
            Box::pin(async move {
                use gw_db::repo::users::UserRepo;
                repo.claim_setup_in(tx, &admin_id, "2026-01-01T00:00:00.000Z")
                    .await
            })
        })
        .await
        .unwrap();

        let mut failures = Vec::new();
        for (index, c) in cases().into_iter().enumerate() {
            let ip = u8::try_from(index + 10).unwrap();
            let cookie = match c.principal {
                Principal::Anonymous => None,
                Principal::User => app.login(&user.username, &user_pw, ip).await.1,
                Principal::Admin => app.login(&admin.username, &admin_pw, ip).await.1,
            };
            let target = match c.relation {
                Relation::Own => String::new(),
                Relation::Other => other.id.clone(),
                Relation::Unknown => gw_db::new_id(),
            };
            let path = c.route.1.replace("{id}", &target);
            let mut call = Call::new(c.route.0.clone(), &path).ip(ip);
            if let Some(cookie) = &cookie {
                call = call.cookie(cookie);
            }
            call = match c.route.1 {
                "/api/v1/me/password" => {
                    call.json(json!({ "current_password": user_pw, "new_password": password() }))
                }
                "/api/v1/setup" => call.json(json!({
                    "token": "0".repeat(64),
                    "username": "late",
                    "email": "late@example.com",
                    "password": password(),
                })),
                "/api/v1/auth/register" => call.json(json!({})),
                _ => call,
            };
            let status = app.send(call.build()).await.status;
            if status != c.expect {
                failures.push(format!("{c:?} got {status}"));
            }
            // Restore the original password so later rows can still sign in.
            if c.route.1 == "/api/v1/me/password" && status == StatusCode::OK {
                return_password(&app, &user.id, &user_pw).await;
            }
        }
        assert!(failures.is_empty(), "{failures:#?}");
    })
    .await;
}

/// Put the original password back so the remaining rows can sign in with it.
async fn return_password(app: &TestApp, user_id: &str, original: &str) {
    gw_server::auth::accounts::Accounts::new(&app.db, &app.state.auth)
        .set_password(
            user_id,
            &secrecy::SecretString::from(original),
            gw_server::audit::AuditActor::LocalCli,
        )
        .await
        .unwrap();
}
