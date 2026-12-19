//! Per-server metrics and logs: samples from the server's own host are charted, rolled up once
//! per minute and published; the log list, download and tail come from the game definition and
//! the host, never from the request; and the allow, deny and not-found rows of every route.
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

use std::time::Duration;

use auth_support::Call;
use authz::Relation::{Other, Own, Unknown};
use authz::{Case, Who, World, authz_cases, case};
use axum::http::{Method, StatusCode, header};
use gw_db::Db;
use gw_db::repo::game_servers::{GameServerRepo, GameServerRow, SqlGameServerRepo};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::profiles::{ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_db::repo::server_metrics::{ServerMetricsRepo, SqlServerMetricsRepo};
use gw_protocol::b64;
use gw_protocol::browser::EventPayload;
use gw_protocol::command::{CommandKind, LogSource};
use gw_protocol::envelope::Body;
use gw_protocol::event::{
    CommandResult, ConsoleLine, ConsoleStream, Event, FileEntry, Outcome, ResultData,
};
use gw_protocol::metrics::ServerMetrics;
use gw_server::events::Topic;
use gw_server::rbac::Level;
use gw_server::servers::metrics::ServerTelemetry;
use harness::with_each_backend;
use serde_json::{Value, json};
use time::OffsetDateTime;
use tower::ServiceExt;
use uuid::Uuid;
use woven_session::{FakeWoven, Identity, WAIT, hello, serve, stop};
use woven_support::rig;

const GAME: &str = "00000000-0000-7000-8000-0000000000dd";
const OLD: &str = "2020-01-01T00:00:00.000Z";

fn game_row() -> GameRow {
    GameRow {
        id: GAME.to_owned(),
        name: "Log Game".into(),
        slug: "log-game".into(),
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
    }
}

fn profile_row(id: &str, kind: &str, definition: &Value) -> ProfileRow {
    ProfileRow {
        id: id.to_owned(),
        game_id: GAME.to_owned(),
        kind: kind.to_owned(),
        name: format!("{kind} {}", &id[..8]),
        owner_id: None,
        allow_auto_delete: false,
        origin: gw_db::repo::profiles::ORIGIN_NATIVE.to_owned(),
        review_required: false,
        definition_json: definition.to_string(),
        schema_version: 1,
        version: 1,
        created_at: OLD.into(),
        updated_at: OLD.into(),
    }
}

fn server_row(id: &str, host: &str, owner: &str, actual: &str) -> GameServerRow {
    GameServerRow {
        id: id.to_owned(),
        name: format!("server {}", &id[..8]),
        owner_id: Some(owner.to_owned()),
        host_id: host.to_owned(),
        game_id: GAME.to_owned(),
        override_profile_id: gw_db::new_id(),
        shared_profile_id: None,
        desired_state: "running".into(),
        actual_state: actual.into(),
        state_reason: None,
        state_changed_at: None,
        build_version: String::new(),
        config_hash: String::new(),
        config_revision: 0,
        game_port: None,
        peer_port: None,
        query_port: None,
        rcon_port: None,
        password_secret_id: None,
        admin_password_secret_id: None,
        rcon_password_secret_id: None,
        is_private: false,
        eula_accepted_by: None,
        eula_accepted_at: None,
        max_players: None,
        memory_min_mb: None,
        memory_max_mb: None,
        delete_requested_at: None,
        delete_backups: false,
        delete_command_id: None,
        version: 1,
        created_at: OLD.into(),
        updated_at: OLD.into(),
    }
}

async fn insert_server(db: &Db, row: GameServerRow) {
    let (profiles, servers) = (
        SqlProfileRepo::new(db.clone()),
        SqlGameServerRepo::new(db.clone()),
    );
    let profile = profile_row(
        &row.override_profile_id,
        "server",
        &json!({"schema_version": 1}),
    );
    db.tx(move |tx| {
        Box::pin(async move {
            profiles.create_in(tx, &profile).await?;
            servers.create_in(tx, &row).await
        })
    })
    .await
    .unwrap();
}

/// The game's definition: a log directory, a log file, a config file that is no log, and a
/// helper launch step `db` before the game step, so `db` keeps its console in `.gameweaver/s1`.
fn definition() -> Value {
    json!({
        "schema_version": 1,
        "launch": [
            { "key": "game", "executable": "bin/game", "priority": 2 },
            { "key": "db", "executable": "bin/db", "priority": 1 }
        ],
        "resources": [
            { "key": "logs", "kind": "log_path_root", "content": "ignore",
              "path_linux": "logs", "path_windows": "logs" },
            { "key": "main", "kind": "log_file", "content": "ignore",
              "path_linux": "server.log", "path_windows": "server.log" },
            { "key": "cfg", "kind": "config_file", "content": "raw",
              "path_linux": "secret.cfg", "path_windows": "secret.cfg" }
        ]
    })
}

/// A rigged world with the game and its default profile, the servers feature started and the
/// world's own and other servers stored as stopped.
async fn setup(db: Db) -> World {
    let (mut world, _) = rig(db.clone()).await;
    let games = SqlGameRepo::new(db.clone());
    let profiles = SqlProfileRepo::new(db.clone());
    let default = profile_row(&gw_db::new_id(), "default", &definition());
    db.tx(move |tx| {
        Box::pin(async move {
            games.create_in(tx, &game_row()).await?;
            profiles.create_in(tx, &default).await
        })
    })
    .await
    .unwrap();
    for (id, host, owner) in [
        (
            world.entities.server_own.clone(),
            world.entities.host_own.clone(),
            world.owner.0.id.clone(),
        ),
        (
            world.entities.server_other.clone(),
            world.entities.host_other.clone(),
            world.other_owner.0.id.clone(),
        ),
    ] {
        insert_server(&db, server_row(&id, &host, &owner, "stopped")).await;
    }
    world.app.state = gw_server::servers::start(world.app.state.clone()).unwrap();
    world
}

fn request(world: &World, who: Who, path: &str) -> Call {
    let _ = (world, who);
    Call::new(Method::GET, path).ip(84)
}

async fn get(world: &World, who: Who, path: &str) -> (StatusCode, Value) {
    let mut call = request(world, who, path);
    if let Some(cookie) = world.session_for(who).await {
        call = call.cookie(&cookie);
    }
    let reply = world.app.send(call.build()).await;
    (reply.status, reply.body)
}

/// A raw response: status, headers and body bytes.
async fn get_raw(
    world: &World,
    who: Who,
    path: &str,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut call = request(world, who, path);
    if let Some(cookie) = world.session_for(who).await {
        call = call.cookie(&cookie);
    }
    let response = world.app.router().oneshot(call.build()).await.unwrap();
    let (status, headers) = (response.status(), response.headers().clone());
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, headers, bytes.to_vec())
}

fn sample(server_id: Uuid, cpu: f32, players: Option<u32>, net: Option<u64>) -> ServerMetrics {
    ServerMetrics {
        server_id,
        cpu_percent: cpu,
        memory_bytes: 4096,
        uptime_secs: 10,
        players,
        max_players: players.map(|_| 16),
        net_rx_bytes_per_sec: net,
        net_tx_bytes_per_sec: net.map(|n| n * 2),
    }
}

fn at(text: &str) -> OffsetDateTime {
    gw_server::auth::parse_timestamp(text).unwrap()
}

/// The next command that is not a desired state sync, which is answered on the way.
async fn next(woven: &mut FakeWoven) -> gw_protocol::command::Command {
    loop {
        let command = woven.command().await;
        if matches!(command.kind, CommandKind::DesiredStateSync { .. }) {
            woven.ack(command.command_id).await;
            woven.result(command.command_id, Outcome::Succeeded).await;
            continue;
        }
        return command;
    }
}

type Reply = Result<ResultData, (&'static str, &'static str)>;

/// Answers the next `count` commands with `reply`; returns what they asked for.
async fn answer(
    woven: &mut FakeWoven,
    count: usize,
    mut reply: impl FnMut(&CommandKind) -> Reply,
) -> Vec<CommandKind> {
    let mut seen = Vec::new();
    for _ in 0..count {
        let command = next(woven).await;
        woven.ack(command.command_id).await;
        match reply(&command.kind) {
            Ok(data) => {
                woven
                    .send(Body::Result(CommandResult {
                        command_id: command.command_id,
                        outcome: Outcome::Succeeded,
                        data: Some(data),
                    }))
                    .await;
            }
            Err((code, message)) => {
                woven
                    .result(
                        command.command_id,
                        Outcome::Failed {
                            code: code.into(),
                            message: message.into(),
                        },
                    )
                    .await;
            }
        }
        seen.push(command.kind);
    }
    seen
}

fn file(name: &str, size: u64) -> FileEntry {
    FileEntry {
        name: name.to_owned(),
        is_dir: false,
        size_bytes: size,
        modified_at: 1_700_000_000_000,
    }
}

fn path_of(kind: &CommandKind) -> Option<String> {
    match kind {
        CommandKind::LogFetch {
            source:
                LogSource::File { path } | LogSource::Directory { path } | LogSource::Chunk { path, .. },
            ..
        } => Some(path.clone()),
        _ => None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn rollups_are_written_once_per_minute() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let world = setup(db.clone()).await;
            let id = world.entities.server_own.clone();
            let server = Uuid::parse_str(&id).unwrap();
            // A private instance: nothing flushes it but this test.
            let telemetry = ServerTelemetry::new(db.clone(), world.app.state.events.clone());
            let repo = SqlServerMetricsRepo::new(db.clone());
            let range = |repo: &SqlServerMetricsRepo| {
                let repo = repo.clone();
                let id = id.clone();
                async move {
                    repo.range(&id, "2026-01-01T00:00:00.000Z", "2026-01-02T00:00:00.000Z")
                        .await
                        .unwrap()
                }
            };

            for (second, cpu) in [(0, 10.0), (15, 20.0), (30, 30.0), (45, 40.0)] {
                let written = telemetry
                    .record(
                        &id,
                        &sample(server, cpu, Some(2), None),
                        at(&format!("2026-01-01T00:00:{second:02}.000Z")),
                    )
                    .await
                    .unwrap();
                assert_eq!(written, 0, "the open minute is not written");
            }
            assert_eq!(range(&repo).await.len(), 0);
            assert!(telemetry.pending(&id).is_some());

            // The first sample of the next minute closes the previous one, once.
            let written = telemetry
                .record(
                    &id,
                    &sample(server, 50.0, Some(4), Some(1000)),
                    at("2026-01-01T00:01:00.000Z"),
                )
                .await
                .unwrap();
            assert_eq!(written, 1);
            let rows = range(&repo).await;
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].minute, "2026-01-01T00:00:00.000Z");
            assert!((rows[0].cpu_avg - 25.0).abs() < 1e-9);
            assert_eq!(rows[0].players_avg, Some(2.0));
            assert_eq!((rows[0].rx_avg, rows[0].tx_avg), (None, None));

            // A flush inside the same minute writes nothing; after it, the minute goes out once.
            assert_eq!(
                telemetry
                    .flush(at("2026-01-01T00:01:30.000Z"))
                    .await
                    .unwrap(),
                0
            );
            assert_eq!(
                telemetry
                    .flush(at("2026-01-01T00:02:00.000Z"))
                    .await
                    .unwrap(),
                1
            );
            assert_eq!(
                telemetry
                    .flush(at("2026-01-01T00:03:00.000Z"))
                    .await
                    .unwrap(),
                0
            );
            let rows = range(&repo).await;
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[1].rx_avg, Some(1000));
            assert_eq!(rows[1].tx_avg, Some(2000));

            // Retention removes minutes past the cutoff.
            assert_eq!(
                repo.delete_before("2026-01-01T00:01:00.000Z")
                    .await
                    .unwrap(),
                1
            );
            world.app.state.shutdown.cancel();
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn samples_from_the_servers_host_are_charted_and_published() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let world = setup(db.clone()).await;
            let (port, handle) = serve(&world).await;
            let identity = Identity::enroll(&world, 50).await;
            let mut woven = FakeWoven::connect(port, &identity, hello("0.1.0")).await;
            let id = Uuid::new_v4().to_string();
            insert_server(
                &db,
                server_row(&id, &identity.host_id, &world.owner.0.id, "running"),
            )
            .await;
            let server = Uuid::parse_str(&id).unwrap();
            let mut live = world
                .app
                .state
                .events
                .subscribe(&Topic::server(&id), None)
                .unwrap()
                .events;
            let path = format!("/api/v1/servers/{id}/metrics?range=5m");

            // Another host cannot report for this server.
            let intruder = Identity::enroll(&world, 51).await;
            let mut other = FakeWoven::connect(port, &intruder, hello("0.1.0")).await;
            other
                .send(Body::Event(Event::ServerMetrics(sample(
                    server,
                    99.0,
                    Some(99),
                    None,
                ))))
                .await;

            woven
                .send(Body::Event(Event::ServerMetrics(sample(
                    server,
                    10.0,
                    Some(3),
                    None,
                ))))
                .await;
            let first = wait_for(&world, &path, |body| {
                !body["points"].as_array().unwrap().is_empty()
            })
            .await;
            assert_eq!(first["network_available"], false);
            let point = &first["points"][0];
            assert_eq!(point["cpu_percent"], 10.0);
            assert_eq!(point["players"], 3.0);
            assert_eq!(point["memory_bytes"], 4096);
            assert!(point.get("net_rx_bytes_per_sec").is_none());

            woven
                .send(Body::Event(Event::ServerMetrics(sample(
                    server,
                    30.0,
                    Some(5),
                    Some(500),
                ))))
                .await;
            let second = wait_for(&world, &path, |body| body["network_available"] == true).await;
            let net: Vec<i64> = second["points"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|p| p["net_rx_bytes_per_sec"].as_i64())
                .collect();
            assert_eq!(net, [500]);

            // The topic carried the two accepted samples and never the intruder's.
            let mut cpu = Vec::new();
            while let Ok(event) = live.try_recv() {
                if let EventPayload::ServerMetrics { cpu_tenths, .. } = event.payload {
                    cpu.push(cpu_tenths);
                }
            }
            assert_eq!(cpu, [100, 300]);

            // The history needs `server.view`; callers who cannot see the server get 404.
            let (status, _) = get(&world, Who::Unrelated, &path).await;
            assert_eq!(status, StatusCode::NOT_FOUND);
            let (status, body) = get(
                &world,
                Who::Admin,
                &format!("/api/v1/servers/{id}/metrics?range=2d"),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

            other.close().await;
            woven.close().await;
            stop(&world, handle).await;
        })
    })
    .await;
}

/// Polls `path` as Admin until `done` accepts the body, within the test patience.
async fn wait_for(world: &World, path: &str, done: impl Fn(&Value) -> bool) -> Value {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let (status, body) = get(world, Who::Admin, path).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        if done(&body) {
            return body;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the condition never held: {body}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn logs_are_listed_downloaded_and_tailed_from_the_definition_only() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let world = setup(db.clone()).await;
            let (port, handle) = serve(&world).await;
            let identity = Identity::enroll(&world, 52).await;
            let mut woven = FakeWoven::connect(port, &identity, hello("0.1.0")).await;
            let id = Uuid::new_v4().to_string();
            insert_server(
                &db,
                server_row(&id, &identity.host_id, &world.owner.0.id, "running"),
            )
            .await;
            let base = format!("/api/v1/servers/{id}/logs");

            // The list: console files, the definition's log file and the files of its log
            // directory, as the host reports them.
            let call = get(&world, Who::Admin, &base);
            let host = answer(&mut woven, 3, |kind| match path_of(kind).as_deref() {
                Some(".gameweaver") => Ok(ResultData::FileList {
                    entries: vec![file("console.log", 40), file("console.log.1", 90)],
                }),
                Some(".gameweaver/s1") => Ok(ResultData::FileList {
                    entries: vec![file("console.log", 7)],
                }),
                Some("logs") => Ok(ResultData::FileList {
                    entries: vec![file("a.log", 12)],
                }),
                other => panic!("unexpected {other:?}"),
            });
            let ((status, body), asked) = tokio::join!(call, host);
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(asked.len(), 3);
            assert_eq!(body["host_online"], true);
            let keys: Vec<&str> = body["logs"]
                .as_array()
                .unwrap()
                .iter()
                .map(|l| l["key"].as_str().unwrap())
                .collect();
            assert_eq!(
                keys,
                ["console", "console.1", "db:console", "main", "logs/a.log"]
            );
            assert_eq!(body["logs"][0]["kind"], "console");
            assert_eq!(body["logs"][0]["size_bytes"], 40);
            assert!(body["logs"][0].get("step").is_none());
            assert_eq!(body["logs"][2]["kind"], "console");
            assert_eq!(body["logs"][2]["step"], "db");
            assert_eq!(body["logs"][2]["size_bytes"], 7);
            assert!(body["logs"][3].get("size_bytes").is_none());

            // A download streams the chunks the host returns, as an attachment.
            let path = format!("{base}/download?key=logs%2Fa.log");
            let call = get_raw(&world, Who::Admin, &path);
            let host = answer(&mut woven, 2, |kind| match kind {
                CommandKind::LogFetch {
                    source: LogSource::Chunk { path, offset, .. },
                    ..
                } => {
                    assert_eq!(path, "logs/a.log");
                    Ok(match offset {
                        0 => ResultData::FileContent {
                            data_base64: b64::encode(b"hello "),
                            eof: false,
                        },
                        6 => ResultData::FileContent {
                            data_base64: b64::encode(b"world"),
                            eof: true,
                        },
                        other => panic!("unexpected offset {other}"),
                    })
                }
                other => panic!("unexpected {other:?}"),
            });
            let ((status, headers, bytes), _) = tokio::join!(call, host);
            assert_eq!(status, StatusCode::OK);
            assert_eq!(bytes, b"hello world");
            assert_eq!(
                headers[header::CONTENT_DISPOSITION],
                "attachment; filename=\"a.log\""
            );
            assert_eq!(headers["x-content-type-options"], "nosniff");
            assert_eq!(headers[header::CONTENT_TYPE], "application/octet-stream");
            assert!(
                world
                    .app
                    .audit
                    .events()
                    .iter()
                    .any(|e| e.action == "server.log_download")
            );

            // A tail returns at most the requested lines, even from a host that sends more.
            let path = format!("{base}/download?key=main&tail=2");
            let call = get(&world, Who::Admin, &path);
            let host = answer(&mut woven, 1, |kind| {
                assert!(matches!(
                    kind,
                    CommandKind::LogFetch {
                        tail_lines: 2,
                        source: LogSource::File { path },
                        ..
                    } if path == "server.log"
                ));
                Ok(ResultData::Logs {
                    lines: (1..=5)
                        .map(|n| ConsoleLine {
                            at: n,
                            stream: ConsoleStream::Stdout,
                            text: format!("line {n}"),
                        })
                        .collect(),
                })
            });
            let ((status, body), _) = tokio::join!(call, host);
            assert_eq!(status, StatusCode::OK, "{body}");
            let lines: Vec<&str> = body["lines"]
                .as_array()
                .unwrap()
                .iter()
                .map(|l| l["text"].as_str().unwrap())
                .collect();
            assert_eq!(lines, ["line 4", "line 5"]);

            // `tail=100` is within range; 0 and above 256 are not.
            let path = format!("{base}/download?key=console&tail=100");
            let call = get(&world, Who::Admin, &path);
            let host = answer(&mut woven, 1, |kind| {
                assert!(matches!(
                    kind,
                    CommandKind::LogFetch {
                        tail_lines: 100,
                        source: LogSource::File { path },
                        ..
                    } if path == ".gameweaver/console.log"
                ));
                Ok(ResultData::Logs { lines: Vec::new() })
            });
            let ((status, body), _) = tokio::join!(call, host);
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["lines"], json!([]));

            // A launch step's console is read from its own directory, chosen by the server.
            let path = format!("{base}/download?key=db%3Aconsole.1&tail=10");
            let call = get(&world, Who::Admin, &path);
            let host = answer(&mut woven, 1, |kind| {
                assert!(matches!(
                    kind,
                    CommandKind::LogFetch {
                        source: LogSource::File { path },
                        ..
                    } if path == ".gameweaver/s1/console.log.1"
                ));
                Ok(ResultData::Logs { lines: Vec::new() })
            });
            let ((status, body), _) = tokio::join!(call, host);
            assert_eq!(status, StatusCode::OK, "{body}");
            for tail in [0, 257] {
                let (status, _) = get(
                    &world,
                    Who::Admin,
                    &format!("{base}/download?key=main&tail={tail}"),
                )
                .await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "tail={tail}");
            }

            // Keys that the definition does not name never reach the host.
            for key in [
                "cfg",
                "secret.cfg",
                "logs%2F..%2Fsecret.cfg",
                "logs%2Fsub%2Fa.log",
                "..%2Fserver.log",
                "console.x",
                "unknown",
                "game%3Aconsole",
                "proxy%3Aconsole",
                "db%3A..%2Fconsole",
                "db%3Aconsole.x",
            ] {
                let (status, body) =
                    get(&world, Who::Admin, &format!("{base}/download?key={key}")).await;
                assert_eq!(status, StatusCode::NOT_FOUND, "{key}: {body}");
            }
            assert!(
                woven
                    .command_within(Duration::from_millis(300))
                    .await
                    .is_none_or(|c| matches!(c.kind, CommandKind::DesiredStateSync { .. })),
                "a refused key reached the host"
            );

            // The host's own refusals are told apart.
            for (code, expected) in [
                ("log_not_found", StatusCode::NOT_FOUND),
                ("log_untrusted", StatusCode::CONFLICT),
                ("log_io", StatusCode::BAD_GATEWAY),
            ] {
                let path = format!("{base}/download?key=main");
                let call = get(&world, Who::Admin, &path);
                let host = answer(&mut woven, 1, |_| Err((code, "refused")));
                let ((status, body), _) = tokio::join!(call, host);
                assert_eq!(status, expected, "{code}: {body}");
            }

            woven.close().await;
            stop(&world, handle).await;
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn log_and_metric_routes_allow_deny_and_hide() {
    with_each_backend(|db, _| async move {
        let world = setup(db).await;
        let (ok, conflict, unauth, hidden) = (
            StatusCode::OK,
            StatusCode::CONFLICT,
            StatusCode::UNAUTHORIZED,
            StatusCode::NOT_FOUND,
        );
        let mut cases: Vec<Case> = Vec::new();
        // The seeded host is not connected: the list still answers from the definition, a
        // download needs the host (409). Callers without a read verb see nothing (404).
        for (route, allowed) in [
            ("/api/v1/servers/{server}/logs", ok),
            (
                "/api/v1/servers/{server}/logs/download?key=console",
                conflict,
            ),
        ] {
            for (who, rel, expect) in [
                (Who::Admin, Own, allowed),
                (Who::Operator, Own, allowed),
                (Who::Owner, Own, allowed),
                (Who::Granted(Level::Start), Own, allowed),
                (Who::Granted(Level::Edit), Own, allowed),
                (Who::Granted(Level::View), Own, hidden),
                (Who::Unrelated, Own, hidden),
                (Who::Owner, Other, hidden),
                (Who::Admin, Unknown, hidden),
                (Who::Anonymous, Own, unauth),
                (Who::Disabled, Own, unauth),
            ] {
                cases.push(case(Method::GET, route, who, rel, expect));
            }
        }
        for (who, rel, expect) in [
            (Who::Admin, Own, ok),
            (Who::Owner, Own, ok),
            (Who::Granted(Level::View), Own, ok),
            (Who::Unrelated, Own, hidden),
            (Who::Owner, Other, hidden),
            (Who::Admin, Unknown, hidden),
            (Who::Anonymous, Own, unauth),
        ] {
            cases.push(case(
                Method::GET,
                "/api/v1/servers/{server}/metrics",
                who,
                rel,
                expect,
            ));
        }
        authz_cases(&world, &cases).await;
        world.app.state.shutdown.cancel();
    })
    .await;
}
