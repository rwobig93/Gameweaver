//! Built-in games over HTTP: the list with its `added` flag, adding one, the duplicate and
//! unknown id answers, and the allow, deny and not-found rows of both routes.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness, woven_support};

use auth_support::Call;
use authz::{Case, Relation, Who, World, authz_cases, case};
use axum::http::{Method, StatusCode};
use gw_db::repo::game_files::{GameFileRepo, SqlGameFileRepo};
use gw_db::repo::games::{GameRepo, SqlGameRepo};
use gw_db::repo::profiles::{ProfileRepo, SqlProfileRepo};
use gw_server::catalog::collection::Catalog;
use harness::with_each_backend;
use serde_json::Value;
use woven_support::rig;

const LIST: &str = "/api/v1/catalog/builtins";
const MINECRAFT: &str = "/api/v1/catalog/builtins/minecraft-java";
const UNKNOWN: &str = "/api/v1/catalog/builtins/no-such-game";

/// The entry of Minecraft Java in the list, which holds every game of the built-in catalog.
fn minecraft(list: &Value) -> &Value {
    let entries = list.as_array().expect("a list");
    assert_eq!(entries.len(), Catalog::built_in().unwrap().list().len());
    entries
        .iter()
        .find(|e| e["id"] == "minecraft-java")
        .expect("minecraft")
}

async fn send(world: &World, who: Who, method: Method, path: &str) -> (StatusCode, Value) {
    let mut call = Call::new(method, path).ip(95);
    if let Some(cookie) = world.session_for(who).await {
        call = call.cookie(&cookie);
    }
    let reply = world.app.send(call.build()).await;
    (reply.status, reply.body)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_builtin_is_listed_added_once_and_then_marked_added() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;

        let (status, list) = send(&world, Who::Operator, Method::GET, LIST).await;
        assert_eq!(status, StatusCode::OK, "{list}");
        let entry = minecraft(&list);
        assert_eq!(entry["id"], "minecraft-java");
        assert_eq!(entry["added"], false);
        assert_eq!(entry["linked"], false);
        assert_eq!(entry["game_id"], Value::Null);
        assert_eq!(entry["source_kind"], "manual");
        assert_eq!(entry["java_min_major"], 25);
        assert!(entry["eula_url"].as_str().unwrap().starts_with("https://"));

        let (status, game) = send(&world, Who::Admin, Method::POST, MINECRAFT).await;
        assert_eq!(status, StatusCode::CREATED, "{game}");
        assert_eq!(game["slug"], "minecraft-java");
        let id = game["id"].as_str().unwrap();
        assert!(SqlGameRepo::new(db.clone()).get(id).await.is_ok());
        let profile = SqlProfileRepo::new(db.clone())
            .default_for_game(id)
            .await
            .unwrap()
            .expect("default profile");
        assert_eq!(profile.origin, "native");
        assert!(!profile.review_required);
        assert!(
            SqlGameFileRepo::new(db.clone())
                .check(id)
                .await
                .unwrap()
                .is_some()
        );

        let (_, list) = send(&world, Who::Operator, Method::GET, LIST).await;
        let entry = minecraft(&list);
        assert_eq!(entry["added"], true);
        assert_eq!(entry["linked"], true);
        assert_eq!(entry["game_id"], id);
        let added = list
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["added"] == true);
        assert_eq!(added.count(), 1, "{list}");

        let (status, again) = send(&world, Who::Admin, Method::POST, MINECRAFT).await;
        assert_eq!(status, StatusCode::CONFLICT, "{again}");
        let (status, missing) = send(&world, Who::Admin, Method::POST, UNKNOWN).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn every_route_has_allow_deny_and_not_found_rows() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let (ok, created, unauth, forbidden, hidden, conflict) = (
            StatusCode::OK,
            StatusCode::CREATED,
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
            StatusCode::NOT_FOUND,
            StatusCode::CONFLICT,
        );
        let row = |m: Method, p: &'static str, who: Who, expect: StatusCode| -> Case {
            case(m, p, who, Relation::Own, expect)
        };
        let mut cases: Vec<Case> = Vec::new();

        for (who, expect) in [
            (Who::Admin, ok),
            (Who::Operator, ok),
            (Who::Owner, ok),
            (Who::Unrelated, ok),
            (Who::ServiceAccount, ok),
            (Who::Granted(gw_server::rbac::catalog::Level::View), ok),
            (Who::Anonymous, unauth),
            (Who::Disabled, unauth),
        ] {
            cases.push(row(Method::GET, LIST, who, expect));
        }

        // Denied callers first: the first successful add makes every later one a duplicate.
        for (who, expect) in [
            (Who::Operator, forbidden),
            (Who::Owner, forbidden),
            (Who::Unrelated, forbidden),
            (Who::ServiceAccount, forbidden),
            (Who::Anonymous, unauth),
            (Who::Disabled, unauth),
            (Who::Admin, hidden),
        ] {
            let path = if expect == hidden { UNKNOWN } else { MINECRAFT };
            cases.push(row(Method::POST, path, who, expect));
        }
        cases.push(row(Method::POST, MINECRAFT, Who::Admin, created));
        cases.push(row(Method::POST, MINECRAFT, Who::Admin, conflict));
        authz_cases(&world, &cases).await;
    })
    .await;
}
