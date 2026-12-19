//! The configuration a server pushes to its host: the `config_apply` before a start and after a
//! change of the override, the rendered items it carries, and that no password reaches a
//! response, a stored command or the log. It is its own test binary because the log capture is
//! the process-wide subscriber.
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

use std::io::Write;
use std::sync::{Arc, Mutex};

use auth_support::Call;
use authz::{Who, World};
use axum::http::{Method, StatusCode};
use gw_db::Db;
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::profiles::{ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_protocol::command::{CommandKind, ConfigFormat, ConfigMode, ConfigScope};
use gw_protocol::envelope::Body;
use gw_protocol::event::{Event, Outcome, ServerRunState};
use harness::with_each_backend;
use serde_json::{Value, json};
use uuid::Uuid;
use woven_session::{FakeWoven, Identity, hello, serve, stop};
use woven_support::rig;

const SERVERS: &str = "/api/v1/servers";
const GAME: &str = "00000000-0000-7000-8000-0000000000cc";
const OLD: &str = "2020-01-01T00:00:00.000Z";

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Capture {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

fn definition() -> Value {
    json!({
        "schema_version": 1,
        "resources": [
            {
                "key": "game-ini", "kind": "config_file", "content": "ini",
                "path_windows": "Config/Game.ini", "path_linux": "Config/Game.ini",
                "restart_required": true,
                "items": [
                    { "category": "Server", "key": "Name", "value": "{{gw.server_name}}" },
                    { "category": "Server", "key": "Password", "value": "{{gw.password}}" },
                    { "category": "Server", "key": "Rcon", "value": "{{gw.rcon_password}}" },
                    { "category": "Server", "key": "Slots", "value": "{{gw.max_players}}" },
                    { "category": "Server", "key": "Peer", "value": "{{gw.peer_port}}" }
                ]
            },
            { "key": "jar", "kind": "executable", "content": "binary",
              "path_windows": "server.jar", "path_linux": "server.jar" }
        ],
        "launch": [{ "key": "server", "executable": "bin/server", "args": ["-port", "{{gw.game_port}}"] }],
        "ports": { "ports": [{ "role": "game", "protocol": "udp" }] }
    })
}

fn profile_row(id: &str, kind: &str, document: &Value) -> ProfileRow {
    ProfileRow {
        id: id.to_owned(),
        game_id: GAME.to_owned(),
        kind: kind.to_owned(),
        name: format!("{kind} {}", &id[..8]),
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
        name: "Config Game".into(),
        slug: "config-game".into(),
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
    let default = profile_row(&gw_db::new_id(), "default", &definition());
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
    let mut call = Call::new(method, path).ip(83);
    if let Some(cookie) = world.session_for(Who::Admin).await {
        call = call.cookie(&cookie);
    }
    if let Some(body) = body {
        call = call.json(body);
    }
    let reply = world.app.send(call.build()).await;
    (reply.status, reply.body)
}

/// Answer `command` as succeeded.
async fn finish(woven: &mut FakeWoven, command: Uuid) {
    woven.ack(command).await;
    woven.result(command, Outcome::Succeeded).await;
}

/// The values of the first file of a `config_apply` by item key.
fn item_values(kind: &CommandKind) -> Vec<(String, String)> {
    let CommandKind::ConfigApply { files, .. } = kind else {
        panic!("expected a config_apply: {kind:?}");
    };
    files[0]
        .edit
        .as_ref()
        .unwrap()
        .items
        .iter()
        .map(|i| (i.key.clone(), i.value.expose().clone()))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_and_a_change_of_the_override_push_the_rendered_configuration() {
    let capture = Capture::default();
    let sink = capture.clone();
    tracing::subscriber::set_global_default(
        tracing_subscriber::fmt()
            .with_writer(move || sink.clone())
            .with_max_level(tracing::Level::DEBUG)
            .finish(),
    )
    .unwrap();

    with_each_backend(|db, _| {
        let capture = capture.clone();
        async move {
        let world = setup(db.clone()).await;
        let (port, handle) = serve(&world).await;
        let identity = Identity::enroll(&world, 41).await;
        let mut woven = FakeWoven::connect(port, &identity, hello("0.1.0")).await;
        let mut seen = String::new();

        let (status, created) = send(
            &world,
            Method::POST,
            SERVERS,
            Some(json!({ "name": "Pushed", "host_id": identity.host_id, "game_id": GAME, "max_players": 20 })),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{created}");
        seen.push_str(&created.to_string());
        let id = created["server"]["id"].as_str().unwrap().to_owned();
        let path = format!("{SERVERS}/{id}");

        // The install runs first; no configuration is pushed to a server without files.
        let install = next(&mut woven).await;
        assert!(matches!(install.kind, CommandKind::ServerInstall { .. }));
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
        let join = Uuid::new_v4().simple().to_string();
        let (status, body) = send(
            &world,
            Method::PUT,
            &format!("{path}/secrets/password"),
            Some(json!({ "value": join })),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        // The state report is processed asynchronously.
        for _ in 0..100 {
            let (_, read) = send(&world, Method::GET, &path, None).await;
            if read["actual_state"] == "stopped" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }

        let (status, started) = send(&world, Method::POST, &format!("{path}/start"), None).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{started}");
        seen.push_str(&started.to_string());

        // The configuration comes first and carries the rendered items.
        let config = next(&mut woven).await;
        let CommandKind::ConfigApply {
            scope,
            revision,
            files,
            ..
        } = &config.kind
        else {
            panic!("the first command is the configuration: {config:?}");
        };
        assert_eq!(*scope, ConfigScope::Full);
        assert_eq!(*revision, 0);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "Config/Game.ini");
        let edit = files[0].edit.as_ref().unwrap();
        assert_eq!(edit.format, ConfigFormat::Ini);
        assert_eq!(edit.mode, ConfigMode::Merge);
        assert!(edit.restart_required);
        assert_eq!(edit.resource.as_deref(), Some("game-ini"));
        assert_eq!(edit.max_bytes, Some(10 * 1024 * 1024));
        let values = item_values(&config.kind);
        let value_of = |key: &str| {
            values
                .iter()
                .find(|(k, _)| k == key)
                .map_or_else(
                    || panic!("no item {key}: {} items", values.len()),
                    |(_, v)| v.clone(),
                )
        };
        assert_eq!(value_of("Name"), "Pushed");
        assert_eq!(value_of("Slots"), "20");
        assert_eq!(value_of("Password"), join);
        let rcon = value_of("Rcon");
        assert_eq!(rcon.len(), 24, "the generated RCON password is rendered");
        assert!(
            !values.iter().any(|(k, _)| k == "Peer"),
            "the peer port has no value and is left out"
        );
        assert!(!format!("{config:?}").contains(&join));
        finish(&mut woven, config.command_id).await;
        let start = next(&mut woven).await;
        assert!(matches!(start.kind, CommandKind::ServerStart { .. }), "{start:?}");
        finish(&mut woven, start.command_id).await;

        // Neither the stored commands nor the responses hold a password.
        let stored = world
            .app
            .state
            .woven
            .as_ref()
            .unwrap()
            .commands()
            .get(&config.command_id.to_string())
            .await
            .unwrap()
            .unwrap();
        assert!(!stored.payload_json.contains(&join));
        assert!(!stored.payload_json.contains(&rcon));

        // A change of the override reaches the installed server at once, as the next revision.
        let overlay = json!({
            "schema_version": 1,
            "resources": [{
                "key": "game-ini",
                "items": [{ "category": "Server", "key": "Name", "value": "Mine {{gw.server_name}}" }]
            }]
        });
        let (status, patched) = send(
            &world,
            Method::PATCH,
            &path,
            Some(json!({ "override": overlay, "expected_version": 2 })),
        )
        .await;
        // The password write bumped the version; read it instead of guessing.
        let patched = if status == StatusCode::OK {
            patched
        } else {
            let (_, read) = send(&world, Method::GET, &path, None).await;
            let version = read["version"].clone();
            let (status, again) = send(
                &world,
                Method::PATCH,
                &path,
                Some(json!({ "override": overlay, "expected_version": version })),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{again}");
            again
        };
        seen.push_str(&patched.to_string());
        assert_eq!(patched["config_revision"], 1);
        let pushed = next(&mut woven).await;
        let CommandKind::ConfigApply { revision, .. } = &pushed.kind else {
            panic!("expected the pushed configuration: {pushed:?}");
        };
        assert_eq!(*revision, 1);
        let values = item_values(&pushed.kind);
        assert!(
            values.iter().any(|(k, v)| k == "Name" && v == "Mine Pushed"),
            "{}",
            values.len()
        );
        finish(&mut woven, pushed.command_id).await;

        // A rename alone pushes no configuration (only the launch values): the next start carries it.
        let (status, _) = send(
            &world,
            Method::PATCH,
            &path,
            Some(json!({ "name": "Renamed", "expected_version": patched["version"] })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        while let Some(command) = woven
            .command_within(std::time::Duration::from_millis(400))
            .await
        {
            assert!(
                matches!(
                    command.kind,
                    CommandKind::DesiredStateSync { .. } | CommandKind::LaunchValuesSet { .. }
                ),
                "{command:?}"
            );
            finish(&mut woven, command.command_id).await;
        }

        woven.close().await;
        stop(&world, handle).await;

        let logs = capture.text();
        for secret in [&join, &rcon] {
            assert!(!seen.contains(secret.as_str()), "a response holds a password");
            assert!(!logs.contains(secret.as_str()), "the log holds a password");
        }
        assert!(
            logs.contains("peer_port"),
            "the left-out item is logged by placeholder name"
        );
        }
    })
    .await;
}

/// The next command that is not a desired state sync, which is answered on the way.
async fn next(woven: &mut FakeWoven) -> gw_protocol::command::Command {
    loop {
        let command = woven.command().await;
        if matches!(
            command.kind,
            CommandKind::DesiredStateSync { .. } | CommandKind::LaunchValuesSet { .. }
        ) {
            finish(woven, command.command_id).await;
            continue;
        }
        return command;
    }
}
