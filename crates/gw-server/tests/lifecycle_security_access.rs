//! Cross-feature access rules of the server life cycle: another user reaches nothing of a
//! server (console, RCON, files, backups) and nothing reaches the host on their behalf;
//! revoking a grant ends the console subscription and voids the transfer tokens; deleting a
//! server voids its tokens; the password API never returns a value.
//!
//! Per-route allow, deny and 404 rows live with each feature (`servers_console.rs`,
//! `servers_files.rs`, `backups_api.rs`, `steam_accounts_api.rs`); the backup restore and
//! orphan rules and the Steam account ownership rules are pinned there.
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
#[path = "support/ws.rs"]
mod ws_support;

use std::sync::Arc;
use std::time::Duration;

use auth_support::Call;
use authz::{Who, World};
use axum::http::{Method, StatusCode};
use gw_db::Db;
use gw_db::repo::backups::{BackupRepo, BackupRow, SqlBackupRepo};
use gw_db::repo::game_servers::{GameServerRepo, GameServerRow, SqlGameServerRepo};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::profiles::{ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_db::repo::roles::USER_ROLE_ID;
use gw_protocol::browser::{ServerMessage, UnsubscribeReason};
use gw_protocol::command::CommandKind;
use gw_protocol::event::Outcome;
use gw_server::events::Topic;
use gw_server::rbac::scope::{Scope, ScopeKind};
use gw_server::servers::files::Direction;
use harness::with_each_backend;
use serde_json::{Value, json};
use uuid::Uuid;
use woven_session::{FakeWoven, Identity, hello, serve, stop};
use woven_support::rig;
use ws_support::{Incoming, Live, PATIENCE};

const GAME: &str = "00000000-0000-7000-8000-0000000000ac";
const OLD: &str = "2020-01-01T00:00:00.000Z";
const SHA: &str = "0000000000000000000000000000000000000000000000000000000000000000";

fn game_row() -> GameRow {
    GameRow {
        id: GAME.to_owned(),
        name: "Access Game".into(),
        slug: "access-game".into(),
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

async fn insert_backup(db: &Db, server: &str, host: &str, owner: &str) -> String {
    let id = gw_db::new_id();
    let row = BackupRow {
        id: id.clone(),
        server_id: Some(server.to_owned()),
        source_server_id: server.to_owned(),
        owner_id: Some(owner.to_owned()),
        server_name_snapshot: "snapshot".into(),
        host_id: host.to_owned(),
        game_id: GAME.to_owned(),
        kind: "manual".into(),
        status: "ready".into(),
        size: 10,
        sha256: SHA.into(),
        path_on_woven: format!("{server}/{id}.tar.zst"),
        include_json: "[]".into(),
        files: 1,
        skipped_json: "[]".into(),
        skipped_total: 0,
        note: String::new(),
        error: None,
        command_id: None,
        created_at: "2021-01-01T00:01:00.000Z".into(),
        updated_at: OLD.into(),
    };
    let repo = SqlBackupRepo::new(db.clone());
    db.tx(move |tx| Box::pin(async move { repo.insert_in(tx, &row).await }))
        .await
        .unwrap();
    id
}

/// A rigged world with the game, the servers feature started, and the world's own and other
/// servers stored.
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
        insert_server(&db, server_row(&id, &host, &owner, "running")).await;
    }
    world.app.state = gw_server::servers::start(world.app.state.clone()).unwrap();
    world
}

async fn api(
    world: &World,
    who: Who,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut call = Call::new(method, path).ip(86);
    if let Some(cookie) = world.session_for(who).await {
        call = call.cookie(&cookie);
    }
    if let Some(body) = body {
        call = call.json(body);
    }
    let reply = world.app.send(call.build()).await;
    (reply.status, reply.body)
}

async fn next(woven: &mut FakeWoven) -> gw_protocol::command::Command {
    loop {
        let command = woven.command().await;
        woven.ack(command.command_id).await;
        if matches!(command.kind, CommandKind::DesiredStateSync { .. }) {
            woven.result(command.command_id, Outcome::Succeeded).await;
            continue;
        }
        return command;
    }
}

/// Every request a stranger can make against `id`, with a body where the route takes one.
fn routes(id: &str, backup: &str, other_server: &str) -> Vec<(Method, String, Option<Value>)> {
    vec![
        (Method::GET, format!("/api/v1/servers/{id}"), None),
        (Method::GET, format!("/api/v1/servers/{id}/console"), None),
        (
            Method::POST,
            format!("/api/v1/servers/{id}/console"),
            Some(json!({ "line": "say hi" })),
        ),
        (
            Method::POST,
            format!("/api/v1/servers/{id}/rcon"),
            Some(json!({ "command": "list" })),
        ),
        (
            Method::GET,
            format!("/api/v1/servers/{id}/files?path=world"),
            None,
        ),
        (
            Method::POST,
            format!("/api/v1/servers/{id}/files/transfers"),
            Some(json!({ "path": "a.txt", "direction": "download" })),
        ),
        (
            Method::PUT,
            format!("/api/v1/servers/{id}/secrets/rcon_password"),
            Some(json!({ "value": "x" })),
        ),
        (Method::GET, format!("/api/v1/backups/{backup}"), None),
        (
            Method::GET,
            format!("/api/v1/backups/{backup}/download"),
            None,
        ),
        (
            Method::POST,
            format!("/api/v1/backups/{backup}/restore"),
            Some(json!({ "target_server_id": other_server })),
        ),
        (Method::DELETE, format!("/api/v1/backups/{backup}"), None),
    ]
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stranger_reaches_nothing_of_another_users_server_and_nothing_reaches_its_host() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let world = setup(db.clone()).await;
            let (port, handle) = serve(&world).await;
            let identity = Identity::enroll(&world, 44).await;
            let mut woven = FakeWoven::connect(port, &identity, hello("0.1.0")).await;
            let live = Live::start(world.app.state.clone()).await;

            // A's running server and backup are on the host the fake is connected as; a
            // request that slipped through would become a command for it.
            let id = Uuid::new_v4().to_string();
            let owner = world.owner.0.id.clone();
            insert_server(&db, server_row(&id, &identity.host_id, &owner, "running")).await;
            authz::set_owner(&db, &Scope::new(ScopeKind::Server, id.clone()), &owner).await;
            let backup = insert_backup(&db, &id, &identity.host_id, &owner).await;
            let others_server = world.entities.server_other.clone();
            let others_backup = insert_backup(
                &db,
                &others_server,
                &world.entities.host_other,
                &world.other_owner.0.id,
            )
            .await;

            for stranger in [Who::Unrelated, Who::Granted(gw_server::rbac::Level::Admin)] {
                // The Admin-level grant is on another server; it must not reach this one.
                for (method, path, body) in routes(&id, &backup, &world.entities.server_own) {
                    let (status, reply) = api(&world, stranger, method.clone(), &path, body).await;
                    assert_eq!(
                        status,
                        StatusCode::NOT_FOUND,
                        "{stranger:?} {method} {path}: {reply}"
                    );
                }
            }
            // The owner of one server is a stranger to another user's server.
            for (method, path, body) in
                routes(&others_server, &others_backup, &world.entities.server_own)
            {
                let (status, reply) = api(&world, Who::Owner, method.clone(), &path, body).await;
                assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}: {reply}");
            }

            // Their sockets get nothing either: a refusal for the console, its steps and the
            // server topic.
            for who in [Who::Unrelated, Who::Owner] {
                let cookie = world.session_for(who).await.unwrap();
                let mut client = live.connect(&cookie).await;
                let topics = [
                    Topic::console(&others_server).key().to_owned(),
                    format!("console:{others_server}:2"),
                ];
                for topic in topics {
                    client.subscribe(&topic).await;
                    match client.next_within(PATIENCE).await {
                        Incoming::Message(ServerMessage::Error { topic: Some(t), .. }) => {
                            assert_eq!(t, topic);
                        }
                        other => panic!("{who:?} subscribing to {topic}: {other:?}"),
                    }
                }
                client.close().await;
            }
            let cookie = world.session_for(Who::Unrelated).await.unwrap();
            let mut client = live.connect(&cookie).await;
            client.subscribe(Topic::console(&id).key()).await;
            assert!(matches!(
                client.next_within(PATIENCE).await,
                Incoming::Message(ServerMessage::Error { .. })
            ));
            client.close().await;

            // The owner's own line is the first and only command the host sees: nothing a
            // stranger sent was queued ahead of it.
            let (status, body) = api(
                &world,
                Who::Owner,
                Method::POST,
                &format!("/api/v1/servers/{id}/console"),
                Some(json!({ "line": "say from the owner" })),
            )
            .await;
            assert_eq!(status, StatusCode::ACCEPTED, "{body}");
            let command = next(&mut woven).await;
            match &command.kind {
                CommandKind::ConsoleInput { line, .. } => {
                    assert_eq!(line.expose(), "say from the owner");
                }
                other => panic!("a stranger's request reached the host: {other:?}"),
            }

            live.stop().await;
            stop(&world, handle).await;
        })
    })
    .await;
}

fn grant_body(user: &str, server: &str) -> Value {
    json!({
        "principal_type": "user", "principal_id": user,
        "permission": "level:edit", "scope_type": "server", "scope_id": server,
    })
}

async fn until_tokens(world: &World, wanted: usize) {
    let transfers = Arc::clone(&world.app.state.servers.as_ref().unwrap().files);
    let end = tokio::time::Instant::now() + PATIENCE;
    while transfers.token_count() != wanted {
        assert!(
            tokio::time::Instant::now() < end,
            "{} transfer tokens, wanted {wanted}",
            transfers.token_count()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn revoking_a_grant_ends_the_console_subscription_and_voids_the_transfer_tokens() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let mut world = setup(db).await;
            let live = Live::start(world.app.state.clone()).await;
            let (sharee, _) = world.add_user("w-sharee", &[USER_ROLE_ID], &[]).await;
            let server = world.entities.server_own.clone();
            let transfers = Arc::clone(&world.app.state.servers.as_ref().unwrap().files);

            let (status, reply) = api(
                &world,
                Who::Admin,
                Method::POST,
                "/api/v1/grants",
                Some(grant_body(&sharee.id, &server)),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED, "{reply}");
            let grant = reply["id"].as_str().unwrap().to_owned();

            let cookie = world.session_for(Who::Named("w-sharee")).await.unwrap();
            let mut client = live.connect(&cookie).await;
            let topic = Topic::console(&server).key().to_owned();
            client.subscribe(&topic).await;
            assert!(matches!(
                client.next_within(PATIENCE).await,
                Incoming::Message(ServerMessage::Subscribed { .. })
            ));

            let token_path = format!("/api/v1/servers/{server}/files/transfers");
            let body = json!({ "path": "a.txt", "direction": "download" });
            let tokens = |who| api(&world, who, Method::POST, &token_path, Some(body.clone()));
            let (status, theirs) = tokens(Who::Named("w-sharee")).await;
            assert_eq!(status, StatusCode::CREATED, "{theirs}");
            let theirs = theirs["token"].as_str().unwrap().to_owned();
            let (status, kept) = tokens(Who::Admin).await;
            assert_eq!(status, StatusCode::CREATED, "{kept}");
            let kept = kept["token"].as_str().unwrap().to_owned();
            until_tokens(&world, 2).await;

            let (status, _) = api(
                &world,
                Who::Admin,
                Method::DELETE,
                &format!("/api/v1/grants/{grant}"),
                None,
            )
            .await;
            assert_eq!(status, StatusCode::NO_CONTENT);

            // The subscription ends with a forbidden notice, without any event to trigger it.
            let end = tokio::time::Instant::now() + PATIENCE;
            loop {
                assert!(
                    tokio::time::Instant::now() < end,
                    "the subscription stayed open"
                );
                match client.next_within(Duration::from_millis(250)).await {
                    Incoming::Message(ServerMessage::Unsubscribed {
                        topic: t,
                        reason: UnsubscribeReason::Forbidden,
                    }) => {
                        assert_eq!(t, topic);
                        break;
                    }
                    Incoming::Closed(code) => panic!("closed instead: {code:?}"),
                    _ => {}
                }
            }

            // Only the revoked account's token went; the Admin's still works.
            until_tokens(&world, 1).await;
            let redeem = |token: &str, account: &str| {
                transfers.redeem(token, account, &server, "a.txt", Direction::Download)
            };
            assert!(redeem(&theirs, &sharee.id).is_err());
            assert!(redeem(&kept, &world.admin.0.id).is_ok());

            // And the account no longer reaches the server at all.
            let (status, _) = api(
                &world,
                Who::Named("w-sharee"),
                Method::GET,
                &format!("/api/v1/servers/{server}/console"),
                None,
            )
            .await;
            assert_eq!(status, StatusCode::NOT_FOUND);
            client.close().await;
            live.stop().await;
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_server_voids_its_transfer_tokens() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let world = setup(db).await;
            let (own, other) = (
                world.entities.server_own.clone(),
                world.entities.server_other.clone(),
            );
            let transfers = Arc::clone(&world.app.state.servers.as_ref().unwrap().files);
            let mut issued = Vec::new();
            for server in [&own, &other] {
                let (status, reply) = api(
                    &world,
                    Who::Admin,
                    Method::POST,
                    &format!("/api/v1/servers/{server}/files/transfers"),
                    Some(json!({ "path": "a.txt", "direction": "upload" })),
                )
                .await;
                assert_eq!(status, StatusCode::CREATED, "{reply}");
                issued.push(reply["token"].as_str().unwrap().to_owned());
            }
            until_tokens(&world, 2).await;

            // The host is disabled, so the removal needs no answer from it.
            let (status, reply) = api(
                &world,
                Who::Admin,
                Method::POST,
                &format!("/api/v1/hosts/{}/disable", world.entities.host_own),
                None,
            )
            .await;
            assert!(status.is_success(), "{status} {reply}");
            let (status, reply) = api(
                &world,
                Who::Admin,
                Method::DELETE,
                &format!("/api/v1/servers/{own}"),
                None,
            )
            .await;
            assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");

            // Only the deleted server's tokens are voided; other servers keep theirs.
            until_tokens(&world, 1).await;
            let admin = world.admin.0.id.clone();
            assert!(
                transfers
                    .redeem(&issued[0], &admin, &own, "a.txt", Direction::Upload)
                    .is_err()
            );
            assert!(
                transfers
                    .redeem(&issued[1], &admin, &other, "a.txt", Direction::Upload)
                    .is_ok()
            );
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_password_api_is_write_only() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let world = setup(db).await;
            let id = world.entities.server_own.clone();
            let canary = format!("pw-{}", Uuid::new_v4().simple());
            let path = format!("/api/v1/servers/{id}");
            let mut seen = Vec::new();

            for kind in ["password", "admin_password", "rcon_password"] {
                let (status, reply) = api(
                    &world,
                    Who::Owner,
                    Method::PUT,
                    &format!("{path}/secrets/{kind}"),
                    Some(json!({ "value": canary })),
                )
                .await;
                assert_eq!(status, StatusCode::NO_CONTENT, "{kind}: {reply}");
                seen.push(reply.to_string());
            }
            // No route reads one back.
            for kind in ["password", "admin_password", "rcon_password"] {
                let (status, reply) = api(
                    &world,
                    Who::Admin,
                    Method::GET,
                    &format!("{path}/secrets/{kind}"),
                    None,
                )
                .await;
                assert!(
                    matches!(
                        status,
                        StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
                    ),
                    "{kind}: {status}"
                );
                seen.push(reply.to_string());
            }
            for who in [Who::Owner, Who::Admin] {
                for read in [
                    path.clone(),
                    "/api/v1/servers".to_owned(),
                    format!("{path}/effective-config"),
                    "/api/v1/activity".to_owned(),
                ] {
                    let (_, reply) = api(&world, who, Method::GET, &read, None).await;
                    seen.push(reply.to_string());
                }
            }
            for text in &seen {
                assert!(
                    !text.contains(&canary),
                    "a response returned the password: {text}"
                );
            }
            let audit = format!("{:?}", world.app.audit.events());
            assert!(
                !audit.contains(&canary),
                "the audit trail holds the password"
            );
            assert!(
                world
                    .app
                    .audit
                    .actions()
                    .iter()
                    .any(|a| a.contains("secret") || a.contains("password")),
                "setting a password is audited: {:?}",
                world.app.audit.actions()
            );
        })
    })
    .await;
}
