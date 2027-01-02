//! The profiles API: creation rules, optimistic concurrency, size limits, the effective-config
//! preview with provenance, per-profile grants, cleanup and the allow, deny and not-found rows
//! of every route.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness, woven_support};

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use auth_support::Call;
use authz::{Case, Ctx, Relation, Who, World, authz_cases, case, insert_grant};
use axum::http::{HeaderValue, Method, StatusCode, header};
use gw_db::Db;
use gw_db::repo::game_servers::{GameServerRepo, GameServerRow, SqlGameServerRepo};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::grants::GrantPrincipal;
use gw_db::repo::profiles::{ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_server::catalog::profiles::{ProfileCleanup, ProfileUsage, ProfileUsages, UsageFuture};
use gw_server::jobs::clock::SystemClock;
use gw_server::jobs::{Job, JobContext, JobDeps};
use gw_server::rbac::catalog::Level;
use gw_server::servers::service::ServerSources;
use gw_server::settings::Settings;
use harness::with_each_backend;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use woven_support::rig;

const PROFILES: &str = "/api/v1/profiles";
const UNKNOWN: &str = "/api/v1/profiles/00000000-0000-7000-8000-00000000dead";
const GAME: &str = "00000000-0000-7000-8000-0000000000aa";
const OLD: &str = "2020-01-01T00:00:00.000Z";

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
                    { "category": "Server", "key": "Motd", "value": "Welcome" }
                ]
            },
            { "key": "notes", "kind": "config_file", "content": "raw", "path_linux": "notes.txt" }
        ],
        "launch": [{
            "key": "server", "executable": "bin/server",
            "args": ["-port", "{{gw.game_port}}"],
            "options": [{ "key": "log", "args": ["-log"], "enabled": true }]
        }],
        "ports": { "ports": [{ "role": "game", "protocol": "udp" }] }
    })
}

fn shared_overlay() -> Value {
    json!({
        "schema_version": 1,
        "resources": [{
            "key": "game-ini",
            "items": [{ "category": "Server", "key": "Motd", "value": "Shared hello" }]
        }]
    })
}

fn server_overlay() -> Value {
    json!({
        "schema_version": 1,
        "resources": [{
            "key": "game-ini",
            "items": [{ "category": "Server", "key": "Name", "value": "Mine {{gw.server_name}}" }]
        }],
        "launch": [{ "step": "server", "options": { "log": false } }]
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

fn profile_row(id: &str, kind: &str, name: &str, document: &Value) -> ProfileRow {
    ProfileRow {
        id: id.to_owned(),
        game_id: GAME.to_owned(),
        kind: kind.to_owned(),
        name: name.to_owned(),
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

async fn insert_profile(db: &Db, row: ProfileRow) {
    let repo = SqlProfileRepo::new(db.clone());
    db.tx(move |tx| Box::pin(async move { repo.create_in(tx, &row).await }))
        .await
        .unwrap();
}

/// The game with its default profile, and a shared profile for each of the world's own and
/// other entities.
async fn seed(world: &World) -> String {
    let db = world.db().clone();
    let (games, game) = (SqlGameRepo::new(db.clone()), game_row());
    db.tx(move |tx| Box::pin(async move { games.create_in(tx, &game).await }))
        .await
        .unwrap();
    let default_id = gw_db::new_id();
    insert_profile(
        &db,
        profile_row(&default_id, "default", "Default", &default_definition()),
    )
    .await;
    for (id, name) in [
        (&world.entities.profile_own, "Own"),
        (&world.entities.profile_other, "Other"),
    ] {
        insert_profile(&db, profile_row(id, "shared", name, &shared_overlay())).await;
    }
    default_id
}

/// A server of the game that runs with the shared profile `shared`.
async fn insert_server(db: &Db, id: &str, host: &str, owner: &str, shared: &str) {
    let row = GameServerRow {
        id: id.to_owned(),
        name: format!("server {}", &id[..8]),
        owner_id: Some(owner.to_owned()),
        host_id: host.to_owned(),
        game_id: GAME.to_owned(),
        override_profile_id: gw_db::new_id(),
        shared_profile_id: Some(shared.to_owned()),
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
    let own = profile_row(
        &row.override_profile_id,
        "server",
        "Override",
        &server_overlay(),
    );
    insert_profile(db, own).await;
    let servers = SqlGameServerRepo::new(db.clone());
    db.tx(move |tx| Box::pin(async move { servers.create_in(tx, &row).await }))
        .await
        .unwrap();
}

async fn send_with(
    world: &World,
    who: Who,
    method: Method,
    path: &str,
    body: Option<Value>,
    headers: &[(header::HeaderName, &str)],
) -> (StatusCode, Value, axum::http::HeaderMap) {
    let mut call = Call::new(method, path).ip(81);
    if let Some(cookie) = world.session_for(who).await {
        call = call.cookie(&cookie);
    }
    if let Some(body) = body {
        call = call.json(body);
    }
    let mut request = call.build();
    for (name, value) in headers {
        request
            .headers_mut()
            .insert(name.clone(), HeaderValue::from_str(value).unwrap());
    }
    let reply = world.app.send(request).await;
    (reply.status, reply.body, reply.headers)
}

async fn send(
    world: &World,
    who: Who,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (status, body, _) = send_with(world, who, method, path, body, &[]).await;
    (status, body)
}

async fn create(
    world: &World,
    who: Who,
    kind: &str,
    name: &str,
    document: Value,
) -> (StatusCode, Value) {
    send(
        world,
        who,
        Method::POST,
        PROFILES,
        Some(json!({ "game_id": GAME, "kind": kind, "name": name, "definition": document })),
    )
    .await
}

fn path_of(profile: &Value) -> String {
    format!("{PROFILES}/{}", profile["id"].as_str().unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_game_gets_one_default_profile() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let game = game_row();
        let (games, row) = (SqlGameRepo::new(world.db().clone()), game.clone());
        world
            .db()
            .tx(move |tx| Box::pin(async move { games.create_in(tx, &row).await }))
            .await
            .unwrap();
        let (status, first) = create(
            &world,
            Who::Admin,
            "default",
            "Default",
            default_definition(),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{first}");
        assert_eq!(first["kind"], "default");
        let (_, game_after) = send(
            &world,
            Who::Admin,
            Method::GET,
            &format!("/api/v1/games/{GAME}"),
            None,
        )
        .await;
        assert_eq!(game_after["default_profile_id"], first["id"]);
        let (status, again) = create(
            &world,
            Who::Admin,
            "default",
            "Second",
            default_definition(),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{again}");
        // An operator holds profile.edit but not game.manage.
        let (status, _) = create(
            &world,
            Who::Operator,
            "default",
            "Third",
            default_definition(),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        // A shared profile needs the game's default to exist and validate against it.
        let (status, _) = create(&world, Who::Operator, "shared", "Hard", shared_overlay()).await;
        assert_eq!(status, StatusCode::CREATED);
        let (status, _) = create(
            &world,
            Who::Operator,
            "shared",
            "Broken",
            json!({ "schema_version": 1, "stop": {} }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = create(&world, Who::Admin, "server", "Mine", server_overlay()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shared_profile_needs_a_default_first() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let (games, row) = (SqlGameRepo::new(world.db().clone()), game_row());
        world
            .db()
            .tx(move |tx| Box::pin(async move { games.create_in(tx, &row).await }))
            .await
            .unwrap();
        let (status, body) = create(&world, Who::Admin, "shared", "Early", shared_overlay()).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_second_patch_with_the_same_version_gets_412() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        seed(&world).await;
        let (status, profile) = create(
            &world,
            Who::Operator,
            "shared",
            "Versioned",
            shared_overlay(),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{profile}");
        let path = path_of(&profile);
        let (status, read, headers) =
            send_with(&world, Who::Operator, Method::GET, &path, None, &[]).await;
        assert_eq!(status, StatusCode::OK);
        let etag = headers
            .get(header::ETAG)
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        assert_eq!(etag, "\"1\"");
        assert_eq!(read["version"], 1);

        let rename = |name: &str| Some(json!({ "name": name }));
        let (status, first, headers) = send_with(
            &world,
            Who::Operator,
            Method::PATCH,
            &path,
            rename("First"),
            &[(header::IF_MATCH, &etag)],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{first}");
        assert_eq!(first["version"], 2);
        assert_eq!(headers.get(header::ETAG).unwrap(), "\"2\"");

        let (status, second, headers) = send_with(
            &world,
            Who::Operator,
            Method::PATCH,
            &path,
            rename("Second"),
            &[(header::IF_MATCH, &etag)],
        )
        .await;
        assert_eq!(status, StatusCode::PRECONDITION_FAILED, "{second}");
        assert_eq!(second["code"], "version_conflict");
        assert_eq!(second["current"]["name"], "First");
        assert_eq!(second["current"]["version"], 2);
        assert_eq!(headers.get(header::ETAG).unwrap(), "\"2\"");

        // expected_version in the body works the same, and one of the two is required.
        let (status, _) = send(
            &world,
            Who::Operator,
            Method::PATCH,
            &path,
            Some(json!({ "name": "Third", "expected_version": 1 })),
        )
        .await;
        assert_eq!(status, StatusCode::PRECONDITION_FAILED);
        let (status, ok) = send(
            &world,
            Who::Operator,
            Method::PATCH,
            &path,
            Some(json!({ "name": "Third", "expected_version": 2 })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{ok}");
        let (status, body) = send(
            &world,
            Who::Operator,
            Method::PATCH,
            &path,
            rename("Fourth"),
        )
        .await;
        assert_eq!(status, StatusCode::PRECONDITION_REQUIRED, "{body}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_review_mark_can_only_be_cleared() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        seed(&world).await;
        let (status, profile) =
            create(&world, Who::Operator, "shared", "Marked", shared_overlay()).await;
        assert_eq!(status, StatusCode::CREATED, "{profile}");
        assert_eq!(profile["origin"], "native");
        assert_eq!(profile["review_required"], false);
        let path = path_of(&profile);

        // Mark it as a converted profile the way an import does.
        let repo = SqlProfileRepo::new(db.clone());
        let mut row = repo.get(profile["id"].as_str().unwrap()).await.unwrap();
        row.origin = "legacy".into();
        row.review_required = true;
        let expected = row.version;
        db.tx(move |tx| Box::pin(async move { repo.update_in(tx, &row, expected).await }))
            .await
            .unwrap();

        let (status, body) = send(
            &world,
            Who::Operator,
            Method::PATCH,
            &path,
            Some(json!({ "review_required": true, "expected_version": 2 })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let (status, view) = send(&world, Who::Operator, Method::GET, &path, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(view["review_required"], true);

        let (status, body) = send(
            &world,
            Who::Operator,
            Method::PATCH,
            &path,
            Some(json!({ "review_required": false, "expected_version": 2 })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["review_required"], false);
        assert_eq!(body["origin"], "legacy");
    })
    .await;
}

async fn set_limit(settings: &Settings, bytes: i64) {
    let change = BTreeMap::from([("profiles.max_file_bytes".to_owned(), json!(bytes))]);
    let prepared = settings.prepare(&change).map_err(|_| ()).unwrap();
    settings.apply(prepared, None).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_oversize_raw_file_gets_413_with_the_limit() {
    with_each_backend(|db, _| async move {
        let (world, settings) = rig(db).await;
        seed(&world).await;
        set_limit(&settings, 1024).await;
        let big = json!({
            "schema_version": 1,
            "resources": [{
                "key": "notes",
                "items": [
                    { "key": "a", "value": "x".repeat(600) },
                    { "key": "b", "value": "y".repeat(600) }
                ]
            }]
        });
        let (status, body) = create(&world, Who::Admin, "shared", "Big", big).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body}");
        assert!(body["message"].as_str().unwrap().contains("1024"), "{body}");
        // A document over the limit is refused even when no raw file is large.
        let wide = json!({
            "schema_version": 1,
            "resources": [{
                "key": "game-ini",
                "items": (0..40).map(|n| json!({
                    "category": "Server", "key": format!("Key{n:02}"), "value": "v".repeat(40)
                })).collect::<Vec<_>>()
            }]
        });
        let (status, body) = create(&world, Who::Admin, "shared", "Wide", wide).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body}");
        set_limit(&settings, 10 * 1024 * 1024).await;
        let (status, _) = create(&world, Who::Admin, "shared", "Fine", shared_overlay()).await;
        assert_eq!(status, StatusCode::CREATED);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_preview_shows_each_layer_with_its_provenance() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        seed(&world).await;
        let (status, shared) =
            create(&world, Who::Admin, "shared", "Shared", shared_overlay()).await;
        assert_eq!(status, StatusCode::CREATED, "{shared}");
        let (status, preview) = send(
            &world,
            Who::Operator,
            Method::POST,
            &format!("{PROFILES}/preview"),
            Some(json!({
                "game_id": GAME,
                "shared_profile_id": shared["id"],
                "override": server_overlay(),
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{preview}");
        assert_eq!(preview["issues"], json!([]));
        let resolved = &preview["resolved"];
        let ini = resolved["resources"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["key"] == "game-ini")
            .unwrap();
        let item = |key: &str| {
            ini["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|i| i["item"]["key"] == key)
                .unwrap()
                .clone()
        };
        assert_eq!(item("Motd")["item"]["value"], "Shared hello");
        assert_eq!(item("Motd")["provenance"], "shared_profile");
        assert_eq!(item("Name")["item"]["value"], "Mine {{gw.server_name}}");
        assert_eq!(item("Name")["provenance"], "server_override");
        // Secrets stay placeholders.
        assert_eq!(item("Password")["item"]["value"], "{{gw.password}}");
        assert_eq!(item("Password")["provenance"], "game_default");
        let step = &resolved["launch"][0];
        assert_eq!(step["step"]["options"][0]["enabled"], false);
        assert_eq!(step["options"][0]["provenance"], "server_override");
        assert_eq!(step["extra_args_provenance"], "game_default");

        // No shared profile and no override is the game default.
        let (status, plain) = send(
            &world,
            Who::Operator,
            Method::POST,
            &format!("{PROFILES}/preview"),
            Some(json!({ "game_id": GAME })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{plain}");
        let motd = plain["resolved"]["resources"][0]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["item"]["key"] == "Motd")
            .unwrap();
        assert_eq!(motd["provenance"], "game_default");

        // An invalid override is reported, not stored.
        let (status, bad) = send(
            &world,
            Who::Operator,
            Method::POST,
            &format!("{PROFILES}/preview"),
            Some(json!({ "game_id": GAME, "override": { "schema_version": 1, "stop": {} } })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_grant_on_one_profile_does_not_reveal_another() {
    with_each_backend(|db, _| async move {
        let (mut world, _) = rig(db).await;
        seed(&world).await;
        let (a, b) = (
            world.entities.profile_own.clone(),
            world.entities.profile_other.clone(),
        );
        let (member, _) = world.add_user("profile-reader", &[], &[]).await;
        insert_grant(
            world.db(),
            GrantPrincipal::User(member.id.clone()),
            &Level::View.stored(),
            "profile",
            &a,
        )
        .await;
        let who = Who::Named("profile-reader");
        let (status, body) = send(&world, who, Method::GET, &format!("{PROFILES}/{a}"), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, _) = send(&world, who, Method::GET, &format!("{PROFILES}/{b}"), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = send(
            &world,
            who,
            Method::PATCH,
            &format!("{PROFILES}/{b}"),
            Some(json!({ "name": "x", "expected_version": 1 })),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        // The list holds only what the grant reaches.
        let (status, list) = send(&world, who, Method::GET, PROFILES, None).await;
        assert_eq!(status, StatusCode::OK);
        let ids: Vec<&str> = list["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, [a.as_str()]);
        // View does not allow changes.
        let (status, _) = send(
            &world,
            who,
            Method::PATCH,
            &format!("{PROFILES}/{a}"),
            Some(json!({ "name": "x", "expected_version": 1 })),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn extra_args_in_a_shared_profile_need_settings_manage() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        seed(&world).await;
        let extra = json!({
            "schema_version": 1,
            "launch": [{ "step": "server", "extra_args": ["-debug"] }]
        });
        let (status, body) = create(&world, Who::Operator, "shared", "Extra", extra.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        let (status, body) = create(&world, Who::Admin, "shared", "Extra", extra).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        // The same applies when an operator edits an existing profile.
        let (_, plain) = create(&world, Who::Operator, "shared", "Plain", shared_overlay()).await;
        let (status, body) = send(
            &world,
            Who::Operator,
            Method::PATCH,
            &path_of(&plain),
            Some(json!({
                "expected_version": 1,
                "definition": { "schema_version": 1, "launch": [{ "step": "server", "extra_args": ["-x"] }] }
            })),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    })
    .await;
}

#[derive(Debug)]
struct InUse(Mutex<Vec<String>>);

impl ProfileUsage for InUse {
    fn profile_ids_in_use(&self) -> UsageFuture<'_> {
        Box::pin(async move { Ok(self.0.lock().unwrap().clone()) })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_profile_in_use_cannot_be_deleted_and_clones_are_owned() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        seed(&world).await;
        let (_, busy) = create(&world, Who::Operator, "shared", "Busy", shared_overlay()).await;
        ProfileUsages::register(Arc::new(InUse(Mutex::new(vec![
            busy["id"].as_str().unwrap().to_owned(),
        ]))));
        let (status, body) =
            send(&world, Who::Operator, Method::DELETE, &path_of(&busy), None).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], "profile_in_use");

        let (status, copy) = send(
            &world,
            Who::Operator,
            Method::POST,
            &format!("{}/clone", path_of(&busy)),
            Some(json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{copy}");
        assert_eq!(copy["name"], "Busy (copy)");
        assert_eq!(copy["definition"], busy["definition"]);
        assert_eq!(copy["owner_id"], world.operator.0.id);
        let (status, _) = send(&world, Who::Operator, Method::DELETE, &path_of(&copy), None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = send(&world, Who::Operator, Method::GET, &path_of(&copy), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_cleanup_job_removes_only_unused_old_opted_in_shared_profiles() {
    with_each_backend(|db, _| async move {
        let (world, settings) = rig(db.clone()).await;
        seed(&world).await;
        let row = |name: &str, auto: bool, updated: &str| {
            let mut row = profile_row(&gw_db::new_id(), "shared", name, &shared_overlay());
            row.allow_auto_delete = auto;
            row.updated_at = updated.to_owned();
            row
        };
        let (stale, used, fresh, kept) = (
            row("stale", true, OLD),
            row("used", true, OLD),
            row("fresh", true, "2999-01-01T00:00:00.000Z"),
            row("kept", false, OLD),
        );
        for r in [&stale, &used, &fresh, &kept] {
            insert_profile(&db, r.clone()).await;
        }
        ProfileUsages::register(Arc::new(InUse(Mutex::new(vec![used.id.clone()]))));
        let app = &world.app.state;
        let deps = JobDeps::new(db.clone(), Arc::clone(&app.config), Arc::clone(&app.auth))
            .unwrap()
            .with_settings(Some(Arc::clone(&settings)));
        let job = ProfileCleanup::new(&deps);
        let ctx = JobContext {
            run_id: "test".into(),
            cancel: CancellationToken::new(),
            progress: gw_server::jobs::Progress::detached(),
            input: serde_json::Value::Null,
            clock: Arc::new(SystemClock),
        };
        let report = job.run(&ctx).await.unwrap();
        assert!(report.message.starts_with("1 "), "{}", report.message);
        let repo = SqlProfileRepo::new(db.clone());
        assert!(repo.get(&stale.id).await.is_err());
        for survivor in [&used, &fresh, &kept] {
            assert!(repo.get(&survivor.id).await.is_ok(), "{}", survivor.name);
        }
        // Switched off, nothing is removed.
        let change = BTreeMap::from([("profiles.auto_cleanup".to_owned(), json!(false))]);
        let prepared = settings.prepare(&change).map_err(|_| ()).unwrap();
        settings.apply(prepared, None).await.unwrap();
        let again = row("again", true, OLD);
        insert_profile(&db, again.clone()).await;
        job.run(&ctx).await.unwrap();
        assert!(repo.get(&again.id).await.is_ok());
    })
    .await;
}

/// Number of servers per profile name, as the list answers it.
async fn server_counts(world: &World, who: Who, query: &str) -> BTreeMap<String, i64> {
    let (status, list) = send(world, who, Method::GET, &format!("{PROFILES}{query}"), None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    list["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["kind"] != "server")
        .map(|p| {
            (
                p["name"].as_str().unwrap().to_owned(),
                p["server_count"].as_i64().unwrap(),
            )
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_list_counts_the_servers_of_each_profile() {
    with_each_backend(|db, _| async move {
        let (mut world, _) = rig(db.clone()).await;
        let default_id = seed(&world).await;
        let (used, unused) = (
            world.entities.profile_own.clone(),
            world.entities.profile_other.clone(),
        );
        ProfileUsages::register(Arc::new(ServerSources::new(db.clone())));
        let named = |pairs: &[(&str, i64)]| -> BTreeMap<String, i64> {
            pairs.iter().map(|(n, c)| ((*n).to_owned(), *c)).collect()
        };
        assert_eq!(
            server_counts(&world, Who::Admin, "").await,
            named(&[("Default", 0), ("Own", 0), ("Other", 0)])
        );

        for (id, host, owner) in [
            (
                &world.entities.server_own,
                &world.entities.host_own,
                &world.owner.0.id,
            ),
            (
                &world.entities.server_other,
                &world.entities.host_other,
                &world.other_owner.0.id,
            ),
        ] {
            insert_server(&db, id, host, owner, &used).await;
        }
        assert_eq!(
            server_counts(&world, Who::Admin, "").await,
            named(&[("Default", 2), ("Own", 2), ("Other", 0)])
        );
        assert_eq!(
            server_counts(&world, Who::Admin, "?filter%5Bin_use%5D=true").await,
            named(&[("Default", 2), ("Own", 2)])
        );
        assert_eq!(
            server_counts(&world, Who::Admin, "?filter%5Bin_use%5D=false").await,
            named(&[("Other", 0)])
        );
        let (status, _) = send(
            &world,
            Who::Admin,
            Method::GET,
            &format!("{PROFILES}?filter%5Bin_use%5D=yes"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        // A view grant on one profile shows its number, and nothing about the other profiles.
        let (member, _) = world.add_user("profile-reader", &[], &[]).await;
        insert_grant(
            world.db(),
            GrantPrincipal::User(member.id.clone()),
            &Level::View.stored(),
            "profile",
            &used,
        )
        .await;
        assert_eq!(
            server_counts(&world, Who::Named("profile-reader"), "").await,
            named(&[("Own", 2)])
        );

        // The delete check follows the rule the list counts by.
        for (id, expected) in [
            (&default_id, StatusCode::CONFLICT),
            (&used, StatusCode::CONFLICT),
            (&unused, StatusCode::NO_CONTENT),
        ] {
            let path = format!("{PROFILES}/{id}");
            let (status, body) = send(&world, Who::Admin, Method::DELETE, &path, None).await;
            assert_eq!(status, expected, "{body}");
        }
    })
    .await;
}

fn new_shared(ctx: &Ctx) -> Value {
    json!({
        "game_id": GAME, "kind": "shared",
        "name": format!("Route {}", ctx.unique), "definition": shared_overlay()
    })
}

fn stale_rename(ctx: &Ctx) -> Value {
    json!({ "name": format!("Renamed {}", ctx.unique), "expected_version": 1 })
}

fn preview_body(_: &Ctx) -> Value {
    json!({ "game_id": GAME })
}

fn clone_body(ctx: &Ctx) -> Value {
    json!({ "name": format!("Copy {}", ctx.unique) })
}

#[tokio::test(flavor = "multi_thread")]
async fn profile_routes_allow_deny_and_hide() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        seed(&world).await;
        let (ok, created, gone, unauth, forbidden, hidden, stale) = (
            StatusCode::OK,
            StatusCode::CREATED,
            StatusCode::NO_CONTENT,
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
            StatusCode::NOT_FOUND,
            StatusCode::PRECONDITION_FAILED,
        );
        let own = "/api/v1/profiles/{profile}";
        let clone_path = "/api/v1/profiles/{profile}/clone";
        let preview = "/api/v1/profiles/preview";
        let row = |m: Method, p: &'static str, who: Who, rel: Relation, expect: StatusCode| {
            case(m, p, who, rel, expect)
        };
        let mut cases: Vec<Case> = Vec::new();

        // Reads.
        for (who, expect) in [
            (Who::Admin, ok),
            (Who::Operator, ok),
            (Who::Owner, ok),
            (Who::Unrelated, ok),
            (Who::ServiceAccount, ok),
            (Who::Anonymous, unauth),
            (Who::Disabled, unauth),
        ] {
            cases.push(row(Method::GET, PROFILES, who, Relation::Own, expect));
            cases.push(row(Method::GET, own, who, Relation::Own, expect));
        }
        for (who, expect) in [
            (Who::Granted(Level::View), ok),
            (Who::Granted(Level::Configure), ok),
            (Who::Granted(Level::Start), ok),
        ] {
            cases.push(row(Method::GET, own, who, Relation::Own, expect));
        }
        for who in [Who::Admin, Who::Operator, Who::Unrelated] {
            cases.push(row(Method::GET, UNKNOWN, who, Relation::Own, hidden));
        }
        cases.push(row(
            Method::GET,
            UNKNOWN,
            Who::Anonymous,
            Relation::Own,
            unauth,
        ));

        // Preview.
        for (who, expect) in [
            (Who::Admin, ok),
            (Who::Operator, ok),
            (Who::Owner, ok),
            (Who::Unrelated, ok),
            (Who::ServiceAccount, ok),
            (Who::Anonymous, unauth),
            (Who::Disabled, unauth),
        ] {
            cases.push(
                row(Method::POST, preview, who, Relation::Own, expect).with_body(preview_body),
            );
        }
        cases.push(
            row(Method::POST, preview, Who::Admin, Relation::Own, hidden)
                .with_body(|_| json!({ "game_id": "00000000-0000-7000-8000-00000000dead" })),
        );

        // Create.
        for (who, expect) in [
            (Who::Admin, created),
            (Who::Operator, created),
            (Who::Owner, forbidden),
            (Who::Unrelated, forbidden),
            (Who::ServiceAccount, forbidden),
            (Who::Anonymous, unauth),
            (Who::Disabled, unauth),
        ] {
            cases.push(
                row(Method::POST, PROFILES, who, Relation::Own, expect).with_body(new_shared),
            );
        }
        cases.push(
            row(
                Method::POST,
                PROFILES,
                Who::Admin,
                Relation::Own,
                StatusCode::BAD_REQUEST,
            )
            .with_body(|_| json!({ "game_id": GAME, "name": "x", "definition": {} })),
        );

        // Changes: the owner goes first with the current version; later authorized callers
        // reach the version check and get 412.
        for (who, expect) in [
            (Who::Owner, ok),
            (Who::Operator, stale),
            (Who::Admin, stale),
            (Who::Granted(Level::Edit), stale),
            (Who::Granted(Level::Configure), stale),
            (Who::Granted(Level::View), forbidden),
            (Who::Granted(Level::Start), forbidden),
            (Who::Unrelated, forbidden),
            (Who::ServiceAccount, forbidden),
            (Who::Anonymous, unauth),
            (Who::Disabled, unauth),
        ] {
            cases.push(row(Method::PATCH, own, who, Relation::Own, expect).with_body(stale_rename));
        }
        cases.push(
            row(Method::PATCH, UNKNOWN, Who::Admin, Relation::Own, hidden).with_body(stale_rename),
        );
        cases.push(
            row(Method::PATCH, UNKNOWN, Who::Operator, Relation::Own, hidden)
                .with_body(stale_rename),
        );
        // Another owner's profile: visible through the global view verb, not editable.
        cases.push(
            row(
                Method::PATCH,
                "/api/v1/profiles/{profile}",
                Who::Owner,
                Relation::Other,
                forbidden,
            )
            .with_body(stale_rename),
        );
        cases.push(row(
            Method::DELETE,
            "/api/v1/profiles/{profile}",
            Who::Owner,
            Relation::Other,
            forbidden,
        ));

        // Clones.
        for (who, expect) in [
            (Who::Admin, created),
            (Who::Operator, created),
            (Who::Owner, forbidden),
            (Who::Granted(Level::View), forbidden),
            (Who::Unrelated, forbidden),
            (Who::ServiceAccount, forbidden),
            (Who::Anonymous, unauth),
            (Who::Disabled, unauth),
        ] {
            cases.push(
                row(Method::POST, clone_path, who, Relation::Own, expect).with_body(clone_body),
            );
        }
        cases.push(
            row(
                Method::POST,
                "/api/v1/profiles/00000000-0000-7000-8000-00000000dead/clone",
                Who::Admin,
                Relation::Own,
                hidden,
            )
            .with_body(clone_body),
        );

        // Deletes last: the owner's delete removes the profile the rows above address.
        for (who, expect) in [
            (Who::Granted(Level::View), forbidden),
            (Who::Granted(Level::Start), forbidden),
            (Who::Unrelated, forbidden),
            (Who::ServiceAccount, forbidden),
            (Who::Anonymous, unauth),
            (Who::Disabled, unauth),
            (Who::Owner, gone),
        ] {
            cases.push(row(Method::DELETE, own, who, Relation::Own, expect));
        }
        cases.push(row(
            Method::DELETE,
            UNKNOWN,
            Who::Admin,
            Relation::Own,
            hidden,
        ));
        cases.push(row(
            Method::DELETE,
            UNKNOWN,
            Who::Operator,
            Relation::Own,
            hidden,
        ));
        authz_cases(&world, &cases).await;
    })
    .await;
}

/// A document of about 3 MiB: over the 2 MiB `http.body_limit_bytes` default, under the 10 MiB
/// profile limit.
fn large_document() -> Value {
    json!({
        "schema_version": 1,
        "resources": [{
            "key": "notes",
            "items": (0..48).map(|n| json!({
                "key": format!("part{n}"), "value": "x".repeat(60_000)
            })).collect::<Vec<_>>()
        }]
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn profile_requests_accept_bodies_up_to_the_profile_limit_only() {
    with_each_backend(|db, _| async move {
        let (world, settings) = rig(db).await;
        seed(&world).await;

        let (status, created) =
            create(&world, Who::Admin, "shared", "Large", large_document()).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let path = path_of(&created);

        let (status, patched) = send(
            &world,
            Who::Admin,
            Method::PATCH,
            &path,
            Some(json!({ "definition": large_document(), "expected_version": 1 })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{patched}");

        let (status, preview) = send(
            &world,
            Who::Admin,
            Method::POST,
            &format!("{PROFILES}/preview"),
            Some(json!({ "game_id": GAME, "override": large_document() })),
        )
        .await;
        assert_ne!(status, StatusCode::PAYLOAD_TOO_LARGE, "{preview}");

        // The route limit is the setting: a body over it is refused before parsing.
        set_limit(&settings, 2 * 1024 * 1024).await;
        let (status, _) = create(&world, Who::Admin, "shared", "Larger", large_document()).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);

        // Other routes keep the global limit even with an oversize profile document.
        let (status, _) = send(
            &world,
            Who::Admin,
            Method::POST,
            &format!("{path}/clone"),
            Some(json!({ "name": "x".repeat(3 * 1024 * 1024) })),
        )
        .await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    })
    .await;
}
