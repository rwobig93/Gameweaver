//! The game catalogue API: creation rules, filters, deletion, images, versions and the
//! allow, deny and not-found rows of every route.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness, woven_support};

use std::sync::{Arc, Mutex};

use auth_support::Call;
use authz::{Case, Ctx, Relation, Who, World, authz_cases, case};
use axum::http::{Method, StatusCode};
use gw_db::repo::games::{GameRepo, GameVersionRow, SqlGameRepo};
use gw_server::catalogue::games::{GameUsage, GameUsages, UsageFuture};
use harness::with_each_backend;
use serde_json::{Value, json};
use woven_support::rig;

const GAMES: &str = "/api/v1/games";
const UNKNOWN: &str = "/api/v1/games/00000000-0000-7000-8000-00000000dead";
const STEAM_IMAGE: &str = "https://shared.fastly.steamstatic.com/store_item_assets/a.jpg";

async fn send(
    world: &World,
    who: Who,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut call = Call::new(method, path).ip(79);
    if let Some(cookie) = world.session_for(who).await {
        call = call.cookie(&cookie);
    }
    if let Some(body) = body {
        call = call.json(body);
    }
    let reply = world.app.send(call.build()).await;
    (reply.status, reply.body)
}

async fn create(world: &World, body: Value) -> (StatusCode, Value) {
    send(world, Who::Admin, Method::POST, GAMES, Some(body)).await
}

fn manual(name: &str) -> Value {
    json!({ "name": name, "source_kind": "manual", "supports_linux": true })
}

#[derive(Debug)]
struct Stub(Mutex<Vec<String>>);

impl GameUsage for Stub {
    fn game_ids_with_servers(&self) -> UsageFuture<'_> {
        Box::pin(async move { Ok(self.0.lock().unwrap().clone()) })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_manual_game_is_created_without_steam_ids() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let (status, game) = create(
            &world,
            json!({
                "name": "My Minecraft",
                "source_kind": "manual",
                "supports_linux": true,
                "genres": ["Sandbox"],
                "cover_image_url": STEAM_IMAGE,
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{game}");
        assert_eq!(game["slug"], "my-minecraft");
        assert_eq!(game["source_kind"], "manual");
        assert_eq!(game["steam_server_app_id"], Value::Null);
        assert_eq!(game["genres"], json!(["Sandbox"]));
        let path = format!("{GAMES}/{}", game["id"].as_str().unwrap());
        let (status, again) = send(&world, Who::Admin, Method::GET, &path, None).await;
        let mut created = game;
        // Only an answer to a change says what happened to its image links.
        created.as_object_mut().unwrap().remove("image_warnings");
        assert_eq!((status, again), (StatusCode::OK, created));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_steam_game_needs_a_server_app_id() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let (status, _) =
            create(&world, json!({ "name": "Valheim", "source_kind": "steam", "supports_linux": true })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = create(
            &world,
            json!({ "name": "Valheim", "source_kind": "steam", "supports_linux": true, "steam_server_app_id": 0 }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, game) = create(
            &world,
            json!({ "name": "Valheim", "source_kind": "steam", "supports_linux": true, "steam_server_app_id": 896_660 }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{game}");
        assert_eq!(game["steam_server_app_id"], 896_660);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_game_supports_at_least_one_system() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let none = json!({ "name": "Nowhere", "source_kind": "manual" });
        let (status, body) = create(&world, none).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let (_, game) = create(&world, manual("Linux Only")).await;
        let path = format!("{GAMES}/{}", game["id"].as_str().unwrap());
        for (body, expect) in [
            (json!({ "supports_linux": false }), StatusCode::BAD_REQUEST),
            (
                json!({ "supports_linux": false, "supports_windows": true }),
                StatusCode::OK,
            ),
        ] {
            let (status, reply) =
                send(&world, Who::Admin, Method::PATCH, &path, Some(body.clone())).await;
            assert_eq!(status, expect, "{body}: {reply}");
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_game_with_servers_cannot_be_deleted() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let (_, busy) = create(&world, manual("Busy")).await;
        let (_, idle) = create(&world, manual("Idle")).await;
        let busy_path = format!("{GAMES}/{}", busy["id"].as_str().unwrap());
        let idle_path = format!("{GAMES}/{}", idle["id"].as_str().unwrap());
        GameUsages::register(Arc::new(Stub(Mutex::new(vec![
            busy["id"].as_str().unwrap().to_owned(),
        ]))));
        let (status, body) = send(&world, Who::Admin, Method::DELETE, &busy_path, None).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], "game_has_servers");
        let (status, _) = send(&world, Who::Admin, Method::GET, &busy_path, None).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = send(&world, Who::Admin, Method::DELETE, &idle_path, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = send(&world, Who::Admin, Method::GET, &idle_path, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn list_filters_search_sort_and_page() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let unique = world.entities.host_own[..8].to_owned();
        let name = |n: &str| format!("{n} {unique}");
        create(
            &world,
            json!({ "name": name("Alpha"), "source_kind": "steam", "steam_server_app_id": 1,
                    "supports_windows": true, "supports_linux": true }),
        )
        .await;
        create(
            &world,
            json!({ "name": name("Bravo"), "source_kind": "manual", "supports_windows": true }),
        )
        .await;
        let (_, used) = create(&world, json!({ "name": name("Charlie_100%"), "source_kind": "manual", "supports_linux": true })).await;
        GameUsages::register(Arc::new(Stub(Mutex::new(vec![
            used["id"].as_str().unwrap().to_owned(),
        ]))));
        let names = |body: &Value| -> Vec<String> {
            body["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|g| g["name"].as_str().unwrap().replace(&format!(" {unique}"), ""))
                .collect()
        };
        let list = |query: String| {
            let world = &world;
            let unique = unique.clone();
            async move {
                let (status, body) = send(
                    world,
                    Who::Admin,
                    Method::GET,
                    &format!("{GAMES}?q={unique}&{query}"),
                    None,
                )
                .await;
                assert_eq!(status, StatusCode::OK, "{body}");
                body
            }
        };
        assert_eq!(names(&list(String::new()).await), ["Alpha", "Bravo", "Charlie_100%"]);
        assert_eq!(names(&list("sort=name&dir=desc".into()).await), ["Charlie_100%", "Bravo", "Alpha"]);
        assert_eq!(names(&list("filter[source]=manual".into()).await), ["Bravo", "Charlie_100%"]);
        assert_eq!(names(&list("filter[source]=steam".into()).await), ["Alpha"]);
        assert_eq!(names(&list("filter[os]=windows".into()).await), ["Alpha", "Bravo"]);
        assert_eq!(names(&list("filter[os]=linux".into()).await), ["Alpha", "Charlie_100%"]);
        assert_eq!(names(&list("filter[has_servers]=true".into()).await), ["Charlie_100%"]);
        assert_eq!(names(&list("filter[has_servers]=false".into()).await), ["Alpha", "Bravo"]);
        let page = list("per_page=1&page=2".into()).await;
        assert_eq!((names(&page), page["total"].as_u64()), (vec!["Bravo".to_owned()], Some(3)));
        let (status, body) = send(
            &world,
            Who::Admin,
            Method::GET,
            &format!("{GAMES}?q=Ch%25"),
            None,
        )
        .await;
        assert_eq!((status, body["total"].as_u64()), (StatusCode::OK, Some(0)), "a wildcard is literal");
        for bad in ["filter[source]=gog", "filter[os]=mac", "filter[has_servers]=maybe", "sort=slug"] {
            let (status, _) = send(&world, Who::Admin, Method::GET, &format!("{GAMES}?{bad}"), None).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn images_must_be_https_on_an_allowed_host() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        for url in [
            "http://shared.fastly.steamstatic.com/a.jpg",
            "https://tracker.example.com/pixel.gif",
            "https://shared.fastly.steamstatic.com@tracker.example.com/a.jpg",
            "data:image/png;base64,AAAA",
        ] {
            let (status, body) = create(
                &world,
                json!({ "name": "Img", "source_kind": "manual", "supports_linux": true, "header_image_url": url }),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{url}: {body}");
        }
        let (status, game) = create(&world, manual("Img")).await;
        assert_eq!(status, StatusCode::CREATED);
        let path = format!("{GAMES}/{}", game["id"].as_str().unwrap());
        let (status, _) = send(&world, Who::Admin, Method::PATCH, &path, Some(json!({ "cover_image_url": "https://tracker.example.com/a.png" }))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, patched) = send(&world, Who::Admin, Method::PATCH, &path, Some(json!({ "cover_image_url": STEAM_IMAGE, "store_url": "https://store.example.com/app/1" }))).await;
        assert_eq!(status, StatusCode::OK, "{patched}");
        assert_eq!(patched["cover_image_url"], STEAM_IMAGE);
        let (status, cleared) = send(&world, Who::Admin, Method::PATCH, &path, Some(json!({ "cover_image_url": "" }))).await;
        assert_eq!((status, cleared["cover_image_url"].as_str()), (StatusCode::OK, Some("")));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn slugs_are_unique_and_edits_validate() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let (_, first) = create(&world, manual("Same Name")).await;
        let (status, _) = create(&world, manual("Same Name")).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, second) = create(
            &world,
            json!({ "name": "Same Name", "slug": "same-name-2", "source_kind": "manual", "supports_linux": true }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{second}");
        let path = format!("{GAMES}/{}", first["id"].as_str().unwrap());
        for (body, expect) in [
            (json!({ "slug": "same-name-2" }), StatusCode::CONFLICT),
            (json!({ "slug": "Bad Slug" }), StatusCode::BAD_REQUEST),
            (json!({}), StatusCode::BAD_REQUEST),
            (json!({ "source_kind": "steam" }), StatusCode::BAD_REQUEST),
            (json!({ "name": "  " }), StatusCode::BAD_REQUEST),
            (
                json!({ "name": "Renamed", "genres": ["RPG"] }),
                StatusCode::OK,
            ),
        ] {
            let (status, reply) =
                send(&world, Who::Admin, Method::PATCH, &path, Some(body.clone())).await;
            assert_eq!(status, expect, "{body}: {reply}");
        }
        let (status, _) = create(&world, json!({ "name": "X", "source_kind": "gog", "supports_linux": true })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn versions_list_newest_first_with_one_current() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        let (_, game) = create(&world, manual("Versioned")).await;
        let id = game["id"].as_str().unwrap().to_owned();
        let repo = SqlGameRepo::new(db.clone());
        for (version, at) in [
            ("1.0", "2026-01-01T00:00:00.000Z"),
            ("1.1", "2026-02-01T00:00:00.000Z"),
        ] {
            let row = GameVersionRow {
                id: gw_db::new_id(),
                game_id: id.clone(),
                version: version.into(),
                build_id: String::new(),
                detected_at: at.into(),
                source: "manual".into(),
                notes: String::new(),
                is_current: true,
            };
            let repo = repo.clone();
            db.tx(move |tx| Box::pin(async move { repo.record_version_in(tx, &row).await }))
                .await
                .unwrap();
        }
        let (status, versions) = send(
            &world,
            Who::Admin,
            Method::GET,
            &format!("{GAMES}/{id}/versions"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let versions = versions.as_array().unwrap();
        assert_eq!(
            versions
                .iter()
                .map(|v| v["version"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["1.1", "1.0"]
        );
        assert_eq!(
            versions
                .iter()
                .map(|v| v["is_current"].as_bool().unwrap())
                .collect::<Vec<_>>(),
            [true, false]
        );
        let (_, game) = send(
            &world,
            Who::Admin,
            Method::GET,
            &format!("{GAMES}/{id}"),
            None,
        )
        .await;
        assert_eq!(game["latest_version"], "1.1");
    })
    .await;
}

fn new_manual(ctx: &Ctx) -> Value {
    json!({ "name": format!("Route {}", ctx.unique), "source_kind": "manual", "supports_linux": true })
}

fn rename(ctx: &Ctx) -> Value {
    json!({ "name": format!("Renamed {}", ctx.unique) })
}

#[tokio::test(flavor = "multi_thread")]
async fn game_routes_allow_deny_and_hide() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        let mut ids = Vec::new();
        for n in 0..3 {
            let (_, game) = create(&world, manual(&format!("Seed {n}"))).await;
            ids.push(game["id"].as_str().unwrap().to_owned());
        }
        let leak = |path: String| -> &'static str { Box::leak(path.into_boxed_str()) };
        let (one, patch_path, delete_path) = (
            leak(format!("{GAMES}/{}", ids[0])),
            leak(format!("{GAMES}/{}", ids[1])),
            leak(format!("{GAMES}/{}", ids[2])),
        );
        let versions = leak(format!("{GAMES}/{}/versions", ids[0]));
        let unknown_versions = leak(format!("{UNKNOWN}/versions"));
        let (ok, created, gone, unauth, forbidden, hidden, invalid) = (
            StatusCode::OK,
            StatusCode::CREATED,
            StatusCode::NO_CONTENT,
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
            StatusCode::NOT_FOUND,
            StatusCode::BAD_REQUEST,
        );
        let own = Relation::Own;
        let row =
            |m: Method, p: &'static str, who: Who, expect: StatusCode| case(m, p, who, own, expect);
        let mut cases: Vec<Case> = Vec::new();
        for path in [GAMES, one, versions] {
            for (who, expect) in [
                (Who::Admin, ok),
                (Who::Operator, ok),
                (Who::Owner, ok),
                (Who::Unrelated, ok),
                (Who::ServiceAccount, ok),
                (Who::Anonymous, unauth),
                (Who::Disabled, unauth),
            ] {
                cases.push(row(Method::GET, path, who, expect));
            }
        }
        for path in [UNKNOWN, unknown_versions] {
            cases.push(row(Method::GET, path, Who::Admin, hidden));
            cases.push(row(Method::GET, path, Who::Unrelated, hidden));
            cases.push(row(Method::GET, path, Who::Anonymous, unauth));
        }
        for (who, expect) in [
            (Who::Admin, created),
            (Who::Operator, forbidden),
            (Who::Owner, forbidden),
            (Who::Unrelated, forbidden),
            (Who::ServiceAccount, forbidden),
            (Who::Anonymous, unauth),
        ] {
            cases.push(row(Method::POST, GAMES, who, expect).with_body(new_manual));
        }
        cases.push(
            row(Method::POST, GAMES, Who::Admin, invalid).with_body(|_| json!({ "name": "x" })),
        );
        for (who, expect) in [
            (Who::Operator, forbidden),
            (Who::Owner, forbidden),
            (Who::Unrelated, forbidden),
            (Who::Anonymous, unauth),
            (Who::Admin, ok),
        ] {
            cases.push(row(Method::PATCH, patch_path, who, expect).with_body(rename));
        }
        cases.push(row(Method::PATCH, UNKNOWN, Who::Admin, hidden).with_body(rename));
        cases.push(row(Method::PATCH, UNKNOWN, Who::Operator, forbidden).with_body(rename));
        for (who, expect) in [
            (Who::Operator, forbidden),
            (Who::Owner, forbidden),
            (Who::Unrelated, forbidden),
            (Who::Anonymous, unauth),
            (Who::Admin, gone),
        ] {
            cases.push(row(Method::DELETE, delete_path, who, expect));
        }
        cases.push(row(Method::DELETE, UNKNOWN, Who::Admin, hidden));
        cases.push(row(Method::DELETE, UNKNOWN, Who::Operator, forbidden));
        authz_cases(&world, &cases).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_csp_never_lists_the_allowed_image_hosts() {
    use axum::body::Body;
    use axum::http::{Request, header};
    use std::collections::BTreeMap;
    use tower::ServiceExt;

    with_each_backend(|db, _| async move {
        let (world, settings) = rig(db).await;
        let router = world.app.router();
        let policy = |router: axum::Router| async move {
            let request = Request::builder()
                .uri("/api/v1/nothing")
                .body(Body::empty())
                .unwrap();
            let response = router.oneshot(request).await.unwrap();
            let csp = response
                .headers()
                .get(header::CONTENT_SECURITY_POLICY)
                .unwrap();
            csp.to_str().unwrap().to_owned()
        };
        let before = policy(router.clone()).await;
        assert!(before.contains("img-src 'self' data:;"), "{before}");
        assert!(!before.contains("https://"), "{before}");

        let change = BTreeMap::from([(
            "ui.allowed_image_hosts".to_owned(),
            json!(["img.example.com"]),
        )]);
        let prepared = settings.prepare(&change).map_err(|_| ()).unwrap();
        settings.apply(prepared, None).await.unwrap();
        assert_eq!(policy(router.clone()).await, before);

        // A hostile value is refused by the setting itself.
        let change = BTreeMap::from([(
            "ui.allowed_image_hosts".to_owned(),
            json!(["a.com; script-src *"]),
        )]);
        assert!(settings.prepare(&change).is_err());
    })
    .await;
}
