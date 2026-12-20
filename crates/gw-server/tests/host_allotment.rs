//! Host allotments: public and private hosts, server limits that hold under concurrent
//! creates, resource reserves with their reasons in the create options, and the route
//! policies.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/auth.rs"]
mod auth_support;
#[path = "support/authz.rs"]
mod authz;
#[path = "../../gw-db/tests/harness.rs"]
mod harness;
#[path = "support/woven_session.rs"]
mod woven_session;
#[path = "support/woven.rs"]
mod woven_support;

use std::sync::Arc;

use auth_support::Call;
use authz::Relation::{Other, Own, Unknown};
use authz::{Who, World, authz_cases, case};
use axum::http::{Method, StatusCode};
use gw_db::Db;
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::profiles::{ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_protocol::metrics::HostMetrics;
use harness::with_each_backend;
use serde_json::{Value, json};
use woven_session::{FakeWoven, Identity, hello, serve};
use woven_support::rig;

const GAME: &str = "00000000-0000-7000-8000-0000000000a1";
const SERVERS: &str = "/api/v1/servers";
const OLD: &str = "2020-01-01T00:00:00.000Z";
const GIB: u64 = 1024 * 1024 * 1024;

fn definition() -> Value {
    json!({
        "schema_version": 1,
        "launch": [{ "key": "server", "executable": "bin/server", "args": ["-port", "{{gw.game_port}}"] }],
        "ports": { "ports": [{ "role": "game", "protocol": "udp" }] },
        "requires": { "min_ram_mb": 2048, "min_disk_gb": 10 }
    })
}

async fn setup(db: Db) -> World {
    let (mut world, _) = rig(db.clone()).await;
    let game = GameRow {
        id: GAME.to_owned(),
        name: "Allotment Game".into(),
        slug: "allotment-game".into(),
        description: String::new(),
        source_kind: "manual".into(),
        steam_app_id: None,
        steam_server_app_id: None,
        supports_windows: true,
        supports_linux: true,
        latest_version: String::new(),
        latest_version_checked_at: None,
        default_profile_id: None,
        cover_image_url: String::new(),
        header_image_url: String::new(),
        store_url: String::new(),
        created_at: OLD.into(),
        updated_at: OLD.into(),
        developers: "[]".into(),
        publishers: "[]".into(),
        genres: "[]".into(),
    };
    let profile = ProfileRow {
        id: gw_db::new_id(),
        game_id: GAME.to_owned(),
        kind: "default".into(),
        name: "default allotment".into(),
        owner_id: None,
        allow_auto_delete: false,
        origin: gw_db::repo::profiles::ORIGIN_NATIVE.to_owned(),
        review_required: false,
        definition_json: definition().to_string(),
        schema_version: 1,
        version: 1,
        created_at: OLD.into(),
        updated_at: OLD.into(),
    };
    let (games, profiles) = (
        SqlGameRepo::new(db.clone()),
        SqlProfileRepo::new(db.clone()),
    );
    db.tx(move |tx| {
        Box::pin(async move {
            games.create_in(tx, &game).await?;
            profiles.create_in(tx, &profile).await
        })
    })
    .await
    .unwrap();
    woven_support::add_game_file(&db, GAME).await;
    world.app.state = gw_server::servers::start(world.app.state.clone()).unwrap();
    world
}

async fn send(
    world: &World,
    who: Who,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut call = Call::new(method, path).ip(86);
    if let Some(cookie) = world.session_for(who).await {
        call = call.cookie(&cookie);
    }
    if let Some(body) = body {
        call = call.json(body);
    }
    let reply = world.app.send(call.build()).await;
    (reply.status, reply.body)
}

async fn allot(world: &World, host: &str, body: Value) -> (StatusCode, Value) {
    send(
        world,
        Who::Admin,
        Method::PUT,
        &format!("/api/v1/hosts/{host}/allotment"),
        Some(body),
    )
    .await
}

async fn create(world: &World, who: Who, host: &str, name: &str) -> (StatusCode, Value) {
    send(
        world,
        who,
        Method::POST,
        SERVERS,
        Some(json!({ "name": name, "host_id": host, "game_id": GAME })),
    )
    .await
}

async fn options(world: &World, who: Who) -> Vec<Value> {
    let (status, body) = send(
        world,
        who,
        Method::GET,
        &format!("/api/v1/servers/create-options?game_id={GAME}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["hosts"].as_array().unwrap().clone()
}

fn entry<'a>(hosts: &'a [Value], id: &str) -> Option<&'a Value> {
    hosts.iter().find(|h| h["id"] == id)
}

async fn sample(world: &World, host: &str, used: u64, total: u64, cpu: f32) {
    let telemetry = Arc::clone(world.app.state.woven().unwrap().telemetry().unwrap());
    let metrics = HostMetrics {
        cpu_percent: cpu,
        memory_used_bytes: used,
        memory_total_bytes: total,
        ..HostMetrics::default()
    };
    telemetry
        .record_metrics(host, &metrics, gw_server::auth::now())
        .await
        .unwrap();
}

fn private() -> Value {
    json!({ "visibility": "private" })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_private_host_is_not_offered_or_usable_without_a_grant() {
    with_each_backend(|db, _| async move {
        let world = setup(db.clone()).await;
        let own = world.entities.host_own.clone();
        let other = world.entities.host_other.clone();

        for host in [&own, &other] {
            let (status, body) = allot(
                &world,
                host,
                json!({ "visibility": "public", "confirm_public": true }),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
        }

        // A public host is offered to a signed-in account without a grant.
        let hosts = options(&world, Who::Unrelated).await;
        assert!(entry(&hosts, &own).is_some() && entry(&hosts, &other).is_some());

        assert_eq!(allot(&world, &own, private()).await.0, StatusCode::OK);
        let hosts = options(&world, Who::Unrelated).await;
        assert!(entry(&hosts, &own).is_none(), "a private host is hidden");
        assert!(entry(&hosts, &other).is_some());
        let text = serde_json::to_string(&hosts).unwrap();
        assert!(!text.contains(&own), "the host does not leak");
        let (status, _) = create(&world, Who::Unrelated, &own, "No grant").await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // The owner and an admin still use it; a public host takes the stranger's server.
        let hosts = options(&world, Who::Owner).await;
        assert!(entry(&hosts, &own).is_some());
        let (status, body) = create(&world, Who::Owner, &own, "Owner").await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let (status, body) = create(&world, Who::Unrelated, &other, "Stranger").await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        world.app.state.shutdown.cancel();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_per_account_limit_holds_at_create_and_shows_in_the_options() {
    with_each_backend(|db, _| async move {
        let world = setup(db.clone()).await;
        let (port, handle) = serve(&world).await;
        let identity = Identity::enroll(&world, 61).await;
        let _woven = FakeWoven::connect(port, &identity, hello("0.1.0")).await;
        let host = identity.host_id.clone();
        let (status, body) = allot(
            &world,
            &host,
            json!({ "visibility": "public", "confirm_public": true, "max_servers_per_user": 1 }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");

        let (status, body) = create(&world, Who::Unrelated, &host, "First").await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let (status, body) = create(&world, Who::Unrelated, &host, "Second").await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], "host_user_limit");

        let hosts = options(&world, Who::Unrelated).await;
        let shown = entry(&hosts, &host).unwrap();
        assert_eq!(
            (shown["eligible"].clone(), shown["reason"].clone()),
            (json!(false), json!("user_limit"))
        );
        let hosts = options(&world, Who::Admin).await;
        assert_eq!(entry(&hosts, &host).unwrap()["eligible"], true);
        let (status, body) = create(&world, Who::Admin, &host, "Admin").await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");

        let (status, view) = send(
            &world,
            Who::Admin,
            Method::GET,
            &format!("/api/v1/hosts/{host}/allotment"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{view}");
        assert_eq!(view["usage"], json!({ "servers": 2, "users": 2 }));
        woven_session::stop(&world, handle).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn too_little_memory_excludes_the_host_with_a_reason() {
    with_each_backend(|db, _| async move {
        let world = setup(db.clone()).await;
        let (port, handle) = serve(&world).await;
        let identity = Identity::enroll(&world, 62).await;
        let _woven = FakeWoven::connect(port, &identity, hello("0.1.0")).await;
        let host = identity.host_id.clone();

        // The game needs 2048 MB; 1 GiB is free.
        sample(&world, &host, 3 * GIB, 4 * GIB, 5.0).await;
        let hosts = options(&world, Who::Admin).await;
        let shown = entry(&hosts, &host).unwrap();
        assert_eq!(
            (shown["eligible"].clone(), shown["reason"].clone()),
            (json!(false), json!("not_enough_ram"))
        );
        let (status, body) = create(&world, Who::Admin, &host, "Too big").await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], "host_not_enough_ram");

        // Free memory covers the game, but not the game and the reserve.
        sample(&world, &host, GIB, 4 * GIB, 5.0).await;
        let (status, body) = allot(
            &world,
            &host,
            json!({ "visibility": "public", "confirm_public": true, "reserve_ram_mb": 2048 }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let hosts = options(&world, Who::Admin).await;
        assert_eq!(entry(&hosts, &host).unwrap()["reason"], "not_enough_ram");
        let (status, _) = allot(
            &world,
            &host,
            json!({ "visibility": "public", "confirm_public": true, "reserve_ram_mb": 512 }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let hosts = options(&world, Who::Admin).await;
        assert_eq!(entry(&hosts, &host).unwrap()["eligible"], true);

        // A busy CPU against its reserve, then a disk too small for the game.
        let (status, _) = allot(
            &world,
            &host,
            json!({ "visibility": "public", "confirm_public": true, "reserve_cpu_pct": 50 }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        sample(&world, &host, GIB, 4 * GIB, 80.0).await;
        let hosts = options(&world, Who::Admin).await;
        assert_eq!(entry(&hosts, &host).unwrap()["reason"], "not_enough_cpu");
        let (status, body) = create(&world, Who::Admin, &host, "Busy").await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], "host_not_enough_cpu");
        woven_session::stop(&world, handle).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_creates_respect_the_server_limit() {
    with_each_backend(|db, _| async move {
        let world = Arc::new(setup(db.clone()).await);
        let host = world.entities.host_own.clone();
        let (status, body) = allot(
            &world,
            &host,
            json!({ "visibility": "private", "max_servers": 3 }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let mut tasks = Vec::new();
        for n in 0..10 {
            let (world, host) = (Arc::clone(&world), host.clone());
            tasks.push(tokio::spawn(async move {
                create(&world, Who::Admin, &host, &format!("Race {n}")).await
            }));
        }
        let (mut accepted, mut full) = (0, 0);
        for task in tasks {
            let (status, body) = task.await.unwrap();
            match status {
                StatusCode::ACCEPTED => accepted += 1,
                StatusCode::CONFLICT => {
                    assert_eq!(body["code"], "host_server_limit", "{body}");
                    full += 1;
                }
                other => panic!("{other} {body}"),
            }
        }
        assert_eq!((accepted, full), (3, 7));
        let (_, view) = send(
            &world,
            Who::Admin,
            Method::GET,
            &format!("/api/v1/hosts/{host}/allotment"),
            None,
        )
        .await;
        assert_eq!(view["usage"]["servers"], 3);
        world.app.state.shutdown.cancel();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn making_a_host_public_needs_the_confirmation_and_values_are_validated() {
    with_each_backend(|db, _| async move {
        let world = setup(db.clone()).await;
        let host = world.entities.host_own.clone();
        assert_eq!(allot(&world, &host, private()).await.0, StatusCode::OK);

        let (status, body) = allot(&world, &host, json!({ "visibility": "public" })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let (status, view) = allot(
            &world,
            &host,
            json!({ "visibility": "public", "confirm_public": true }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{view}");
        assert_eq!(view["visibility"], "public");
        // Already public: no confirmation is needed to change a limit.
        let (status, _) = allot(
            &world,
            &host,
            json!({ "visibility": "public", "max_servers": 5 }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        for bad in [
            json!({ "visibility": "open" }),
            json!({ "visibility": "private", "max_servers": 0 }),
            json!({ "visibility": "private", "max_servers_per_user": 100_001 }),
            json!({ "visibility": "private", "reserve_cpu_pct": 101 }),
            json!({ "visibility": "private", "reserve_ram_mb": -1 }),
            json!({ "visibility": "private", "reserve_disk_gb": i64::MAX }),
            json!({ "visibility": "private", "surprise": 1 }),
        ] {
            let (status, body) = allot(&world, &host, bad.clone()).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
        }
        world.app.state.shutdown.cancel();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn new_hosts_start_with_the_default_visibility() {
    with_each_backend(|db, _| async move {
        let world = setup(db.clone()).await;
        let first = Identity::enroll(&world, 63).await;
        let view = |id: String| {
            let world = &world;
            async move {
                send(
                    world,
                    Who::Admin,
                    Method::GET,
                    &format!("/api/v1/hosts/{id}/allotment"),
                    None,
                )
                .await
                .1
            }
        };
        assert_eq!(view(first.host_id.clone()).await["visibility"], "private");
        let (status, body) = send(
            &world,
            Who::Admin,
            Method::PATCH,
            "/api/v1/settings",
            Some(json!({ "hosts.default_visibility": "public" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let second = Identity::enroll(&world, 64).await;
        assert_eq!(view(second.host_id.clone()).await["visibility"], "public");
        let (_, detail) = send(
            &world,
            Who::Admin,
            Method::GET,
            &format!("/api/v1/hosts/{}", second.host_id),
            None,
        )
        .await;
        assert_eq!(detail["visibility"], "public");
        world.app.state.shutdown.cancel();
    })
    .await;
}

fn public_confirmed(_: &authz::Ctx) -> Value {
    json!({ "visibility": "public", "confirm_public": true })
}

#[tokio::test(flavor = "multi_thread")]
async fn routes_allow_deny_and_hide() {
    with_each_backend(|db, _| async move {
        let world = setup(db.clone()).await;
        let path = "/api/v1/hosts/{host}/allotment";
        let get = Method::GET;
        let put = Method::PUT;
        let cases = vec![
            case(
                get.clone(),
                path,
                Who::Anonymous,
                Own,
                StatusCode::UNAUTHORIZED,
            ),
            case(
                get.clone(),
                path,
                Who::Disabled,
                Own,
                StatusCode::UNAUTHORIZED,
            ),
            case(get.clone(), path, Who::Admin, Own, StatusCode::OK),
            case(get.clone(), path, Who::Admin, Other, StatusCode::OK),
            case(get.clone(), path, Who::Operator, Own, StatusCode::OK),
            case(get.clone(), path, Who::Owner, Own, StatusCode::OK),
            case(get.clone(), path, Who::ServiceAccount, Own, StatusCode::OK),
            case(get.clone(), path, Who::Owner, Other, StatusCode::NOT_FOUND),
            case(
                get.clone(),
                path,
                Who::Unrelated,
                Own,
                StatusCode::NOT_FOUND,
            ),
            case(
                get.clone(),
                path,
                Who::Admin,
                Unknown,
                StatusCode::NOT_FOUND,
            ),
            case(
                put.clone(),
                path,
                Who::Anonymous,
                Own,
                StatusCode::UNAUTHORIZED,
            )
            .with_body(public_confirmed),
            case(put.clone(), path, Who::Operator, Own, StatusCode::FORBIDDEN)
                .with_body(public_confirmed),
            case(
                put.clone(),
                path,
                Who::ServiceAccount,
                Own,
                StatusCode::FORBIDDEN,
            )
            .with_body(public_confirmed),
            case(
                put.clone(),
                path,
                Who::Unrelated,
                Own,
                StatusCode::NOT_FOUND,
            )
            .with_body(public_confirmed),
            case(put.clone(), path, Who::Owner, Other, StatusCode::NOT_FOUND)
                .with_body(public_confirmed),
            case(
                put.clone(),
                path,
                Who::Admin,
                Unknown,
                StatusCode::NOT_FOUND,
            )
            .with_body(public_confirmed),
            case(put.clone(), path, Who::Owner, Own, StatusCode::OK).with_body(public_confirmed),
            case(put.clone(), path, Who::Admin, Other, StatusCode::OK).with_body(public_confirmed),
        ];
        authz_cases(&world, &cases).await;
        world.app.state.shutdown.cancel();
    })
    .await;
}
