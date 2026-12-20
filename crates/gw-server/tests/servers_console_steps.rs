//! Consoles of servers with several launch steps: `step` selects a launch step's console for
//! reading and input, the primary step's key or no `step` means the primary, and a step the
//! server does not run is 404 like a server the caller cannot see. Input for a step names the
//! step by key and only goes to a Woven that announces `console_steps`. Allow, deny and
//! not-found rows for every route that takes `step`.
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
use authz::Relation::{Other, Own, Unknown};
use authz::{Case, Who, World, authz_cases, case};
use axum::http::{Method, StatusCode};
use gw_db::Db;
use gw_db::repo::game_servers::{GameServerRepo, GameServerRow, SqlGameServerRepo};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::profiles::{ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_protocol::command::{Command, CommandKind};
use gw_protocol::event::Outcome;
use gw_server::rbac::Level;
use harness::with_each_backend;
use serde_json::{Value, json};
use woven_session::{FakeWoven, Identity, hello, serve, stop};
use woven_support::rig;

const GAME: &str = "00000000-0000-7000-8000-0000000000cd";
const OLD: &str = "2020-01-01T00:00:00.000Z";

fn game_row() -> GameRow {
    GameRow {
        id: GAME.to_owned(),
        name: "Step Game".into(),
        slug: "step-game".into(),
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

fn server_row(id: &str, host: &str, owner: &str) -> GameServerRow {
    GameServerRow {
        id: id.to_owned(),
        name: format!("server {}", &id[..8]),
        owner_id: Some(owner.to_owned()),
        host_id: host.to_owned(),
        game_id: GAME.to_owned(),
        override_profile_id: gw_db::new_id(),
        shared_profile_id: None,
        desired_state: "stopped".into(),
        actual_state: "stopped".into(),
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

/// A helper step `db` that starts before the game step `game` (the primary, being last).
fn definition() -> Value {
    json!({
        "schema_version": 1,
        "launch": [
            { "key": "game", "executable": "bin/game", "priority": 2 },
            { "key": "db", "executable": "bin/db", "priority": 1 }
        ]
    })
}

/// A rigged world with the game and its default profile, the servers feature started and the
/// world's own and other servers stored as stopped on their Linux hosts.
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
        let row = server_row(&id, &host, &owner);
        let profile = profile_row(
            &row.override_profile_id,
            "server",
            &json!({"schema_version": 1}),
        );
        let (profiles, servers) = (
            SqlProfileRepo::new(db.clone()),
            SqlGameServerRepo::new(db.clone()),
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
    world.app.state = gw_server::servers::start(world.app.state.clone()).unwrap();
    world
}

async fn get(world: &World, path: &str) -> (StatusCode, Value) {
    let mut call = Call::new(Method::GET, path).ip(85);
    if let Some(cookie) = world.session_for(Who::Admin).await {
        call = call.cookie(&cookie);
    }
    let reply = world.app.send(call.build()).await;
    (reply.status, reply.body)
}

fn db_input(_: &authz::Ctx) -> Value {
    json!({ "line": "status", "step": "db" })
}

fn unknown_input(_: &authz::Ctx) -> Value {
    json!({ "line": "status", "step": "nope" })
}

fn hostile_input(_: &authz::Ctx) -> Value {
    json!({ "line": "status", "step": "../db" })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_step_console_has_its_own_topic_and_the_primary_key_means_the_primary() {
    with_each_backend(|db, _| async move {
        let world = setup(db).await;
        let id = world.entities.server_own.clone();
        let (status, body) = get(&world, &format!("/api/v1/servers/{id}/console?step=db")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["topic"], format!("console:{id}:db"));
        assert_eq!(body["last_seq"], 0);
        for path in [
            format!("/api/v1/servers/{id}/console"),
            format!("/api/v1/servers/{id}/console?step=game"),
        ] {
            let (status, body) = get(&world, &path).await;
            assert_eq!(status, StatusCode::OK, "{path}: {body}");
            assert_eq!(body["topic"], format!("console:{id}"), "{path}");
        }
        for step in ["nope", "..%2Fdb", "a%20b", "DB"] {
            let (status, body) =
                get(&world, &format!("/api/v1/servers/{id}/console?step={step}")).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{step}: {body}");
        }
        world.app.state.shutdown.cancel();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn step_console_routes_allow_deny_and_hide() {
    with_each_backend(|db, _| async move {
        let world = setup(db).await;
        let (ok, conflict, unauth, forbidden, hidden) = (
            StatusCode::OK,
            StatusCode::CONFLICT,
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
            StatusCode::NOT_FOUND,
        );
        let read = "/api/v1/servers/{server}/console?step=db";
        let read_unknown = "/api/v1/servers/{server}/console?step=nope";
        let write = "/api/v1/servers/{server}/console";
        let mut cases: Vec<Case> = Vec::new();
        for (who, rel, expect) in [
            (Who::Admin, Own, ok),
            (Who::Owner, Own, ok),
            (Who::Granted(Level::Start), Own, ok),
            (Who::Granted(Level::View), Own, forbidden),
            (Who::Unrelated, Own, hidden),
            (Who::Owner, Other, hidden),
            (Who::Admin, Unknown, hidden),
            (Who::Anonymous, Own, unauth),
            (Who::Disabled, Own, unauth),
        ] {
            cases.push(case(Method::GET, read, who, rel, expect));
        }
        // An unknown step is 404 for callers who may read; others are refused first.
        for (who, rel, expect) in [
            (Who::Admin, Own, hidden),
            (Who::Owner, Own, hidden),
            (Who::Granted(Level::View), Own, forbidden),
            (Who::Owner, Other, hidden),
            (Who::Anonymous, Own, unauth),
        ] {
            cases.push(case(Method::GET, read_unknown, who, rel, expect));
        }
        // Allowed callers reach the state check: the seeded servers are stopped (409).
        for (who, rel, expect) in [
            (Who::Admin, Own, conflict),
            (Who::Owner, Own, conflict),
            (Who::Granted(Level::Edit), Own, conflict),
            (Who::Granted(Level::Start), Own, forbidden),
            (Who::Granted(Level::View), Own, forbidden),
            (Who::Unrelated, Own, hidden),
            (Who::Owner, Other, hidden),
            (Who::Admin, Unknown, hidden),
            (Who::Anonymous, Own, unauth),
        ] {
            cases.push(case(Method::POST, write, who, rel, expect).with_body(db_input));
        }
        for (who, rel, expect) in [
            (Who::Admin, Own, hidden),
            (Who::Owner, Own, hidden),
            (Who::Granted(Level::View), Own, forbidden),
            (Who::Owner, Other, hidden),
            (Who::Anonymous, Own, unauth),
        ] {
            cases.push(case(Method::POST, write, who, rel, expect).with_body(unknown_input));
        }
        cases.push(case(Method::POST, write, Who::Admin, Own, hidden).with_body(hostile_input));
        authz_cases(&world, &cases).await;
        world.app.state.shutdown.cancel();
    })
    .await;
}

/// Stores a running server of the step game on `host`, owned by the world's owner.
async fn running_server(db: &Db, world: &World, host: &str) -> String {
    let id = gw_db::new_id();
    let mut row = server_row(&id, host, &world.owner.0.id);
    row.desired_state = "running".into();
    row.actual_state = "running".into();
    let profile = profile_row(
        &row.override_profile_id,
        "server",
        &json!({"schema_version": 1}),
    );
    let (profiles, servers) = (
        SqlProfileRepo::new(db.clone()),
        SqlGameServerRepo::new(db.clone()),
    );
    db.tx(move |tx| {
        Box::pin(async move {
            profiles.create_in(tx, &profile).await?;
            servers.create_in(tx, &row).await
        })
    })
    .await
    .unwrap();
    id
}

async fn post_input(world: &World, id: &str, body: Value) -> (StatusCode, Value) {
    let cookie = world.session_for(Who::Admin).await.unwrap();
    let call = Call::new(Method::POST, &format!("/api/v1/servers/{id}/console"))
        .ip(86)
        .cookie(&cookie)
        .json(body);
    let reply = world.app.send(call.build()).await;
    (reply.status, reply.body)
}

/// The next command that is not a desired state sync, which is answered on the way.
async fn next(woven: &mut FakeWoven) -> Command {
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

/// The step `console_input` the host received: its server id and step.
async fn received_input(woven: &mut FakeWoven) -> (String, Option<String>) {
    let command = next(woven).await;
    woven.ack(command.command_id).await;
    woven.result(command.command_id, Outcome::Succeeded).await;
    match command.kind {
        CommandKind::ConsoleInput {
            server_id, step, ..
        } => (server_id.to_string(), step),
        other => panic!("unexpected {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn step_input_names_the_server_and_step_and_needs_a_woven_that_can_route_it() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let world = setup(db.clone()).await;
            let (port, handle) = serve(&world).await;

            let current = Identity::enroll(&world, 44).await;
            let mut announcing = hello("0.1.0");
            announcing.capabilities =
                vec![gw_protocol::envelope::capability::CONSOLE_STEPS.to_owned()];
            let mut woven = FakeWoven::connect(port, &current, announcing).await;
            let id = running_server(&db, &world, &current.host_id).await;

            let (status, body) =
                post_input(&world, &id, json!({"line": "status", "step": "db"})).await;
            assert_eq!(status, StatusCode::ACCEPTED, "{body}");
            assert_eq!(
                received_input(&mut woven).await,
                (id.clone(), Some("db".to_owned()))
            );
            // The primary's key and no step both address the primary.
            for body in [
                json!({"line": "status", "step": "game"}),
                json!({"line": "status"}),
            ] {
                let (status, reply) = post_input(&world, &id, body).await;
                assert_eq!(status, StatusCode::ACCEPTED, "{reply}");
                assert_eq!(received_input(&mut woven).await, (id.clone(), None));
            }

            // A Woven that does not announce step input would ignore `step` and write the line
            // to the primary: step input is refused before anything is queued.
            let older = Identity::enroll(&world, 45).await;
            let mut old_woven = FakeWoven::connect(port, &older, hello("0.1.0")).await;
            let old_id = running_server(&db, &world, &older.host_id).await;
            let (status, body) =
                post_input(&world, &old_id, json!({"line": "status", "step": "db"})).await;
            assert_eq!(status, StatusCode::CONFLICT, "{body}");
            assert_eq!(body["code"], "unsupported_on_host");
            let (status, body) = post_input(&world, &old_id, json!({"line": "status"})).await;
            assert_eq!(status, StatusCode::ACCEPTED, "{body}");
            assert_eq!(received_input(&mut old_woven).await, (old_id.clone(), None));

            woven.close().await;
            old_woven.close().await;
            stop(&world, handle).await;
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn step_input_is_checked_again_when_it_is_dispatched() {
    use gw_protocol::command::Sensitive;
    use gw_server::servers::console::StepInputGate;
    use gw_server::woven::commands::{CommandActor, NewCommand, PreDispatchAuthorize};

    with_each_backend(|db, _| {
        Box::pin(async move {
            let world = setup(db.clone()).await;
            let (port, handle) = serve(&world).await;
            let service = world.app.state.servers().unwrap().clone();
            let gate = StepInputGate::new(service.clone());
            let commands =
                std::sync::Arc::clone(world.app.state.woven.as_ref().unwrap().commands());
            let queued = |host: &str, step: Option<&str>| {
                let prepared = commands
                    .prepare(NewCommand::new(
                        host.to_owned(),
                        CommandKind::ConsoleInput {
                            server_id: uuid::Uuid::new_v4(),
                            line: Sensitive::new("status".to_owned()),
                            step: step.map(str::to_owned),
                        },
                        CommandActor::System("test"),
                    ))
                    .unwrap();
                prepared.row().clone()
            };

            let capable = Identity::enroll(&world, 46).await;
            let mut announcing = hello("0.1.0");
            announcing.capabilities =
                vec![gw_protocol::envelope::capability::CONSOLE_STEPS.to_owned()];
            let woven = FakeWoven::connect(port, &capable, announcing).await;
            assert!(
                gate.authorize(&queued(&capable.host_id, Some("db")))
                    .await
                    .is_ok()
            );

            // The same host, after a rollback to a Woven without step input.
            woven.close().await;
            let rolled_back = FakeWoven::connect(port, &capable, hello("0.1.0")).await;
            let refusal = gate
                .authorize(&queued(&capable.host_id, Some("db")))
                .await
                .unwrap_err();
            assert_eq!(refusal.code, "unsupported_on_host");
            assert!(
                gate.authorize(&queued(&capable.host_id, None))
                    .await
                    .is_ok(),
                "input for the primary needs no capability"
            );

            rolled_back.close().await;
            stop(&world, handle).await;
        })
    })
    .await;
}
