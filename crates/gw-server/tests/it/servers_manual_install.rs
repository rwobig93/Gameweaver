//! Installs of manual games through a connected host: the plan `server_install` and
//! `server_update` carry (the current file, its hash and size, where it goes, the resolved
//! definition and the recorded license acceptance), the refusals before anything is queued
//! (no acceptance, no file), and rollbacks.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness, woven_session, woven_support};

use std::time::Duration;

use auth_support::Call;
use authz::{Who, World};
use axum::http::{Method, StatusCode};
use gw_db::Db;
use gw_db::repo::commands::CommandRepo;
use gw_db::repo::game_files::GameFileRow;
use gw_db::repo::game_servers::{GameServerRepo, GameServerRow, SqlGameServerRepo};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::profiles::{ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_protocol::command::{Command, CommandKind};
use gw_protocol::envelope::Body;
use gw_protocol::event::{CommandResult, Event, Outcome, ResultData};
use gw_protocol::install::{ArtifactSource, HashKind, Layout};
use gw_protocol::inventory::{InstalledServer, Inventory};
use gw_protocol::limits::Validate;
use harness::with_each_backend;
use serde_json::{Value, json};
use uuid::Uuid;
use woven_session::{FakeWoven, Identity, hello, serve, stop};
use woven_support::{add_game_file, rig};

const SERVERS: &str = "/api/v1/servers";
const GAME: &str = "00000000-0000-7000-8000-0000000000d1";
const NO_FILE_GAME: &str = "00000000-0000-7000-8000-0000000000d2";
const STEAM_GAME: &str = "00000000-0000-7000-8000-0000000000d3";
const OLD: &str = "2020-01-01T00:00:00.000Z";

/// A Java game with a license: its `eula.txt` renders the acceptance.
fn definition() -> Value {
    json!({
        "schema_version": 1,
        "resources": [{
            "key": "eula", "kind": "config_file", "content": "raw",
            "path_windows": "eula.txt", "path_linux": "eula.txt", "load_existing": false,
            "items": [{ "path": "content", "value": "eula={{gw.eula_accepted}}" }]
        }],
        "launch": [{
            "key": "server", "executable": "server.jar", "interpreter": "java",
            "args": ["--port", "{{gw.game_port}}"]
        }],
        "ports": { "ports": [{ "role": "game", "protocol": "tcp" }] }
    })
}

pub(crate) fn game_row(id: &str, slug: &str, source: &str) -> GameRow {
    GameRow {
        id: id.to_owned(),
        name: format!("Game {slug}"),
        slug: slug.to_owned(),
        description: String::new(),
        source_kind: source.to_owned(),
        steam_app_id: (source == "steam").then_some(4_000_731),
        steam_server_app_id: (source == "steam").then_some(4_000_732),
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

pub(crate) fn profile_row(game: &str, kind: &str, document: &Value) -> ProfileRow {
    ProfileRow {
        id: gw_db::new_id(),
        game_id: game.to_owned(),
        kind: kind.to_owned(),
        name: format!("{kind} profile"),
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

/// The games (manual with a file, manual without one, Steam), their default profiles and the
/// servers feature; returns the current file of [`GAME`].
async fn setup(db: Db) -> (World, GameFileRow) {
    let (mut world, _) = rig(db.clone()).await;
    let (games, profiles) = (
        SqlGameRepo::new(db.clone()),
        SqlProfileRepo::new(db.clone()),
    );
    db.tx(move |tx| {
        Box::pin(async move {
            for (id, slug, source) in [
                (GAME, "licensed", "manual"),
                (NO_FILE_GAME, "no-file", "manual"),
                (STEAM_GAME, "steam-game", "steam"),
            ] {
                games.create_in(tx, &game_row(id, slug, source)).await?;
                profiles
                    .create_in(tx, &profile_row(id, "default", &definition()))
                    .await?;
            }
            Ok(())
        })
    })
    .await
    .unwrap();
    let file = add_game_file(&db, GAME).await;
    world.app.state = gw_server::servers::start(world.app.state.clone()).unwrap();
    (world, file)
}

/// Store a server of `game` on `host` directly, with no license acceptance recorded.
pub(crate) async fn insert_server(db: &Db, game: &str, host: &str, owner: &str) -> String {
    let id = gw_db::new_id();
    let profile = profile_row(game, "server", &json!({ "schema_version": 1 }));
    let row = GameServerRow {
        id: id.clone(),
        name: format!("server {}", &id[..8]),
        owner_id: Some(owner.to_owned()),
        host_id: host.to_owned(),
        game_id: game.to_owned(),
        override_profile_id: profile.id.clone(),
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
    };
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

/// Answers an install or update the way the manual installer does.
async fn finish_installed(woven: &mut FakeWoven, command: Uuid, version: &str) {
    woven.ack(command).await;
    woven
        .send(Body::Result(CommandResult {
            command_id: command,
            outcome: Outcome::Succeeded,
            data: Some(ResultData::ManualInstalled {
                build_version: version.to_owned(),
                artifact_sha256: "0".repeat(64),
                previous_kept: true,
                discovered_files: Vec::new(),
            }),
        }))
        .await;
}

fn inventory(server_id: Uuid, version: &str) -> Body {
    Body::Event(Event::Inventory(Inventory {
        servers: vec![InstalledServer {
            server_id,
            game_id: GAME.into(),
            version: Some(version.to_owned()),
            size_bytes: 0,
            launch_values_hash: None,
        }],
        ..Inventory::default()
    }))
}

/// Waits until the server at `path` is stopped with `version` installed.
async fn holds(world: &World, path: &str, version: &str) {
    let mut last = Value::Null;
    for _ in 0..200 {
        last = send(world, Method::GET, path, None).await.1;
        if last["actual_state"] == "stopped" && last["build_version"] == version {
            return;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    panic!("not stopped with version {version}: {last}");
}

/// The next command that is not desired state or launch values.
async fn next(woven: &mut FakeWoven) -> Command {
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

async fn open_installs(world: &World, host: &str) -> usize {
    gw_db::repo::commands::SqlCommandRepo::new(world.app.db.clone())
        .open_of_kind(host, "server_install")
        .await
        .unwrap()
        .len()
}

#[tokio::test(flavor = "multi_thread")]
async fn manual_installs_carry_their_plan_and_need_the_license_accepted() {
    with_each_backend(|db, _| async move {
        let (world, file) = setup(db.clone()).await;
        let (port, handle) = serve(&world).await;
        let identity = Identity::enroll(&world, 44).await;
        let host = identity.host_id.clone();
        let mut woven = FakeWoven::connect(port, &identity, hello("0.1.0")).await;
        let create = |game: &str, accepted: bool| {
            json!({ "name": "Licensed", "host_id": host, "game_id": game, "eula_accepted": accepted })
        };

        // Without the acceptance, or without a file, nothing is created or queued.
        let (status, refused) = send(&world, Method::POST, SERVERS, Some(create(GAME, false))).await;
        assert_eq!(status, StatusCode::CONFLICT, "{refused}");
        assert_eq!(refused["code"], "acceptance_required");
        let (status, refused) =
            send(&world, Method::POST, SERVERS, Some(create(NO_FILE_GAME, true))).await;
        assert_eq!(status, StatusCode::CONFLICT, "{refused}");
        assert_eq!(refused["code"], "no_game_file");
        assert_eq!(open_installs(&world, &host).await, 0);

        // With the acceptance the install carries the plan of the current file.
        let (status, created) = send(&world, Method::POST, SERVERS, Some(create(GAME, true))).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{created}");
        let id = created["server"]["id"].as_str().unwrap().to_owned();
        let install = next(&mut woven).await;
        assert_eq!(install.command_id.to_string(), created["activity_id"]);
        let CommandKind::ServerInstall {
            server_id,
            game_id,
            manual: Some(plan),
            ..
        } = &install.kind
        else {
            panic!("an install with a manual plan: {install:?}");
        };
        assert_eq!(server_id.to_string(), id);
        assert_eq!(game_id, GAME);
        plan.validate().unwrap();
        assert_eq!(
            plan.artifact.source,
            ArtifactSource::ServerFile {
                file_id: Uuid::parse_str(&file.id).unwrap()
            }
        );
        assert_eq!(plan.artifact.hash_kind, HashKind::Sha256);
        assert_eq!(plan.artifact.hash, file.sha256);
        assert_eq!(plan.artifact.max_bytes, u64::try_from(file.size).unwrap());
        assert_eq!(plan.version, file.version);
        assert_eq!(
            plan.layout,
            Layout::Binary {
                path: "server.jar".into()
            }
        );
        assert!(plan.requires_acceptance && plan.stop_first);
        let acceptance = plan.acceptance.as_ref().expect("the acceptance travels");
        assert_eq!(acceptance.by, world.admin.0.id);
        assert_ne!(acceptance.at, "", "the acceptance has a time");
        assert_eq!(plan.definition["launch"][0]["executable"], "server.jar");
        let path = format!("{SERVERS}/{id}");
        let (_, before) = send(&world, Method::GET, &path, None).await;
        assert_eq!(before["actual_state"], "not_installed");

        // The result alone makes the server startable: Woven sends no state after an install.
        finish_installed(&mut woven, install.command_id, &file.version).await;
        holds(&world, &path, &file.version).await;

        // This Woven would delete the game, because there is no version before the first install.
        let rollback = format!("{path}/rollback");
        let (status, refused) = send(&world, Method::POST, &rollback, None).await;
        assert_eq!(status, StatusCode::CONFLICT, "{refused}");
        assert_eq!(refused["code"], "no_previous");

        // An update carries the plan as well.
        let (status, body) = send(&world, Method::POST, &format!("{path}/update"), None).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let update = next(&mut woven).await;
        let CommandKind::ServerUpdate {
            manual: Some(plan), ..
        } = &update.kind
        else {
            panic!("an update with a manual plan: {update:?}");
        };
        plan.validate().unwrap();
        assert_eq!(plan.artifact.hash, file.sha256);
        finish_installed(&mut woven, update.command_id, "2.0").await;
        holds(&world, &path, "2.0").await;

        // A rollback reaches the host and is audited.
        let (status, body) = send(&world, Method::POST, &format!("{path}/rollback"), None).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let rollback = next(&mut woven).await;
        assert_eq!(rollback.command_id.to_string(), body["activity_id"]);
        assert_eq!(
            rollback.kind,
            CommandKind::ServerRollback {
                server_id: *server_id
            }
        );
        // The inventory that follows names the version that is back.
        woven.send(inventory(*server_id, "1.9")).await;
        finish(&mut woven, rollback.command_id).await;
        holds(&world, &path, "1.9").await;
        assert!(
            world
                .app
                .audit
                .events()
                .iter()
                .any(|e| e.action == "server.rollback"),
            "the rollback is audited"
        );

        // A server without a recorded acceptance is never installed.
        let owner = world.admin.0.id.clone();
        let bare = insert_server(&db, GAME, &host, &owner).await;
        for action in ["install", "update"] {
            let (status, refused) =
                send(&world, Method::POST, &format!("{SERVERS}/{bare}/{action}"), None).await;
            assert_eq!(status, StatusCode::CONFLICT, "{action}: {refused}");
            assert_eq!(refused["code"], "acceptance_required", "{action}");
        }
        assert_eq!(open_installs(&world, &host).await, 0);

        // Steam games keep no previous files to roll back to.
        let steam = insert_server(&db, STEAM_GAME, &host, &owner).await;
        let (status, refused) =
            send(&world, Method::POST, &format!("{SERVERS}/{steam}/rollback"), None).await;
        assert_eq!(status, StatusCode::CONFLICT, "{refused}");
        assert_eq!(refused["code"], "rollback_unsupported");

        // What the host lists on a connection stands in for a result that never arrived; another
        // host's list changes nothing.
        let missed = insert_server(&db, STEAM_GAME, &host, &owner).await;
        let repo = SqlGameServerRepo::new(db.clone());
        repo.set_actual(&missed, "not_installed", None, OLD).await.unwrap();
        let missed_id = Uuid::parse_str(&missed).unwrap();
        let stranger = Identity::enroll(&world, 45).await;
        let mut other = FakeWoven::connect(port, &stranger, hello("0.1.0")).await;
        other.send(inventory(missed_id, "666")).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let row = repo.get(&missed).await.unwrap();
        assert_eq!((row.actual_state.as_str(), row.build_version.as_str()), ("not_installed", ""));
        woven.send(inventory(missed_id, "77")).await;
        holds(&world, &format!("{SERVERS}/{missed}"), "77").await;
        other.close().await;

        woven.close().await;
        stop(&world, handle).await;
    })
    .await;
}
