//! Port allocation and reachability: creates get distinct ports from the host's ranges, manual
//! changes are validated at the boundary, and the reachability answer carries the firewall
//! commands of the host's operating system.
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

use auth_support::Call;
use authz::{Who, World};
use axum::http::{Method, StatusCode};
use gw_db::Db;
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::port_allocations::{PortAllocationRepo, SqlPortAllocationRepo};
use gw_db::repo::profiles::{ProfileRepo, ProfileRow, SqlProfileRepo};
use harness::with_each_backend;
use serde_json::{Value, json};
use woven_session::{Identity, serve, stop};
use woven_support::rig;

const SERVERS: &str = "/api/v1/servers";
const GAME: &str = "00000000-0000-7000-8000-0000000000dd";
const OLD: &str = "2020-01-01T00:00:00.000Z";

fn definition() -> Value {
    json!({
        "schema_version": 1,
        "launch": [{ "key": "server", "executable": "bin/server", "args": ["-port", "{{gw.game_port}}"] }],
        "ports": { "ports": [
            { "role": "game", "protocol": "both" },
            { "role": "query", "protocol": "udp", "offset_from": { "role": "game", "offset": 1 } }
        ] }
    })
}

async fn setup(db: Db) -> World {
    let (mut world, _) = rig(db.clone()).await;
    let game = GameRow {
        id: GAME.to_owned(),
        name: "Ports Game".into(),
        slug: "ports-game".into(),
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
        name: "default ports".into(),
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
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut call = Call::new(method, path).ip(84);
    if let Some(cookie) = world.session_for(Who::Admin).await {
        call = call.cookie(&cookie);
    }
    if let Some(body) = body {
        call = call.json(body);
    }
    let reply = world.app.send(call.build()).await;
    (reply.status, reply.body)
}

async fn create(world: &World, host: &str, name: &str) -> (StatusCode, Value) {
    send(
        world,
        Method::POST,
        SERVERS,
        Some(json!({ "name": name, "host_id": host, "game_id": GAME })),
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn creates_get_distinct_ports_and_changes_are_validated() {
    with_each_backend(|db, _| async move {
        let world = std::sync::Arc::new(setup(db.clone()).await);
        let (port, handle) = serve(&world).await;
        let identity = Identity::enroll(&world, 42).await;
        let host = identity.host_id.clone();
        let host_path = format!("/api/v1/hosts/{host}");

        // A host without ranges allocates nothing; a manual port is refused.
        let (status, bare) = create(&world, &host, "Bare").await;
        assert_eq!(status, StatusCode::ACCEPTED, "{bare}");
        assert!(bare["server"]["ports"]["game"].is_null());
        let bare_path = format!("{SERVERS}/{}", bare["server"]["id"].as_str().unwrap());
        let (status, _) = send(
            &world,
            Method::PATCH,
            &format!("{bare_path}/ports"),
            Some(json!({ "ports": { "game": 27015 }, "expected_version": bare["server"]["version"] })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (status, _) = send(&world, Method::PATCH, &host_path, Some(json!({ "port_ranges": "80" }))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "privileged ranges are refused");
        let (status, body) = send(
            &world,
            Method::PATCH,
            &host_path,
            Some(json!({ "port_ranges": "27015-27040" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");

        // Concurrent creates never share a port.
        let mut tasks = Vec::new();
        for n in 0..6 {
            let (world, host) = (std::sync::Arc::clone(&world), host.clone());
            tasks.push(tokio::spawn(async move { create(&world, &host, &format!("S{n}")).await }));
        }
        let mut ids = Vec::new();
        for task in tasks {
            let (status, body) = task.await.unwrap();
            assert_eq!(status, StatusCode::ACCEPTED, "{body}");
            ids.push(body["server"]["id"].as_str().unwrap().to_owned());
        }
        let rows = SqlPortAllocationRepo::new(db.clone()).for_host(&host).await.unwrap();
        let mut keys: Vec<_> = rows.iter().map(|r| (r.port, r.protocol.clone())).collect();
        let total = keys.len();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), total, "no port and transport is allocated twice");
        // game is tcp and udp, query is udp: three rows per server.
        assert_eq!(total, 18);
        for id in &ids {
            let (_, server) = send(&world, Method::GET, &format!("{SERVERS}/{id}"), None).await;
            let game = server["ports"]["game"].as_i64().unwrap();
            assert_eq!(server["ports"]["query"].as_i64().unwrap(), game + 1);
        }

        // One server takes manual ports.
        let path = format!("{SERVERS}/{}", ids[0]);
        let (_, server) = send(&world, Method::GET, &path, None).await;
        let version = server["version"].clone();
        let ask = |ports: Value| json!({ "ports": ports, "expected_version": version });
        for (ports, expected) in [
            (json!({ "game": 27099 }), StatusCode::BAD_REQUEST),
            (json!({ "game": 1000 }), StatusCode::BAD_REQUEST),
            (json!({ "rcon": 27030 }), StatusCode::BAD_REQUEST),
            (json!({ "query": 27030 }), StatusCode::BAD_REQUEST),
            (json!({}), StatusCode::BAD_REQUEST),
        ] {
            let (status, body) =
                send(&world, Method::PATCH, &format!("{path}/ports"), Some(ask(ports.clone()))).await;
            assert_eq!(status, expected, "{ports} {body}");
        }
        // A port another server holds is a conflict.
        let (_, other) = send(&world, Method::GET, &format!("{SERVERS}/{}", ids[1]), None).await;
        let taken = other["ports"]["game"].clone();
        let (status, body) = send(
            &world,
            Method::PATCH,
            &format!("{path}/ports"),
            Some(ask(json!({ "game": taken }))),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");

        let (status, moved) = send(
            &world,
            Method::PATCH,
            &format!("{path}/ports"),
            Some(ask(json!({ "game": 27040 }))),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "the query port 27041 is outside: {moved}");
        let (status, moved) = send(
            &world,
            Method::PATCH,
            &format!("{path}/ports"),
            Some(ask(json!({ "game": 27038 }))),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{moved}");
        assert_eq!(moved["ports"]["game"], 27038);
        assert_eq!(moved["ports"]["query"], 27039);
        // The old version is stale now.
        let (status, _) = send(
            &world,
            Method::PATCH,
            &format!("{path}/ports"),
            Some(ask(json!({ "game": 27037 }))),
        )
        .await;
        assert_eq!(status, StatusCode::PRECONDITION_FAILED);

        // Reachability: the host answers nothing here, the commands match its system.
        let (status, report) = send(&world, Method::POST, &format!("{path}/reachability"), None).await;
        assert_eq!(status, StatusCode::OK, "{report}");
        assert_eq!(report["probe"], "disabled");
        let commands: Vec<&str> = report["firewall"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["command"].as_str().unwrap())
            .collect();
        match report["host_os"].as_str().unwrap() {
            "linux" => assert!(commands.contains(&"ufw allow 27038/udp"), "{commands:?}"),
            "windows" => assert!(commands.iter().all(|c| c.starts_with("netsh ")), "{commands:?}"),
            other => panic!("unexpected host os {other}"),
        }

        // Deleting a server releases its ports.
        let (status, _) = send(&world, Method::DELETE, &path, None).await;
        assert!(status.is_success(), "{status}");
        let _ = port;
        stop(&world, handle).await;
    })
    .await;
}
