//! The dashboard summary: the same visibility rules as the lists, and no data without a session.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness, woven_support, ws_support};

use auth_support::Call;
use authz::Relation::Own;
use authz::{Who, Who::*, World, authz_cases, case, insert_grant};
use axum::http::{Method, StatusCode};
use gw_db::Db;
use gw_db::repo::commands::{CommandRepo, CommandRow, SqlCommandRepo};
use gw_db::repo::game_servers::{GameServerRepo, GameServerRow, SqlGameServerRepo};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::grants::GrantPrincipal;
use gw_db::repo::profiles::{ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_db::repo::roles::USER_ROLE_ID;
use gw_db::repo::users::UserRow;
use gw_protocol::browser::{ActivityEvent, EventPayload, ServerMessage};
use gw_protocol::command::CommandKind;
use gw_server::auth::{now, timestamp};
use gw_server::events::Topic;
use gw_server::rbac::Verb;
use harness::with_each_backend;
use serde_json::{Value, json};
use uuid::Uuid;
use woven_support::rig;
use ws_support::Live;

const PATH: &str = "/api/v1/dashboard/summary";
const GAME: &str = "00000000-0000-7000-8000-0000000000dd";
const OLD: &str = "2020-01-01T00:00:00.000Z";

fn event_of(row: &CommandRow) -> EventPayload {
    EventPayload::Activity {
        activity: Box::new(ActivityEvent {
            id: row.id.clone(),
            kind: row.kind.clone(),
            server_id: row.server_id.clone(),
            state: row.state.clone(),
            phase: None,
            percent: None,
            message: None,
            error_code: None,
            at: row.updated_at.clone(),
        }),
    }
}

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

async fn insert_command(
    db: &Db,
    host: &str,
    server: &str,
    state: &str,
    updated_at: String,
) -> CommandRow {
    let kind = CommandKind::ServerStart {
        server_id: Uuid::nil(),
        profile: None,
        first_start: false,
    };
    insert_command_of(db, host, server, kind, state, updated_at).await
}

async fn insert_command_of(
    db: &Db,
    host: &str,
    server: &str,
    kind: CommandKind,
    state: &str,
    updated_at: String,
) -> CommandRow {
    let row = CommandRow {
        id: gw_db::new_id(),
        host_id: host.to_owned(),
        server_id: Some(server.to_owned()),
        kind: kind.name().into(),
        mutating: !matches!(kind, CommandKind::FileList { .. }),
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
    let (repo, stored) = (SqlCommandRepo::new(db.clone()), row.clone());
    db.tx(move |tx| Box::pin(async move { repo.insert_in(tx, &stored).await }))
        .await
        .unwrap();
    row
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

async fn get(world: &World, account: &(UserRow, String), path: &str) -> (StatusCode, Value) {
    let cookie = world.session_for(Who::Named("viewer")).await;
    assert!(cookie.is_some(), "no session for {}", account.0.id);
    let call = Call::new(Method::GET, path).ip(89).cookie(&cookie.unwrap());
    let reply = world.app.send(call.build()).await;
    (reply.status, reply.body)
}

/// Every tile's figure next to the total of the list the tile links to.
const TILES: [(&str, &str); 8] = [
    ("/servers/running", "/api/v1/servers?filter[state]=running"),
    ("/servers/stopped", "/api/v1/servers?filter[state]=stopped"),
    (
        "/servers/crashed",
        "/api/v1/servers?filter[state]=crashed,failed",
    ),
    (
        "/servers/updating",
        "/api/v1/servers?filter[state]=installing,updating",
    ),
    ("/hosts/online", "/api/v1/hosts?filter[status]=online"),
    ("/hosts/offline", "/api/v1/hosts?filter[status]=offline"),
    (
        "/running_activities",
        "/api/v1/activity?filter[state]=open&filter[lookups]=false",
    ),
    (
        "/failed_activities_24h",
        "/api/v1/activity?filter[state]=failed&filter[since]=24h&filter[lookups]=false",
    ),
];

#[tokio::test(flavor = "multi_thread")]
async fn each_figure_equals_the_list_behind_it() {
    with_each_backend(|db, _| async move {
        let mut world = seeded(db.clone()).await;
        let (own_host, other_host) = (
            world.entities.host_own.clone(),
            world.entities.host_other.clone(),
        );
        let (own_server, owner) = (
            world.entities.server_own.clone(),
            world.owner.0.id.clone(),
        );
        for state in ["running", "stopped", "failed", "installing", "updating"] {
            insert_server(
                &db,
                server_row(&gw_db::new_id(), &own_host, &owner, state),
            )
            .await;
        }
        let mut private = server_row(&gw_db::new_id(), &other_host, &owner, "running");
        private.is_private = true;
        private.name = "hidden from global viewers".into();
        let private_id = private.id.clone();
        insert_server(&db, private).await;
        let recent = timestamp(now() - time::Duration::hours(1));
        insert_command(&db, &other_host, &private_id, "queued", recent.clone()).await;
        insert_command(&db, &own_host, &own_server, "failed", OLD.into()).await;
        for state in ["running", "failed"] {
            insert_command_of(
                &db,
                &own_host,
                &own_server,
                CommandKind::FileList {
                    server_id: Uuid::nil(),
                    path: String::new(),
                },
                state,
                recent.clone(),
            )
            .await;
        }

        let server_only = world.add_user("w-one-server", &[USER_ROLE_ID], &[]).await;
        insert_grant(
            &db,
            GrantPrincipal::User(server_only.0.id.clone()),
            Verb::ServerView.as_str(),
            "server",
            &own_server,
        )
        .await;
        let host_only = world.add_user("w-one-host", &[USER_ROLE_ID], &[]).await;
        for verb in [Verb::HostView, Verb::HostManage, Verb::ServerView] {
            insert_grant(
                &db,
                GrantPrincipal::User(host_only.0.id.clone()),
                verb.as_str(),
                "host",
                &own_host,
            )
            .await;
        }
        let global = world
            .add_user("w-global", &[USER_ROLE_ID], &[Verb::ServerView])
            .await;
        let viewers = [
            world.admin.clone(),
            world.owner.clone(),
            world.unrelated.clone(),
            server_only.clone(),
            host_only.clone(),
            global.clone(),
        ];

        for account in &viewers {
            world.named.insert("viewer", account.clone());
            let (status, summary) = get(&world, account, PATH).await;
            assert_eq!(status, StatusCode::OK, "{summary}");
            for (figure, path) in TILES {
                let (status, list) = get(&world, account, path).await;
                assert_eq!(status, StatusCode::OK, "{path}: {list}");
                assert_eq!(
                    summary.pointer(figure),
                    list.get("total"),
                    "{} {path}: {list}",
                    account.0.username
                );
            }
        }

        let activity = "/api/v1/activity?per_page=200";
        world.named.insert("viewer", server_only.clone());
        let (_, body) = get(&world, &server_only, activity).await;
        assert!(body["total"].as_u64() > Some(0), "{body}");
        for row in body["items"].as_array().unwrap() {
            assert_eq!(row["server_id"], json!(own_server), "{row}");
            assert!(row["server_name"].is_string(), "{row}");
            assert_eq!(row["host_name"], Value::Null, "{row}");
        }
        world.named.insert("viewer", global.clone());
        let (_, body) = get(&world, &global, activity).await;
        let text = body.to_string();
        assert!(!text.contains(&private_id), "{text}");
        assert!(!text.contains("hidden from global viewers"), "{text}");

        world.named.insert("viewer", world.admin.clone());
        let admin = world.admin.clone();
        for path in [
            "/api/v1/servers?filter[state]=running,lost",
            "/api/v1/servers?filter[state]=running,",
            "/api/v1/activity?filter[state]=open,failed",
            "/api/v1/activity?filter[state]=failed,failed,failed,failed,failed,failed,failed,failed,failed",
            "/api/v1/activity?filter[since]=24",
            "/api/v1/activity?filter[since]=0h",
            "/api/v1/activity?filter[since]=8761h",
            "/api/v1/activity?filter[lookups]=no",
        ] {
            let (status, body) = get(&world, &admin, path).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {body}");
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn activities_of_a_removed_private_server_stay_hidden() {
    with_each_backend(|db, _| async move {
        let mut world = seeded(db.clone()).await;
        let (host, owner) = (world.entities.host_other.clone(), world.owner.0.id.clone());
        let mut activities = Vec::new();
        for private in [true, false] {
            let mut row = server_row(&gw_db::new_id(), &host, &owner, "running");
            row.is_private = private;
            let id = row.id.clone();
            insert_server(&db, row).await;
            activities.push(insert_command(&db, &host, &id, "failed", timestamp(now())).await);
        }
        let [hidden, shown] = <[CommandRow; 2]>::try_from(activities).unwrap();
        let viewer = world
            .add_user(
                "w-global",
                &[USER_ROLE_ID],
                &[Verb::ServerView, Verb::JobsManage],
            )
            .await;
        let accounts = [viewer, world.admin.clone()];

        let live = Live::start(world.app.state.clone()).await;
        let topic = |row: &CommandRow| format!("server:{}", row.server_id.as_ref().unwrap());
        let mut sockets = Vec::new();
        for account in &accounts {
            world.named.insert("viewer", account.clone());
            let cookie = world.session_for(Who::Named("viewer")).await.unwrap();
            let mut socket = live.connect(&cookie).await;
            for topic in ["jobs".to_owned(), topic(&shown)] {
                socket.subscribe(&topic).await;
                let answer = socket.expect_message().await;
                assert!(
                    matches!(answer, ServerMessage::Subscribed { .. }),
                    "{answer:?}"
                );
            }
            sockets.push(socket);
        }

        for removed in [false, true] {
            if removed {
                for row in [&hidden, &shown] {
                    let servers = SqlGameServerRepo::new(db.clone());
                    let id = row.server_id.clone().unwrap();
                    db.tx(move |tx| Box::pin(async move { servers.delete_in(tx, &id).await }))
                        .await
                        .unwrap();
                }
            }
            for (who, all) in [("viewer", false), ("admin", true)] {
                let account = accounts[usize::from(all)].clone();
                world.named.insert("viewer", account.clone());
                let (_, list) = get(&world, &account, "/api/v1/activity?per_page=200").await;
                let (text, state) = (list.to_string(), format!("{who}, removed {removed}"));
                assert!(text.contains(&shown.id), "{state}: {text}");
                assert_eq!(text.contains(&hidden.id), all, "{state}: {text}");
                let (_, summary) = get(&world, &account, PATH).await;
                let failed =
                    "/api/v1/activity?filter[state]=failed&filter[since]=24h&filter[lookups]=false";
                let (_, list) = get(&world, &account, failed).await;
                assert_eq!(summary["failed_activities_24h"], list["total"], "{state}");
                // Whoever can open the private server can open what it does, until it is gone.
                for (row, found) in [(&shown, true), (&hidden, all || !removed)] {
                    let path = format!("/api/v1/activity/{}", row.id);
                    let (status, body) = get(&world, &account, &path).await;
                    let expected = if found {
                        StatusCode::OK
                    } else {
                        StatusCode::NOT_FOUND
                    };
                    assert_eq!(status, expected, "{state}: {body}");
                }
            }

            let bus = &live.state.events;
            bus.publish(&Topic::jobs(), event_of(&hidden)).unwrap();
            bus.publish(&Topic::jobs(), event_of(&shown)).unwrap();
            for (socket, all) in sockets.iter_mut().zip([false, true]) {
                let expected = if all {
                    vec![&hidden, &shown]
                } else {
                    vec![&shown]
                };
                for row in expected {
                    match socket.expect_message().await {
                        ServerMessage::Event { payload, .. } => {
                            assert_eq!(payload, event_of(row), "all {all}, removed {removed}");
                        }
                        other => panic!("{other:?}"),
                    }
                }
            }
        }

        // The topic of a server that is gone, for somebody who may view every server.
        let bus = &live.state.events;
        for (socket, all) in sockets.iter_mut().zip([false, true]) {
            socket.subscribe(&topic(&hidden)).await;
            let _ = socket.expect_message().await;
            bus.publish(
                &Topic::server(hidden.server_id.as_ref().unwrap()),
                event_of(&hidden),
            )
            .unwrap();
            if all {
                let answer = socket.expect_message().await;
                assert!(matches!(answer, ServerMessage::Event { .. }), "{answer:?}");
            } else {
                socket
                    .expect_silence(std::time::Duration::from_millis(300))
                    .await;
            }
        }
        live.stop().await;
    })
    .await;
}
