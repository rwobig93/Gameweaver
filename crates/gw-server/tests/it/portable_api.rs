//! Portable profiles and games: export and import round trips, dry runs that write nothing,
//! the original `GameWeaver` export converter, size caps, the games CSV and the allow, deny and
//! not-found rows of every route.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness, woven_support};

use std::collections::BTreeMap;
use std::io::Write;

use auth_support::Call;
use authz::{Case, Ctx, Relation, Who, World, authz_cases, case};
use axum::body::Body;
use axum::http::{Method, StatusCode, header};
use gw_db::Db;
use gw_db::repo::games::{GameQuery, GameRepo, GameRow, GameSort, SqlGameRepo};
use gw_db::repo::profiles::{ProfileQuery, ProfileRepo, ProfileRow, ProfileSort, SqlProfileRepo};
use gw_server::settings::Settings;
use harness::with_each_backend;
use serde_json::{Value, json};
use tower::ServiceExt;
use woven_support::rig;

const GAME: &str = "00000000-0000-7000-8000-0000000000aa";
const UNKNOWN_GAME: &str = "00000000-0000-7000-8000-00000000dead";
const UNKNOWN_PROFILE: &str = "/api/v1/profiles/00000000-0000-7000-8000-00000000dead/export";
const IMPORT: &str = "/api/v1/portable/import";
const OLD: &str = "2020-01-01T00:00:00.000Z";
const LEGACY: &str = include_str!("../fixtures/legacy_game_export.json");

fn default_definition() -> Value {
    json!({
        "schema_version": 1,
        "resources": [
            {
                "key": "game-ini", "kind": "config_file", "content": "ini",
                "path_windows": "Config/Game.ini", "path_linux": "Config/Game.ini",
                "items": [
                    { "category": "Server", "key": "Name", "value": "{{gw.server_name}}" },
                    { "category": "Server", "key": "Password", "value": "{{gw.password}}" },
                    { "category": "Server", "key": "Motd", "value": "Welcome" },
                    { "category": "Server", "key": "Mode", "value": "{{gw.var.mode}}" },
                    { "category": "Server", "key": "AdminPassword", "omit_when_empty": true,
                      "value": "{{gw.admin_password}}" }
                ]
            },
            {
                "key": "server-xml", "kind": "config_file", "content": "xml",
                "path_linux": "server.xml",
                "items": [{ "path": "root/property[@name='Port']/@value", "value": "1" }]
            },
            { "key": "notes", "kind": "config_file", "content": "raw", "path_linux": "notes.txt" }
        ],
        "launch": [{
            "key": "caves", "executable": "bin/server",
            "stop": { "method": "stdin", "command": "quit", "before": ["save"], "wait_secs": 2 }
        }, {
            "key": "server", "executable": "bin/server",
            "working_dir": "bin",
            "args": ["-port", "{{gw.game_port}}"],
            "options": [{ "key": "log", "args": ["-log"], "enabled": true }]
        }, {
            "key": "create", "executable": "bin/server", "args": ["--create", "world.zip"],
            "first_start": { "creates": "world.zip", "timeout_secs": 60 }
        }],
        "stop": { "method": "rcon", "signal": "sigint", "command": "quit", "before": ["save"],
            "graceful_timeout_secs": 60 },
        "backup": { "quiesce": { "before": ["save"], "steps": ["server", "caves"] } },
        "archive_folder": { "linux": "*/Linux" },
        "profile_folder": { "windows": "profile", "linux": "profile" },
        "steam_branch": { "linux": "linux_test" },
        "steam_client": true,
        "values": { "password": { "required": true, "generate": true } },
        "variables": { "mode": { "label": "Mode", "default": "pve" } },
        "ports": { "ports": [{ "role": "game", "protocol": "udp" }] }
    })
}

/// The document as the server stores it: parsed and written back by `gw-gamedef`.
fn normalized(document: &Value) -> Value {
    let definition = gw_gamedef::Definition::from_json(&document.to_string()).unwrap();
    serde_json::to_value(definition).unwrap()
}

fn shared_overlay() -> Value {
    json!({
        "schema_version": 1,
        "resources": [{
            "key": "game-ini",
            "items": [{ "category": "Server", "key": "Motd", "value": "Shared hello {{gw.server_name}}" }]
        }]
    })
}

fn game_row() -> GameRow {
    GameRow {
        id: GAME.to_owned(),
        name: "Profile Game".into(),
        slug: "profile-game".into(),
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

fn profile_row(id: &str, kind: &str, name: &str, definition_json: String) -> ProfileRow {
    ProfileRow {
        id: id.to_owned(),
        game_id: GAME.to_owned(),
        kind: kind.to_owned(),
        name: name.to_owned(),
        owner_id: None,
        allow_auto_delete: false,
        origin: gw_db::repo::profiles::ORIGIN_NATIVE.to_owned(),
        review_required: false,
        definition_json,
        schema_version: 1,
        version: 1,
        created_at: OLD.into(),
        updated_at: OLD.into(),
    }
}

async fn insert_profile(db: &Db, row: ProfileRow) {
    let repo = SqlProfileRepo::new(db.clone());
    db.tx(move |tx| Box::pin(async move { repo.create_in(tx, &row).await }))
        .await
        .unwrap();
}

/// The game with its default profile, and a shared profile for each of the world's own and
/// other entities.
async fn seed(world: &World) {
    let db = world.db().clone();
    let (games, game) = (SqlGameRepo::new(db.clone()), game_row());
    db.tx(move |tx| Box::pin(async move { games.create_in(tx, &game).await }))
        .await
        .unwrap();
    insert_profile(
        &db,
        profile_row(&gw_db::new_id(), "default", "Default", stored_default()),
    )
    .await;
    for (id, name) in [
        (&world.entities.profile_own, "Own"),
        (&world.entities.profile_other, "Other"),
    ] {
        insert_profile(&db, profile_row(id, "shared", name, stored_overlay())).await;
    }
}

async fn send(
    world: &World,
    who: Who,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut call = Call::new(method, path).ip(93);
    if let Some(cookie) = world.session_for(who).await {
        call = call.cookie(&cookie);
    }
    if let Some(body) = body {
        call = call.json(body);
    }
    let reply = world.app.send(call.build()).await;
    (reply.status, reply.body)
}

async fn import(world: &World, who: Who, dry: bool, body: Value) -> (StatusCode, Value) {
    let path = format!("{IMPORT}?dry_run={dry}");
    send(world, who, Method::POST, &path, Some(body)).await
}

/// A request with a raw body, and the raw reply.
async fn send_raw(
    world: &World,
    who: Who,
    method: Method,
    path: &str,
    body: Vec<u8>,
) -> (StatusCode, axum::http::HeaderMap, String) {
    let mut call = Call::new(method, path).ip(94);
    if let Some(cookie) = world.session_for(who).await {
        call = call.cookie(&cookie);
    }
    let mut request = call.build();
    *request.body_mut() = Body::from(body);
    let response = world.app.router().oneshot(request).await.unwrap();
    let (status, headers) = (response.status(), response.headers().clone());
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        headers,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

async fn games(db: &Db) -> Vec<GameRow> {
    SqlGameRepo::new(db.clone())
        .list(&GameQuery {
            q: None,
            source_kind: None,
            windows: false,
            linux: false,
            ids: None,
            sort: GameSort::Name,
            descending: false,
            offset: 0,
            limit: 100,
        })
        .await
        .unwrap()
        .0
}

/// Every game and profile with the fields an import would touch.
async fn snapshot(db: &Db) -> Value {
    let profiles = SqlProfileRepo::new(db.clone())
        .list(&ProfileQuery {
            q: None,
            game_id: None,
            kind: None,
            sort: ProfileSort::Name,
            descending: false,
        })
        .await
        .unwrap();
    json!({
        "games": games(db).await.iter().map(|g| json!([g.slug, g.name, g.updated_at, g.default_profile_id])).collect::<Vec<_>>(),
        "profiles": profiles.iter().map(|p| json!([p.id, p.name, p.version, p.updated_at])).collect::<Vec<_>>(),
    })
}

async fn default_json(db: &Db, game_id: &str) -> String {
    SqlProfileRepo::new(db.clone())
        .default_for_game(game_id)
        .await
        .unwrap()
        .unwrap()
        .definition_json
}

fn new_slugs(report: &Value) -> Vec<String> {
    report["report"]["new"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["slug"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn export_then_import_round_trips_to_an_equal_definition() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        seed(&world).await;
        let before = default_json(&db, GAME).await;

        // Nothing of a definition gets lost: every part of it is written into both documents.
        let full = normalized(&default_definition());
        for part in [
            "archive_folder",
            "profile_folder",
            "steam_branch",
            "values",
            "variables",
        ] {
            assert!(full[part].is_object(), "{part}");
        }

        // The default profile: an import of its own export changes nothing.
        let default_id = games(&db).await[0].default_profile_id.clone().unwrap();
        let (status, doc) = send(
            &world,
            Who::Admin,
            Method::GET,
            &format!("/api/v1/profiles/{default_id}/export"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{doc}");
        assert_eq!(doc["kind"], "gameweaver-profile");
        assert_eq!(doc["schema_version"], 1);
        assert_eq!(doc["game"]["slug"], "profile-game");
        assert_eq!(
            doc["profile"],
            json!({ "kind": "default", "name": "Default" })
        );
        assert_eq!(doc["definition"], normalized(&default_definition()));
        let (status, report) = import(&world, Who::Admin, false, doc.clone()).await;
        assert_eq!(status, StatusCode::OK, "{report}");
        assert_eq!(report["kind"], "profile");
        assert_eq!(
            report["report"]["unchanged"][0]["slug"], "profile-game",
            "{report}"
        );
        assert_eq!(report["diff"], json!([]));

        // A changed default shows up in the diff and is written.
        let mut edited = doc.clone();
        edited["definition"]["resources"][0]["items"][2]["value"] = json!("Changed");
        let (_, dry) = import(&world, Who::Admin, true, edited.clone()).await;
        assert_eq!(
            dry["report"]["updated"][0]["changed"],
            json!(["default_profile"])
        );
        assert!(
            dry["diff"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d["section"] == "items"
                    && d["key"] == "game-ini: [Server]Motd"
                    && d["change"] == "changed"),
            "{dry}"
        );
        assert_eq!(default_json(&db, GAME).await, before, "dry run wrote");
        let (_, done) = import(&world, Who::Admin, false, edited).await;
        assert_eq!(
            done["report"]["updated"].as_array().unwrap().len(),
            1,
            "{done}"
        );
        assert!(default_json(&db, GAME).await.contains("Changed"));
        let (_, restored) = import(&world, Who::Admin, false, doc).await;
        assert_eq!(restored["report"]["updated"].as_array().unwrap().len(), 1);
        assert_eq!(default_json(&db, GAME).await, before);

        // A shared profile: the import adds a profile with an equal overlay.
        let own = &world.entities.profile_own;
        let (_, shared_doc) = send(
            &world,
            Who::Admin,
            Method::GET,
            &format!("/api/v1/profiles/{own}/export"),
            None,
        )
        .await;
        assert_eq!(shared_doc["profile"]["kind"], "shared");
        let (status, added) = import(&world, Who::Operator, false, shared_doc.clone()).await;
        assert_eq!(status, StatusCode::OK, "{added}");
        let new_id = added["shared_profile"]["id"].as_str().unwrap().to_owned();
        let (_, stored) = send(
            &world,
            Who::Admin,
            Method::GET,
            &format!("/api/v1/profiles/{new_id}"),
            None,
        )
        .await;
        assert_eq!(stored["definition"], shared_doc["definition"]);
        assert_eq!(stored["kind"], "shared");

        // The game: delete it, import its export, get the same default profile back.
        let (status, game_doc) = send(
            &world,
            Who::Admin,
            Method::GET,
            &format!("/api/v1/games/{GAME}/export"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{game_doc}");
        assert_eq!(game_doc["kind"], "gameweaver-game");
        assert_eq!(game_doc["game"]["slug"], "profile-game");
        assert_eq!(
            game_doc["game"]["default_profile"],
            normalized(&default_definition())
        );
        let (status, _) = send(
            &world,
            Who::Admin,
            Method::DELETE,
            &format!("/api/v1/games/{GAME}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(games(&db).await.len(), 0);
        let (status, report) = import(&world, Who::Admin, false, game_doc).await;
        assert_eq!(status, StatusCode::OK, "{report}");
        assert_eq!(new_slugs(&report), ["profile-game"]);
        let restored = games(&db).await;
        assert_eq!(restored.len(), 1);
        assert_eq!(default_json(&db, &restored[0].id).await, before);

        // A profile whose game is unknown is not imported.
        let mut stray = shared_doc;
        stray["game"]["slug"] = json!("nowhere");
        let (status, _) = import(&world, Who::Admin, false, stray).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    })
    .await;
}

fn bundle(games: &[Value]) -> Value {
    json!({
        "format": "gameweaver-catalog", "schema_version": 1,
        "generated_at": "2026-01-01T00:00:00.000Z", "source_instance": "test", "games": games,
    })
}

fn extra_game(slug: &str) -> Value {
    json!({
        "slug": slug, "name": "Extra Game", "source_kind": "manual",
        "metadata": { "supports_linux": true },
        "default_profile": default_definition(),
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dry_run_changes_nothing() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        seed(&world).await;
        let before = snapshot(&db).await;
        let legacy: Value = serde_json::from_str(LEGACY).unwrap();
        let game_doc = json!({
            "kind": "gameweaver-game", "schema_version": 1,
            "game": extra_game("extra-game"),
        });
        let shared = json!({
            "kind": "gameweaver-profile", "schema_version": 1,
            "game": { "slug": "profile-game" },
            "profile": { "kind": "shared", "name": "Imported" },
            "definition": shared_overlay(),
        });
        let default = json!({
            "kind": "gameweaver-profile", "schema_version": 1,
            "game": { "slug": "profile-game" },
            "profile": { "kind": "default", "name": "Default" },
            "definition": { "schema_version": 1 },
        });
        for (name, document, who) in [
            ("catalog", bundle(&[extra_game("extra-game")]), Who::Admin),
            ("game", game_doc, Who::Admin),
            ("legacy", legacy, Who::Admin),
            ("shared", shared, Who::Operator),
            ("default", default, Who::Admin),
        ] {
            let (status, report) = import(&world, who, true, document).await;
            assert_eq!(status, StatusCode::OK, "{name}: {report}");
            assert_eq!(report["dry_run"], true, "{name}");
            assert_eq!(report["report"]["dry_run"], true, "{name}");
            assert_eq!(snapshot(&db).await, before, "{name} wrote on a dry run");
        }
        let (_, report) = import(
            &world,
            Who::Admin,
            true,
            bundle(&[extra_game("extra-game")]),
        )
        .await;
        assert_eq!(new_slugs(&report), ["extra-game"]);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_original_export_is_converted_and_marked_for_review() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        let legacy: Value = serde_json::from_str(LEGACY).unwrap();

        let (status, dry) = import(&world, Who::Admin, true, legacy.clone()).await;
        assert_eq!(status, StatusCode::OK, "{dry}");
        assert_eq!(dry["kind"], "legacy");
        assert_eq!(dry["origin"], "legacy");
        assert_eq!(dry["review_required"], true);
        assert_eq!(new_slugs(&dry), ["legacy-survival"]);
        let issues = dry["issues"].to_string();
        for want in [
            "MYSTERY_TOKEN",
            "Lua scripts",
            "unknown ResourceType",
            "macOS",
        ] {
            assert!(issues.contains(want), "{want} in {issues}");
        }
        assert_eq!(games(&db).await.len(), 0);

        let (status, done) = import(&world, Who::Admin, false, legacy).await;
        assert_eq!(status, StatusCode::OK, "{done}");
        let stored = games(&db).await;
        assert_eq!(stored.len(), 1);
        let game = &stored[0];
        assert_eq!(game.source_kind, "steam");
        assert_eq!(game.steam_app_id, Some(100_001));
        assert_eq!(game.steam_server_app_id, Some(100_002));
        let definition = default_json(&db, &game.id).await;
        assert!(definition.contains("{{gw.server_name}}"), "{definition}");
        assert!(definition.contains("{{gw.admin_password}}"));
        assert!(definition.contains("-port={{gw.game_port}}"));
        assert!(!definition.contains("%%%"), "{definition}");
        assert!(!definition.contains("MYSTERY"));

        // The review mark is stored and shown, and the edit right clears it.
        let profile = SqlProfileRepo::new(db.clone())
            .default_for_game(&game.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(profile.origin, "legacy");
        assert!(profile.review_required);
        let path = format!("/api/v1/profiles/{}", profile.id);
        let (status, view) = send(&world, Who::Admin, Method::GET, &path, None).await;
        assert_eq!(status, StatusCode::OK, "{view}");
        assert_eq!(view["origin"], "legacy");
        assert_eq!(view["review_required"], true);
        let (status, patched) = send(
            &world,
            Who::Admin,
            Method::PATCH,
            &path,
            Some(json!({ "review_required": false, "expected_version": profile.version })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{patched}");
        assert_eq!(patched["origin"], "legacy");
        assert_eq!(patched["review_required"], false);

        // Importing it again changes nothing.
        let (_, again) = import(
            &world,
            Who::Admin,
            false,
            serde_json::from_str(LEGACY).unwrap(),
        )
        .await;
        assert_eq!(
            again["report"]["unchanged"].as_array().unwrap().len(),
            1,
            "{again}"
        );

        // Not an export at all, and an original export without a usable name.
        let (status, _) = import(&world, Who::Admin, true, json!({ "unrelated": 1 })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = import(&world, Who::Admin, true, json!({ "FriendlyName": "***" })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn imports_accept_gzip_and_enforce_the_size_caps() {
    with_each_backend(|db, _| async move {
        let (world, settings) = rig(db.clone()).await;
        seed(&world).await;
        let document = bundle(&[extra_game("extra-game")]).to_string();
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(document.as_bytes()).unwrap();
        let zipped = encoder.finish().unwrap();
        let path = format!("{IMPORT}?dry_run=true");
        let (status, _, body) =
            send_raw(&world, Who::Admin, Method::POST, &path, zipped.clone()).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.contains("extra-game"));

        // The cap counts decompressed bytes.
        set(&settings, "catalog.max_import_bytes", json!(1024)).await;
        let padded = bundle(&[json!({
            "slug": "padded", "name": "Padded", "source_kind": "manual",
            "metadata": { "description": "a".repeat(3000), "supports_linux": true },
        })])
        .to_string();
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        encoder.write_all(padded.as_bytes()).unwrap();
        let bomb = encoder.finish().unwrap();
        assert!(bomb.len() < 1024, "the upload itself is small");
        let (status, _, body) = send_raw(&world, Who::Admin, Method::POST, &path, bomb).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body}");
        assert!(body.contains("payload_too_large"));

        // A profile document over profiles.max_file_bytes is refused.
        set(&settings, "catalog.max_import_bytes", json!(1_000_000)).await;
        set(&settings, "profiles.max_file_bytes", json!(1024)).await;
        let big = json!({
            "kind": "gameweaver-profile", "schema_version": 1,
            "game": { "slug": "profile-game" },
            "profile": { "kind": "shared", "name": "Big" },
            "definition": {
                "schema_version": 1,
                "resources": [{ "key": "game-ini", "items": [
                    { "category": "Server", "key": "Motd", "value": "x".repeat(2000) }
                ]}],
            },
        });
        let (status, body) = import(&world, Who::Admin, true, big).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_import_route_takes_bodies_over_the_global_limit() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        seed(&world).await;
        let padded = bundle(&[json!({
            "slug": "padded", "name": "Padded", "source_kind": "manual",
            "metadata": { "description": "a".repeat(3 * 1024 * 1024), "supports_linux": true },
        })])
        .to_string();
        assert!(padded.len() > 3 * 1024 * 1024);
        let path = format!("{IMPORT}?dry_run=true");
        let (status, _, body) = send_raw(
            &world,
            Who::Admin,
            Method::POST,
            &path,
            padded.clone().into_bytes(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{}", &body[..body.len().min(300)]);

        // Any other route keeps the global limit.
        let (status, _, _) = send_raw(
            &world,
            Who::Admin,
            Method::POST,
            "/api/v1/games",
            padded.into_bytes(),
        )
        .await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    })
    .await;
}

async fn set(settings: &Settings, name: &str, value: Value) {
    let change = BTreeMap::from([(name.to_owned(), value)]);
    let prepared = settings.prepare(&change).map_err(|_| ()).unwrap();
    settings.apply(prepared, None).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_games_csv_escapes_formula_prefixes() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        let names = [
            "=SUM(A1:A2)",
            "+cmd",
            "-cmd",
            "@home",
            "Plain, \"quoted\" game",
            "Fine",
        ];
        for (n, name) in names.iter().enumerate() {
            let mut row = game_row();
            row.id = gw_db::new_id();
            row.slug = format!("csv-{n}");
            row.name = (*name).to_owned();
            row.genres = r#"["=Evil","Fine"]"#.to_owned();
            let repo = SqlGameRepo::new(db.clone());
            db.tx(move |tx| Box::pin(async move { repo.create_in(tx, &row).await }))
                .await
                .unwrap();
        }
        let (status, headers, body) = send_raw(
            &world,
            Who::Admin,
            Method::GET,
            "/api/v1/games/export.csv",
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(
            headers[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with("text/csv")
        );
        assert!(
            headers[header::CONTENT_DISPOSITION]
                .to_str()
                .unwrap()
                .starts_with("attachment")
        );
        let lines: Vec<&str> = body.split("\r\n").filter(|l| !l.is_empty()).collect();
        assert!(lines[0].starts_with("name,slug,source,"), "{body}");
        assert_eq!(lines.len(), 1 + names.len());
        for expected in [
            "'=SUM(A1:A2),csv-0,",
            "'+cmd,csv-1,",
            "'-cmd,csv-2,",
            "'@home,csv-3,",
            "\"Plain, \"\"quoted\"\" game\",csv-4,",
            "Fine,csv-5,",
        ] {
            assert!(
                lines.iter().any(|l| l.starts_with(expected)),
                "{expected} in {body}"
            );
        }
        assert!(body.contains("'=Evil; Fine"), "{body}");
        assert!(
            !body.split("\r\n").any(|line| line
                .split(',')
                .any(|cell| cell.starts_with(['=', '+', '@']))),
            "an unescaped formula cell in {body}"
        );
    })
    .await;
}

fn empty_bundle(_: &Ctx) -> Value {
    bundle(&[])
}

fn shared_doc(_: &Ctx) -> Value {
    json!({
        "kind": "gameweaver-profile", "schema_version": 1,
        "game": { "slug": "profile-game" },
        "profile": { "kind": "shared", "name": "Imported" },
        "definition": shared_overlay(),
    })
}

fn shared_with_extra_args(_: &Ctx) -> Value {
    json!({
        "kind": "gameweaver-profile", "schema_version": 1,
        "game": { "slug": "profile-game" },
        "profile": { "kind": "shared", "name": "Args" },
        "definition": {
            "schema_version": 1,
            "launch": [{ "step": "server", "extra_args": ["-extra"] }],
        },
    })
}

fn shared_unknown_game(_: &Ctx) -> Value {
    json!({
        "kind": "gameweaver-profile", "schema_version": 1,
        "game": { "slug": "nowhere" },
        "profile": { "kind": "shared", "name": "Lost" },
        "definition": shared_overlay(),
    })
}

fn default_doc(_: &Ctx) -> Value {
    json!({
        "kind": "gameweaver-profile", "schema_version": 1,
        "game": { "slug": "profile-game" },
        "profile": { "kind": "default", "name": "Default" },
        "definition": default_definition(),
    })
}

fn legacy_doc(_: &Ctx) -> Value {
    serde_json::from_str(LEGACY).unwrap()
}

fn garbage(_: &Ctx) -> Value {
    json!({ "unrelated": true })
}

#[tokio::test(flavor = "multi_thread")]
async fn every_route_has_allow_deny_and_not_found_rows() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        seed(&world).await;
        let (ok, unauth, forbidden, hidden, invalid) = (
            StatusCode::OK,
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
            StatusCode::NOT_FOUND,
            StatusCode::BAD_REQUEST,
        );
        let row =
            |m: Method, p: &'static str, who: Who, rel: Relation, expect: StatusCode| -> Case {
                case(m, p, who, rel, expect)
            };
        let profile = "/api/v1/profiles/{profile}/export";
        let game: &'static str = Box::leak(format!("/api/v1/games/{GAME}/export").into_boxed_str());
        let unknown_game: &'static str =
            Box::leak(format!("/api/v1/games/{UNKNOWN_GAME}/export").into_boxed_str());
        let csv = "/api/v1/games/export.csv";
        let (live, dry) = (IMPORT, "/api/v1/portable/import?dry_run=true");
        let mut cases: Vec<Case> = Vec::new();

        // Reads: global view verbs; every signed-in role sees every profile and game.
        for (who, expect) in [
            (Who::Admin, ok),
            (Who::Operator, ok),
            (Who::Owner, ok),
            (Who::Unrelated, ok),
            (Who::ServiceAccount, ok),
            (Who::Granted(gw_server::rbac::catalog::Level::View), ok),
            (Who::Anonymous, unauth),
            (Who::Disabled, unauth),
        ] {
            cases.push(row(Method::GET, profile, who, Relation::Own, expect));
            cases.push(row(Method::GET, profile, who, Relation::Other, expect));
            cases.push(row(Method::GET, game, who, Relation::Own, expect));
            cases.push(row(Method::GET, csv, who, Relation::Own, expect));
        }
        for who in [Who::Admin, Who::Operator, Who::Unrelated, Who::Owner] {
            cases.push(row(Method::GET, profile, who, Relation::Unknown, hidden));
            cases.push(row(
                Method::GET,
                UNKNOWN_PROFILE,
                who,
                Relation::Own,
                hidden,
            ));
            cases.push(row(Method::GET, unknown_game, who, Relation::Own, hidden));
        }
        for path in [UNKNOWN_PROFILE, unknown_game] {
            cases.push(row(
                Method::GET,
                path,
                Who::Anonymous,
                Relation::Own,
                unauth,
            ));
        }

        // Imports of games, bundles, default profiles and original exports: game.manage.
        for (path, body) in [
            (dry, empty_bundle as fn(&Ctx) -> Value),
            (dry, default_doc),
            (dry, legacy_doc),
            (live, empty_bundle),
        ] {
            for (who, expect) in [
                (Who::Admin, ok),
                (Who::Operator, forbidden),
                (Who::Owner, forbidden),
                (Who::Unrelated, forbidden),
                (Who::ServiceAccount, forbidden),
                (Who::Anonymous, unauth),
                (Who::Disabled, unauth),
            ] {
                cases.push(row(Method::POST, path, who, Relation::Own, expect).with_body(body));
            }
        }

        // Shared profiles: profile.edit; free-form arguments also need settings.manage.
        for (who, expect) in [
            (Who::Admin, ok),
            (Who::Operator, ok),
            (Who::Owner, forbidden),
            (Who::Unrelated, forbidden),
            (Who::ServiceAccount, forbidden),
            (Who::Anonymous, unauth),
            (Who::Disabled, unauth),
        ] {
            cases.push(row(Method::POST, dry, who, Relation::Own, expect).with_body(shared_doc));
        }
        cases.push(
            row(Method::POST, dry, Who::Admin, Relation::Own, ok).with_body(shared_with_extra_args),
        );
        cases.push(
            row(Method::POST, dry, Who::Operator, Relation::Own, forbidden)
                .with_body(shared_with_extra_args),
        );

        // Not found and malformed.
        for who in [Who::Admin, Who::Operator] {
            cases.push(
                row(Method::POST, dry, who, Relation::Own, hidden).with_body(shared_unknown_game),
            );
        }
        cases.push(row(Method::POST, dry, Who::Admin, Relation::Own, invalid).with_body(garbage));
        cases.push(
            row(
                Method::POST,
                "/api/v1/portable/import?bogus=1",
                Who::Admin,
                Relation::Own,
                invalid,
            )
            .with_body(empty_bundle),
        );
        authz_cases(&world, &cases).await;
    })
    .await;
}

/// The default definition in the text form the server stores.
fn stored_default() -> String {
    let definition = gw_gamedef::Definition::from_json(&default_definition().to_string()).unwrap();
    serde_json::to_string(&definition).unwrap()
}

/// The shared overlay in the text form the server stores.
fn stored_overlay() -> String {
    let overlay = gw_gamedef::ProfileOverlay::from_json(&shared_overlay().to_string()).unwrap();
    serde_json::to_string(&overlay).unwrap()
}
