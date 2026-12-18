//! API tokens and service accounts end to end: scopes intersected with live grants,
//! revocation and expiry, hashing at rest, per-address throttling, the grant ceiling and
//! step-up on minting, the bearer and cookie rules, and the authorization rows of every
//! route.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/auth.rs"]
mod auth_support;
#[path = "support/authz.rs"]
mod authz;
#[path = "../../gw-db/tests/harness.rs"]
mod harness;

use std::sync::Arc;

use auth_support::{Call, Reply, TestApp};
use authz::{Ctx, Relation, Who, World, authz_cases, case, insert_grant, mint_token};
use axum::extract::{Path, State};
use axum::http::{Method, StatusCode, header};
use gw_db::Db;
use gw_db::repo::grants::GLOBAL_SCOPE;
use gw_db::repo::grants::GrantPrincipal;
use gw_db::repo::roles::{ADMIN_ROLE_ID, RoleRepo, SqlRoleRepo, USER_ROLE_ID, VIEWER_ROLE_ID};
use gw_db::repo::secrets::SqlSecretRepo;
use gw_server::app::AppState;
use gw_server::audit::AuditActor;
use gw_server::auth::accounts::Accounts;
use gw_server::auth::{now, sha256, timestamp};
use gw_server::crypto::{self, KekLocator, SecretStore};
use gw_server::error::ApiError;
use gw_server::rbac::catalog::Verb;
use gw_server::rbac::manage::Rbac;
use gw_server::rbac::routes::guarded;
use gw_server::rbac::scope::ScopeKind;
use gw_server::rbac::{Authz, Policy, Routes};
use gw_server::settings::{Settings, SettingsRegistry};
use harness::with_each_backend;
use serde_json::{Value, json};
use totp_rs::{Algorithm, Builder, Secret};
use tower::ServiceExt;

const MY_TOKENS: &str = "/api/v1/me/tokens";
const MY_TOKEN: &str = "/api/v1/me/tokens/{token}";
const SERVICE_ACCOUNTS: &str = "/api/v1/service-accounts";
const SA_TOKENS: &str = "/api/v1/service-accounts/{service}/tokens";
const SA_TOKEN: &str = "/api/v1/service-accounts/{service}/tokens/{token}";

fn code_of(reply: &Reply) -> &str {
    reply.body["code"].as_str().unwrap_or_default()
}

fn new_token(_: &Ctx) -> Value {
    json!({ "name": "ci", "scopes": ["game.view"] })
}

fn service_token(_: &Ctx) -> Value {
    json!({ "name": "deploy", "scopes": ["server.view"], "expires_in_days": 30 })
}

fn new_service(ctx: &Ctx) -> Value {
    json!({ "username": format!("svc-{}", ctx.unique) })
}

async fn send(app: &TestApp, call: Call) -> Reply {
    app.send(call.build()).await
}

/// Create a token through the API on the session `cookie`; returns the reply.
async fn create_own(app: &TestApp, cookie: &str, body: Value) -> Reply {
    send(app, Call::post(MY_TOKENS).cookie(cookie).json(body)).await
}

/// Create a token through the API and return its id and text.
async fn mint_own(app: &TestApp, cookie: &str, scopes: &[&str]) -> (String, String) {
    let reply = create_own(app, cookie, json!({ "name": "t", "scopes": scopes })).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{reply:?}");
    assert_eq!(reply.headers[header::CACHE_CONTROL], "no-store");
    (
        reply.body["token"]["id"].as_str().unwrap().to_owned(),
        reply.body["value"].as_str().unwrap().to_owned(),
    )
}

/// Run `sql` with two text parameters on either backend.
async fn exec(db: &Db, sql: &'static str, a: &str, b: &str) {
    match db {
        Db::Sqlite(p) => {
            sqlx::query(sql)
                .bind(a)
                .bind(b)
                .execute(&p.writer)
                .await
                .unwrap();
        }
        Db::Postgres(p) => {
            sqlx::query(sql)
                .bind(a)
                .bind(b)
                .execute(&p.pool)
                .await
                .unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn token_routes_allow_deny_and_hide() {
    use Relation::{Other, Own, Unknown};
    use Who::{Admin, Anonymous, Disabled, Named, Operator, ServiceAccount, Unrelated, Woven};
    with_each_backend(|db, _| async move {
        let mut world = World::new(db).await;
        world
            .add_user("manager", &[VIEWER_ROLE_ID], &[Verb::UserManage])
            .await;
        let (ok, created, gone) = (StatusCode::OK, StatusCode::CREATED, StatusCode::NO_CONTENT);
        let (unauth, forbidden, hidden) = (
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
            StatusCode::NOT_FOUND,
        );
        let mut cases = vec![
            case(Method::GET, MY_TOKENS, Unrelated, Own, ok),
            case(Method::GET, MY_TOKENS, ServiceAccount, Own, ok),
            case(Method::POST, MY_TOKENS, Unrelated, Own, created).with_body(new_token),
            case(Method::POST, MY_TOKENS, Operator, Own, created).with_body(new_token),
            // A token cannot mint or revoke tokens.
            case(Method::POST, MY_TOKENS, ServiceAccount, Own, forbidden).with_body(new_token),
            case(Method::DELETE, MY_TOKEN, ServiceAccount, Own, forbidden),
            case(Method::DELETE, MY_TOKEN, Unrelated, Own, gone),
            case(Method::DELETE, MY_TOKEN, Unrelated, Other, hidden),
            case(Method::DELETE, MY_TOKEN, Unrelated, Unknown, hidden),
            case(Method::DELETE, MY_TOKEN, Admin, Other, hidden),
            case(Method::GET, SERVICE_ACCOUNTS, Admin, Own, ok),
            case(Method::GET, SERVICE_ACCOUNTS, Named("manager"), Own, ok),
            case(Method::GET, SERVICE_ACCOUNTS, Operator, Own, forbidden),
            case(Method::GET, SERVICE_ACCOUNTS, Unrelated, Own, forbidden),
            case(
                Method::GET,
                SERVICE_ACCOUNTS,
                ServiceAccount,
                Own,
                forbidden,
            ),
            case(Method::POST, SERVICE_ACCOUNTS, Admin, Own, created).with_body(new_service),
            case(
                Method::POST,
                SERVICE_ACCOUNTS,
                Named("manager"),
                Own,
                created,
            )
            .with_body(new_service),
            case(Method::POST, SERVICE_ACCOUNTS, Unrelated, Own, forbidden).with_body(new_service),
            case(Method::GET, SA_TOKENS, Admin, Own, ok),
            case(Method::GET, SA_TOKENS, Named("manager"), Own, ok),
            // The account of a person is not a service account.
            case(Method::GET, SA_TOKENS, Admin, Other, hidden),
            case(Method::GET, SA_TOKENS, Admin, Unknown, hidden),
            case(Method::GET, SA_TOKENS, Unrelated, Own, forbidden),
            case(Method::POST, SA_TOKENS, Admin, Own, created).with_body(service_token),
            case(Method::POST, SA_TOKENS, Named("manager"), Own, created).with_body(service_token),
            case(Method::POST, SA_TOKENS, Admin, Other, hidden).with_body(service_token),
            case(Method::POST, SA_TOKENS, Admin, Unknown, hidden).with_body(service_token),
            case(Method::POST, SA_TOKENS, Unrelated, Own, forbidden).with_body(service_token),
            case(Method::POST, SA_TOKENS, ServiceAccount, Own, forbidden).with_body(service_token),
            case(Method::DELETE, SA_TOKEN, Admin, Own, gone),
            case(Method::DELETE, SA_TOKEN, Named("manager"), Own, gone),
            case(Method::DELETE, SA_TOKEN, Admin, Other, hidden),
            case(Method::DELETE, SA_TOKEN, Admin, Unknown, hidden),
            case(Method::DELETE, SA_TOKEN, Unrelated, Own, forbidden),
        ];
        for route in [
            (Method::GET, MY_TOKENS),
            (Method::POST, MY_TOKENS),
            (Method::DELETE, MY_TOKEN),
            (Method::GET, SERVICE_ACCOUNTS),
            (Method::POST, SERVICE_ACCOUNTS),
            (Method::GET, SA_TOKENS),
            (Method::POST, SA_TOKENS),
            (Method::DELETE, SA_TOKEN),
        ] {
            for who in [Anonymous, Disabled, Woven] {
                let row = case(route.0.clone(), route.1, who, Own, unauth);
                cases.push(if route.0 == Method::POST {
                    row.with_body(new_token)
                } else {
                    row
                });
            }
        }
        authz_cases(&world, &cases).await;
    })
    .await;
}

async fn view_server(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let scope = Rbac::new(&state)?.entity(ScopeKind::Server, &id).await?;
    authz.authorize(Verb::ServerView, Some(&scope))?;
    Ok(StatusCode::OK)
}

async fn start_server(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let scope = Rbac::new(&state)?.entity(ScopeKind::Server, &id).await?;
    authz.authorize(Verb::ServerStart, Some(&scope))?;
    Ok(StatusCode::NO_CONTENT)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_token_scoped_to_view_cannot_start_a_server_its_owner_can() {
    with_each_backend(|db, _| async move {
        let world = World::new(db.clone()).await;
        let state = world.app.state.clone();
        // Server routes as the lifecycle feature declares them, behind the real guard.
        let (router, table) = Routes::new()
            .get(
                "/servers/{id}",
                view_server,
                Policy::Scoped(&[Verb::ServerView]),
            )
            .post(
                "/servers/{id}/start",
                start_server,
                Policy::Scoped(&[Verb::ServerStart]),
            )
            .into_parts();
        let app = guarded(router, state.clone(), table).with_state(state);
        let status = |call: Call| {
            let app = app.clone();
            async move { app.oneshot(call.build()).await.unwrap().status() }
        };
        let own = world.entities.server_own.clone();
        let start = format!("/servers/{own}/start");
        let owner = world.session_for(Who::Owner).await.unwrap();
        let (_, view_only) = mint_own(&world.app, &owner, &["server.view"]).await;
        let (_, starter) = mint_own(&world.app, &owner, &["server.view", "server.start"]).await;

        assert_eq!(
            status(Call::post(&start).cookie(&owner)).await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            status(Call::get(&format!("/servers/{own}")).bearer(&view_only)).await,
            StatusCode::OK
        );
        assert_eq!(
            status(Call::post(&start).bearer(&view_only)).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            status(Call::post(&start).bearer(&starter)).await,
            StatusCode::NO_CONTENT
        );
        // Another owner's server stays hidden from the token, as from its owner.
        let other = format!("/servers/{}/start", world.entities.server_other);
        assert_eq!(
            status(Call::post(&other).bearer(&starter)).await,
            StatusCode::NOT_FOUND
        );

        // A narrow token of an Admin holds only its scopes, and no Admin-only powers.
        let admin = world.session_for(Who::Admin).await.unwrap();
        let (_, narrow) = mint_own(&world.app, &admin, &["game.view"]).await;
        let (_, auditor) = mint_own(&world.app, &admin, &["audit.read"]).await;
        let audit = |token: &str| send(&world.app, Call::get("/api/v1/audit").bearer(token));
        assert_eq!(audit(&narrow).await.status, StatusCode::FORBIDDEN);
        assert_eq!(audit(&auditor).await.status, StatusCode::OK);
        assert_eq!(
            status(Call::post(&start).bearer(&narrow)).await,
            StatusCode::NOT_FOUND
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn token_permissions_follow_the_owners_grants_live() {
    with_each_backend(|db, _| async move {
        let world = World::new(db.clone()).await;
        let (live, _) = world.app.user_with_roles("live", &[USER_ROLE_ID]).await;
        let grant = insert_grant(
            &db,
            GrantPrincipal::User(live.id.clone()),
            Verb::RoleManage.as_str(),
            GLOBAL_SCOPE,
            "",
        )
        .await;
        let (_, token) = mint_token(&db, &live.id, &["role.manage", "game.view"]).await;
        let roles = || send(&world.app, Call::get("/api/v1/roles").bearer(&token));
        assert_eq!(roles().await.status, StatusCode::OK);

        // Removing the owner's grant applies to the token at its next request.
        let admin = world.session_for(Who::Admin).await.unwrap();
        let removed = send(
            &world.app,
            Call::delete(&format!("/api/v1/grants/{grant}")).cookie(&admin),
        )
        .await;
        assert_eq!(removed.status, StatusCode::NO_CONTENT, "{removed:?}");
        assert_eq!(roles().await.status, StatusCode::FORBIDDEN);
        // The token keeps working for what the owner still holds.
        assert_eq!(
            send(
                &world.app,
                Call::get("/api/v1/permissions/catalog").bearer(&token)
            )
            .await
            .status,
            StatusCode::OK
        );
        // A role that grants the verb again brings it back, still without new credentials.
        let assigned = send(
            &world.app,
            Call::new(
                Method::PUT,
                &format!("/api/v1/users/{}/roles/{ADMIN_ROLE_ID}", live.id),
            )
            .cookie(&admin),
        )
        .await;
        assert_eq!(assigned.status, StatusCode::NO_CONTENT, "{assigned:?}");
        assert_eq!(roles().await.status, StatusCode::OK);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn revoked_expired_and_disabled_tokens_get_401() {
    with_each_backend(|db, _| async move {
        let world = World::new(db.clone()).await;
        let cookie = world.session_for(Who::Unrelated).await.unwrap();
        let list = |token: String| send(&world.app, Call::get(MY_TOKENS).bearer(&token));

        let (id, token) = mint_own(&world.app, &cookie, &["game.view"]).await;
        let reply = list(token.clone()).await;
        assert_eq!(reply.status, StatusCode::OK);
        // The use is recorded on the token.
        let listed = reply.body.as_array().unwrap();
        let entry = listed.iter().find(|t| t["id"] == id.as_str()).unwrap();
        assert!(entry["last_used_at"].is_string(), "{entry}");
        assert_eq!(entry["last_used_ip"], "192.0.2.1");
        assert_eq!(entry["status"], "active");
        assert!(entry.get("value").is_none() && entry.get("token_hash").is_none());

        let revoked = send(
            &world.app,
            Call::delete(&format!("{MY_TOKENS}/{id}")).cookie(&cookie),
        )
        .await;
        assert_eq!(revoked.status, StatusCode::NO_CONTENT);
        let reply = list(token.clone()).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
        assert_eq!(code_of(&reply), "unauthorized");
        // Revoking twice is fine; the listing says what happened.
        let again = send(
            &world.app,
            Call::delete(&format!("{MY_TOKENS}/{id}")).cookie(&cookie),
        )
        .await;
        assert_eq!(again.status, StatusCode::NO_CONTENT);
        let mine = send(&world.app, Call::get(MY_TOKENS).cookie(&cookie)).await;
        assert_eq!(mine.body[0]["status"], "revoked");

        let (id, token) = mint_own(&world.app, &cookie, &["game.view"]).await;
        let past = timestamp(now() - time::Duration::seconds(1));
        exec(
            &db,
            "UPDATE api_tokens SET expires_at = $1 WHERE id = $2",
            &past,
            &id,
        )
        .await;
        assert_eq!(list(token).await.status, StatusCode::UNAUTHORIZED);

        // Disabling the owner revokes every token; enabling it again does not restore them.
        let (_, token) = mint_own(&world.app, &cookie, &["game.view"]).await;
        assert_eq!(list(token.clone()).await.status, StatusCode::OK);
        let accounts = Accounts::new(&world.app.db, &world.app.state.auth);
        accounts
            .set_disabled(&world.unrelated.0.id, true, AuditActor::LocalCli)
            .await
            .unwrap();
        assert_eq!(list(token.clone()).await.status, StatusCode::UNAUTHORIZED);
        accounts
            .set_disabled(&world.unrelated.0.id, false, AuditActor::LocalCli)
            .await
            .unwrap();
        assert_eq!(list(token).await.status, StatusCode::UNAUTHORIZED);
        let fresh = world.session_for(Who::Unrelated).await.unwrap();
        let mine = send(&world.app, Call::get(MY_TOKENS).cookie(&fresh)).await;
        assert!(
            mine.body
                .as_array()
                .unwrap()
                .iter()
                .all(|t| t["status"] != "active"),
            "{mine:?}"
        );
        // Failed uses are audited with the token id only.
        let events = world.app.audit.events();
        assert!(
            events
                .iter()
                .any(|e| e.action == "token.auth" && e.summary.contains("revoked"))
        );
    })
    .await;
}

type Row = (
    String,
    String,
    String,
    Vec<u8>,
    Option<String>,
    String,
    String,
);

#[tokio::test(flavor = "multi_thread")]
async fn the_database_and_the_audit_trail_hold_no_token_text() {
    with_each_backend(|db, _| async move {
        let world = World::new(db.clone()).await;
        let cookie = world.session_for(Who::Operator).await.unwrap();
        let (id, token) = mint_own(&world.app, &cookie, &["server.view", "server.start"]).await;
        assert!(token.starts_with("gw_") && token.len() == 55);
        assert_eq!(&token[3..11], id);
        let secret_part = &token[12..];

        let sql = "SELECT id, user_id, name, token_hash, created_by, created_at, expires_at FROM api_tokens";
        let scopes_sql = "SELECT token_id, verb FROM api_token_scopes";
        let (rows, scopes): (Vec<Row>, Vec<(String, String)>) = match &db {
            Db::Sqlite(p) => (
                sqlx::query_as(sql).fetch_all(&p.reader).await.unwrap(),
                sqlx::query_as(scopes_sql).fetch_all(&p.reader).await.unwrap(),
            ),
            Db::Postgres(p) => (
                sqlx::query_as(sql).fetch_all(&p.pool).await.unwrap(),
                sqlx::query_as(scopes_sql).fetch_all(&p.pool).await.unwrap(),
            ),
        };
        let row = rows.iter().find(|r| r.0 == id).unwrap();
        assert_eq!(row.3, sha256(token.as_bytes()).to_vec());
        let text = format!("{rows:?} {scopes:?}");
        assert!(!text.contains(secret_part) && !text.contains(&token));
        for value in [&row.0, &row.1, &row.2, &row.5, &row.6] {
            assert!(!value.contains(secret_part));
        }
        assert!(
            !row.3
                .windows(secret_part.len())
                .any(|w| w == secret_part.as_bytes())
        );
        let events = format!("{:?}", world.app.audit.events());
        assert!(events.contains("token.create") && events.contains(&id));
        assert!(!events.contains(secret_part));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn repeated_invalid_tokens_are_throttled_without_locking_the_owner() {
    with_each_backend(|db, _| async move {
        let world = World::new(db.clone()).await;
        let (owner, password) = world.app.user_with_roles("victim", &[USER_ROLE_ID]).await;
        let (_, valid) = mint_token(&db, &owner.id, &["game.view"]).await;
        let guess = |token: String| send(&world.app, Call::get(MY_TOKENS).ip(50).bearer(&token));
        let mut limited = None;
        for attempt in 0..10 {
            let wrong = authz::mint_token(&db, &owner.id, &["game.view"]).await.1;
            let forged = format!("{}{}", &wrong[..12], &valid[12..]);
            let reply = guess(if attempt % 2 == 0 {
                forged
            } else {
                "not-a-token".into()
            })
            .await;
            if reply.status == StatusCode::TOO_MANY_REQUESTS {
                limited = Some((attempt, reply));
                break;
            }
            assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{reply:?}");
        }
        let (attempt, reply) = limited.expect("invalid tokens are throttled");
        assert!(attempt >= 5, "throttled after {attempt} attempts");
        assert!(reply.headers.contains_key(header::RETRY_AFTER));
        // The address waits, valid token or not; other addresses are unaffected.
        assert_eq!(
            guess(valid.clone()).await.status,
            StatusCode::TOO_MANY_REQUESTS
        );
        let elsewhere = send(&world.app, Call::get(MY_TOKENS).ip(51).bearer(&valid)).await;
        assert_eq!(elsewhere.status, StatusCode::OK);
        // The owner still signs in, even from the throttled address.
        let (login, cookie) = world.app.login("victim", &password, 50).await;
        assert_eq!(login.status, StatusCode::OK, "{login:?}");
        assert_eq!(
            world.app.session_status(&cookie.unwrap()).await,
            StatusCode::OK
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn minting_for_a_service_account_needs_a_superset_or_admin() {
    with_each_backend(|db, _| async move {
        let mut world = World::new(db.clone()).await;
        // The service account holds the Viewer role.
        world
            .add_user("weak", &[USER_ROLE_ID], &[Verb::UserManage])
            .await;
        world
            .add_user("equal", &[VIEWER_ROLE_ID], &[Verb::UserManage])
            .await;
        let path = format!("{SERVICE_ACCOUNTS}/{}/tokens", world.service.id);
        let body = json!({ "name": "deploy", "scopes": ["server.view"] });
        let mint = |who: Who| {
            let (path, body) = (path.clone(), body.clone());
            let world = &world;
            async move {
                let cookie = world.session_for(who).await.unwrap();
                send(&world.app, Call::post(&path).cookie(&cookie).json(body)).await
            }
        };
        let refused = mint(Who::Named("weak")).await;
        assert_eq!(refused.status, StatusCode::FORBIDDEN, "{refused:?}");
        assert_eq!(code_of(&refused), "grant_exceeds_actor");
        assert!(
            world
                .app
                .audit
                .events()
                .iter()
                .any(|e| e.action == "token.create"
                    && e.outcome == gw_server::audit::AuditOutcome::Denied)
        );
        for who in [Who::Named("equal"), Who::Admin] {
            let reply = mint(who).await;
            assert_eq!(reply.status, StatusCode::CREATED, "{who:?}: {reply:?}");
            let token = reply.body["value"].as_str().unwrap();
            // The token acts as the service account within its scopes.
            let audit = send(&world.app, Call::get("/api/v1/audit").bearer(token)).await;
            assert_eq!(audit.status, StatusCode::FORBIDDEN);
            let listed = send(&world.app, Call::get(MY_TOKENS).bearer(token)).await;
            assert_eq!(listed.status, StatusCode::OK);
        }
        // Scopes are limited to what the service account holds, even for an Admin.
        let admin = world.session_for(Who::Admin).await.unwrap();
        let reply = send(
            &world.app,
            Call::post(&path)
                .cookie(&admin)
                .json(json!({ "name": "x", "scopes": ["server.start"] })),
        )
        .await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{reply:?}");
        for bad in [
            json!({ "name": "x", "scopes": [] }),
            json!({ "name": "", "scopes": ["server.view"] }),
            json!({ "name": "x", "scopes": ["no.such.verb"] }),
            json!({ "name": "x", "scopes": ["server.view"], "expires_in_days": 366 }),
            json!({ "name": "x", "scopes": ["server.view"], "expires_in_days": 0 }),
        ] {
            let reply = send(&world.app, Call::post(&path).cookie(&admin).json(bad)).await;
            assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{reply:?}");
        }
        // Revoking a service account's token passes the same ceiling.
        let listed = send(&world.app, Call::get(&path).cookie(&admin)).await;
        let id = listed.body[0]["id"].as_str().unwrap().to_owned();
        let weak = world.session_for(Who::Named("weak")).await.unwrap();
        let reply = send(
            &world.app,
            Call::delete(&format!("{path}/{id}")).cookie(&weak),
        )
        .await;
        assert_eq!(code_of(&reply), "grant_exceeds_actor");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn service_accounts_cannot_sign_in() {
    with_each_backend(|db, _| async move {
        let world = World::new(db).await;
        let admin = world.session_for(Who::Admin).await.unwrap();
        let created = send(
            &world.app,
            Call::post(SERVICE_ACCOUNTS)
                .cookie(&admin)
                .json(json!({ "username": "Deploy-Bot", "display_name": "Deploy bot" })),
        )
        .await;
        assert_eq!(created.status, StatusCode::CREATED, "{created:?}");
        assert_eq!(created.body["username"], "deploy-bot");
        let duplicate = send(
            &world.app,
            Call::post(SERVICE_ACCOUNTS)
                .cookie(&admin)
                .json(json!({ "username": "deploy-bot" })),
        )
        .await;
        assert_eq!(duplicate.status, StatusCode::CONFLICT);
        let listed = send(&world.app, Call::get(SERVICE_ACCOUNTS).cookie(&admin)).await;
        let names: Vec<&str> = listed
            .body
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["username"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["deploy-bot", "w-service"]);
        let (login, _) = world
            .app
            .login("deploy-bot", &auth_support::password(), 60)
            .await;
        assert_eq!(login.status, StatusCode::UNAUTHORIZED);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn bearer_requests_skip_csrf_and_never_combine_with_the_cookie() {
    with_each_backend(|db, _| async move {
        let world = World::new(db).await;
        let cookie = world.session_for(Who::Unrelated).await.unwrap();
        let (_, token) = mint_own(&world.app, &cookie, &["game.view"]).await;
        let read_all = "/api/v1/notifications/read-all";

        // A bearer request changes state without the CSRF header; a cookie request cannot.
        let bearer = send(
            &world.app,
            Call::post(read_all).bearer(&token).without_csrf(),
        )
        .await;
        assert_eq!(bearer.status, StatusCode::OK, "{bearer:?}");
        let cookie_only = send(
            &world.app,
            Call::post(read_all).cookie(&cookie).without_csrf(),
        )
        .await;
        assert_eq!(cookie_only.status, StatusCode::FORBIDDEN);

        // Both together are refused, with or without the CSRF header and on reads too, and
        // also when the bearer token is not valid, so the cookie never rides along.
        for call in [
            Call::post(read_all)
                .cookie(&cookie)
                .bearer(&token)
                .without_csrf(),
            Call::post(read_all).cookie(&cookie).bearer(&token),
            Call::get(MY_TOKENS).cookie(&cookie).bearer(&token),
            Call::post(read_all)
                .cookie(&cookie)
                .bearer("junk")
                .without_csrf(),
            Call::post("/api/v1/auth/logout")
                .cookie(&cookie)
                .bearer(&token),
        ] {
            let reply = send(&world.app, call).await;
            assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{reply:?}");
            assert_eq!(code_of(&reply), "ambiguous_credentials");
        }
        assert_eq!(world.app.session_status(&cookie).await, StatusCode::OK);

        // Another scheme, such as a proxy's own Basic authentication, leaves the cookie
        // flow and its CSRF check as they are.
        let basic = |call: Call| {
            let mut request = call.build();
            request.headers_mut().insert(
                header::AUTHORIZATION,
                header::HeaderValue::from_static("Basic Zm9vOmJhcg=="),
            );
            world.app.send(request)
        };
        assert_eq!(
            basic(Call::get(MY_TOKENS).cookie(&cookie)).await.status,
            StatusCode::OK
        );
        assert_eq!(
            basic(Call::post(read_all).cookie(&cookie).without_csrf())
                .await
                .status,
            StatusCode::FORBIDDEN
        );

        // Routes bound to a browser session refuse tokens.
        for call in [
            Call::get("/api/v1/session").bearer(&token),
            Call::get("/api/v1/me/mfa").bearer(&token),
            Call::post(MY_TOKENS)
                .bearer(&token)
                .json(json!({ "name": "x", "scopes": ["game.view"] })),
            Call::delete(&format!("{MY_TOKENS}/{}", &token[3..11])).bearer(&token),
            Call::post("/api/v1/me/password")
                .bearer(&token)
                .json(json!({ "current_password": "a", "new_password": "b" })),
        ] {
            let reply = send(&world.app, call).await;
            assert_eq!(reply.status, StatusCode::FORBIDDEN, "{reply:?}");
            assert_eq!(code_of(&reply), "session_required");
        }
        // An unknown bearer token is a 401, never a fallback to anything else.
        let reply = send(&world.app, Call::get(MY_TOKENS).bearer("gw_x")).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    })
    .await;
}

// --- second factor ---

async fn store_for(db: &Db, dir: &std::path::Path) -> SecretStore {
    let repo = SqlSecretRepo::new(db.clone());
    let locator = KekLocator {
        configured: None,
        credentials_dir: None,
        docker_secret: None,
        default_path: KekLocator::default_path_in(dir),
    };
    let loaded = crypto::load_or_create_with(&locator, dir, &repo)
        .await
        .unwrap();
    SecretStore::new(repo, loaded.kek)
}

/// A seeded world with the secret store and the production settings attached.
async fn rig(db: Db) -> (World, Arc<Settings>) {
    let mut world = World::new(db.clone()).await;
    let store = store_for(&db, world.app.dir.path()).await;
    let settings = Settings::load(
        db,
        Arc::new(store.clone()),
        Arc::clone(&world.app.state.events),
        SettingsRegistry::production().build().unwrap(),
        Vec::new(),
    )
    .await
    .unwrap();
    world.app.state = world
        .app
        .state
        .clone()
        .with_secrets(store)
        .with_settings(Arc::clone(&settings));
    (world, settings)
}

fn totp(secret: &str) -> String {
    let totp = Builder::new()
        .with_algorithm(Algorithm::SHA1)
        .with_secret(Secret::try_from_base32(secret).unwrap())
        .build()
        .unwrap();
    totp.generate(u64::try_from(now().unix_timestamp()).unwrap())
        .to_string()
}

/// Enroll an authenticator on `cookie`; returns its secret.
async fn enroll(app: &TestApp, cookie: &str, password: &str) -> String {
    let begun = send(
        app,
        Call::post("/api/v1/me/mfa/totp/begin")
            .cookie(cookie)
            .json(json!({ "password": password })),
    )
    .await;
    assert_eq!(begun.status, StatusCode::OK, "{begun:?}");
    let secret = begun.body["secret"].as_str().unwrap().to_owned();
    let confirmed = send(
        app,
        Call::post("/api/v1/me/mfa/totp/confirm")
            .cookie(cookie)
            .json(json!({ "code": totp(&secret) })),
    )
    .await;
    assert_eq!(confirmed.status, StatusCode::OK, "{confirmed:?}");
    secret
}

#[tokio::test(flavor = "multi_thread")]
async fn minting_asks_accounts_with_mfa_for_a_fresh_code() {
    with_each_backend(|db, _| async move {
        let (world, settings) = rig(db.clone()).await;
        let (alice, password) = world.app.user_with_roles("alice", &[ADMIN_ROLE_ID]).await;
        let (login, cookie) = world.app.login("alice", &password, 70).await;
        assert_eq!(login.status, StatusCode::OK);
        let cookie = cookie.unwrap();
        enroll(&world.app, &cookie, &password).await;
        let body = json!({ "name": "ci", "scopes": ["game.view"] });

        // Enrollment counts as a fresh verification; eleven minutes later it does not.
        assert_eq!(
            create_own(&world.app, &cookie, body.clone()).await.status,
            StatusCode::CREATED
        );
        let stale = timestamp(now() - time::Duration::minutes(11));
        exec(
            &db,
            "UPDATE sessions SET mfa_verified_at = $1 WHERE user_id = $2",
            &stale,
            &alice.id,
        )
        .await;
        let reply = create_own(&world.app, &cookie, body.clone()).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{reply:?}");
        assert_eq!(code_of(&reply), "mfa_stepup_required");
        let sa = format!("{SERVICE_ACCOUNTS}/{}/tokens", world.service.id);
        let reply = send(
            &world.app,
            Call::post(&sa).cookie(&cookie).json(body.clone()),
        )
        .await;
        assert_eq!(code_of(&reply), "mfa_stepup_required");
        let id = send(&world.app, Call::get(MY_TOKENS).cookie(&cookie))
            .await
            .body[0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let reply = send(
            &world.app,
            Call::delete(&format!("{MY_TOKENS}/{id}")).cookie(&cookie),
        )
        .await;
        assert_eq!(code_of(&reply), "mfa_stepup_required");

        // With the toggle off, the stale session mints again.
        let plain_admin = world.session_for(Who::Admin).await.unwrap();
        let toggled = send(
            &world.app,
            Call::new(Method::PATCH, "/api/v1/settings")
                .cookie(&plain_admin)
                .json(json!({ "auth.stepup.tokens": false })),
        )
        .await;
        assert_eq!(toggled.status, StatusCode::OK, "{toggled:?}");
        assert!(!settings.get::<bool>("auth.stepup.tokens").unwrap());
        assert_eq!(
            create_own(&world.app, &cookie, body.clone()).await.status,
            StatusCode::CREATED
        );

        // An account without a second factor is never asked.
        let plain = world.session_for(Who::Unrelated).await.unwrap();
        assert_eq!(
            create_own(&world.app, &plain, body.clone()).await.status,
            StatusCode::CREATED
        );

        // A session still waiting for its second factor cannot mint at all.
        let (pending, pending_cookie) = world.app.login("alice", &password, 71).await;
        assert_eq!(pending.body["mfa_required"], true);
        let reply = create_own(&world.app, &pending_cookie.unwrap(), body).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN);
        assert_eq!(code_of(&reply), "mfa_required");
    })
    .await;
}

fn warning_codes(reply: &Reply) -> Vec<&str> {
    reply.body["warnings"]
        .as_array()
        .expect("the mint reply always has a warnings array")
        .iter()
        .filter_map(|w| w["code"].as_str())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn admin_level_tokens_carry_a_warning_and_an_audit_flag() {
    with_each_backend(|db, _| async move {
        let mut world = World::new(db.clone()).await;
        let all: Vec<&str> = Verb::ALL.iter().map(|v| v.as_str()).collect();
        let admin = world.session_for(Who::Admin).await.unwrap();

        let full = create_own(&world.app, &admin, json!({ "name": "all", "scopes": all })).await;
        assert_eq!(full.status, StatusCode::CREATED, "{full:?}");
        assert_eq!(warning_codes(&full), ["token_full_access"]);
        assert!(
            full.body["warnings"][0]["message"]
                .as_str()
                .unwrap()
                .contains("full control of this server")
        );
        assert_eq!(full.body["token"]["admin_level"], true);
        let full_id = full.body["token"]["id"].as_str().unwrap().to_owned();
        let full_text = full.body["value"].as_str().unwrap().to_owned();

        let scoped = create_own(
            &world.app,
            &admin,
            json!({ "name": "narrow", "scopes": ["server.view"] }),
        )
        .await;
        assert_eq!(scoped.status, StatusCode::CREATED, "{scoped:?}");
        assert_eq!(scoped.body["warnings"], json!([]));
        assert_eq!(scoped.body["token"]["admin_level"], false);
        let scoped_id = scoped.body["token"]["id"].as_str().unwrap().to_owned();

        // A non-Admin holding every verb through grants has no Admin role to keep.
        world
            .add_user("everything", &[USER_ROLE_ID], Verb::ALL)
            .await;
        let cookie = world.session_for(Who::Named("everything")).await.unwrap();
        let plain = create_own(&world.app, &cookie, json!({ "name": "all", "scopes": all })).await;
        assert_eq!(plain.status, StatusCode::CREATED, "{plain:?}");
        assert_eq!(plain.body["warnings"], json!([]));
        assert_eq!(plain.body["token"]["admin_level"], false);

        let listed = send(&world.app, Call::get(MY_TOKENS).cookie(&admin)).await;
        let flag = |id: &str| {
            listed
                .body
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["id"] == id)
                .map(|t| t["admin_level"].clone())
        };
        assert_eq!(flag(&full_id), Some(json!(true)));
        assert_eq!(flag(&scoped_id), Some(json!(false)));

        let events = world.app.audit.events();
        let created = |id: &str| {
            events
                .iter()
                .find(|e| {
                    e.action == "token.create" && e.target.as_ref().is_some_and(|t| t.1 == id)
                })
                .unwrap()
                .summary
                .clone()
        };
        assert!(created(&full_id).contains("admin_level: true"));
        assert!(created(&scoped_id).contains("admin_level: false"));
        assert!(!format!("{events:?}").contains(&full_text[12..]));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_service_account_token_is_admin_level_when_the_account_holds_admin() {
    with_each_backend(|db, _| async move {
        let world = World::new(db.clone()).await;
        let repo = SqlRoleRepo::new(db.clone());
        let (user, role, at) = (
            world.service.id.clone(),
            ADMIN_ROLE_ID.to_owned(),
            timestamp(now()),
        );
        db.tx(move |tx| Box::pin(async move { repo.assign_in(tx, &user, &role, &at).await }))
            .await
            .unwrap();
        let path = format!("{SERVICE_ACCOUNTS}/{}/tokens", world.service.id);
        let admin = world.session_for(Who::Admin).await.unwrap();
        let all: Vec<&str> = Verb::ALL.iter().map(|v| v.as_str()).collect();
        let full = send(
            &world.app,
            Call::post(&path)
                .cookie(&admin)
                .json(json!({ "name": "ci", "scopes": all })),
        )
        .await;
        assert_eq!(full.status, StatusCode::CREATED, "{full:?}");
        assert_eq!(warning_codes(&full), ["token_full_access"]);
        let narrow = send(
            &world.app,
            Call::post(&path)
                .cookie(&admin)
                .json(json!({ "name": "ci2", "scopes": ["server.view"] })),
        )
        .await;
        assert_eq!(narrow.body["warnings"], json!([]));
        let listed = send(&world.app, Call::get(&path).cookie(&admin)).await;
        let flags: Vec<bool> = listed
            .body
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["admin_level"].as_bool().unwrap())
            .collect();
        assert_eq!(flags.iter().filter(|f| **f).count(), 1);
        assert_eq!(flags.len(), 3, "the fixture token plus the two new ones");
    })
    .await;
}
