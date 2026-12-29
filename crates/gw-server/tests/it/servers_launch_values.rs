//! The launch values a server pushes with its limits: the player and memory limits it renders,
//! when it queues the set again, and the drift check against the hash a host reports.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness, woven_session, woven_support};

use std::time::Duration;

use auth_support::Call;
use authz::{Who, World};
use axum::http::{Method, StatusCode};
use gw_db::Db;
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::profiles::{ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_protocol::command::{Command, CommandKind};
use gw_protocol::envelope::Body;
use gw_protocol::event::{Event, Outcome, ServerRunState};
use gw_protocol::inventory::{InstalledServer, Inventory};
use gw_protocol::launch::{LaunchValue, launch_values_hash};
use harness::with_each_backend;
use serde_json::{Value, json};
use uuid::Uuid;
use woven_session::{FakeWoven, Identity, hello, serve, stop};
use woven_support::rig;

const SERVERS: &str = "/api/v1/servers";
const GAME: &str = "00000000-0000-7000-8000-0000000000dd";
const OLD: &str = "2020-01-01T00:00:00.000Z";
const QUIET: Duration = Duration::from_millis(400);
const DEADLINE: Duration = Duration::from_secs(10);

fn definition() -> Value {
    json!({
        "schema_version": 1,
        "resources": [
            { "key": "jar", "kind": "executable", "content": "binary",
              "path_windows": "server.jar", "path_linux": "server.jar" }
        ],
        "launch": [{
            "key": "server", "executable": "java",
            "args": [
                "-Xms{{gw.memory_min}}", "-Xmx{{gw.memory_max}}", "-jar", "server.jar",
                "--players", "{{gw.max_players}}", "--port", "{{gw.game_port}}"
            ]
        }],
        "ports": { "ports": [{ "role": "game", "protocol": "udp" }] }
    })
}

fn profile_row(id: &str, document: &Value) -> ProfileRow {
    ProfileRow {
        id: id.to_owned(),
        game_id: GAME.to_owned(),
        kind: "default".to_owned(),
        name: "default".into(),
        owner_id: None,
        allow_auto_delete: false,
        origin: gw_db::repo::profiles::ORIGIN_NATIVE.to_owned(),
        review_required: false,
        definition_json: document.to_string(),
        schema_version: 1,
        version: 1,
        created_at: OLD.into(),
        updated_at: OLD.into(),
    }
}

async fn setup(db: Db) -> World {
    let (mut world, _) = rig(db.clone()).await;
    let game = GameRow {
        id: GAME.to_owned(),
        name: "Limits Game".into(),
        slug: "limits-game".into(),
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
    let (games, profiles) = (
        SqlGameRepo::new(db.clone()),
        SqlProfileRepo::new(db.clone()),
    );
    let default = profile_row(&gw_db::new_id(), &definition());
    db.tx(move |tx| {
        Box::pin(async move {
            games.create_in(tx, &game).await?;
            profiles.create_in(tx, &default).await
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

async fn finish(woven: &mut FakeWoven, command: Uuid) {
    woven.ack(command).await;
    woven.result(command, Outcome::Succeeded).await;
}

/// The launch value sets queued within `QUIET`, each answered; other commands are answered
/// and ignored.
async fn launch_sets(woven: &mut FakeWoven) -> Vec<Vec<LaunchValue>> {
    let mut sets = Vec::new();
    while let Some(command) = woven.command_within(QUIET).await {
        finish(woven, command.command_id).await;
        if let CommandKind::LaunchValuesSet { values, .. } = command.kind {
            sets.push(values);
        }
    }
    sets
}

/// Waits for a launch value set, then collects the ones that follow within `QUIET`.
async fn expect_sets(woven: &mut FakeWoven) -> Vec<Vec<LaunchValue>> {
    let deadline = tokio::time::Instant::now() + DEADLINE;
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        let command = woven
            .command_within(left)
            .await
            .expect("a launch_values_set arrives");
        finish(woven, command.command_id).await;
        if let CommandKind::LaunchValuesSet { values, .. } = command.kind {
            let mut sets = vec![values];
            sets.extend(launch_sets(woven).await);
            return sets;
        }
    }
}

fn value_of(set: &[LaunchValue], name: &str) -> Option<String> {
    set.iter()
        .find(|v| v.name == name)
        .map(|v| v.value.expose().clone())
}

fn hash_of(set: &[LaunchValue]) -> String {
    launch_values_hash(
        set.iter()
            .map(|v| (v.name.as_str(), v.value.expose().as_str())),
    )
}

fn inventory(server: &str, hash: Option<String>) -> Body {
    Body::Event(Event::Inventory(Inventory {
        servers: vec![InstalledServer {
            server_id: Uuid::parse_str(server).unwrap(),
            game_id: GAME.into(),
            version: None,
            size_bytes: 0,
            launch_values_hash: hash,
        }],
        ..Inventory::default()
    }))
}

async fn next_install(woven: &mut FakeWoven) -> Command {
    loop {
        let command = woven.command().await;
        if matches!(command.kind, CommandKind::ServerInstall { .. }) {
            return command;
        }
        finish(woven, command.command_id).await;
    }
}

async fn read(world: &World, path: &str) -> Value {
    send(world, Method::GET, path, None).await.1
}

async fn patch(world: &World, path: &str, mut body: Value) -> (StatusCode, Value) {
    let version = read(world, path).await["version"].clone();
    body["expected_version"] = version;
    send(world, Method::PATCH, path, Some(body)).await
}

#[tokio::test(flavor = "multi_thread")]
async fn limits_are_required_validated_pushed_and_checked_against_the_host() {
    with_each_backend(|db, _| async move {
        let world = setup(db.clone()).await;
        let (port, handle) = serve(&world).await;
        let identity = Identity::enroll(&world, 42).await;
        let mut woven = FakeWoven::connect(port, &identity, hello("0.1.0")).await;
        let create = |extra: Value| {
            let mut body =
                json!({ "name": "Limits", "host_id": identity.host_id, "game_id": GAME });
            for (key, value) in extra.as_object().unwrap() {
                body[key] = value.clone();
            }
            body
        };

        // The definition uses all three limits: a create without them, or with bad ones, fails.
        let (status, body) = send(&world, Method::POST, SERVERS, Some(create(json!({})))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let message = body.to_string();
        for name in ["max_players", "memory_min_mb", "memory_max_mb"] {
            assert!(message.contains(name), "{message}");
        }
        for bad in [
            json!({ "max_players": 0, "memory_min_mb": 512, "memory_max_mb": 2048 }),
            json!({ "max_players": 100_001, "memory_min_mb": 512, "memory_max_mb": 2048 }),
            json!({ "max_players": 10, "memory_min_mb": 63, "memory_max_mb": 2048 }),
            json!({ "max_players": 10, "memory_min_mb": 512, "memory_max_mb": 1_048_577 }),
            json!({ "max_players": 10, "memory_min_mb": 4096, "memory_max_mb": 2048 }),
        ] {
            let (status, body) =
                send(&world, Method::POST, SERVERS, Some(create(bad.clone()))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad} {body}");
        }

        let (status, created) = send(
            &world,
            Method::POST,
            SERVERS,
            Some(create(
                json!({ "max_players": 20, "memory_min_mb": 1024, "memory_max_mb": 2048 }),
            )),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{created}");
        assert_eq!(created["server"]["max_players"], 20);
        assert_eq!(created["server"]["memory_max_mb"], 2048);
        let id = created["server"]["id"].as_str().unwrap().to_owned();
        let path = format!("{SERVERS}/{id}");

        let install = next_install(&mut woven).await;
        finish(&mut woven, install.command_id).await;
        woven
            .send(Body::Event(Event::ServerState {
                server_id: Uuid::parse_str(&id).unwrap(),
                state: ServerRunState::Stopped,
                detail: None,
                exit_code: None,
                config_hash: None,
                console_tail: Vec::new(),
                degraded_steps: Vec::new(),
            }))
            .await;
        let deadline = tokio::time::Instant::now() + DEADLINE;
        while read(&world, &path).await["actual_state"] != "stopped" {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the state was not stored"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        launch_sets(&mut woven).await;

        // A change of a limit queues the whole set once; the same value again queues none.
        let (status, body) = patch(&world, &path, json!({ "memory_max_mb": 4096 })).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["memory_max_mb"], 4096);
        let sets = expect_sets(&mut woven).await;
        assert_eq!(sets.len(), 1, "one set per change");
        let set = &sets[0];
        assert_eq!(value_of(set, "memory_max").as_deref(), Some("4096M"));
        assert_eq!(value_of(set, "memory_min").as_deref(), Some("1024M"));
        assert_eq!(value_of(set, "max_players").as_deref(), Some("20"));
        assert_eq!(value_of(set, "server_name").as_deref(), Some("Limits"));
        assert!(value_of(set, "install_dir").is_none());
        assert!(value_of(set, "rcon_password").is_some_and(|p| !p.is_empty()));
        let (status, body) = patch(&world, &path, json!({ "memory_max_mb": 4096 })).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(
            launch_sets(&mut woven).await.is_empty(),
            "a no-op queues nothing"
        );

        // Bad and still-needed values are refused and change nothing.
        for bad in [
            json!({ "memory_max_mb": 10 }),
            json!({ "memory_min_mb": 8192 }),
            json!({ "max_players": 100_001 }),
            json!({ "max_players": null }),
        ] {
            let (status, body) = patch(&world, &path, bad.clone()).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad} {body}");
        }
        assert_eq!(launch_sets(&mut woven).await.len(), 0);

        // Drift: the hash of the same set is left alone, a missing hash gets one push, and a
        // second report inside the interval gets none.
        let expected = hash_of(set);
        woven.send(inventory(&id, Some(expected.clone()))).await;
        assert!(
            launch_sets(&mut woven).await.is_empty(),
            "an equal hash pushes nothing"
        );
        let frame = inventory(&id, Some(expected.clone()));
        let Body::Event(Event::Inventory(report)) = &frame else {
            unreachable!();
        };
        assert!(
            !format!("{report:?}").contains(&expected),
            "Debug shows no hash"
        );
        woven.send(inventory(&id, None)).await;
        let sets = expect_sets(&mut woven).await;
        assert_eq!(sets.len(), 1, "a missing hash pushes the set once");
        assert_eq!(hash_of(&sets[0]), expected);
        woven.send(inventory(&id, Some("0".repeat(64)))).await;
        assert!(
            launch_sets(&mut woven).await.is_empty(),
            "no second push inside the interval"
        );

        // The hash is not kept on the server.
        let host = gw_db::repo::hosts::HostTelemetryRepo::telemetry(
            &gw_db::repo::hosts::SqlHostRepo::new(world.db().clone()),
            &identity.host_id,
        )
        .await
        .unwrap();
        assert!(
            !host
                .inventory_json
                .unwrap_or_default()
                .contains(&"0".repeat(64))
        );

        woven.close().await;
        stop(&world, handle).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn create_options_ask_for_initial_memory_outside_the_advanced_settings() {
    with_each_backend(|db, _| async move {
        let world = setup(db).await;
        let path = format!("{SERVERS}/create-options?game_id={GAME}");
        let (status, options) = send(&world, Method::GET, &path, None).await;
        assert_eq!(status, StatusCode::OK, "{options}");
        let settings = options["settings"].as_array().unwrap();
        for name in ["max_players", "memory_max_mb", "memory_min_mb"] {
            let setting = settings
                .iter()
                .find(|s| s["name"] == name)
                .unwrap_or_else(|| panic!("{name} is asked for: {options}"));
            assert_eq!(setting["required"], true, "{setting}");
            assert_eq!(setting["advanced"], false, "{setting}");
        }
        world.app.state.shutdown.cancel();
    })
    .await;
}
