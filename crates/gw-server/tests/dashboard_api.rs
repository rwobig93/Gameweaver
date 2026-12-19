//! The dashboard summary: the same visibility rules as the lists, and no data without a session.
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
use authz::Relation::Own;
use authz::{Who, Who::*, World, authz_cases, case};
use axum::http::{Method, StatusCode};
use gw_db::Db;
use gw_db::repo::commands::{CommandRepo, CommandRow, SqlCommandRepo};
use gw_db::repo::game_servers::{GameServerRepo, GameServerRow, SqlGameServerRepo};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::profiles::{ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_protocol::command::CommandKind;
use gw_server::auth::{now, timestamp};
use harness::with_each_backend;
use serde_json::{Value, json};
use uuid::Uuid;
use woven_support::rig;

const PATH: &str = "/api/v1/dashboard/summary";
const GAME: &str = "00000000-0000-7000-8000-0000000000dd";
const OLD: &str = "2020-01-01T00:00:00.000Z";

fn game_row() -> GameRow {
    GameRow {
        id: GAME.to_owned(),
        name: "Dashboard Game".into(),
        slug: "dashboard-game".into(),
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

fn profile_row(id: &str, kind: &str) -> ProfileRow {
    ProfileRow {
        id: id.to_owned(),
        game_id: GAME.to_owned(),
        kind: kind.to_owned(),
        name: format!("{kind} {}", &id[..8]),
        owner_id: None,
        allow_auto_delete: false,
        origin: gw_db::repo::profiles::ORIGIN_NATIVE.to_owned(),
        review_required: false,
        definition_json: json!({"schema_version": 1}).to_string(),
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
        desired_state: "stopped".into(),
        actual_state: actual.into(),
        state_reason: None,
        state_changed_at: Some(OLD.into()),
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
    let profile = profile_row(&row.override_profile_id, "server");
    db.tx(move |tx| {
        Box::pin(async move {
            profiles.create_in(tx, &profile).await?;
            servers.create_in(tx, &row).await
        })
    })
    .await
    .unwrap();
}

async fn insert_command(db: &Db, host: &str, server: &str, state: &str, updated_at: String) {
    let kind = CommandKind::ServerStart {
        server_id: Uuid::nil(),
    };
    let row = CommandRow {
        id: gw_db::new_id(),
        host_id: host.to_owned(),
        server_id: Some(server.to_owned()),
        kind: "server_start".into(),
        mutating: true,
        payload_json: serde_json::to_string(&kind).unwrap(),
        actor_id: None,
        target_id: None,
        state: state.to_owned(),
        attempt: 1,
        max_attempts: 1,
        lease_until: None,
        expires_at: None,
        expect_version: None,
        phase: None,
        percent: None,
        message: None,
        error_code: None,
        result_json: None,
        completed_after_expiry: false,
        created_at: updated_at.clone(),
        started_at: None,
        finished_at: None,
        updated_at,
    };
    let repo = SqlCommandRepo::new(db.clone());
    db.tx(move |tx| Box::pin(async move { repo.insert_in(tx, &row).await }))
        .await
        .unwrap();
}

/// Each of the two owners has a crashed server on their own host, one running command and
/// one command that failed an hour ago.
async fn seeded(db: Db) -> World {
    let (mut world, _) = rig(db.clone()).await;
    let games = SqlGameRepo::new(db.clone());
    let profiles = SqlProfileRepo::new(db.clone());
    let default = profile_row(&gw_db::new_id(), "default");
    db.tx(move |tx| {
        Box::pin(async move {
            games.create_in(tx, &game_row()).await?;
            profiles.create_in(tx, &default).await
        })
    })
    .await
    .unwrap();
    let recent = timestamp(now() - time::Duration::hours(1));
    for (server, host, owner) in [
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
        insert_server(&db, server_row(&server, &host, &owner, "crashed")).await;
        insert_command(&db, &host, &server, "running", timestamp(now())).await;
        insert_command(&db, &host, &server, "failed", recent.clone()).await;
    }
    world.app.state = gw_server::servers::start(world.app.state.clone()).unwrap();
    world
}

async fn summary(world: &World, who: Who) -> (StatusCode, Value) {
    let mut call = Call::new(Method::GET, PATH).ip(87);
    if let Some(cookie) = world.session_for(who).await {
        call = call.cookie(&cookie);
    }
    let reply = world.app.send(call.build()).await;
    (reply.status, reply.body)
}

fn entity_ids(body: &Value) -> Vec<String> {
    body["attention"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["entity_id"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_summary_needs_a_session() {
    with_each_backend(|db, _| async move {
        let world = seeded(db).await;
        let (ok, unauth) = (StatusCode::OK, StatusCode::UNAUTHORIZED);
        let mut cases = Vec::new();
        for who in [Admin, Operator, Owner, Unrelated] {
            cases.push(case(Method::GET, PATH, who, Own, ok));
        }
        for who in [Anonymous, Disabled, Woven] {
            cases.push(case(Method::GET, PATH, who, Own, unauth));
        }
        authz_cases(&world, &cases).await;
        let reply = world
            .app
            .send(Call::new(Method::GET, PATH).ip(88).build())
            .await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{}", reply.body);
        assert!(reply.body.get("servers").is_none(), "{}", reply.body);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_summary_covers_only_what_the_caller_can_see() {
    with_each_backend(|db, _| async move {
        let world = seeded(db).await;
        let (own_server, other_server) = (
            world.entities.server_own.clone(),
            world.entities.server_other.clone(),
        );
        let (own_host, other_host) = (
            world.entities.host_own.clone(),
            world.entities.host_other.clone(),
        );

        let (status, body) = summary(&world, Owner).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["servers"]["total"], 1, "{body}");
        assert_eq!(body["servers"]["crashed"], 1, "{body}");
        assert_eq!(body["hosts"]["total"], 1, "{body}");
        assert_eq!(body["running_activities"], 1, "{body}");
        assert_eq!(body["failed_activities_24h"], 1, "{body}");
        let ids = entity_ids(&body);
        assert!(ids.contains(&own_server), "{body}");
        assert!(ids.contains(&own_host), "{body}");
        assert!(!ids.contains(&other_server), "{body}");
        assert!(!ids.contains(&other_host), "{body}");
        let text = body.to_string();
        assert!(
            !text.contains(&other_server) && !text.contains(&other_host),
            "{text}"
        );

        let (status, body) = summary(&world, Unrelated).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["servers"]["total"], 0, "{body}");
        assert_eq!(body["hosts"]["total"], 0, "{body}");
        assert_eq!(body["running_activities"], 0, "{body}");
        assert_eq!(body["failed_activities_24h"], 0, "{body}");
        assert_eq!(body["attention"], json!([]), "{body}");

        let (status, body) = summary(&world, Admin).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["servers"]["total"], 2, "{body}");
        assert_eq!(body["hosts"]["total"], 2, "{body}");
        assert_eq!(body["running_activities"], 2, "{body}");
        assert_eq!(body["failed_activities_24h"], 2, "{body}");
        let ids = entity_ids(&body);
        for id in [&own_server, &other_server, &own_host, &other_host] {
            assert!(ids.contains(id), "{body}");
        }
    })
    .await;
}
