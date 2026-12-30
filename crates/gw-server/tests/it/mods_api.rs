//! Server mods: who may list, install, change and remove them, what the queued commands carry,
//! how finished commands settle the rows, which downloads the mod gate admits, and the update
//! check against a fake Steam Web API.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness, woven_support};

use std::sync::{Arc, Mutex};

use auth_support::{Call, Reply};
use authz::Relation::{Other, Own, Unknown};
use authz::{Who, World, authz_cases, case};
use axum::Router;
use axum::http::{Method, StatusCode};
use axum::routing::post;
use gw_db::Db;
use gw_db::repo::commands::CommandRepo;
use gw_db::repo::game_files::{GameFileRepo, GameFileRow, SqlGameFileRepo};
use gw_db::repo::game_servers::{GameServerRepo, GameServerRow, SqlGameServerRepo};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::mods::{ModRepo, ModRow, ServerModRow, SqlModRepo};
use gw_db::repo::profiles::{ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_protocol::command::CommandKind;
use gw_protocol::event::ResultData;
use gw_protocol::install::ArtifactSource;
use gw_protocol::mods::ModSource;
use gw_server::events::EventBus;
use gw_server::mods::update_check::UpdateChecker;
use gw_server::mods::workshop::WorkshopClient;
use gw_server::notifications::Notifier;
use gw_server::rbac::Level;
use gw_server::woven::downloads::{DownloadGates, InstallGate};
use harness::with_each_backend;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use woven_support::rig;

const GAME: &str = "00000000-0000-7000-8000-0000000000d1";
const FILE: &str = "00000000-0000-7000-8000-0000000000f1";
const FILE_NEW: &str = "00000000-0000-7000-8000-0000000000f2";
const SEEDED_MOD: &str = "00000000-0000-7000-8000-0000000000e1";
const OLD: &str = "2020-01-01T00:00:00.000Z";
const LATER: &str = "2021-01-01T00:00:00.000Z";
const APP: u32 = 107_410;
const ITEM: u64 = 450_814_997;
const MODS: &str = "/api/v1/servers/{server}/mods";

fn game_row() -> GameRow {
    GameRow {
        id: GAME.to_owned(),
        name: "Modded Game".into(),
        slug: "modded-game".into(),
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
        desired_state: "running".into(),
        actual_state: "stopped".into(),
        state_reason: None,
        state_changed_at: None,
        build_version: "1".into(),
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

fn file_row(id: &str, filename: &str, version: &str, format: &str, at: &str) -> GameFileRow {
    GameFileRow {
        id: id.to_owned(),
        game_id: GAME.to_owned(),
        version: version.to_owned(),
        os: String::new(),
        filename: filename.to_owned(),
        format: format.to_owned(),
        size: 1024,
        sha256: "ab".repeat(32),
        storage_path: format!("files/{id}"),
        uploaded_by: None,
        created_at: at.to_owned(),
        is_current: false,
        notes: String::new(),
    }
}

async fn setup(db: Db, workshop: bool) -> World {
    let (mut world, _) = rig(db.clone()).await;
    let (games, profiles, files) = (
        SqlGameRepo::new(db.clone()),
        SqlProfileRepo::new(db.clone()),
        SqlGameFileRepo::new(db.clone()),
    );
    let mut mods = json!({ "mod_dir": "mods", "file_layout": "folder" });
    if workshop {
        mods["workshop_app_id"] = json!(APP);
    }
    let default = profile_row(
        &gw_db::new_id(),
        "default",
        &json!({
            "schema_version": 1,
            "resources": [{
                "key": "mods",
                "kind": "mod_path_root",
                "content": "ignore",
                "path_linux": "game/mods",
                "path_windows": "game\\mods"
            }],
            "mods": mods,
            "launch": [{ "key": "server", "executable": "bin/server", "args": [] }]
        }),
    );
    db.tx(move |tx| {
        Box::pin(async move {
            games.create_in(tx, &game_row()).await?;
            profiles.create_in(tx, &default).await?;
            files
                .create_in(tx, &file_row(FILE, "Better Trees.zip", "1.0", "zip", OLD))
                .await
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
    gw_server::mods::start(&world.app.state).unwrap();
    world
}

/// An installed workshop mod on the own server.
async fn seed_mod(db: &Db, server: &str, installed: &str, latest: &str) {
    let repo = SqlModRepo::new(db.clone());
    let row = ModRow {
        id: SEEDED_MOD.to_owned(),
        game_id: GAME.to_owned(),
        source: "workshop".into(),
        external_id: ITEM.to_string(),
        name: "CBA_A3".into(),
        latest_version: latest.to_owned(),
        latest_checked_at: None,
        file_id: None,
        created_at: OLD.into(),
        updated_at: OLD.into(),
    };
    let server_mod = ServerModRow {
        server_id: server.to_owned(),
        mod_id: SEEDED_MOD.to_owned(),
        state: "installing".into(),
        installed_version: String::new(),
        enabled: true,
        load_order: 0,
        command_id: Some("seed".into()),
        last_error: String::new(),
        created_at: OLD.into(),
        updated_at: OLD.into(),
    };
    db.tx(move |tx| {
        Box::pin(async move {
            repo.create_in(tx, &row).await?;
            repo.put_in(tx, &server_mod).await
        })
    })
    .await
    .unwrap();
    assert!(
        SqlModRepo::new(db.clone())
            .settle("seed", "installed", Some(installed), "", OLD)
            .await
            .unwrap()
    );
}

async fn send(world: &World, who: Who, method: Method, path: &str, body: Option<Value>) -> Reply {
    let mut call = Call::new(method, path).ip(84);
    if let Some(cookie) = world.session_for(who).await {
        call = call.cookie(&cookie);
    }
    if let Some(body) = body {
        call = call.json(body);
    }
    world.app.send(call.build()).await
}

/// Mark command `id` finished with `state` (and `result`) as Woven's result would.
async fn finish(db: &Db, id: &str, state: &str, result: Option<&ResultData>) {
    let json = result.map(|r| serde_json::to_string(r).unwrap());
    match db {
        Db::Sqlite(p) => {
            sqlx::query("UPDATE commands SET state = ?, result_json = ?, error_code = CASE WHEN ? = 'failed' THEN 'mod_path_conflict' ELSE NULL END WHERE id = ?")
                .bind(state)
                .bind(json)
                .bind(state)
                .bind(id)
                .execute(&p.writer)
                .await
                .unwrap();
        }
        Db::Postgres(p) => {
            sqlx::query("UPDATE commands SET state = $1, result_json = $2, error_code = CASE WHEN $1 = 'failed' THEN 'mod_path_conflict' ELSE NULL END WHERE id = $3")
                .bind(state)
                .bind(json)
                .bind(id)
                .execute(&p.pool)
                .await
                .unwrap();
        }
    }
}

async fn set_running(db: &Db, id: &str) {
    match db {
        Db::Sqlite(p) => {
            sqlx::query("UPDATE commands SET state = 'running' WHERE id = ?")
                .bind(id)
                .execute(&p.writer)
                .await
                .unwrap();
        }
        Db::Postgres(p) => {
            sqlx::query("UPDATE commands SET state = 'running' WHERE id = $1")
                .bind(id)
                .execute(&p.pool)
                .await
                .unwrap();
        }
    }
}

fn file_body(_: &authz::Ctx) -> Value {
    json!({ "file_id": FILE })
}

fn patch_body(_: &authz::Ctx) -> Value {
    json!({ "enabled": false, "load_order": 5 })
}

#[tokio::test]
async fn a_mod_that_the_host_cannot_unpack_is_refused() {
    with_each_backend(|db, _| async move {
        let world = setup(db.clone(), false).await;
        let id = gw_db::new_id();
        let mut row = file_row(&id, "Better Rocks.tar.xz", "1.0", "tar_xz", OLD);
        row.game_id = GAME.to_owned();
        let files = SqlGameFileRepo::new(db.clone());
        db.tx(move |tx| Box::pin(async move { files.create_in(tx, &row).await }))
            .await
            .unwrap();
        let path = format!("/api/v1/servers/{}/mods", world.entities.server_own);
        for (version, status) in [
            ("0.2.0", StatusCode::CONFLICT),
            ("0.3.0", StatusCode::ACCEPTED),
        ] {
            let host = &world.entities.host_own;
            match &db {
                Db::Sqlite(p) => {
                    sqlx::query("UPDATE hosts SET woven_version = ? WHERE id = ?")
                        .bind(version)
                        .bind(host)
                        .execute(&p.writer)
                        .await
                        .unwrap();
                }
                Db::Postgres(p) => {
                    sqlx::query("UPDATE hosts SET woven_version = $1 WHERE id = $2")
                        .bind(version)
                        .bind(host)
                        .execute(&p.pool)
                        .await
                        .unwrap();
                }
            }
            let body = json!({ "file_id": id });
            let reply = send(&world, Who::Admin, Method::POST, &path, Some(body)).await;
            assert_eq!(reply.status, status, "{version}: {}", reply.body);
            if status == StatusCode::CONFLICT {
                assert_eq!(reply.body["code"], "woven_too_old");
            }
        }
    })
    .await;
}

#[tokio::test]
async fn mods_follow_server_view_and_files_write() {
    with_each_backend(|db, _| async move {
        let world = setup(db.clone(), false).await;
        seed_mod(&db, &world.entities.server_own, "1", "1").await;
        let one: &'static str =
            Box::leak(format!("/api/v1/servers/{{server}}/mods/{SEEDED_MOD}").into_boxed_str());
        let (ok, accepted, forbidden, hidden, unauth) = (
            StatusCode::OK,
            StatusCode::ACCEPTED,
            StatusCode::FORBIDDEN,
            StatusCode::NOT_FOUND,
            StatusCode::UNAUTHORIZED,
        );
        let view = Who::Granted(Level::View);
        let edit = Who::Granted(Level::Edit);
        let mut cases = Vec::new();
        for (who, rel, expect) in [
            (Who::Owner, Own, ok),
            (view, Own, ok),
            (Who::Admin, Own, ok),
            (Who::Unrelated, Own, hidden),
            (Who::Owner, Other, hidden),
            (Who::Admin, Unknown, hidden),
            (Who::Anonymous, Own, unauth),
        ] {
            cases.push(case(Method::GET, MODS, who, rel, expect));
        }
        for (who, rel, expect) in [
            (view, Own, forbidden),
            (Who::Unrelated, Own, hidden),
            (Who::Owner, Other, hidden),
            (Who::Admin, Unknown, hidden),
            (Who::Anonymous, Own, unauth),
            (edit, Own, accepted),
        ] {
            cases.push(case(Method::POST, MODS, who, rel, expect).with_body(file_body));
        }
        for (who, rel, expect) in [
            (view, Own, forbidden),
            (Who::Unrelated, Own, hidden),
            (Who::Owner, Other, hidden),
            (Who::Anonymous, Own, unauth),
            (Who::Owner, Own, ok),
            (edit, Own, ok),
        ] {
            cases.push(case(Method::PATCH, one, who, rel, expect).with_body(patch_body));
        }
        for (who, rel, expect) in [
            (view, Own, forbidden),
            (Who::Unrelated, Own, hidden),
            (Who::Owner, Other, hidden),
            (Who::Anonymous, Own, unauth),
            (Who::Owner, Own, accepted),
        ] {
            cases.push(case(
                Method::POST,
                "/api/v1/servers/{server}/mods/update",
                who,
                rel,
                expect,
            ));
        }
        for (who, rel, expect) in [
            (view, Own, forbidden),
            (Who::Unrelated, Own, hidden),
            (Who::Owner, Other, hidden),
            (Who::Anonymous, Own, unauth),
            (Who::Owner, Own, accepted),
        ] {
            cases.push(case(Method::DELETE, one, who, rel, expect));
        }
        authz_cases(&world, &cases).await;
    })
    .await;
}

#[tokio::test]
async fn installs_queue_confined_plans_and_settle_from_results() {
    with_each_backend(|db, _| async move {
        let world = setup(db.clone(), false).await;
        let server = world.entities.server_own.clone();
        let path = format!("/api/v1/servers/{server}/mods");

        // Hostile or unknown inputs are refused before anything is queued.
        for body in [
            json!({}),
            json!({ "file_id": FILE, "workshop": "1" }),
            json!({ "workshop": "1" }),
            json!({ "file_id": gw_db::new_id() }),
            json!({ "file_id": FILE, "extra": true }),
        ] {
            let reply = send(&world, Who::Owner, Method::POST, &path, Some(body.clone())).await;
            assert!(
                matches!(
                    reply.status,
                    StatusCode::BAD_REQUEST
                        | StatusCode::CONFLICT
                        | StatusCode::UNPROCESSABLE_ENTITY
                ),
                "{body}: {} {:?}",
                reply.status,
                reply.body
            );
        }
        let reply = send(
            &world,
            Who::Owner,
            Method::POST,
            &path,
            Some(json!({ "workshop": "1" })),
        )
        .await;
        assert_eq!(
            reply.body["code"], "workshop_not_supported",
            "{:?}",
            reply.body
        );

        // The plan names the newest file of the name and a folder below the mod root.
        let reply = send(
            &world,
            Who::Owner,
            Method::POST,
            &path,
            Some(json!({ "file_id": FILE })),
        )
        .await;
        assert_eq!(reply.status, StatusCode::ACCEPTED, "{:?}", reply.body);
        let activity = reply.body["activity_id"].as_str().unwrap().to_owned();
        let mod_id = reply.body["mod_id"].as_str().unwrap().to_owned();
        let commands = Arc::clone(world.app.state.woven.as_ref().unwrap().commands());
        let row = commands.repo().get(&activity).await.unwrap().unwrap();
        let Some(CommandKind::ModInstall { plan, .. }) =
            gw_server::woven::commands::stored_kind(&row)
        else {
            panic!("not a mod install: {}", row.kind);
        };
        assert_eq!(plan.target_dir, "game/mods/Better Trees");
        assert!(plan.stop_first);
        let ModSource::File {
            artifact,
            archive,
            file_name,
            version,
            ..
        } = &plan.source
        else {
            panic!("not a file mod");
        };
        assert_eq!(file_name, "Better Trees.zip");
        assert_eq!(version, "1.0");
        assert!(archive.is_some());
        assert!(matches!(
            artifact.source,
            ArtifactSource::ServerFile { file_id } if file_id.to_string() == FILE
        ));

        // A second request while it runs is refused.
        let again = send(
            &world,
            Who::Owner,
            Method::POST,
            &path,
            Some(json!({ "file_id": FILE })),
        )
        .await;
        assert_eq!(again.body["code"], "mod_busy");

        // The mod gate admits the host only while the install runs, and only for this game.
        let installs = InstallGate::new(db.clone());
        let host = world.entities.host_own.clone();
        assert!(!DownloadGates::allows(&installs, &host, GAME).await.unwrap());
        set_running(&db, &activity).await;
        assert!(DownloadGates::allows(&installs, &host, GAME).await.unwrap());
        assert!(
            !DownloadGates::allows(&installs, &world.entities.host_other, GAME)
                .await
                .unwrap()
        );

        // A success records the reported version.
        let result = ResultData::ModInstalled {
            mod_id: uuid::Uuid::parse_str(&mod_id).unwrap(),
            version: "1.0".into(),
            files: 3,
        };
        finish(&db, &activity, "succeeded", Some(&result)).await;
        let listed = send(&world, Who::Owner, Method::GET, &path, None).await;
        let entry = &listed.body["mods"][0];
        assert_eq!(entry["state"], "installed", "{listed:?}");
        assert_eq!(entry["installed_version"], "1.0");
        assert_eq!(entry["update_available"], false);
        assert!(!DownloadGates::allows(&installs, &host, GAME).await.unwrap());

        // A newer upload of the same name is found and offered, never installed by itself.
        let files = SqlGameFileRepo::new(db.clone());
        db.tx(move |tx| {
            Box::pin(async move {
                files
                    .create_in(
                        tx,
                        &file_row(FILE_NEW, "Better Trees.zip", "1.1", "zip", LATER),
                    )
                    .await
            })
        })
        .await
        .unwrap();
        let report = UpdateChecker::new(db.clone(), Arc::new(EventBus::default()))
            .check(None, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(report.updated, 1);
        assert_eq!(report.notified, 1);
        let listed = send(&world, Who::Owner, Method::GET, &path, None).await;
        assert_eq!(listed.body["mods"][0]["update_available"], true);
        assert_eq!(listed.body["mods"][0]["latest_version"], "1.1");

        let update = send(
            &world,
            Who::Owner,
            Method::POST,
            &format!("{path}/update"),
            None,
        )
        .await;
        assert_eq!(update.status, StatusCode::ACCEPTED, "{:?}", update.body);
        let ids = update.body["activity_ids"].as_array().unwrap();
        assert_eq!(ids.len(), 1);
        let row = commands
            .repo()
            .get(ids[0].as_str().unwrap())
            .await
            .unwrap()
            .unwrap();
        let Some(CommandKind::ModInstall { plan, .. }) =
            gw_server::woven::commands::stored_kind(&row)
        else {
            panic!("not a mod install");
        };
        assert!(matches!(
            &plan.source,
            ModSource::File { version, .. } if version == "1.1"
        ));

        // A failed command keeps the row with the error; the last installed version stays.
        finish(&db, &row.id, "failed", None).await;
        let listed = send(&world, Who::Owner, Method::GET, &path, None).await;
        assert_eq!(listed.body["mods"][0]["state"], "failed");
        assert_eq!(listed.body["mods"][0]["installed_version"], "1.0");
        assert!(
            listed.body["mods"][0]["last_error"]
                .as_str()
                .unwrap()
                .contains("mod_path_conflict")
        );

        // An uninstall that succeeds removes the row.
        let removed = send(
            &world,
            Who::Owner,
            Method::DELETE,
            &format!("{path}/{mod_id}"),
            None,
        )
        .await;
        assert_eq!(removed.status, StatusCode::ACCEPTED, "{:?}", removed.body);
        let activity = removed.body["activity_id"].as_str().unwrap().to_owned();
        let row = commands.repo().get(&activity).await.unwrap().unwrap();
        assert!(matches!(
            gw_server::woven::commands::stored_kind(&row),
            Some(CommandKind::ModUninstall {
                stop_first: true,
                ..
            })
        ));
        finish(&db, &activity, "succeeded", None).await;
        gw_server::mods::settle_command(&db, &activity)
            .await
            .unwrap();
        let listed = send(&world, Who::Owner, Method::GET, &path, None).await;
        assert_eq!(listed.body["mods"], json!([]));
    })
    .await;
}

/// What the fake Steam Web API answers.
#[derive(Clone, Default)]
struct FakeSteam {
    time_updated: Arc<Mutex<u64>>,
    forms: Arc<Mutex<Vec<String>>>,
}

async fn details(
    axum::extract::State(fake): axum::extract::State<FakeSteam>,
    body: String,
) -> axum::Json<Value> {
    fake.forms.lock().unwrap().push(body);
    let time = *fake.time_updated.lock().unwrap();
    axum::Json(json!({
        "response": {
            "result": 1,
            "resultcount": 1,
            "publishedfiledetails": [{
                "publishedfileid": ITEM.to_string(),
                "result": 1,
                "title": "CBA_A3",
                "time_updated": time,
                "consumer_app_id": APP,
                "file_size": "123"
            }]
        }
    }))
}

async fn serve(fake: &FakeSteam) -> String {
    let app = Router::new()
        .route(
            "/ISteamRemoteStorage/GetPublishedFileDetails/v1/",
            post(details),
        )
        .with_state(fake.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

#[tokio::test]
async fn workshop_items_install_and_a_newer_time_updated_is_flagged() {
    let fake = FakeSteam::default();
    *fake.time_updated.lock().unwrap() = 1_700_000_000;
    let base = serve(&fake).await;
    WorkshopClient::use_instead(Arc::new(WorkshopClient::for_loopback(&base).unwrap()));
    let client = WorkshopClient::for_loopback(&base).unwrap();
    with_each_backend(|db, _| {
        let (fake, client) = (fake.clone(), client.clone());
        async move {
            *fake.time_updated.lock().unwrap() = 1_700_000_000;
            let world = setup(db.clone(), true).await;
            let server = world.entities.server_own.clone();
            let path = format!("/api/v1/servers/{server}/mods");
            let link = format!("https://steamcommunity.com/sharedfiles/filedetails/?id={ITEM}");
            let reply = send(
                &world,
                Who::Owner,
                Method::POST,
                &path,
                Some(json!({ "workshop": link })),
            )
            .await;
            assert_eq!(reply.status, StatusCode::ACCEPTED, "{:?}", reply.body);
            let activity = reply.body["activity_id"].as_str().unwrap().to_owned();
            let mod_id = reply.body["mod_id"].as_str().unwrap().to_owned();
            let form = fake.forms.lock().unwrap().last().cloned().unwrap();
            assert!(form.contains("itemcount=1"), "{form}");
            assert!(form.contains(&ITEM.to_string()), "{form}");

            let commands = Arc::clone(world.app.state.woven.as_ref().unwrap().commands());
            let row = commands.repo().get(&activity).await.unwrap().unwrap();
            let Some(CommandKind::ModInstall { plan, .. }) =
                gw_server::woven::commands::stored_kind(&row)
            else {
                panic!("not a mod install");
            };
            assert_eq!(plan.target_dir, format!("game/mods/{ITEM}"));
            assert!(matches!(
                plan.source,
                ModSource::Workshop {
                    app_id: APP,
                    item_id: ITEM
                }
            ));
            let result = ResultData::ModInstalled {
                mod_id: uuid::Uuid::parse_str(&mod_id).unwrap(),
                version: "1700000000".into(),
                files: 12,
            };
            finish(&db, &activity, "succeeded", Some(&result)).await;
            let listed = send(&world, Who::Owner, Method::GET, &path, None).await;
            assert_eq!(listed.body["mods"][0]["name"], "CBA_A3");
            assert_eq!(listed.body["mods"][0]["update_available"], false);

            // The same time is no update; a newer one is flagged and the owner is told.
            let checker = UpdateChecker::new(db.clone(), Arc::clone(&world.app.state.events));
            let report = checker
                .check(Some(&client), &CancellationToken::new())
                .await
                .unwrap();
            assert_eq!((report.checked, report.updated), (1, 0));
            *fake.time_updated.lock().unwrap() = 1_700_000_500;
            let report = checker
                .check(Some(&client), &CancellationToken::new())
                .await
                .unwrap();
            assert_eq!((report.updated, report.notified), (1, 1));
            let listed = send(&world, Who::Owner, Method::GET, &path, None).await;
            assert_eq!(listed.body["mods"][0]["update_available"], true);
            assert_eq!(listed.body["mods"][0]["latest_version"], "1700000500");
            let notes = Notifier::new(db.clone(), Arc::clone(&world.app.state.events))
                .list(&world.owner.0.id, false, None, None)
                .await
                .unwrap();
            assert!(
                notes.items.iter().any(|n| n.title.contains("CBA_A3")),
                "{:?}",
                notes.items
            );
            // Checking again tells nobody twice.
            let report = checker
                .check(Some(&client), &CancellationToken::new())
                .await
                .unwrap();
            assert_eq!((report.updated, report.notified), (0, 0));
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_disabled_mod_is_left_out_of_updates() {
    with_each_backend(|db, _| async move {
        let world = setup(db.clone(), true).await;
        let server = world.entities.server_own.clone();
        seed_mod(&db, &server, "1700000000", "1700000500").await;
        let base = format!("/api/v1/servers/{server}/mods");
        let option = |enabled: bool| {
            let (world, path) = (&world, format!("{base}/{SEEDED_MOD}"));
            async move {
                let reply = send(
                    world,
                    Who::Owner,
                    Method::PATCH,
                    &path,
                    Some(json!({ "enabled": enabled })),
                )
                .await;
                assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
            }
        };
        let updates = || async {
            let reply = send(
                &world,
                Who::Owner,
                Method::POST,
                &format!("{base}/update"),
                None,
            )
            .await;
            assert_eq!(reply.status, StatusCode::ACCEPTED, "{:?}", reply.body);
            reply.body["activity_ids"].as_array().unwrap().len()
        };
        option(false).await;
        assert_eq!(updates().await, 0, "a disabled mod stays as it is");
        option(true).await;
        assert_eq!(updates().await, 1);
    })
    .await;
}
