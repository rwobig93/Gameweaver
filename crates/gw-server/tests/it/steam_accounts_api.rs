//! Steam accounts: owner-only CRUD with write-only passwords and step-up, the account a
//! server installs with, the dispatch check after an ownership change, the Steam source
//! Woven fetches, and who may relay Steam Guard codes.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness, woven_support};

use std::sync::Arc;

use auth_support::{Call, Reply, TestApp};
use authz::Relation::{Other, Own, Unknown};
use authz::{Ctx, Who, World, authz_cases, case};
use axum::http::{Method, StatusCode};
use gw_db::Db;
use gw_db::repo::commands::{CommandRepo, CommandRow};
use gw_db::repo::game_servers::{GameServerRepo, GameServerRow, SqlGameServerRepo};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::profiles::{ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_db::repo::roles::USER_ROLE_ID;
use gw_protocol::command::CommandKind;
use gw_protocol::steam::SteamLogin;
use gw_server::auth::{now, timestamp};
use gw_server::servers::ServerService;
use gw_server::servers::steam_accounts::{AccountOwner, OwnershipCheck, resolve_source};
use gw_server::woven::commands::{
    CommandActor, CommandService, NewCommand, PreDispatchAuthorize, SteamAccountOwner,
};
use harness::with_each_backend;
use serde_json::{Value, json};
use totp_rs::{Algorithm, Builder, Secret};
use uuid::Uuid;
use woven_support::rig;

const ACCOUNTS: &str = "/api/v1/steam-accounts";
const SELECTION: &str = "/api/v1/servers/{server}/steam-account";
const GAME: &str = "00000000-0000-7000-8000-0000000000cc";
const OLD: &str = "2020-01-01T00:00:00.000Z";
const APP: i64 = 740;

fn game_row() -> GameRow {
    GameRow {
        id: GAME.to_owned(),
        name: "Steam Game".into(),
        slug: "steam-game".into(),
        description: String::new(),
        source_kind: "steam".into(),
        steam_app_id: Some(730),
        steam_server_app_id: Some(APP),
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

fn server_row(id: &str, host: &str, owner: &str, override_profile: &str) -> GameServerRow {
    GameServerRow {
        id: id.to_owned(),
        name: format!("server {}", &id[..8]),
        owner_id: Some(owner.to_owned()),
        host_id: host.to_owned(),
        game_id: GAME.to_owned(),
        override_profile_id: override_profile.to_owned(),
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
    }
}

async fn setup(db: Db) -> World {
    let (mut world, _) = rig(db.clone()).await;
    let (games, profiles) = (
        SqlGameRepo::new(db.clone()),
        SqlProfileRepo::new(db.clone()),
    );
    let default = profile_row(
        &gw_db::new_id(),
        "default",
        &json!({
            "schema_version": 1,
            "launch": [{ "key": "server", "executable": "bin/server", "args": [] }]
        }),
    );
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
        let row = server_row(&id, &host, &owner, &gw_db::new_id());
        let (profiles, servers) = (
            SqlProfileRepo::new(db.clone()),
            SqlGameServerRepo::new(db.clone()),
        );
        let profile = profile_row(
            &row.override_profile_id,
            "server",
            &json!({ "schema_version": 1 }),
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

fn service(world: &World) -> Arc<ServerService> {
    Arc::clone(world.app.state.servers.as_ref().unwrap())
}

fn commands(world: &World) -> Arc<CommandService> {
    Arc::clone(world.app.state.woven.as_ref().unwrap().commands())
}

async fn send(world: &World, who: Who, method: Method, path: &str, body: Option<Value>) -> Reply {
    let mut call = Call::new(method, path).ip(83);
    if let Some(cookie) = world.session_for(who).await {
        call = call.cookie(&cookie);
    }
    if let Some(body) = body {
        call = call.json(body);
    }
    world.app.send(call.build()).await
}

fn new_account(label: &str) -> Value {
    json!({
        "label": label,
        "username": "steamuser",
        "password": Uuid::new_v4().simple().to_string(),
        "guard_mode": "mobile",
    })
}

async fn create_account(world: &World, who: Who, label: &str) -> String {
    let reply = send(world, who, Method::POST, ACCOUNTS, Some(new_account(label))).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{:?}", reply.body);
    reply.body["id"].as_str().unwrap().to_owned()
}

fn selection_path(server: &str) -> String {
    format!("/api/v1/servers/{server}/steam-account")
}

async fn exec(db: &Db, sql_sqlite: &'static str, sql_pg: &'static str, a: &str) {
    match db {
        Db::Sqlite(p) => {
            let query = sqlx::query(sql_sqlite);
            let query = if a.is_empty() { query } else { query.bind(a) };
            query.execute(&p.writer).await.unwrap();
        }
        Db::Postgres(p) => {
            let query = sqlx::query(sql_pg);
            let query = if a.is_empty() { query } else { query.bind(a) };
            query.execute(&p.pool).await.unwrap();
        }
    }
}

async fn install(world: &World, server: &str, actor: CommandActor) -> CommandRow {
    let row = commands(world)
        .enqueue(NewCommand::new(
            world.entities.host_own.clone(),
            CommandKind::ServerInstall {
                server_id: Uuid::parse_str(server).unwrap(),
                game_id: GAME.into(),
                branch: None,
                manual: None,
            },
            actor,
        ))
        .await
        .unwrap();
    exec(
        world.db(),
        "UPDATE commands SET state = 'running' WHERE id = ?",
        "UPDATE commands SET state = 'running' WHERE id = $1",
        &row.id,
    )
    .await;
    commands(world).repo().get(&row.id).await.unwrap().unwrap()
}

fn null_selection(_: &Ctx) -> Value {
    json!({ "steam_account_id": null })
}

#[tokio::test(flavor = "multi_thread")]
async fn every_route_has_allow_deny_and_not_found_rows() {
    with_each_backend(|db, _| async move {
        let world = setup(db).await;
        let (ok, created, none) = (StatusCode::OK, StatusCode::CREATED, StatusCode::NO_CONTENT);
        let (unauth, forbidden, hidden) = (
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
            StatusCode::NOT_FOUND,
        );
        let mut cases = Vec::new();
        for (who, expect) in [(Who::Owner, ok), (Who::Admin, ok), (Who::Anonymous, unauth)] {
            cases.push(case(Method::GET, ACCOUNTS, who, Own, expect));
        }
        for (who, expect) in [
            (Who::Owner, created),
            (Who::Anonymous, unauth),
            (Who::Disabled, unauth),
        ] {
            cases.push(
                case(Method::POST, ACCOUNTS, who, Own, expect).with_body(|ctx| {
                    json!({
                        "label": format!("a-{}", ctx.unique),
                        "username": "steamuser",
                        "password": ctx.unique.clone(),
                    })
                }),
            );
        }
        for (method, who, rel, expect) in [
            (Method::GET, Who::Owner, Own, ok),
            (
                Method::GET,
                Who::Granted(gw_server::rbac::Level::View),
                Own,
                ok,
            ),
            (Method::GET, Who::Unrelated, Own, hidden),
            (Method::GET, Who::Admin, Unknown, hidden),
            (Method::GET, Who::Anonymous, Own, unauth),
            (Method::PUT, Who::Owner, Own, ok),
            (
                Method::PUT,
                Who::Granted(gw_server::rbac::Level::Edit),
                Own,
                ok,
            ),
            (
                Method::PUT,
                Who::Granted(gw_server::rbac::Level::View),
                Own,
                forbidden,
            ),
            (Method::PUT, Who::Owner, Other, hidden),
            (Method::PUT, Who::Unrelated, Own, hidden),
            (Method::PUT, Who::Admin, Unknown, hidden),
            (Method::PUT, Who::Anonymous, Own, unauth),
        ] {
            let row = case(method.clone(), SELECTION, who, rel, expect);
            cases.push(if method == Method::PUT {
                row.with_body(null_selection)
            } else {
                row
            });
        }
        authz_cases(&world, &cases).await;

        // One account: only its owner reads and changes it; an Admin reads and deletes.
        let id = create_account(&world, Who::Owner, "main").await;
        let one = format!("{ACCOUNTS}/{id}");
        let patch = json!({ "label": "renamed" });
        for (method, who, body, expect) in [
            (Method::GET, Who::Owner, None, ok),
            (Method::GET, Who::Admin, None, ok),
            (Method::GET, Who::Unrelated, None, hidden),
            (Method::GET, Who::Anonymous, None, unauth),
            (Method::PATCH, Who::Unrelated, Some(patch.clone()), hidden),
            (Method::PATCH, Who::Admin, Some(patch.clone()), forbidden),
            (Method::PATCH, Who::Owner, Some(patch.clone()), ok),
            (Method::DELETE, Who::Unrelated, None, hidden),
            (Method::DELETE, Who::Anonymous, None, unauth),
        ] {
            let reply = send(&world, who, method.clone(), &one, body).await;
            assert_eq!(
                reply.status, expect,
                "{method} as {who:?}: {:?}",
                reply.body
            );
        }
        let missing = format!("{ACCOUNTS}/{}", gw_db::new_id());
        for method in [Method::GET, Method::PATCH, Method::DELETE] {
            let body = (method == Method::PATCH).then(|| patch.clone());
            let reply = send(&world, Who::Owner, method.clone(), &missing, body).await;
            assert_eq!(reply.status, hidden, "{method} unknown");
        }
        // Passwords never come back, in one account or in lists.
        let listed = send(&world, Who::Owner, Method::GET, ACCOUNTS, None).await;
        let text = listed.body.to_string();
        assert!(!text.contains("password"), "{text}");
        assert_eq!(listed.body.as_array().unwrap().len(), 2);
        let others = send(&world, Who::Unrelated, Method::GET, ACCOUNTS, None).await;
        assert_eq!(others.body.as_array().unwrap().len(), 0);
        assert_eq!(
            send(&world, Who::Admin, Method::DELETE, &one, None)
                .await
                .status,
            none
        );
        world.app.state.shutdown.cancel();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_values_are_refused() {
    with_each_backend(|db, _| async move {
        let world = setup(db).await;
        for body in [
            json!({ "label": "", "username": "steamuser", "password": "x1" }),
            json!({ "label": "a", "username": "anonymous", "password": "x1" }),
            json!({ "label": "a", "username": "bad name", "password": "x1" }),
            json!({ "label": "a", "username": "steamuser", "password": "with\"quote" }),
            json!({ "label": "a", "username": "steamuser", "password": "" }),
            json!({ "label": "a", "username": "steamuser", "password": "x1", "guard_mode": "sms" }),
            json!({ "label": "a", "username": "steamuser", "password": "x1", "owner_id": "x" }),
        ] {
            let reply = send(
                &world,
                Who::Owner,
                Method::POST,
                ACCOUNTS,
                Some(body.clone()),
            )
            .await;
            assert!(
                reply.status == StatusCode::BAD_REQUEST
                    || reply.status == StatusCode::UNPROCESSABLE_ENTITY,
                "{body}: {:?}",
                reply.status
            );
        }
        world.app.state.shutdown.cancel();
    })
    .await;
}

fn totp(secret: &str) -> String {
    Builder::new()
        .with_algorithm(Algorithm::SHA1)
        .with_secret(Secret::try_from_base32(secret).unwrap())
        .build()
        .unwrap()
        .generate(u64::try_from(now().unix_timestamp()).unwrap())
        .to_string()
}

async fn enroll(app: &TestApp, cookie: &str, password: &str) {
    let begun = app
        .send(
            Call::post("/api/v1/me/mfa/totp/begin")
                .cookie(cookie)
                .json(json!({ "password": password }))
                .build(),
        )
        .await;
    assert_eq!(begun.status, StatusCode::OK, "{begun:?}");
    let secret = begun.body["secret"].as_str().unwrap().to_owned();
    let confirmed = app
        .send(
            Call::post("/api/v1/me/mfa/totp/confirm")
                .cookie(cookie)
                .json(json!({ "code": totp(&secret) }))
                .build(),
        )
        .await;
    assert_eq!(confirmed.status, StatusCode::OK, "{confirmed:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn storing_or_changing_credentials_needs_a_fresh_second_factor() {
    with_each_backend(|db, _| async move {
        let world = setup(db.clone()).await;
        let (alice, password) = world.app.user_with_roles("alice", &[USER_ROLE_ID]).await;
        let (_, cookie) = world.app.login("alice", &password, 71).await;
        let cookie = cookie.unwrap();
        enroll(&world.app, &cookie, &password).await;
        let create = |cookie: String| {
            let app = &world.app;
            async move {
                app.send(
                    Call::post(ACCOUNTS)
                        .cookie(&cookie)
                        .json(new_account("a"))
                        .build(),
                )
                .await
            }
        };
        let fresh = create(cookie.clone()).await;
        assert_eq!(fresh.status, StatusCode::CREATED, "{:?}", fresh.body);
        let id = fresh.body["id"].as_str().unwrap().to_owned();

        let stale = timestamp(now() - time::Duration::minutes(11));
        match &db {
            Db::Sqlite(p) => {
                sqlx::query("UPDATE sessions SET mfa_verified_at = ? WHERE user_id = ?")
                    .bind(&stale)
                    .bind(&alice.id)
                    .execute(&p.writer)
                    .await
                    .unwrap();
            }
            Db::Postgres(p) => {
                sqlx::query("UPDATE sessions SET mfa_verified_at = $1 WHERE user_id = $2")
                    .bind(&stale)
                    .bind(&alice.id)
                    .execute(&p.pool)
                    .await
                    .unwrap();
            }
        }
        let refused = create(cookie.clone()).await;
        assert_eq!(refused.status, StatusCode::FORBIDDEN);
        assert_eq!(refused.body["code"], "mfa_stepup_required");
        let changed = world
            .app
            .send(
                Call::new(Method::PATCH, &format!("{ACCOUNTS}/{id}"))
                    .cookie(&cookie)
                    .json(json!({ "password": "another-value" }))
                    .build(),
            )
            .await;
        assert_eq!(changed.status, StatusCode::FORBIDDEN);
        assert_eq!(changed.body["code"], "mfa_stepup_required");
        world.app.state.shutdown.cancel();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_installs_only_with_an_account_of_its_owner() {
    with_each_backend(|db, _| async move {
        let world = setup(db.clone()).await;
        let mine = create_account(&world, Who::Owner, "mine").await;
        let theirs = create_account(&world, Who::Unrelated, "theirs").await;
        let own = world.entities.server_own.clone();

        let refused = send(
            &world,
            Who::Admin,
            Method::PUT,
            &selection_path(&own),
            Some(json!({ "steam_account_id": theirs })),
        )
        .await;
        assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(refused.body["code"], "steam_account_forbidden");
        let accepted = send(
            &world,
            Who::Owner,
            Method::PUT,
            &selection_path(&own),
            Some(json!({ "steam_account_id": mine })),
        )
        .await;
        assert_eq!(accepted.status, StatusCode::OK, "{:?}", accepted.body);
        let shown = send(&world, Who::Owner, Method::GET, &selection_path(&own), None).await;
        assert_eq!(shown.body["steam_account_id"], json!(mine));

        // Woven fetches the source of the running install: the owner's account, its password
        // opened only now, the server app id and the resolved definition.
        let command = install(&world, &own, CommandActor::System("test")).await;
        let id = Uuid::parse_str(&command.id).unwrap();
        let source = resolve_source(&service(&world), &world.entities.host_own, id)
            .await
            .unwrap();
        assert_eq!(source.app_id, u32::try_from(APP).unwrap());
        let SteamLogin::Account { account_id, username, password, .. } = &source.login else {
            panic!("expected an account login");
        };
        assert_eq!(account_id.to_string(), mine);
        assert_eq!(username, "steamuser");
        assert_eq!(password.expose().len(), 32);
        assert!(source.definition.is_some());
        // Another host, or a finished command, gets nothing.
        assert_eq!(
            resolve_source(&service(&world), &world.entities.host_other, id)
                .await
                .unwrap_err()
                .status(),
            StatusCode::FORBIDDEN
        );

        // The server changes hands: dispatch and the source refuse the account without
        // opening its password, which is made unreadable to prove it.
        exec(
            &db,
            "UPDATE secrets SET ciphertext = X'00' WHERE id IN (SELECT password_secret_id FROM steam_accounts)",
            "UPDATE secrets SET ciphertext = '\\x00' WHERE id IN (SELECT password_secret_id FROM steam_accounts)",
            "",
        )
        .await;
        exec(
            &db,
            "UPDATE game_servers SET owner_id = (SELECT id FROM users WHERE username = 'w-unrelated') WHERE id = ?",
            "UPDATE game_servers SET owner_id = (SELECT id FROM users WHERE username = 'w-unrelated') WHERE id = $1",
            &own,
        )
        .await;
        let refusal = OwnershipCheck::new(service(&world))
            .authorize(&command)
            .await
            .unwrap_err();
        assert_eq!(refusal.code, "steam_account_forbidden");
        let error = resolve_source(&service(&world), &world.entities.host_own, id)
            .await
            .unwrap_err();
        assert_eq!(error.status(), StatusCode::FORBIDDEN);
        assert_eq!(error.code(), "steam_account_forbidden");

        // A server without a selection installs anonymously and passes the check.
        let other = install(&world, &world.entities.server_other.clone(), CommandActor::System("test")).await;
        assert!(OwnershipCheck::new(service(&world)).authorize(&other).await.is_ok());
        world.app.state.shutdown.cancel();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_install_names_the_steam_branch_and_later_the_way_back() {
    with_each_backend(|db, _| async move {
        let world = setup(db.clone()).await;
        let own = world.entities.server_own.clone();
        let branch = async |text: &str, with: &str| {
            let sql = |bind: &str, game: &str| {
                format!(
                    "UPDATE profiles SET definition_json = replace(definition_json, '{text}', '{with}') \
                     WHERE {bind} <> '' AND id = (SELECT default_profile_id FROM games WHERE id = {game})"
                )
            };
            woven_support::exec(&db, &sql("?1", "?2"), &sql("$1", "$2"), "x", GAME).await;
            let command = install(&world, &own, CommandActor::System("test")).await;
            let id = Uuid::parse_str(&command.id).unwrap();
            let source = resolve_source(&service(&world), &world.entities.host_own, id)
                .await
                .unwrap();
            assert!(source.definition.unwrap().get("steam_branch").is_none());
            // A server has one open command at a time.
            exec(
                &db,
                "DELETE FROM commands WHERE server_id = ?",
                "DELETE FROM commands WHERE server_id = $1",
                &own,
            )
            .await;
            source.branch
        };
        let plain = r#""schema_version":1"#;
        let evrima = r#""schema_version":1,"steam_branch":{"linux":"evrima","windows":"evrima"}"#;
        assert_eq!(branch(plain, plain).await, None);
        assert_eq!(branch(plain, evrima).await.as_deref(), Some("evrima"));
        assert_eq!(branch(evrima, plain).await.as_deref(), Some("public"));
        world.app.state.shutdown.cancel();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_process_reaches_a_server_unless_it_runs() {
    with_each_backend(|db, _| async move {
        let world = setup(db.clone()).await;
        let own = world.entities.server_own.clone();
        exec(
            &db,
            "UPDATE profiles SET schema_version = 2, definition_json = '{\"schema_version\":2,\"launch\":[{\"step\":\"server\",\"args\":[\"-new\"]}]}' WHERE id = (SELECT override_profile_id FROM game_servers WHERE id = ?)",
            "UPDATE profiles SET schema_version = 2, definition_json = '{\"schema_version\":2,\"launch\":[{\"step\":\"server\",\"args\":[\"-new\"]}]}' WHERE id = (SELECT override_profile_id FROM game_servers WHERE id = $1)",
            &own,
        )
        .await;
        for (state, wanted, sent) in [
            ("not_installed", "stopped", true),
            // Someone pressed start while the first install waits.
            ("not_installed", "running", true),
            ("installing", "running", true),
            ("stopped", "stopped", true),
            ("stopped", "running", false),
            ("updating", "running", false),
        ] {
            let sql = |bind: &str| format!(
                "UPDATE game_servers SET host_profile_hash = '', sent_profile_command_id = NULL, \
                 actual_state = '{state}', desired_state = '{wanted}' WHERE {bind} <> '' AND id = {}",
                if bind == "?1" { "?2" } else { "$2" }
            );
            woven_support::exec(&db, &sql("?1"), &sql("$1"), "x", &own).await;
            let command = install(&world, &own, CommandActor::System("test")).await;
            let id = Uuid::parse_str(&command.id).unwrap();
            let source = resolve_source(&service(&world), &world.entities.host_own, id)
                .await
                .unwrap();
            assert_eq!(
                source.definition.map(|d| d["launch"][0]["args"].clone()),
                sent.then(|| json!(["-new"])),
                "{state} {wanted}"
            );
            exec(
                &db,
                "UPDATE commands SET state = 'failed' WHERE id = ?",
                "UPDATE commands SET state = 'failed' WHERE id = $1",
                &command.id,
            )
            .await;
        }
        world.app.state.shutdown.cancel();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_game_that_is_not_a_steam_game_is_not_steam() {
    with_each_backend(|db, _| async move {
        let world = setup(db.clone()).await;
        exec(
            &db,
            "UPDATE games SET source_kind = 'manual' WHERE id = ?",
            "UPDATE games SET source_kind = 'manual' WHERE id = $1",
            GAME,
        )
        .await;
        let own = world.entities.server_own.clone();
        let command = install(&world, &own, CommandActor::System("test")).await;
        let error = resolve_source(
            &service(&world),
            &world.entities.host_own,
            Uuid::parse_str(&command.id).unwrap(),
        )
        .await
        .unwrap_err();
        assert_eq!(
            (error.status(), error.code()),
            (StatusCode::NOT_FOUND, "not_steam")
        );
        world.app.state.shutdown.cancel();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn steam_guard_codes_come_from_the_actor_or_the_account_owner_only() {
    with_each_backend(|db, _| async move {
        let world = setup(db).await;
        let mine = create_account(&world, Who::Owner, "mine").await;
        let own = world.entities.server_own.clone();
        let selected = send(
            &world,
            Who::Owner,
            Method::PUT,
            &selection_path(&own),
            Some(json!({ "steam_account_id": mine })),
        )
        .await;
        assert_eq!(selected.status, StatusCode::OK);
        let command = install(&world, &own, CommandActor::System("test")).await;
        let owners = AccountOwner::new(world.db().clone());
        assert!(owners.is_owner(&command, &world.owner.0.id).await.unwrap());
        assert!(!owners.is_owner(&command, &world.admin.0.id).await.unwrap());

        let path = format!("/api/v1/activity/{}/steam-guard", command.id);
        let denied = send(
            &world,
            Who::Admin,
            Method::POST,
            &path,
            Some(json!({ "code": "AB12C" })),
        )
        .await;
        assert_eq!(denied.status, StatusCode::FORBIDDEN, "{:?}", denied.body);
        assert_eq!(denied.body["code"], "steam_guard_forbidden");
        let relayed = send(
            &world,
            Who::Owner,
            Method::POST,
            &path,
            Some(json!({ "code": "AB12C" })),
        )
        .await;
        assert_eq!(relayed.status, StatusCode::ACCEPTED, "{:?}", relayed.body);
        world.app.state.shutdown.cancel();
    })
    .await;
}
