//! Launch values (the passwords among them) reach the host and nowhere else: not the logs, the
//! audit entries, the browser events or the API answers. It needs a process of its own, as nextest
//! gives each test, because the global tracing subscriber must see every event of the process.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness, woven_session, woven_support};

use std::fmt::Write as _;
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use auth_support::Call;
use authz::{Who, World};
use axum::http::{Method, StatusCode};
use gw_db::Db;
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::profiles::{ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_protocol::command::CommandKind;
use gw_protocol::event::Outcome;
use gw_server::events::Topic;
use harness::with_each_backend;
use serde_json::{Value, json};
use uuid::Uuid;
use woven_session::{FakeWoven, Identity, hello, serve};
use woven_support::rig;

const SERVERS: &str = "/api/v1/servers";
const GAME: &str = "00000000-0000-7000-8000-0000000000dd";
const OLD: &str = "2020-01-01T00:00:00.000Z";
const DEADLINE: Duration = Duration::from_secs(10);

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
                "-jar", "server.jar", "--port", "{{gw.game_port}}",
                "--admin", "{{gw.admin_password}}", "--token={{gw.game_token}}"
            ]
        }],
        "values": { "admin_password": { "required": true, "generate": true } },
        "ports": { "ports": [{ "role": "game", "protocol": "udp" }] }
    })
}

async fn setup(db: Db) -> World {
    let (mut world, _) = rig(db.clone()).await;
    let game = GameRow {
        id: GAME.to_owned(),
        name: "Capture Game".into(),
        slug: "capture-game".into(),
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
        kind: "default".to_owned(),
        name: "default".into(),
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
    let mut call = Call::new(method, path).ip(85);
    if let Some(cookie) = world.session_for(Who::Admin).await {
        call = call.cookie(&cookie);
    }
    if let Some(body) = body {
        call = call.json(body);
    }
    let reply = world.app.send(call.build()).await;
    (reply.status, reply.body)
}

/// Answers every command until a launch value set arrives, then returns its values as text.
async fn next_launch_set(woven: &mut FakeWoven) -> String {
    let deadline = tokio::time::Instant::now() + DEADLINE;
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        let command = woven
            .command_within(left)
            .await
            .expect("a launch_values_set arrives");
        woven.ack(command.command_id).await;
        woven.result(command.command_id, Outcome::Succeeded).await;
        if let CommandKind::LaunchValuesSet { values, .. } = command.kind {
            return values
                .iter()
                .map(|v| format!("{}={}", v.name, v.value.expose()))
                .collect::<Vec<_>>()
                .join("\n");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn launch_values_appear_only_on_the_wire_to_the_host() {
    crate::process::require_own_process();
    let capture = Capture::default();
    let sink = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || sink.clone())
        .with_max_level(tracing::Level::TRACE)
        .finish();
    tracing::subscriber::set_global_default(subscriber).unwrap();

    // Built at runtime so no credential-shaped literal sits in the source.
    let join = ["join", "canary", "7f3a"].join("-");
    let rcon = ["rcon", "canary", "7f3c"].join("-");
    let token = ["game", "canary", "7f3d"].join("-");

    with_each_backend(|db, _| {
        let (capture, join) = (capture.clone(), join.clone());
        let (rcon, token) = (rcon.clone(), token.clone());
        async move {
            let world = setup(db.clone()).await;
            let (port, _handle) = serve(&world).await;
            let identity = Identity::enroll(&world, 43).await;
            let mut woven = FakeWoven::connect(port, &identity, hello("0.3.0")).await;
            let (status, created) = send(
                &world,
                Method::POST,
                SERVERS,
                Some(json!({
                    "name": "Capture", "host_id": identity.host_id, "game_id": GAME,
                    "password": join, "rcon_password": rcon,
                })),
            )
            .await;
            assert_eq!(status, StatusCode::ACCEPTED, "{created}");
            let id = created["server"]["id"].as_str().unwrap().to_owned();
            let path = format!("{SERVERS}/{id}");
            let mut events = vec![
                world
                    .app
                    .state
                    .events
                    .subscribe(&Topic::server(&id), None)
                    .unwrap(),
                world
                    .app
                    .state
                    .events
                    .subscribe(&Topic::host(&identity.host_id), None)
                    .unwrap(),
            ];

            // The install finishes, then changes push the whole set again.
            loop {
                let command = woven.command().await;
                woven.ack(command.command_id).await;
                woven.result(command.command_id, Outcome::Succeeded).await;
                if matches!(command.kind, CommandKind::ServerInstall { .. }) {
                    break;
                }
            }
            woven
                .send(gw_protocol::envelope::Body::Event(
                    gw_protocol::event::Event::ServerState {
                        server_id: Uuid::parse_str(&id).unwrap(),
                        state: gw_protocol::event::ServerRunState::Stopped,
                        detail: None,
                        exit_code: None,
                        config_hash: None,
                        console_tail: Vec::new(),
                        degraded_steps: Vec::new(),
                    },
                ))
                .await;
            let deadline = tokio::time::Instant::now() + DEADLINE;
            while send(&world, Method::GET, &path, None).await.1["actual_state"] != "stopped" {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "the state was not stored"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            while let Some(command) = woven.command_within(Duration::from_millis(400)).await {
                woven.ack(command.command_id).await;
                woven.result(command.command_id, Outcome::Succeeded).await;
            }
            let mut answers = vec![created.to_string()];
            let (status, body) = send(
                &world,
                Method::PUT,
                &format!("{path}/secrets/rcon_password"),
                Some(json!({ "value": rcon })),
            )
            .await;
            assert!(status.is_success(), "{body}");
            answers.push(body.to_string());
            let wire = next_launch_set(&mut woven).await;
            // A Woven that knows no tokens would refuse the set.
            assert!(
                !wire.contains("game_token"),
                "a token that is not set was sent"
            );
            let (status, body) = send(
                &world,
                Method::PUT,
                &format!("{path}/secrets/game_token"),
                Some(json!({ "value": token })),
            )
            .await;
            assert!(status.is_success(), "{body}");
            answers.push(body.to_string());
            let wire = next_launch_set(&mut woven).await;
            // The admin password was generated; this answer is the one place that shows it.
            let reveal = format!("{path}/secrets/admin_password/reveal");
            let (status, shown) = send(&world, Method::POST, &reveal, None).await;
            assert_eq!(status, StatusCode::OK);
            let admin = shown["value"].as_str().unwrap().to_owned();
            let reveal = format!("{path}/secrets/rcon_password/reveal");
            answers.push(
                send(&world, Method::POST, &reveal, None)
                    .await
                    .1
                    .to_string(),
            );
            for (name, value) in [
                ("password", &join),
                ("admin_password", &admin),
                ("rcon_password", &rcon),
                ("game_token", &token),
            ] {
                assert!(
                    wire.contains(&format!("{name}={value}")),
                    "the host did not receive {name}"
                );
            }
            answers.push(send(&world, Method::GET, &path, None).await.1.to_string());
            answers.push(
                send(
                    &world,
                    Method::GET,
                    &format!("{path}/effective-config"),
                    None,
                )
                .await
                .1
                .to_string(),
            );

            let mut browser = String::new();
            for subscription in &mut events {
                while let Ok(event) = subscription.events.try_recv() {
                    let _ = writeln!(browser, "{event:?}");
                }
            }
            let audit = format!("{:?}", world.app.audit.events());
            let logs = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
            assert!(!audit.is_empty() && !logs.is_empty());
            let api = answers.join("\n");
            for (place, text) in [
                ("logs", &logs),
                ("audit entries", &audit),
                ("browser events", &browser),
                ("API answers", &api),
            ] {
                for secret in [&join, &admin, &rcon, &token] {
                    assert!(!text.contains(secret.as_str()), "{place} leaked a value");
                }
            }
        }
    })
    .await;
}
