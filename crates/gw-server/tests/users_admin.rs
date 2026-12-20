//! The account list and disabling under `/api/v1/users`: allow, deny and not-found rows,
//! filters and paging, the grant ceiling and the effect of disabling on live sessions.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/auth.rs"]
mod auth_support;
#[path = "support/authz.rs"]
mod authz;
#[path = "../../gw-db/tests/harness.rs"]
mod harness;

use auth_support::Call;
use authz::{Who, World, authz_cases, case};
use axum::http::{Method, StatusCode};
use gw_db::repo::roles::{ADMIN_ROLE_ID, VIEWER_ROLE_ID};
use gw_server::rbac::catalog::Verb;
use harness::with_each_backend;
use serde_json::Value;

const USERS: &str = "/api/v1/users";
const USER: &str = "/api/v1/users/{user}";
const DISABLE: &str = "/api/v1/users/{user}/disable";
const ENABLE: &str = "/api/v1/users/{user}/enable";

async fn world(db: gw_db::Db) -> World {
    let mut world = World::new(db).await;
    world
        .add_user("usermgr", &[VIEWER_ROLE_ID], &[Verb::UserManage])
        .await;
    world
}

async fn call(world: &World, who: Who, method: Method, path: &str) -> (StatusCode, Value) {
    let mut call = Call::new(method, path).ip(79);
    if let Some(cookie) = world.session_for(who).await {
        call = call.cookie(&cookie);
    }
    let reply = world.app.send(call.build()).await;
    (reply.status, reply.body)
}

fn find<'a>(page: &'a Value, id: &str) -> &'a Value {
    page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["id"] == id)
        .unwrap_or_else(|| panic!("{id} is not in {page}"))
}

#[tokio::test(flavor = "multi_thread")]
async fn user_routes_allow_deny_and_hide() {
    use Who::{Admin, Anonymous, Named, Unrelated};
    use authz::Relation::{Other, Own, Unknown};
    with_each_backend(|db, _| async move {
        let world = world(db).await;
        let (ok, no_content, unauth, forbidden, hidden, conflict) = (
            StatusCode::OK,
            StatusCode::NO_CONTENT,
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
            StatusCode::NOT_FOUND,
            StatusCode::CONFLICT,
        );
        let cases = vec![
            case(Method::GET, USERS, Anonymous, Own, unauth),
            case(Method::GET, USERS, Unrelated, Own, forbidden),
            case(Method::GET, USERS, Named("usermgr"), Own, ok),
            case(Method::GET, USERS, Admin, Own, ok),
            case(Method::GET, USER, Anonymous, Other, unauth),
            case(Method::GET, USER, Unrelated, Other, forbidden),
            case(Method::GET, USER, Admin, Other, ok),
            case(Method::GET, USER, Admin, Unknown, hidden),
            case(Method::POST, DISABLE, Anonymous, Other, unauth),
            case(Method::POST, DISABLE, Unrelated, Other, forbidden),
            case(Method::POST, DISABLE, Admin, Unknown, hidden),
            case(Method::POST, DISABLE, Admin, Own, conflict),
            case(Method::POST, DISABLE, Admin, Other, no_content),
            case(Method::POST, ENABLE, Anonymous, Other, unauth),
            case(Method::POST, ENABLE, Unrelated, Other, forbidden),
            case(Method::POST, ENABLE, Admin, Unknown, hidden),
            case(Method::POST, ENABLE, Admin, Other, no_content),
        ];
        authz_cases(&world, &cases).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_list_filters_sorts_and_never_shows_credentials() {
    with_each_backend(|db, _| async move {
        let world = world(db).await;
        let admin_id = world.admin.0.id.clone();
        let viewer_id = world.account(Who::Named("usermgr")).unwrap().0.id.clone();
        let disabled_id = world.disabled.0.id.clone();

        let (status, all) = call(&world, Who::Admin, Method::GET, USERS).await;
        assert_eq!(status, StatusCode::OK, "{all}");
        assert!(all["total"].as_u64().unwrap() >= 4);
        assert!(!all.to_string().contains("password"));
        assert_eq!(find(&all, &admin_id)["admin"], true);
        assert_eq!(find(&all, &viewer_id)["admin"], false);
        assert_eq!(find(&all, &viewer_id)["roles"][0], VIEWER_ROLE_ID);
        assert_eq!(find(&all, &world.service.id)["kind"], "service");

        let (_, page) = call(
            &world,
            Who::Admin,
            Method::GET,
            "/api/v1/users?filter%5Bstatus%5D=disabled",
        )
        .await;
        assert_eq!(page["items"].as_array().unwrap().len(), 1, "{page}");
        assert_eq!(find(&page, &disabled_id)["disabled"], true);

        let uri = format!("/api/v1/users?filter%5Brole%5D={ADMIN_ROLE_ID}");
        let (_, page) = call(&world, Who::Admin, Method::GET, &uri).await;
        assert!(
            page["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|u| u["admin"] == true)
        );

        let (_, page) = call(
            &world,
            Who::Admin,
            Method::GET,
            "/api/v1/users?filter%5Bkind%5D=service",
        )
        .await;
        assert!(
            page["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|u| u["kind"] == "service")
        );

        let (_, page) = call(&world, Who::Admin, Method::GET, "/api/v1/users?q=USERMGR").await;
        assert_eq!(page["total"], 1, "{page}");

        let (_, page) = call(
            &world,
            Who::Admin,
            Method::GET,
            "/api/v1/users?per_page=2&page=2&sort=created_at&dir=desc",
        )
        .await;
        assert_eq!(
            (page["page"].clone(), page["per_page"].clone()),
            (2.into(), 2.into())
        );
        assert!(page["items"].as_array().unwrap().len() <= 2);

        for bad in [
            "/api/v1/users?filter%5Bstatus%5D=gone",
            "/api/v1/users?filter%5Bkind%5D=robot",
            "/api/v1/users?sort=password_hash",
            "/api/v1/users?filter%5Bowner%5D=x",
        ] {
            let (status, _) = call(&world, Who::Admin, Method::GET, bad).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn disabling_ends_the_sessions_and_is_audited() {
    with_each_backend(|db, _| async move {
        let world = world(db).await;
        let target = world.unrelated.0.id.clone();
        let cookie = world.session_for(Who::Unrelated).await.unwrap();
        assert_eq!(world.app.session_status(&cookie).await, StatusCode::OK);

        let path = format!("/api/v1/users/{target}/disable");
        let (status, body) = call(&world, Who::Admin, Method::POST, &path).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        assert_eq!(
            world.app.session_status(&cookie).await,
            StatusCode::UNAUTHORIZED
        );
        assert!(world.app.audit.actions().contains(&"user.disable"));

        let (_, detail) = call(
            &world,
            Who::Admin,
            Method::GET,
            &format!("/api/v1/users/{target}"),
        )
        .await;
        assert_eq!(detail["user"]["disabled"], true);

        let path = format!("/api/v1/users/{target}/enable");
        let (status, _) = call(&world, Who::Admin, Method::POST, &path).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(world.app.audit.actions().contains(&"user.enable"));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_grant_ceiling_protects_admins() {
    with_each_backend(|db, _| async move {
        let world = world(db).await;
        let admin = world.admin.0.id.clone();
        let (status, body) = call(
            &world,
            Who::Named("usermgr"),
            Method::GET,
            &format!("/api/v1/users/{admin}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["manageable"], false);

        let (status, body) = call(
            &world,
            Who::Named("usermgr"),
            Method::POST,
            &format!("/api/v1/users/{admin}/disable"),
        )
        .await;
        assert_eq!(
            (status, body["code"].as_str()),
            (StatusCode::FORBIDDEN, Some("grant_exceeds_actor")),
            "{body}"
        );

        let (_, body) = call(
            &world,
            Who::Admin,
            Method::GET,
            &format!("/api/v1/users/{admin}"),
        )
        .await;
        assert_eq!(body["manageable"], true);
    })
    .await;
}
