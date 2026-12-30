//! Install discovery: who may read, scan, accept and dismiss, how a finished install queues a
//! scan and a finished scan becomes a pending report, and that accepting changes the default
//! profile only as chosen and only through the profile rules.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness, woven_session, woven_support};

use std::time::Duration;

use auth_support::Call;
use authz::Relation::{Other, Own};
use authz::{Ctx, Who, World, authz_cases, case};
use axum::http::{Method, StatusCode};
use gw_db::Db;
use gw_db::repo::discovery_reports::{
    DiscoveryReportRepo, DiscoveryReportRow, STATE_PENDING, SqlDiscoveryReportRepo,
};
use gw_db::repo::game_servers::{GameServerRepo, GameServerRow, SqlGameServerRepo};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::profiles::{ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_protocol::command::CommandKind;
use gw_protocol::discovery::{DiscoveredFile, DiscoveredFormat};
use gw_protocol::envelope::Body;
use gw_protocol::event::{CommandResult, Outcome, ResultData};
use harness::with_each_backend;
use serde_json::{Value, json};
use woven_session::{FakeWoven, Identity, hello, serve, stop};
use woven_support::rig;

const GAME: &str = "00000000-0000-7000-8000-0000000000d1";
const OLD: &str = "2020-01-01T00:00:00.000Z";
const OVERVIEW: &str = "/api/v1/games/00000000-0000-7000-8000-0000000000d1/discovery";
const MISSING: &str = "/api/v1/games/00000000-0000-7000-8000-00000000dead/discovery";

fn game_row() -> GameRow {
    GameRow {
        id: GAME.to_owned(),
        name: "Space Game".into(),
        slug: "space-game".into(),
        description: String::new(),
        source_kind: "steam".into(),
        steam_app_id: Some(4_000_731),
        steam_server_app_id: Some(4_000_732),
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

async fn setup(db: Db) -> (World, String) {
    let (mut world, _) = rig(db.clone()).await;
    let default_id = gw_db::new_id();
    let (games, profiles) = (
        SqlGameRepo::new(db.clone()),
        SqlProfileRepo::new(db.clone()),
    );
    let default = profile_row(&default_id, "default", &json!({ "schema_version": 1 }));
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
        insert_server(&db, &id, &host, &owner).await;
    }
    world.app.state = gw_server::servers::start(world.app.state.clone()).unwrap();
    gw_server::catalog::discovery::start(&world.app.state).unwrap();
    (world, default_id)
}

async fn insert_server(db: &Db, id: &str, host: &str, owner: &str) {
    let profile = profile_row(&gw_db::new_id(), "server", &json!({ "schema_version": 1 }));
    let row = GameServerRow {
        id: id.to_owned(),
        name: format!("server {}", &id[..8]),
        owner_id: Some(owner.to_owned()),
        host_id: host.to_owned(),
        game_id: GAME.to_owned(),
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
}

fn files() -> Vec<DiscoveredFile> {
    let file = |path: &str, format, executable| DiscoveredFile {
        path: path.to_owned(),
        size_bytes: 512,
        format,
        executable,
    };
    vec![
        file("SpaceGameServer.exe", DiscoveredFormat::Binary, false),
        file("vcredist_x64.exe", DiscoveredFormat::Binary, false),
        file("spacegame_server.x86_64", DiscoveredFormat::Binary, true),
        file("Config/server.ini", DiscoveredFormat::Ini, false),
    ]
}

async fn seed_report(db: &Db, server: Option<&str>, os: &str) -> String {
    let row = DiscoveryReportRow {
        id: gw_db::new_id(),
        game_id: GAME.to_owned(),
        server_id: server.map(str::to_owned),
        host_os: os.to_owned(),
        files_json: serde_json::to_string(&files()).unwrap(),
        truncated: false,
        skipped: 0,
        state: STATE_PENDING.into(),
        created_at: OLD.into(),
        resolved_at: None,
        resolved_by: None,
    };
    SqlDiscoveryReportRepo::new(db.clone())
        .insert(&row)
        .await
        .unwrap();
    row.id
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

fn scan_body(ctx: &Ctx) -> Value {
    json!({ "server_id": ctx.server })
}

fn picks(version: Option<i64>) -> Value {
    let mut body = json!({
        "launch": { "path": "SpaceGameServer.exe", "key": "server", "args": ["-log"] },
        "configs": [{ "path": "Config/server.ini", "key": "cfg_server_ini" }]
    });
    if let Some(version) = version {
        body["expected_version"] = json!(version);
    }
    body
}

#[tokio::test(flavor = "multi_thread")]
async fn only_game_managers_use_discovery() {
    with_each_backend(|db, _| async move {
        let (world, _) = setup(db.clone()).await;
        let report = seed_report(&db, None, "windows").await;
        let one: &'static str = Box::leak(format!("{OVERVIEW}/{report}").into_boxed_str());
        let routes: Vec<(Method, String, bool)> = vec![
            (Method::GET, OVERVIEW.to_owned(), false),
            (Method::POST, format!("{OVERVIEW}/scan"), true),
            (Method::POST, format!("{one}/preview"), false),
            (Method::POST, format!("{one}/accept"), false),
            (Method::POST, format!("{one}/dismiss"), false),
        ];
        let (forbidden, unauth, hidden) = (
            StatusCode::FORBIDDEN,
            StatusCode::UNAUTHORIZED,
            StatusCode::NOT_FOUND,
        );
        let mut cases = Vec::new();
        for (method, path, with_server) in routes {
            let path: &'static str = Box::leak(path.into_boxed_str());
            for (who, expect) in [
                (Who::Owner, forbidden),
                (Who::Unrelated, forbidden),
                (Who::Anonymous, unauth),
            ] {
                let row = case(method.clone(), path, who, Own, expect);
                cases.push(if with_server {
                    row.with_body(scan_body)
                } else {
                    row
                });
            }
        }
        // An admin reaches the handlers: unknown game and unknown report are 404.
        cases.push(case(Method::GET, MISSING, Who::Admin, Own, hidden));
        cases.push(case(Method::GET, OVERVIEW, Who::Admin, Own, StatusCode::OK));
        cases.push(
            case(
                Method::POST,
                format!("{OVERVIEW}/scan").leak(),
                Who::Admin,
                Own,
                StatusCode::ACCEPTED,
            )
            .with_body(scan_body),
        );
        // A server the admin cannot see through its own grants is still the admin's to scan, but
        // another account's server of another game is refused.
        cases.push(case(
            Method::POST,
            format!("{OVERVIEW}/{}/dismiss", gw_db::new_id()).leak(),
            Who::Admin,
            Other,
            hidden,
        ));
        authz_cases(&world, &cases).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn accepting_adds_only_the_chosen_suggestions_through_the_profile_rules() {
    with_each_backend(|db, _| async move {
        let (world, default_id) = setup(db.clone()).await;
        let report = seed_report(&db, None, "windows").await;
        let base = format!("{OVERVIEW}/{report}");

        let (status, view) = send(&world, Method::GET, OVERVIEW, None).await;
        assert_eq!(status, StatusCode::OK, "{view}");
        assert_eq!(view["launch_missing_for"], json!(["windows", "linux"]));
        let found = &view["reports"][0];
        assert_eq!(found["executables"][0]["path"], "SpaceGameServer.exe");
        assert_eq!(found["executables"].as_array().unwrap().len(), 1, "{found}");
        assert_eq!(found["configs"][0]["content"], "ini");
        let version = view["default_profile_version"].as_i64().unwrap();

        // A path that is not a suggestion is refused, and nothing is stored.
        let mut bad = picks(Some(version));
        bad["launch"]["path"] = json!("vcredist_x64.exe");
        let (status, refused) =
            send(&world, Method::POST, &format!("{base}/accept"), Some(bad)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");

        let (status, diff) = send(
            &world,
            Method::POST,
            &format!("{base}/preview"),
            Some(picks(None)),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{diff}");
        assert_eq!(diff["launch"]["executable"], "SpaceGameServer.exe");
        assert_eq!(diff["resources"][0]["path"], "Config/server.ini");
        let stored = SqlProfileRepo::new(db.clone())
            .get(&default_id)
            .await
            .unwrap();
        assert_eq!(stored.version, version, "a preview changes nothing");

        // A stale version is refused with the conflict code.
        let (status, stale) = send(
            &world,
            Method::POST,
            &format!("{base}/accept"),
            Some(picks(Some(version + 5))),
        )
        .await;
        assert_eq!(status, StatusCode::PRECONDITION_FAILED, "{stale}");
        assert_eq!(stale["code"], "version_conflict");

        let (status, done) = send(
            &world,
            Method::POST,
            &format!("{base}/accept"),
            Some(picks(Some(version))),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{done}");
        let stored = SqlProfileRepo::new(db.clone())
            .get(&default_id)
            .await
            .unwrap();
        assert_eq!(stored.version, version + 1);
        let definition: Value = serde_json::from_str(&stored.definition_json).unwrap();
        assert_eq!(definition["launch"][0]["executable"], "SpaceGameServer.exe");
        assert_eq!(definition["launch"][0]["os"], "windows");
        assert_eq!(
            definition["resources"][0]["path_windows"],
            "Config/server.ini"
        );
        assert!(
            world
                .app
                .audit
                .events()
                .iter()
                .any(|e| e.action == "discovery.accept"),
            "accepting is audited"
        );

        // The report is decided; a second decision is refused.
        let (status, again) = send(
            &world,
            Method::POST,
            &format!("{base}/accept"),
            Some(picks(Some(version + 1))),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{again}");
        assert_eq!(again["code"], "report_decided");
        let (status, _) = send(&world, Method::POST, &format!("{base}/dismiss"), None).await;
        assert_eq!(status, StatusCode::CONFLICT);

        let (_, view) = send(&world, Method::GET, OVERVIEW, None).await;
        assert_eq!(view["launch_missing_for"], json!(["linux"]));
        assert_eq!(view["reports"][0]["state"], "accepted");
        assert_eq!(view["reports"][0]["executables"], json!([]));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dismissed_report_leaves_the_profile_alone() {
    with_each_backend(|db, _| async move {
        let (world, default_id) = setup(db.clone()).await;
        let report = seed_report(&db, None, "windows").await;
        let (status, _) = send(
            &world,
            Method::POST,
            &format!("{OVERVIEW}/{report}/dismiss"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let stored = SqlProfileRepo::new(db.clone())
            .get(&default_id)
            .await
            .unwrap();
        assert_eq!(stored.version, 1);
        let (_, view) = send(&world, Method::GET, OVERVIEW, None).await;
        assert_eq!(view["reports"][0]["state"], "dismissed");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_finished_install_is_scanned_and_the_scan_becomes_a_pending_report() {
    with_each_backend(|db, _| async move {
        let (world, _) = setup(db.clone()).await;
        let (port, handle) = serve(&world).await;
        let identity = Identity::enroll(&world, 45).await;
        let host = identity.host_id.clone();
        let mut woven = FakeWoven::connect(port, &identity, hello("0.1.0")).await;

        let (status, created) = send(
            &world,
            Method::POST,
            "/api/v1/servers",
            Some(json!({ "name": "Fresh", "host_id": host, "game_id": GAME })),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{created}");
        let server_id = created["server"]["id"].as_str().unwrap().to_owned();

        let install = next_command(&mut woven, |k| {
            matches!(k, CommandKind::ServerInstall { .. })
        })
        .await;
        woven.ack(install).await;
        woven.result(install, Outcome::Succeeded).await;

        let scan = next_command(&mut woven, |k| {
            matches!(k, CommandKind::DiscoveryScan { .. })
        })
        .await;
        let CommandKind::DiscoveryScan { server_id: scanned } = &wait_kind(&db, scan).await else {
            panic!("a scan");
        };
        assert_eq!(scanned.to_string(), server_id);
        woven.ack(scan).await;
        woven
            .send(Body::Result(CommandResult {
                command_id: scan,
                outcome: Outcome::Succeeded,
                data: Some(ResultData::DiscoveryScan {
                    files: files(),
                    truncated: false,
                    skipped: 2,
                }),
            }))
            .await;

        let mut reports = Value::Null;
        for _ in 0..100 {
            let (_, view) = send(&world, Method::GET, OVERVIEW, None).await;
            reports = view["reports"].clone();
            if reports.as_array().is_some_and(|r| !r.is_empty()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        let report = &reports[0];
        assert_eq!(report["state"], "pending", "{reports}");
        assert_eq!(report["server_id"], server_id);
        assert_eq!(report["skipped"], 2);
        let expected = if report["host_os"] == "windows" {
            "SpaceGameServer.exe"
        } else {
            "spacegame_server.x86_64"
        };
        assert_eq!(report["executables"][0]["path"], expected, "{report}");

        woven.close().await;
        stop(&world, handle).await;
    })
    .await;
}

/// The id of the next command whose kind `want` accepts; others are acknowledged and finished.
/// A catalog entry for the test game whose Linux program has `program` as its name.
fn untested_entry(program: &str) -> Value {
    json!({
        "id": "space-game",
        "game": { "slug": "space-game", "name": "Space Game", "description": "A test game",
            "supports_windows": true, "supports_linux": true,
            "store_url": "https://store.steampowered.com/app/4000731/",
            "developers": ["Someone"], "publishers": ["Someone"], "genres": ["Action"] },
        "steam_app_id": 4_000_731, "steam_server_app_id": 4_000_732,
        "tested": [],
        "definition": { "schema_version": 1, "launch": [
            { "key": "windows", "os": "windows", "executable": "SpaceGameServer.exe" },
            { "key": "linux", "os": "linux", "executable": program, "args": ["-batch"] }
        ] }
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_program_of_an_untested_entry_is_found_and_replaced() {
    use crate::catalog_source::{SERVER, built_in};
    use gw_server::catalog::repo_sync::store::CatalogStore;
    with_each_backend(|db, _| async move {
        let (mut world, _) = setup(db.clone()).await;
        let entry = untested_entry("old_server.x86_64");
        let store =
            CatalogStore::new(world.app.dir.path()).with_build(SERVER, built_in(1, &[entry]));
        world.app.state.catalog = std::sync::Arc::new(store);
        gw_server::catalog::discovery::start(&world.app.state).unwrap();
        let link = format!("/api/v1/games/{GAME}/catalog-link");
        let body = json!({ "entry_id": "space-game", "default_version": 1 });
        let (status, linked) = send(&world, Method::POST, &link, Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{linked}");

        let (port, handle) = serve(&world).await;
        let identity = Identity::enroll(&world, 45).await;
        let mut woven = FakeWoven::connect(port, &identity, hello("0.1.0")).await;
        let body = json!({ "name": "Fresh", "host_id": identity.host_id, "game_id": GAME });
        let (status, created) = send(&world, Method::POST, "/api/v1/servers", Some(body)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{created}");
        let server_id = created["server"]["id"].as_str().unwrap().to_owned();
        let install = next_command(&mut woven, |k| {
            matches!(k, CommandKind::ServerInstall { .. })
        })
        .await;
        woven.ack(install).await;
        woven.result(install, Outcome::Succeeded).await;
        // The entry has a launch step, but nobody ran it yet.
        next_command(&mut woven, |k| {
            matches!(k, CommandKind::DiscoveryScan { .. })
        })
        .await;

        let report = seed_report(&db, Some(&server_id), "linux").await;
        let (_, view) = send(&world, Method::GET, OVERVIEW, None).await;
        let shown = view["reports"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == json!(report))
            .unwrap();
        assert_eq!(
            shown["missing_programs"],
            json!([{ "step": "linux", "path": "old_server.x86_64" }]),
            "{shown}"
        );
        let base = format!("{OVERVIEW}/{report}");
        let pick = |step: &str, path: &str| json!({ "program": { "step": step, "path": path } });
        for (bad, status) in [
            (pick("linux", "/bin/sh"), StatusCode::BAD_REQUEST),
            (
                pick("windows", "spacegame_server.x86_64"),
                StatusCode::CONFLICT,
            ),
        ] {
            let reply = send(&world, Method::POST, &format!("{base}/preview"), Some(bad)).await;
            assert_eq!(reply.0, status, "{}", reply.1);
        }
        let mut good = pick("linux", "spacegame_server.x86_64");
        let (status, diff) = send(
            &world,
            Method::POST,
            &format!("{base}/preview"),
            Some(good.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{diff}");
        assert_eq!(
            (&diff["profile_kind"], &diff["program"]["after"]),
            (&json!("server"), &json!("spacegame_server.x86_64"))
        );
        good["expected_version"] = diff["profile_version"].clone();
        let (status, done) =
            send(&world, Method::POST, &format!("{base}/accept"), Some(good)).await;
        assert_eq!(status, StatusCode::OK, "{done}");
        let path = format!("/api/v1/servers/{server_id}/effective-config");
        let (_, config) = send(&world, Method::GET, &path, None).await;
        let step = &config["resolved"]["launch"][1]["step"];
        assert_eq!(step["executable"], "spacegame_server.x86_64", "{config}");
        assert_eq!(
            step["args"],
            json!(["-batch"]),
            "the rest of the step stays"
        );

        woven.close().await;
        stop(&world, handle).await;
    })
    .await;
}

async fn next_command(woven: &mut FakeWoven, want: fn(&CommandKind) -> bool) -> uuid::Uuid {
    loop {
        let command = woven.command().await;
        if want(&command.kind) {
            return command.command_id;
        }
        woven.ack(command.command_id).await;
        woven.result(command.command_id, Outcome::Succeeded).await;
    }
}

async fn wait_kind(db: &Db, id: uuid::Uuid) -> CommandKind {
    use gw_db::repo::commands::CommandRepo;
    let row = gw_db::repo::commands::SqlCommandRepo::new(db.clone())
        .get(&id.to_string())
        .await
        .unwrap()
        .expect("the command is stored");
    serde_json::from_str(&row.payload_json).unwrap()
}
