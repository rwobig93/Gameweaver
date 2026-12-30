//! Game server consoles: output from Woven reaches the buffer and the `console:{id}` topic
//! cleaned, capped, in order and without duplicates; resume by line number; only the server's
//! own host may feed it; console input and RCON are checked, audited with secrets redacted and
//! queued for the host; and the allow, deny and not-found rows of every console route.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness, woven_session, woven_support, ws_support};

use std::time::Duration;

use auth_support::Call;
use authz::Relation::{Other, Own, Unknown};
use authz::{Case, Who, World, authz_cases, case};
use axum::http::{Method, StatusCode};
use gw_db::Db;
use gw_db::repo::game_servers::{GameServerRepo, GameServerRow, SqlGameServerRepo};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::profiles::{ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_protocol::browser::{ClientMessage, EventPayload, ServerMessage};
use gw_protocol::command::CommandKind;
use gw_protocol::envelope::Body;
use gw_protocol::event::{
    CommandResult, ConsoleLine, ConsoleStream, Event, Outcome, ResultData, SeqRange,
};
use gw_server::events::Topic;
use gw_server::rbac::Level;
use harness::with_each_backend;
use serde_json::{Value, json};
use uuid::Uuid;
use woven_session::{FakeWoven, Identity, WAIT, hello, serve, stop};
use woven_support::rig;
use ws_support::{Incoming, Live, PATIENCE};

const GAME: &str = "00000000-0000-7000-8000-0000000000cc";
const OLD: &str = "2020-01-01T00:00:00.000Z";

fn game_row() -> GameRow {
    GameRow {
        id: GAME.to_owned(),
        name: "Console Game".into(),
        slug: "console-game".into(),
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

fn profile_row(id: &str) -> ProfileRow {
    ProfileRow {
        id: id.to_owned(),
        game_id: GAME.to_owned(),
        kind: "server".to_owned(),
        name: format!("server {}", &id[..8]),
        owner_id: None,
        allow_auto_delete: false,
        origin: gw_db::repo::profiles::ORIGIN_NATIVE.to_owned(),
        review_required: false,
        definition_json: json!({ "schema_version": 1 }).to_string(),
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
        game_token_secret_id: None,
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
    let profile = profile_row(&row.override_profile_id);
    db.tx(move |tx| {
        Box::pin(async move {
            profiles.create_in(tx, &profile).await?;
            servers.create_in(tx, &row).await
        })
    })
    .await
    .unwrap();
}

/// A rigged world with the game, the servers feature started and the world's own and other
/// servers stored as stopped.
async fn setup(db: Db) -> World {
    let (mut world, _) = rig(db.clone()).await;
    let games = SqlGameRepo::new(db.clone());
    db.tx(move |tx| Box::pin(async move { games.create_in(tx, &game_row()).await }))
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

async fn send(
    world: &World,
    who: Who,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut call = Call::new(method, path).ip(83);
    if let Some(cookie) = world.session_for(who).await {
        call = call.cookie(&cookie);
    }
    if let Some(body) = body {
        call = call.json(body);
    }
    let reply = world.app.send(call.build()).await;
    (reply.status, reply.body)
}

fn console_path(id: &str) -> String {
    format!("/api/v1/servers/{id}/console")
}

fn stdout(text: impl Into<String>) -> ConsoleLine {
    ConsoleLine {
        at: 1,
        stream: ConsoleStream::Stdout,
        text: text.into(),
    }
}

fn lines_event(server_id: Uuid, from_seq: u64, texts: Vec<String>) -> Body {
    Body::Event(Event::ConsoleLines {
        server_id,
        from_seq,
        lines: texts.into_iter().map(stdout).collect(),
        step: None,
    })
}

fn mark(server_id: Uuid, launch_id: Uuid, lost: Option<SeqRange>) -> Body {
    Body::Event(Event::ConsoleMark {
        server_id,
        launch_id,
        lost,
        step: None,
    })
}

/// Polls the console buffer until its newest line is `last`.
async fn until_last(world: &World, id: &str, last: u64) -> Value {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let (status, body) = send(world, Who::Admin, Method::GET, &console_path(id), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        if body["last_seq"] == last {
            return body;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the buffer never reached line {last}: {}",
            body["last_seq"]
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn texts(body: &Value) -> Vec<String> {
    body["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["text"].as_str().unwrap().to_owned())
        .collect()
}

fn seqs(body: &Value) -> Vec<u64> {
    body["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["seq"].as_u64().unwrap())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn output_is_cleaned_capped_resumable_and_free_of_replays() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let world = setup(db.clone()).await;
            let (port, handle) = serve(&world).await;
            let identity = Identity::enroll(&world, 40).await;
            let mut woven = FakeWoven::connect(port, &identity, hello("0.1.0")).await;
            let id = Uuid::new_v4().to_string();
            insert_server(
                &db,
                server_row(&id, &identity.host_id, &world.owner.0.id, "running"),
            )
            .await;
            let server_id = Uuid::parse_str(&id).unwrap();
            let mut live = world
                .app
                .state
                .events
                .subscribe(&Topic::console(&id), None)
                .unwrap()
                .events;

            // A burst of 10,000 lines with control characters and a bidi override.
            let launch = Uuid::new_v4();
            woven.send(mark(server_id, launch, None)).await;
            for chunk in 0..40_u64 {
                let texts = (0..250)
                    .map(|n| format!("line {}\u{7}\u{202E}", chunk * 250 + n + 1))
                    .collect();
                woven
                    .send(lines_event(server_id, chunk * 250 + 1, texts))
                    .await;
            }
            let all = until_last(&world, &id, 10_000).await;
            assert_eq!(all["lines"].as_array().unwrap().len(), 2_000);
            assert_eq!(all["truncated"], true);
            assert_eq!(texts(&all)[0], "line 8001");
            assert!(
                texts(&all)
                    .iter()
                    .all(|t| !t.contains(['\u{7}', '\u{202E}']))
            );
            assert_eq!(all["topic"], format!("console:{id}"));

            // Resume from a line number inside the buffer.
            let (status, recent) = send(
                &world,
                Who::Admin,
                Method::GET,
                &format!("{}?since_seq=9990", console_path(&id)),
                None,
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(recent["truncated"], false);
            assert_eq!(seqs(&recent), (9_991..=10_000).collect::<Vec<u64>>());

            // Woven restarts: the same launch again, a replay of lines the server has, and two
            // lines written while Woven was down. They arrive once, in order.
            woven.send(mark(server_id, launch, None)).await;
            let replay = (9_990..=10_002).map(|n| format!("line {n}")).collect();
            woven.send(lines_event(server_id, 9_990, replay)).await;
            let after = until_last(&world, &id, 10_002).await;
            let tail: Vec<String> = texts(&after).into_iter().rev().take(3).collect();
            assert_eq!(tail, ["line 10002", "line 10001", "line 10000"]);

            // Lost lines on the host become a gap; a new launch keeps the numbers growing.
            woven
                .send(mark(
                    server_id,
                    launch,
                    Some(SeqRange {
                        from_seq: 10_003,
                        to_seq: 10_009,
                    }),
                ))
                .await;
            let next = Uuid::new_v4();
            woven.send(mark(server_id, next, None)).await;
            woven
                .send(lines_event(server_id, 1, vec!["fresh launch".into()]))
                .await;
            let fresh = until_last(&world, &id, 10_003).await;
            assert_eq!(texts(&fresh).last().unwrap(), "fresh launch");
            assert_eq!(
                fresh["gaps"].as_array().unwrap().last().unwrap(),
                &json!({"after_seq": 10_002, "lost": 7})
            );

            // Another host cannot write into this server's console.
            let intruder = Identity::enroll(&world, 41).await;
            let mut other = FakeWoven::connect(port, &intruder, hello("0.1.0")).await;
            other
                .send(lines_event(server_id, 2, vec!["injected".into()]))
                .await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            let still = until_last(&world, &id, 10_003).await;
            assert!(!texts(&still).contains(&"injected".to_owned()));

            // The topic carried every line once, in order.
            let mut next_seq = 1;
            while let Ok(event) = live.try_recv() {
                match &event.payload {
                    EventPayload::ConsoleLines { first_seq, lines } => {
                        assert_eq!(*first_seq, next_seq);
                        next_seq += lines.len() as u64;
                    }
                    EventPayload::ConsoleGap { .. } => {}
                    other => panic!("unexpected {other:?}"),
                }
            }
            assert_eq!(next_seq, 10_004);
            other.close().await;
            woven.close().await;
            stop(&world, handle).await;
        })
    })
    .await;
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

#[tokio::test(flavor = "multi_thread")]
async fn input_and_rcon_are_checked_audited_and_reach_the_host() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let world = setup(db.clone()).await;
            let (port, handle) = serve(&world).await;
            let identity = Identity::enroll(&world, 42).await;
            let mut woven = FakeWoven::connect(port, &identity, hello("0.1.0")).await;
            let id = Uuid::new_v4().to_string();
            insert_server(
                &db,
                server_row(&id, &identity.host_id, &world.owner.0.id, "running"),
            )
            .await;
            let path = console_path(&id);

            for bad in ["say a\nb", "say a\rb", "", "bell\u{7}"] {
                let (status, body) = send(
                    &world,
                    Who::Admin,
                    Method::POST,
                    &path,
                    Some(json!({"line": bad})),
                )
                .await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{bad:?} {body}");
            }
            let long = "x".repeat(1025);
            let (status, _) = send(
                &world,
                Who::Admin,
                Method::POST,
                &path,
                Some(json!({"line": long})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);

            // A secret in the line reaches the game but not the audit record.
            let secret = format!("v{}", Uuid::new_v4().simple());
            let line = format!("rcon_password {secret}");
            let (status, body) = send(
                &world,
                Who::Admin,
                Method::POST,
                &path,
                Some(json!({"line": line})),
            )
            .await;
            assert_eq!(status, StatusCode::ACCEPTED, "{body}");
            let command = next(&mut woven).await;
            match &command.kind {
                CommandKind::ConsoleInput {
                    server_id,
                    line: sent,
                    step,
                } => {
                    assert_eq!(server_id.to_string(), id);
                    assert_eq!(sent.expose(), &line);
                    assert_eq!(step, &None);
                }
                other => panic!("unexpected {other:?}"),
            }
            assert_eq!(command.command_id.to_string(), body["activity_id"]);
            woven.ack(command.command_id).await;
            woven.result(command.command_id, Outcome::Succeeded).await;
            let audited = world
                .app
                .audit
                .events()
                .into_iter()
                .find(|e| e.action == "server.console_input")
                .expect("console input audited");
            let changes = audited.changes.unwrap().to_string();
            assert!(changes.contains("rcon_password [redacted]"), "{changes}");
            assert!(!changes.contains(&secret));
            assert!(!audited.summary.contains(&secret), "{}", audited.summary);

            // RCON: the reply comes back from the host.
            let rcon_path = format!("/api/v1/servers/{id}/rcon");
            let call = send(
                &world,
                Who::Admin,
                Method::POST,
                &rcon_path,
                Some(json!({"command": "say hello everyone"})),
            );
            let answer = async {
                let command = next(&mut woven).await;
                assert!(matches!(
                    &command.kind,
                    CommandKind::RconCommand { command, .. }
                        if command.expose() == "say hello everyone"
                ));
                woven.ack(command.command_id).await;
                woven
                    .send(Body::Result(CommandResult {
                        command_id: command.command_id,
                        outcome: Outcome::Succeeded,
                        data: Some(ResultData::RconReply {
                            text: "There are 0 players online".into(),
                            truncated: false,
                        }),
                    }))
                    .await;
            };
            let ((status, body), ()) = tokio::join!(call, answer);
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["output"], "There are 0 players online");
            assert_eq!(body["truncated"], false);

            // The details keep the whole command, the summary its first word only.
            let audited = world
                .app
                .audit
                .events()
                .into_iter()
                .find(|e| e.action == "server.rcon_command")
                .expect("RCON command audited");
            assert_eq!(
                audited.changes.unwrap().to_string(),
                r#"{"command":"say hello everyone"}"#
            );
            assert!(
                audited
                    .summary
                    .starts_with("sent `say` to the RCON of server "),
                "{}",
                audited.summary
            );
            assert!(!audited.summary.contains("hello"), "{}", audited.summary);

            // A refused password comes back as a coded failure.
            let call = send(
                &world,
                Who::Admin,
                Method::POST,
                &rcon_path,
                Some(json!({"command": "list"})),
            );
            let answer = async {
                let command = next(&mut woven).await;
                woven.ack(command.command_id).await;
                woven
                    .result(
                        command.command_id,
                        Outcome::Failed {
                            code: "rcon_auth_failed".into(),
                            message: "the game refused the RCON password".into(),
                        },
                    )
                    .await;
            };
            let ((status, body), ()) = tokio::join!(call, answer);
            assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
            assert_eq!(body["code"], "rcon_auth_failed");

            // A stopped server or an offline host takes no input.
            let (status, body) = send(
                &world,
                Who::Admin,
                Method::POST,
                &console_path(&world.entities.server_own),
                Some(json!({"line": "say hi"})),
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT, "{body}");
            woven.close().await;
            stop(&world, handle).await;
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn subscribing_needs_console_read() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let world = setup(db).await;
            let live = Live::start(world.app.state.clone()).await;
            let topic = Topic::console(&world.entities.server_own);
            for (who, allowed) in [
                (Who::Admin, true),
                (Who::Owner, true),
                (Who::Granted(Level::Start), true),
                (Who::Granted(Level::View), false),
                (Who::Unrelated, false),
            ] {
                let cookie = world.session_for(who).await.unwrap();
                let mut client = live.connect(&cookie).await;
                client
                    .send(&ClientMessage::Subscribe {
                        topic: topic.key().to_owned(),
                        since_seq: None,
                        epoch: None,
                    })
                    .await;
                match client.next_within(PATIENCE).await {
                    Incoming::Message(ServerMessage::Subscribed { .. }) => {
                        assert!(allowed, "{who:?} subscribed");
                    }
                    Incoming::Message(ServerMessage::Error { .. }) => {
                        assert!(!allowed, "{who:?} was refused");
                    }
                    other => panic!("{who:?}: unexpected {other:?}"),
                }
                client.close().await;
            }
            live.stop().await;
        })
    })
    .await;
}

fn input_body(_: &authz::Ctx) -> Value {
    json!({ "line": "say hi" })
}

fn rcon_body(_: &authz::Ctx) -> Value {
    json!({ "command": "list" })
}

#[tokio::test(flavor = "multi_thread")]
async fn console_routes_allow_deny_and_hide() {
    with_each_backend(|db, _| async move {
        let world = setup(db).await;
        let (ok, conflict, unauth, forbidden, hidden) = (
            StatusCode::OK,
            StatusCode::CONFLICT,
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
            StatusCode::NOT_FOUND,
        );
        let mut cases: Vec<Case> = Vec::new();
        for (who, rel, expect) in [
            (Who::Admin, Own, ok),
            (Who::Operator, Own, ok),
            (Who::Owner, Own, ok),
            (Who::Granted(Level::Start), Own, ok),
            (Who::Granted(Level::View), Own, forbidden),
            (Who::Unrelated, Own, hidden),
            (Who::Owner, Other, hidden),
            (Who::Admin, Unknown, hidden),
            (Who::Anonymous, Own, unauth),
            (Who::Disabled, Own, unauth),
        ] {
            cases.push(case(
                Method::GET,
                "/api/v1/servers/{server}/console",
                who,
                rel,
                expect,
            ));
        }
        // Allowed callers reach the state check: the seeded servers are stopped (409).
        let writes = [
            (Who::Admin, Own, conflict),
            (Who::Owner, Own, conflict),
            (Who::Granted(Level::Edit), Own, conflict),
            (Who::Granted(Level::Start), Own, forbidden),
            (Who::Granted(Level::View), Own, forbidden),
            (Who::Unrelated, Own, hidden),
            (Who::Owner, Other, hidden),
            (Who::Admin, Unknown, hidden),
            (Who::Anonymous, Own, unauth),
        ];
        for (who, rel, expect) in writes {
            cases.push(
                case(
                    Method::POST,
                    "/api/v1/servers/{server}/console",
                    who,
                    rel,
                    expect,
                )
                .with_body(input_body),
            );
            cases.push(
                case(
                    Method::POST,
                    "/api/v1/servers/{server}/rcon",
                    who,
                    rel,
                    expect,
                )
                .with_body(rcon_body),
            );
        }
        authz_cases(&world, &cases).await;
        world.app.state.shutdown.cancel();
    })
    .await;
}
