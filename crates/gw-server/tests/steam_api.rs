//! The Steam catalogue routes: allow, deny and not-found rows, the opt-in refusal and the
//! failure list.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/auth.rs"]
mod auth_support;
#[path = "support/authz.rs"]
mod authz;
#[path = "../../gw-db/tests/harness.rs"]
mod harness;
#[path = "support/woven.rs"]
mod woven_support;

use auth_support::Call;
use authz::{Case, Relation, Who, World, authz_cases, case};
use axum::http::{Method, StatusCode};
use gw_db::repo::steam_import_failures::{
    SqlSteamImportFailureRepo, SteamImportFailureRepo, SteamImportFailureRow,
};
use harness::with_each_backend;
use serde_json::{Value, json};
use woven_support::rig;

const BASE: &str = "/api/v1/catalogue/steam";
const UNKNOWN_GAME: &str = "/api/v1/catalogue/steam/check/00000000-0000-7000-8000-00000000dead";

async fn get(world: &World, path: &str) -> (StatusCode, Value) {
    let cookie = world.session_for(Who::Admin).await.unwrap();
    let reply = world
        .app
        .send(Call::get(path).ip(81).cookie(&cookie).build())
        .await;
    (reply.status, reply.body)
}

fn failure(app_id: i64, reason: &str, excluded: bool) -> SteamImportFailureRow {
    SteamImportFailureRow {
        app_id,
        name: format!("App {app_id}"),
        reason: reason.to_owned(),
        failure_count: 1,
        last_attempt_at: "2026-01-01T00:00:00.000Z".to_owned(),
        next_recheck_at: None,
        excluded,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn failures_are_listed_filtered_and_cleared() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        let repo = SqlSteamImportFailureRepo::new(db);
        repo.upsert(&failure(10, "not_game", true)).await.unwrap();
        repo.upsert(&failure(20, "ambiguous", false)).await.unwrap();
        let (status, page) = get(&world, &format!("{BASE}/failures")).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert_eq!(page["total"], 2);
        let (_, page) = get(&world, &format!("{BASE}/failures?filter[reason]=ambiguous")).await;
        assert_eq!(page["items"][0]["app_id"], 20);
        assert_eq!(page["total"], 1);
        let (_, page) = get(&world, &format!("{BASE}/failures?filter[excluded]=true")).await;
        assert_eq!(page["items"][0]["app_id"], 10);
        let (status, _) = get(&world, &format!("{BASE}/failures?filter[reason]=nope")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sync_needs_the_operator_to_opt_in() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let cookie = world.session_for(Who::Admin).await.unwrap();
        let reply = world
            .app
            .send(
                Call::post(&format!("{BASE}/sync"))
                    .ip(82)
                    .cookie(&cookie)
                    .build(),
            )
            .await;
        assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.body);
        assert_eq!(reply.body["code"], "steam_sync_disabled");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn steam_routes_allow_deny_and_hide() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        let repo = SqlSteamImportFailureRepo::new(db);
        repo.upsert(&failure(777, "error", false)).await.unwrap();
        let cookie = world.session_for(Who::Admin).await.unwrap();
        let made = world
            .app
            .send(
                Call::post("/api/v1/games")
                    .ip(83)
                    .cookie(&cookie)
                    .json(json!({ "name": "Manual", "source_kind": "manual" }))
                    .build(),
            )
            .await;
        let manual_id = made.body["id"].as_str().unwrap().to_owned();
        let leak = |path: String| -> &'static str { Box::leak(path.into_boxed_str()) };
        let manual_check = leak(format!("{BASE}/check/{manual_id}"));
        let (sync, failures, clear, clear_unknown) = (
            leak(format!("{BASE}/sync")),
            leak(format!("{BASE}/failures")),
            leak(format!("{BASE}/failures/777")),
            leak(format!("{BASE}/failures/999")),
        );
        let (ok, gone, unauth, forbidden, hidden, invalid, disabled) = (
            StatusCode::OK,
            StatusCode::NO_CONTENT,
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
            StatusCode::NOT_FOUND,
            StatusCode::BAD_REQUEST,
            StatusCode::CONFLICT,
        );
        let row = |m: Method, p: &'static str, who: Who, expect: StatusCode| -> Case {
            case(m, p, who, Relation::Own, expect)
        };
        let mut cases: Vec<Case> = Vec::new();
        let denied = [
            (Who::Operator, forbidden),
            (Who::Owner, forbidden),
            (Who::Unrelated, forbidden),
            (Who::ServiceAccount, forbidden),
            (Who::Anonymous, unauth),
            (Who::Disabled, unauth),
        ];
        let routes: [(Method, &'static str, StatusCode); 4] = [
            (Method::POST, sync, disabled),
            (Method::POST, manual_check, invalid),
            (Method::GET, failures, ok),
            (Method::DELETE, clear, gone),
        ];
        for (method, path, admin) in routes {
            cases.push(row(method.clone(), path, Who::Admin, admin));
            for (who, expect) in denied {
                cases.push(row(method.clone(), path, who, expect));
            }
        }
        cases.push(row(Method::POST, UNKNOWN_GAME, Who::Admin, hidden));
        cases.push(row(Method::POST, UNKNOWN_GAME, Who::Operator, forbidden));
        cases.push(row(Method::DELETE, clear_unknown, Who::Admin, hidden));
        cases.push(row(Method::DELETE, clear_unknown, Who::Operator, forbidden));
        authz_cases(&world, &cases).await;
    })
    .await;
}
