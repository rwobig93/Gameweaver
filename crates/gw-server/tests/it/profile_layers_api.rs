//! The three profile layers through the API: who may write each kind of patch on every route
//! that stores or assigns a profile, linking a game to the catalog and back, what a catalog
//! update changes for a server, and what a host gets of a changed process.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness, woven_session, woven_support};

use std::collections::BTreeSet;
use std::time::Duration;

use auth_support::Call;
use authz::Relation::{Own, Unknown};
use authz::{Ctx, Who, World, authz_cases, case};
use axum::http::{Method, StatusCode};
use gw_db::Db;
use gw_db::repo::discovery_reports::{
    DiscoveryReportRepo, DiscoveryReportRow, STATE_PENDING, SqlDiscoveryReportRepo,
};
use gw_db::repo::game_servers::{
    GameServerRepo, GameServerRow, HostProfile, Ports, SqlGameServerRepo,
};
use gw_db::repo::games::{GameManager, GameRepo, GameRow, MANAGED_UPSTREAM, SqlGameRepo};
use gw_db::repo::port_allocations::{PortAllocation, PortAllocationRepo, SqlPortAllocationRepo};
use gw_db::repo::profiles::{ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_gamedef::AdminKind;
use gw_protocol::command::{Command, CommandKind};
use gw_protocol::discovery::{DiscoveredFile, DiscoveredFormat};
use gw_protocol::envelope::Body;
use gw_protocol::event::{Event, Outcome, ServerRunState};
use gw_server::catalog::collection::{Catalog, CatalogGame};
use gw_server::catalog::link::{Cause, LinkTarget, Links};
use gw_server::catalog::profiles::ProfileRules;
use gw_server::rbac::catalog::Verb;
use harness::with_each_backend;
use serde_json::{Value, json};
use uuid::Uuid;
use woven_session::{FakeWoven, Identity, hello, serve, stop};
use woven_support::{add_game_file, rig};

pub(crate) const GAME: &str = "00000000-0000-7000-8000-0000000000e1";
pub(crate) const PREVIEW: &str =
    "/api/v1/games/00000000-0000-7000-8000-0000000000e1/catalog-link/preview";
pub(crate) const LINK: &str = "/api/v1/games/00000000-0000-7000-8000-0000000000e1/catalog-link";
pub(crate) const ENTRY: &str = "minecraft-java";
pub(crate) const OLD: &str = "2020-01-01T00:00:00.000Z";
/// Holds every permission that touches profiles, games and servers except `settings.manage`.
pub(crate) const EDITOR: Who = Who::Named("editor");

/// The definition of the built-in entry, the default profile of the test game.
fn entry_definition() -> Value {
    let catalog = Catalog::built_in().unwrap();
    catalog.get(ENTRY).unwrap().definition().clone()
}

pub(crate) fn game_row() -> GameRow {
    GameRow {
        id: GAME.to_owned(),
        name: "Block Game".into(),
        slug: ENTRY.into(),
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

pub(crate) fn profile_row(kind: &str, document: &Value) -> ProfileRow {
    ProfileRow {
        id: gw_db::new_id(),
        game_id: GAME.to_owned(),
        kind: kind.to_owned(),
        name: format!("{kind} profile"),
        owner_id: None,
        allow_auto_delete: false,
        origin: gw_db::repo::profiles::ORIGIN_NATIVE.to_owned(),
        review_required: false,
        definition_json: document.to_string(),
        schema_version: document["schema_version"].as_i64().unwrap(),
        version: 1,
        created_at: OLD.into(),
        updated_at: OLD.into(),
    }
}

pub(crate) async fn insert_profile(db: &Db, row: &ProfileRow) -> String {
    let (repo, insert) = (SqlProfileRepo::new(db.clone()), row.clone());
    db.tx(move |tx| Box::pin(async move { repo.create_in(tx, &insert).await }))
        .await
        .unwrap();
    row.id.clone()
}

/// The game with `default` as its default profile, the servers feature and the editor.
pub(crate) async fn setup(db: &Db, default: &Value) -> World {
    let (mut world, _) = rig(db.clone()).await;
    let games = SqlGameRepo::new(db.clone());
    db.tx(move |tx| Box::pin(async move { games.create_in(tx, &game_row()).await }))
        .await
        .unwrap();
    insert_profile(db, &profile_row("default", default)).await;
    add_game_file(db, GAME).await;
    world.app.state = gw_server::servers::start(world.app.state.clone()).unwrap();
    let verbs = [
        Verb::GameView,
        Verb::GameManage,
        Verb::ProfileView,
        Verb::ProfileEdit,
        Verb::HostView,
        Verb::ServerView,
        Verb::ServerCreate,
        Verb::ServerEdit,
    ];
    world.add_user("editor", &[], &verbs).await;
    world
}

/// A stopped server on `host` with its own profile and optionally a shared one.
pub(crate) async fn insert_server(
    db: &Db,
    host: &str,
    own: &Value,
    shared: Option<&str>,
) -> String {
    let id = gw_db::new_id();
    let profile = profile_row("server", own);
    let row = GameServerRow {
        id: id.clone(),
        name: format!("server {}", &id[30..]),
        owner_id: None,
        host_id: host.to_owned(),
        game_id: GAME.to_owned(),
        override_profile_id: profile.id.clone(),
        shared_profile_id: shared.map(str::to_owned),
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
        eula_accepted_at: Some(OLD.into()),
        max_players: Some(8),
        memory_min_mb: Some(512),
        memory_max_mb: Some(1024),
        delete_requested_at: None,
        delete_backups: false,
        delete_command_id: None,
        version: 1,
        created_at: OLD.into(),
        updated_at: OLD.into(),
    };
    insert_profile(db, &profile).await;
    let (servers, server) = (SqlGameServerRepo::new(db.clone()), id.clone());
    db.tx(move |tx| {
        Box::pin(async move {
            servers.create_in(tx, &row).await?;
            let configured = HostProfile {
                host_configured: true,
                ..HostProfile::default()
            };
            servers.set_host_profile_in(tx, &server, &configured).await
        })
    })
    .await
    .unwrap();
    id
}

pub(crate) async fn send(
    world: &World,
    who: Who,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut call = Call::new(method, path).ip(84);
    if let Some(cookie) = world.session_for(who).await {
        call = call.cookie(&cookie);
    }
    if let Some(body) = body {
        call = call.json(body);
    }
    let reply = world.app.send(call.build()).await;
    (reply.status, reply.body)
}

pub(crate) fn admin(
    world: &World,
) -> impl AsyncFn(Method, &str, Option<Value>) -> (StatusCode, Value) {
    async move |method, path, body| send(world, Who::Admin, method, path, body).await
}

pub(crate) async fn default_of(db: &Db) -> ProfileRow {
    SqlProfileRepo::new(db.clone())
        .default_for_game(GAME)
        .await
        .unwrap()
        .unwrap()
}

async fn profile_of(db: &Db, id: &str) -> ProfileRow {
    SqlProfileRepo::new(db.clone()).get(id).await.unwrap()
}

/// An overlay with one patch of `kind` and nothing else.
fn sample(kind: AdminKind) -> Value {
    let mut overlay = match kind {
        AdminKind::ExtraArgs => json!({ "launch": [{ "step": "server", "extra_args": ["-x"] }] }),
        AdminKind::NewResource => json!({ "resources": [{ "key": "notes", "define": {
            "kind": "config_file", "content": "raw", "path_linux": "n.txt", "path_windows": "n.txt"
        } }] }),
        AdminKind::ResourcePath => {
            json!({ "resources": [{ "key": "latest-log", "path_linux": "logs/other.log" }] })
        }
        AdminKind::NewStep => {
            json!({ "launch": [{ "step": "helper", "define": { "executable": "helper" } }] })
        }
        AdminKind::RemovedStep => json!({ "launch": [{ "step": "server", "remove": true }] }),
        AdminKind::Program => {
            json!({ "launch": [{ "step": "server", "program": { "executable": "other" } }] })
        }
        AdminKind::Arguments => json!({ "launch": [{ "step": "server", "args": ["--gui"] }] }),
        AdminKind::Environment => {
            json!({ "launch": [{ "step": "server", "env": { "EXTRA": "1" } }] })
        }
        // A step the game does not have: the entry has the primary one only.
        AdminKind::StepStop => {
            json!({ "launch": [{ "step": "helper", "stop": { "method": "stdin", "command": "quit" } }] })
        }
        AdminKind::Stop => json!({ "stop": { "method": "stdin", "command": "halt" } }),
        AdminKind::Backup => json!({ "backup": { "include": ["world"] } }),
    };
    overlay["schema_version"] = json!(if kind.is_strict() { 2 } else { 1 });
    overlay
}

/// The entry's definition with a local difference that only a patch of `kind` expresses.
fn edited_default(kind: AdminKind) -> Value {
    let mut def = entry_definition();
    match kind {
        AdminKind::ExtraArgs => def["launch"][0]["extra_args"] = json!(["-x"]),
        AdminKind::NewResource => def["resources"].as_array_mut().unwrap().push(json!({
            "key": "notes", "kind": "config_file", "content": "raw", "path_linux": "n.txt"
        })),
        AdminKind::ResourcePath => def["resources"][3]["path_linux"] = json!("logs/other.log"),
        AdminKind::NewStep => def["launch"]
            .as_array_mut()
            .unwrap()
            .push(json!({ "key": "helper", "executable": "helper" })),
        AdminKind::RemovedStep => def["launch"] = json!([]),
        AdminKind::Program => def["launch"][0]["executable"] = json!("other.jar"),
        AdminKind::Arguments => def["launch"][0]["args"] = json!(["--gui"]),
        AdminKind::Environment => def["launch"][0]["env"] = json!({ "EXTRA": "1" }),
        AdminKind::StepStop => unreachable!("the entry has no step for one"),
        AdminKind::Stop => def["stop"]["command"] = json!("halt"),
        AdminKind::Backup => def["backup"]["include"] = json!(["world"]),
    }
    def
}

/// Every way a profile gets stored or given to a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    Create,
    Edit,
    Clone,
    Import,
    ServerOverride,
    AssignOnCreate,
    AssignOnEdit,
    LinkGame,
    AcceptDiscovery,
}

const ROUTES: [Route; 9] = [
    Route::Create,
    Route::Edit,
    Route::Clone,
    Route::Import,
    Route::ServerOverride,
    Route::AssignOnCreate,
    Route::AssignOnEdit,
    Route::LinkGame,
    Route::AcceptDiscovery,
];

impl Route {
    /// Its operation in the API document.
    fn operation(self) -> &'static str {
        match self {
            Self::Create => "profiles_create",
            Self::Edit => "profiles_patch",
            Self::Clone => "profiles_clone",
            Self::Import => "portable_import",
            Self::ServerOverride | Self::AssignOnEdit => "servers_patch",
            Self::AssignOnCreate => "servers_create",
            Self::LinkGame => "games_catalog_link",
            Self::AcceptDiscovery => "game_discovery_accept",
        }
    }

    /// Whether the route needs an admin for `kind`; `None` when it cannot carry one.
    fn needs_admin(self, kind: AdminKind) -> Option<bool> {
        match self {
            // Free-form arguments and new resources never kept a profile from being assigned.
            Self::AssignOnCreate | Self::AssignOnEdit => Some(kind.is_strict()),
            Self::LinkGame if kind == AdminKind::StepStop => None,
            Self::AcceptDiscovery => {
                matches!(kind, AdminKind::NewStep | AdminKind::NewResource).then_some(true)
            }
            _ => Some(true),
        }
    }

    /// Try to store or assign a patch of `kind` as `who`.
    async fn attempt(self, world: &World, who: Who, kind: AdminKind) -> (StatusCode, Value) {
        let db = world.db();
        let host = world.entities.host_own.clone();
        let plain = json!({ "schema_version": 1 });
        let shared =
            async |document: &Value| insert_profile(db, &profile_row("shared", document)).await;
        match self {
            Self::Create => {
                let body = json!({ "game_id": GAME, "name": "New", "definition": sample(kind) });
                send(world, who, Method::POST, "/api/v1/profiles", Some(body)).await
            }
            Self::Edit => {
                let path = format!("/api/v1/profiles/{}", shared(&plain).await);
                let body = json!({ "expected_version": 1, "definition": sample(kind) });
                send(world, who, Method::PATCH, &path, Some(body)).await
            }
            Self::Clone => {
                let path = format!("/api/v1/profiles/{}/clone", shared(&sample(kind)).await);
                send(world, who, Method::POST, &path, Some(json!({}))).await
            }
            Self::Import => {
                let body = json!({
                    "kind": "gameweaver-profile", "schema_version": 1,
                    "game": { "slug": ENTRY },
                    "profile": { "kind": "shared", "name": "Imported" },
                    "definition": sample(kind),
                });
                send(
                    world,
                    who,
                    Method::POST,
                    "/api/v1/portable/import",
                    Some(body),
                )
                .await
            }
            Self::ServerOverride => {
                let server = insert_server(db, &host, &plain, None).await;
                let path = format!("/api/v1/servers/{server}");
                let body = json!({ "expected_version": 1, "override": sample(kind) });
                send(world, who, Method::PATCH, &path, Some(body)).await
            }
            Self::AssignOnEdit => {
                let server = insert_server(db, &host, &plain, None).await;
                let path = format!("/api/v1/servers/{server}");
                let profile = shared(&sample(kind)).await;
                let body = json!({ "expected_version": 1, "shared_profile_id": profile });
                send(world, who, Method::PATCH, &path, Some(body)).await
            }
            Self::AssignOnCreate => {
                let body = json!({
                    "name": "New", "host_id": host, "game_id": GAME, "eula_accepted": true,
                    "shared_profile_id": shared(&sample(kind)).await,
                    "max_players": 8, "memory_min_mb": 512, "memory_max_mb": 1024
                });
                send(world, who, Method::POST, "/api/v1/servers", Some(body)).await
            }
            Self::LinkGame => {
                let mut default = default_of(db).await;
                let version = default.version;
                default.definition_json = edited_default(kind).to_string();
                let repo = SqlProfileRepo::new(db.clone());
                db.tx(move |tx| {
                    Box::pin(async move { repo.update_in(tx, &default, version).await })
                })
                .await
                .unwrap();
                let body = json!({ "entry_id": ENTRY, "default_version": version + 1 });
                let reply = send(world, who, Method::POST, LINK, Some(body)).await;
                if reply.0 == StatusCode::OK {
                    assert_eq!(
                        send(world, who, Method::DELETE, LINK, None).await.0,
                        StatusCode::NO_CONTENT
                    );
                }
                reply
            }
            Self::AcceptDiscovery => {
                let report = seed_report(db, None, "linux").await;
                let path = format!("/api/v1/games/{GAME}/discovery/{report}/accept");
                let mut body = json!({
                    "expected_version": 1, "shared_profile_id": shared(&plain).await
                });
                if kind == AdminKind::NewStep {
                    // The entry starts on every system already; a shared profile can drop that.
                    let empty = json!({ "schema_version": 2,
                        "launch": [{ "step": "server", "remove": true }] });
                    body["shared_profile_id"] = json!(shared(&empty).await);
                    body["launch"] = json!({ "path": "game_server", "key": "found" });
                } else {
                    body["configs"] = json!([{ "path": "conf/game.ini", "key": "found" }]);
                }
                send(world, who, Method::POST, &path, Some(body)).await
            }
        }
    }
}

async fn seed_report(db: &Db, server: Option<&str>, os: &str) -> String {
    let file = |path: &str, format, executable| DiscoveredFile {
        path: path.to_owned(),
        size_bytes: 512,
        format,
        executable,
    };
    let files = [
        file("game_server", DiscoveredFormat::Binary, true),
        file("conf/game.ini", DiscoveredFormat::Ini, false),
    ];
    let row = DiscoveryReportRow {
        id: gw_db::new_id(),
        game_id: GAME.to_owned(),
        server_id: server.map(str::to_owned),
        host_os: os.to_owned(),
        files_json: serde_json::to_string(&files).unwrap(),
        truncated: false,
        skipped: 0,
        state: STATE_PENDING.into(),
        created_at: OLD.into(),
        resolved_at: None,
        resolved_by: None,
    };
    let id = row.id.clone();
    SqlDiscoveryReportRepo::new(db.clone())
        .insert(&row)
        .await
        .unwrap();
    id
}

#[tokio::test(flavor = "multi_thread")]
async fn each_admin_patch_needs_an_admin_on_every_route() {
    with_each_backend(|db, _| async move {
        let world = setup(&db, &entry_definition()).await;
        for route in ROUTES {
            for kind in AdminKind::ALL {
                let Some(strict) = route.needs_admin(kind) else {
                    continue;
                };
                let (status, body) = route.attempt(&world, EDITOR, kind).await;
                if strict {
                    assert_eq!(status, StatusCode::FORBIDDEN, "{route:?} {kind:?}: {body}");
                    assert!(
                        body["message"]
                            .as_str()
                            .unwrap()
                            .contains("settings.manage"),
                        "{route:?} {kind:?}: {body}"
                    );
                }
                let who = if strict { Who::Admin } else { EDITOR };
                let (status, body) = route.attempt(&world, who, kind).await;
                // The offline host refuses the create after every permission check.
                let passed = status.is_success()
                    || (route == Route::AssignOnCreate && status == StatusCode::CONFLICT);
                assert!(passed, "{route:?} {kind:?} as {who:?}: {status} {body}");
            }
        }
    })
    .await;
}

/// Property names of a request that carry a profile document or give a profile to a server.
const PROFILE_FIELDS: [&str; 5] = [
    "definition",
    "override",
    "shared_profile_id",
    "default_profile",
    "entry_id",
];

/// Operations that take such a field and store no overlay patch.
const OTHER_OPERATIONS: [&str; 3] = [
    // Resolves documents without storing them.
    "profiles_preview",
    // Shows what the accept would do and has the same check.
    "game_discovery_preview",
    // Writes default profiles, which hold definitions and need `game.manage`.
    "catalog_import",
];

#[test]
fn every_operation_that_takes_a_profile_is_in_the_table() {
    fn fields(
        doc: &Value,
        schema: &Value,
        seen: &mut BTreeSet<String>,
        out: &mut BTreeSet<String>,
    ) {
        match schema {
            Value::Object(map) => {
                if let Some(name) = map.get("$ref").and_then(Value::as_str)
                    && seen.insert(name.to_owned())
                {
                    let target = doc.pointer(name.trim_start_matches('#')).unwrap();
                    fields(doc, target, seen, out);
                }
                if let Some(Value::Object(properties)) = map.get("properties") {
                    out.extend(properties.keys().cloned());
                }
                for value in map.values() {
                    fields(doc, value, seen, out);
                }
            }
            Value::Array(items) => {
                for item in items {
                    fields(doc, item, seen, out);
                }
            }
            _ => {}
        }
    }
    let doc = serde_json::to_value(gw_server::api::openapi::document()).unwrap();
    let covered: BTreeSet<&str> = ROUTES
        .iter()
        .map(|route| route.operation())
        .chain(OTHER_OPERATIONS)
        .collect();
    let mut found = BTreeSet::new();
    for path in doc["paths"].as_object().unwrap().values() {
        for operation in path.as_object().unwrap().values() {
            let Some(id) = operation["operationId"].as_str() else {
                continue;
            };
            let mut names = BTreeSet::new();
            fields(
                &doc,
                &operation["requestBody"],
                &mut BTreeSet::new(),
                &mut names,
            );
            if PROFILE_FIELDS.iter().any(|field| names.contains(*field)) {
                assert!(
                    covered.contains(id),
                    "{id} takes a profile; add it to the table"
                );
                found.insert(id.to_owned());
            }
        }
    }
    for route in [
        Route::Create,
        Route::Edit,
        Route::ServerOverride,
        Route::AssignOnCreate,
    ] {
        assert!(found.contains(route.operation()), "{found:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_editor_changes_the_rest_of_a_profile_but_not_its_admin_patches() {
    with_each_backend(|db, _| async move {
        let world = setup(&db, &entry_definition()).await;
        let host = world.entities.host_own.clone();
        let item = |value: &str| {
            json!({ "key": "server-properties", "items": [{ "key": "motd", "value": value }] })
        };
        for kind in AdminKind::ALL.into_iter().filter(|kind| kind.is_strict()) {
            let shared = insert_profile(&db, &profile_row("shared", &sample(kind))).await;
            let server = insert_server(&db, &host, &sample(kind), None).await;
            let own = SqlGameServerRepo::new(db.clone())
                .get(&server)
                .await
                .unwrap()
                .override_profile_id;
            for (profile, path, field) in [
                (&shared, format!("/api/v1/profiles/{shared}"), "definition"),
                (&own, format!("/api/v1/servers/{server}"), "override"),
            ] {
                let edit = async |document: &Value, version: i64| {
                    let mut body = json!({ "expected_version": version });
                    body[field] = document.clone();
                    send(&world, EDITOR, Method::PATCH, &path, Some(body)).await
                };
                // With the patch as it was, the rest may change.
                let mut harmless = sample(kind);
                let mut resources = harmless["resources"].as_array().cloned().unwrap_or_default();
                resources.push(item("hello"));
                harmless["resources"] = json!(resources);
                let (status, body) = edit(&harmless, 1).await;
                assert_eq!(status, StatusCode::OK, "{kind:?} {field}: {body}");
                let stored = profile_of(&db, profile).await;
                let document: Value = serde_json::from_str(&stored.definition_json).unwrap();
                let (name, expected) = sample(kind)
                    .as_object()
                    .unwrap()
                    .iter()
                    .find(|(name, _)| *name != "schema_version")
                    .map(|(name, value)| (name.clone(), value.clone()))
                    .unwrap();
                let kept = match &expected {
                    Value::Array(list) => document[&name][0]["key"] == list[0]["key"]
                        && document[&name][0]["step"] == list[0]["step"],
                    _ => document[&name] == expected,
                };
                assert!(kept, "{kind:?}: {document}");

                // Neither a changed form nor dropping the patch is an edit for them.
                let mut dropped = json!({ "schema_version": 1 });
                dropped["resources"] = json!([item("bye")]);
                let changed = changed_sample(kind);
                for (what, document) in [("changed", changed), ("dropped", dropped)] {
                    let Some(document) = Some(document).filter(|d| !d.is_null()) else {
                        continue;
                    };
                    let (status, body) = edit(&document, 2).await;
                    assert_eq!(status, StatusCode::FORBIDDEN, "{what} {kind:?} {field}: {body}");
                }
                assert_eq!(profile_of(&db, profile).await, stored);
            }
        }
    })
    .await;
}

/// [`sample`] with another value; null for a kind without one.
fn changed_sample(kind: AdminKind) -> Value {
    let mut overlay = sample(kind);
    match kind {
        AdminKind::ExtraArgs => overlay["launch"][0]["extra_args"] = json!(["-y"]),
        AdminKind::NewResource => overlay["resources"][0]["define"]["path_linux"] = json!("m.txt"),
        AdminKind::ResourcePath => overlay["resources"][0]["path_linux"] = json!("logs/x.log"),
        AdminKind::NewStep => overlay["launch"][0]["define"]["executable"] = json!("x"),
        AdminKind::RemovedStep => return Value::Null,
        AdminKind::Program => overlay["launch"][0]["program"]["executable"] = json!("x"),
        AdminKind::Arguments => overlay["launch"][0]["args"] = json!(["-y"]),
        AdminKind::Environment => overlay["launch"][0]["env"]["EXTRA"] = json!("2"),
        AdminKind::StepStop => overlay["launch"][0]["stop"]["command"] = json!("halt"),
        AdminKind::Stop => overlay["stop"]["command"] = json!("quit"),
        AdminKind::Backup => overlay["backup"]["include"] = json!(["eula"]),
    }
    overlay
}

#[tokio::test(flavor = "multi_thread")]
async fn giving_and_taking_a_shared_profile_are_checked_and_keeping_it_is_not() {
    with_each_backend(|db, _| async move {
        let world = setup(&db, &entry_definition()).await;
        let host = world.entities.host_own.clone();
        let shared = insert_profile(&db, &profile_row("shared", &sample(AdminKind::Program))).await;
        let server =
            insert_server(&db, &host, &json!({ "schema_version": 1 }), Some(&shared)).await;
        let path = format!("/api/v1/servers/{server}");
        let body = json!({ "expected_version": 1, "shared_profile_id": shared, "name": "Renamed" });
        let (status, body) = send(&world, EDITOR, Method::PATCH, &path, Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        // Without the profile the server would start another program again.
        let harmless = insert_profile(&db, &profile_row("shared", &motd("harmless"))).await;
        for next in [Value::Null, json!(harmless)] {
            let body = json!({ "expected_version": 2, "shared_profile_id": next });
            let (status, refused) =
                send(&world, EDITOR, Method::PATCH, &path, Some(body.clone())).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{next}: {refused}");
        }
        let body = json!({ "expected_version": 2, "shared_profile_id": harmless });
        let (status, body) = admin(&world)(Method::PATCH, &path, Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        // A profile without such a patch comes and goes with the editor.
        let body = json!({ "expected_version": 3, "shared_profile_id": null });
        let (status, body) = send(&world, EDITOR, Method::PATCH, &path, Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let body = json!({ "expected_version": 4, "shared_profile_id": shared });
        let (status, _) = send(&world, EDITOR, Method::PATCH, &path, Some(body)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    })
    .await;
}

/// The value of the config item `key` and the layer it comes from.
async fn item_of(world: &World, server: &str, key: &str) -> (String, String) {
    let (status, body) = admin(world)(
        Method::GET,
        &format!("/api/v1/servers/{server}/effective-config"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["issues"], json!([]), "{body}");
    let resources = body["resolved"]["resources"].as_array().unwrap().clone();
    let resource = resources
        .iter()
        .find(|r| r["key"] == "server-properties" || r["key"] == "properties")
        .unwrap();
    let item = resource["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["item"]["key"] == key)
        .unwrap_or_else(|| panic!("no {key}: {resource}"));
    (
        item["item"]["value"].as_str().unwrap().to_owned(),
        item["provenance"].as_str().unwrap().to_owned(),
    )
}

/// The built-in entry with its definition and record of changes edited, as a newer version.
fn next_entry(edit: impl FnOnce(&mut Value)) -> LinkTarget {
    let mut document =
        serde_json::to_value(Catalog::built_in().unwrap().get(ENTRY).unwrap().entry()).unwrap();
    edit(&mut document);
    let entry: gw_server::catalog::entry::Entry = serde_json::from_value(document).unwrap();
    CatalogGame::new(entry).unwrap().link_target()
}

async fn update(db: &Db, target: &LinkTarget) -> gw_server::catalog::link::Outcome {
    let game = SqlGameRepo::new(db.clone()).get(GAME).await.unwrap();
    Links::new(db, ProfileRules::with_limit(1 << 20))
        .replace_default(&game, target, Cause::Update, false, Box::new(|_| Ok(())))
        .await
        .unwrap()
}

pub(crate) async fn link(world: &World) -> Value {
    let admin = admin(world);
    let (status, seen) = admin(Method::GET, PREVIEW, None).await;
    assert_eq!(status, StatusCode::OK, "{seen}");
    let body = json!({ "entry_id": seen["entry_id"], "default_version": seen["default_version"] });
    let (status, done) = admin(Method::POST, LINK, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["moved"], seen["moved"]);
    assert_eq!(done["not_moved"], seen["not_moved"]);
    assert_eq!(done["servers_assigned"], seen["servers_assigned"]);
    done
}

pub(crate) fn motd(value: &str) -> Value {
    json!({ "schema_version": 1, "resources": [{
        "key": "server-properties", "items": [{ "key": "motd", "value": value }]
    }] })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_catalog_update_changes_only_what_no_layer_above_sets() {
    with_each_backend(|db, _| async move {
        let world = setup(&db, &entry_definition()).await;
        let host = world.entities.host_own.clone();
        let plain = json!({ "schema_version": 1 });
        let shared = insert_profile(&db, &profile_row("shared", &motd("shared"))).await;
        let own = insert_server(&db, &host, &motd("own"), Some(&shared)).await;
        let inherits = insert_server(&db, &host, &plain, Some(&shared)).await;
        let neither = insert_server(&db, &host, &plain, None).await;
        let done = link(&world).await;
        assert_eq!(
            done["moved"],
            Value::Null,
            "an unchanged default has no differences"
        );
        assert_eq!(done["profiles_changed"], 0);

        let before = SqlGameServerRepo::new(db.clone())
            .get(&neither)
            .await
            .unwrap();
        // The update also renames the resource and the item.
        let target = next_entry(|entry| {
            let resource = &mut entry["definition"]["resources"][2];
            resource["key"] = json!("properties");
            resource["items"][2]["key"] = json!("message");
            resource["items"][2]["value"] = json!("catalog");
            entry["changes"] = json!({ "renamed": [
                { "type": "resource", "key": "properties", "renamed_from": "server-properties" },
                { "type": "item", "resource": "properties", "item": { "key": "message" },
                  "renamed_from": { "key": "motd" } }
            ] });
        });
        let outcome = update(&db, &target).await;
        assert_eq!(outcome.profiles_changed, 2);
        assert!(outcome.not_moved.is_empty(), "{:?}", outcome.not_moved);
        assert_eq!(outcome.servers_with_new_issues, Vec::new());
        for (server, value, layer) in [
            (&own, "own", "server_override"),
            (&inherits, "shared", "shared_profile"),
            (&neither, "catalog", "game_default"),
        ] {
            assert_eq!(
                item_of(&world, server, "message").await,
                (value.to_owned(), layer.to_owned())
            );
        }
        // Nothing reaches the servers themselves: no start, no version, no host state.
        let after = SqlGameServerRepo::new(db.clone())
            .get(&neither)
            .await
            .unwrap();
        assert_eq!(after, before);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn linking_twice_keeps_the_local_differences() {
    with_each_backend(|db, _| async move {
        let mut default = entry_definition();
        default["resources"][2]["items"][2]["value"] = json!("local");
        default["launch"][0]["args"] = json!(["--local"]);
        default["ports"]["ports"][1]["protocol"] = json!("udp");
        let world = setup(&db, &default).await;
        let admin = admin(&world);
        let host = world.entities.host_own.clone();
        let plain = json!({ "schema_version": 1 });
        let shared = insert_profile(&db, &profile_row("shared", &json!({
            "schema_version": 1, "resources": [{
                "key": "server-properties", "items": [{ "key": "enable-status", "value": "false" }]
            }]
        })))
        .await;
        let alone = insert_server(&db, &host, &plain, None).await;
        let sharing = insert_server(&db, &host, &motd("own"), Some(&shared)).await;
        let args = async |server: &str| {
            let path = format!("/api/v1/servers/{server}/effective-config");
            let (_, body) = admin(Method::GET, &path, None).await;
            assert_eq!(body["update_needed"], false, "{body}");
            body["resolved"]["launch"][0]["step"]["args"].clone()
        };

        let done = link(&world).await;
        assert_eq!(
            (&done["servers"], &done["servers_assigned"]),
            (&json!(2), &json!(1))
        );
        assert_eq!(done["profiles_changed"], 1);
        assert_eq!(done["not_moved"][0]["location"], "ports", "{done}");
        assert_eq!(done["admin_reasons"].as_array().unwrap().len(), 1, "{done}");
        let moved = done["shared_profile_id"].as_str().unwrap().to_owned();
        let row = SqlGameServerRepo::new(db.clone())
            .get(&alone)
            .await
            .unwrap();
        assert_eq!(row.shared_profile_id.as_deref(), Some(moved.as_str()));
        let check = async || {
            assert_eq!(item_of(&world, &alone, "motd").await.0, "local");
            assert_eq!(item_of(&world, &sharing, "motd").await.0, "own");
            assert_eq!(item_of(&world, &sharing, "enable-status").await.0, "false");
            assert_eq!(args(&alone).await, json!(["--local"]));
            assert_eq!(args(&sharing).await, json!(["--local"]));
        };
        check().await;

        // The game says who manages it and its default profile is read only.
        let (_, game) = admin(Method::GET, &format!("/api/v1/games/{GAME}"), None).await;
        assert_eq!(game["managed_by"], "catalog");
        assert_eq!(game["catalog_entry_id"], ENTRY);
        let current = default_of(&db).await;
        let path = format!("/api/v1/profiles/{}", current.id);
        let body = json!({ "expected_version": current.version, "definition": default });
        let (status, refused) = admin(Method::PATCH, &path, Some(body.clone())).await;
        assert_eq!(
            (status, &refused["code"]),
            (StatusCode::CONFLICT, &json!("game_linked"))
        );
        let (status, refused) = admin(Method::DELETE, &path, None).await;
        assert_eq!(
            (status, &refused["code"]),
            (StatusCode::CONFLICT, &json!("game_linked"))
        );
        let import = json!({
            "kind": "gameweaver-profile", "schema_version": 1, "game": { "slug": ENTRY },
            "profile": { "kind": "default", "name": "D" }, "definition": default,
        });
        let (_, report) = admin(Method::POST, "/api/v1/portable/import", Some(import)).await;
        assert!(report.to_string().contains("follows a catalog"), "{report}");
        assert_eq!(default_of(&db).await, current);
        let again = json!({ "entry_id": ENTRY, "default_version": current.version });
        let (status, _) = admin(Method::POST, LINK, Some(again)).await;
        assert_eq!(status, StatusCode::CONFLICT);

        // Unlinked, the default is an editable copy; its new edits survive the next link.
        assert_eq!(
            admin(Method::DELETE, LINK, None).await.0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            admin(Method::DELETE, LINK, None).await.0,
            StatusCode::CONFLICT
        );
        check().await;
        let mut edited: Value = serde_json::from_str(&current.definition_json).unwrap();
        edited["resources"][2]["items"][3]["value"] = json!("edited");
        let body = json!({ "expected_version": current.version, "definition": edited });
        let (status, body) = admin(Method::PATCH, &path, Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let stale = json!({ "entry_id": ENTRY, "default_version": current.version });
        let (status, _) = admin(Method::POST, LINK, Some(stale)).await;
        assert_eq!(status, StatusCode::CONFLICT, "the preview is out of date");
        link(&world).await;
        check().await;
        assert_eq!(item_of(&world, &alone, "enable-status").await.0, "edited");
        assert_eq!(
            default_of(&db).await.definition_json,
            current.definition_json
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_link_changes_nothing() {
    with_each_backend(|db, _| async move {
        let mut default = entry_definition();
        default["launch"][0]["args"] = json!(["--local"]);
        let world = setup(&db, &default).await;
        let host = world.entities.host_own.clone();
        insert_server(&db, &host, &json!({ "schema_version": 1 }), None).await;
        let before = default_of(&db).await;
        let body = json!({ "entry_id": ENTRY, "default_version": 1 });
        let (status, _) = send(&world, EDITOR, Method::POST, LINK, Some(body)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(default_of(&db).await, before);
        let games = SqlGameRepo::new(db.clone());
        assert!(!games.manager(GAME).await.unwrap().is_linked());
        let (_, list) = admin(&world)(Method::GET, "/api/v1/profiles", None).await;
        assert!(!list.to_string().contains("Local changes"), "{list}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn discovery_on_a_linked_game_goes_to_the_server_or_a_shared_profile() {
    with_each_backend(|db, _| async move {
        let world = setup(&db, &entry_definition()).await;
        let admin = admin(&world);
        let host = world.entities.host_own.clone();
        let server = insert_server(&db, &host, &motd("own"), None).await;
        link(&world).await;
        let default = default_of(&db).await;
        let picks = json!({ "configs": [{ "path": "conf/game.ini", "key": "found" }] });

        let report = seed_report(&db, Some(&server), "linux").await;
        let base = format!("/api/v1/games/{GAME}/discovery/{report}");
        let (status, seen) = admin(
            Method::POST,
            &format!("{base}/preview"),
            Some(picks.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{seen}");
        assert_eq!(seen["profile_kind"], "server");
        let mut body = picks.clone();
        body["expected_version"] = seen["profile_version"].clone();
        let accept = format!("{base}/accept");
        let (status, _) = send(&world, EDITOR, Method::POST, &accept, Some(body.clone())).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, done) = admin(Method::POST, &accept, Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{done}");
        assert_eq!(done["profile_id"], seen["profile_id"]);
        let own = profile_of(&db, done["profile_id"].as_str().unwrap()).await;
        assert!(own.definition_json.contains("conf/game.ini"));
        assert!(own.definition_json.contains("motd"), "the rest stays");
        assert_eq!(own.version, 2);

        // Without a server only a shared profile can take it.
        let orphan = seed_report(&db, None, "linux").await;
        let base = format!("/api/v1/games/{GAME}/discovery/{orphan}");
        let (status, refused) = admin(
            Method::POST,
            &format!("{base}/preview"),
            Some(picks.clone()),
        )
        .await;
        assert_eq!(
            (status, &refused["code"]),
            (StatusCode::CONFLICT, &json!("game_linked"))
        );
        let shared = insert_profile(&db, &profile_row("shared", &motd("shared"))).await;
        let mut body = picks;
        body["shared_profile_id"] = json!(shared);
        body["expected_version"] = json!(1);
        let (status, done) = admin(Method::POST, &format!("{base}/accept"), Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{done}");
        assert_eq!(done["profile_id"], json!(shared));
        assert_eq!(default_of(&db).await, default);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn warnings_are_apart_from_issues_and_do_not_stop_a_save() {
    with_each_backend(|db, _| async move {
        let mut default = entry_definition();
        default["resources"].as_array_mut().unwrap().push(json!({
            "key": "settings", "kind": "config_file", "content": "json", "path_linux": "s.json",
            "items": [{ "path": "/a", "value": "1" }]
        }));
        let world = setup(&db, &default).await;
        let admin = admin(&world);
        let overlay = json!({ "schema_version": 1, "resources": [{
            "key": "settings", "items": [{ "path": "/a/b", "value": "2" }]
        }] });
        let body = json!({ "game_id": GAME, "name": "Overlap", "definition": overlay });
        let (status, saved) = admin(Method::POST, "/api/v1/profiles", Some(body)).await;
        assert_eq!(status, StatusCode::CREATED, "{saved}");
        assert_eq!(saved["warnings"].as_array().unwrap().len(), 1, "{saved}");
        let id = saved["id"].as_str().unwrap();
        let (_, read) = admin(Method::GET, &format!("/api/v1/profiles/{id}"), None).await;
        assert_eq!(read["warnings"], saved["warnings"]);
        let host = world.entities.host_own.clone();
        let server = insert_server(&db, &host, &overlay, None).await;
        let path = format!("/api/v1/servers/{server}/effective-config");
        let (_, config) = admin(Method::GET, &path, None).await;
        assert_eq!(config["issues"], json!([]), "{config}");
        assert_eq!(config["warnings"].as_array().unwrap().len(), 1, "{config}");
    })
    .await;
}

fn no_body(_: &Ctx) -> Value {
    json!({ "entry_id": ENTRY, "default_version": 1 })
}

#[tokio::test(flavor = "multi_thread")]
async fn catalog_link_routes_allow_deny_and_hide() {
    with_each_backend(|db, _| async move {
        let world = setup(&db, &entry_definition()).await;
        let unknown = "/api/v1/games/{server}/catalog-link";
        let unknown_preview = "/api/v1/games/{server}/catalog-link/preview";
        let mut cases = Vec::new();
        for (method, path) in [
            (Method::GET, PREVIEW),
            (Method::POST, LINK),
            (Method::DELETE, LINK),
        ] {
            for (who, status) in [
                (Who::Anonymous, StatusCode::UNAUTHORIZED),
                (Who::Unrelated, StatusCode::FORBIDDEN),
                (Who::Owner, StatusCode::FORBIDDEN),
            ] {
                let one = case(method.clone(), path, who, Own, status);
                cases.push(if method == Method::POST {
                    one.with_body(no_body)
                } else {
                    one
                });
            }
        }
        cases.extend([
            case(
                Method::GET,
                unknown_preview,
                Who::Admin,
                Unknown,
                StatusCode::NOT_FOUND,
            ),
            case(
                Method::POST,
                unknown,
                Who::Admin,
                Unknown,
                StatusCode::NOT_FOUND,
            )
            .with_body(no_body),
            case(
                Method::DELETE,
                unknown,
                Who::Admin,
                Unknown,
                StatusCode::NOT_FOUND,
            ),
            case(Method::GET, PREVIEW, Who::Admin, Own, StatusCode::OK),
            case(Method::POST, LINK, Who::Admin, Own, StatusCode::OK).with_body(no_body),
            case(
                Method::DELETE,
                LINK,
                Who::Admin,
                Own,
                StatusCode::NO_CONTENT,
            ),
        ]);
        authz_cases(&world, &cases).await;
    })
    .await;
}

pub(crate) async fn finish(woven: &mut FakeWoven, command: Uuid) {
    woven.ack(command).await;
    woven.result(command, Outcome::Succeeded).await;
}

/// The commands up to and including the first that `last` accepts, without desired state.
pub(crate) async fn until(woven: &mut FakeWoven, last: fn(&CommandKind) -> bool) -> Vec<Command> {
    let mut seen = Vec::new();
    loop {
        let command = woven.command().await;
        finish(woven, command.command_id).await;
        let done = last(&command.kind);
        if !matches!(command.kind, CommandKind::DesiredStateSync { .. }) {
            seen.push(command);
        }
        if done {
            return seen;
        }
    }
}

async fn wait_update_needed(world: &World, server: &str, wanted: bool) {
    let path = format!("/api/v1/servers/{server}/effective-config");
    for _ in 0..200 {
        let (_, body) = admin(world)(Method::GET, &path, None).await;
        if body["update_needed"] == wanted {
            return;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    panic!("update_needed never became {wanted}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_gets_a_changed_process_as_a_whole_or_not_at_all() {
    with_each_backend(|db, _| async move {
        let world = setup(&db, &entry_definition()).await;
        let admin = admin(&world);
        let (port, handle) = serve(&world).await;
        let identity = Identity::enroll(&world, 44).await;
        let mut woven = FakeWoven::connect(port, &identity, hello("0.1.0")).await;
        let server = insert_server(
            &db,
            &identity.host_id,
            &json!({ "schema_version": 1 }),
            None,
        )
        .await;
        let path = format!("/api/v1/servers/{server}");
        let is_start = |kind: &CommandKind| matches!(kind, CommandKind::ServerStart { .. });

        // The profile changes a file and the arguments that go with it. The host gets neither,
        // and a start uses what it has.
        let mut overlay = motd("new");
        overlay["schema_version"] = json!(2);
        overlay["launch"] = json!([{ "step": "server", "args": ["--new"] }]);
        let body = json!({ "expected_version": 1, "override": overlay });
        let (status, body) = admin(Method::PATCH, &path, Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        wait_update_needed(&world, &server, true).await;
        let (status, body) = admin(Method::POST, &format!("{path}/start"), None).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let sent = until(&mut woven, is_start).await;
        assert_eq!(sent.len(), 1, "only the start: {sent:?}");

        let body = json!({ "expected_version": 2, "ports": { "game": 25_570 } });
        let (status, refused) = admin(Method::PATCH, &format!("{path}/ports"), Some(body)).await;
        assert_eq!(
            (status, &refused["code"]),
            (StatusCode::CONFLICT, &json!("profile_update_needed")),
            "{refused}"
        );

        // Its new definition would be started before the new files arrive, so it must stop first.
        let (status, refused) = admin(Method::POST, &format!("{path}/update"), None).await;
        assert_eq!(
            (status, &refused["code"]),
            (StatusCode::CONFLICT, &json!("stop_before_update"))
        );
        let (status, body) = admin(Method::POST, &format!("{path}/stop"), None).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        until(&mut woven, |kind| {
            matches!(kind, CommandKind::ServerStop { .. })
        })
        .await;
        let (status, body) = admin(Method::POST, &format!("{path}/update"), None).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let sent = until(&mut woven, |kind| {
            matches!(kind, CommandKind::ServerUpdate { .. })
        })
        .await;
        let Some(CommandKind::ServerUpdate {
            manual: Some(plan), ..
        }) = sent.last().map(|command| &command.kind)
        else {
            panic!("an update with a plan: {sent:?}");
        };
        // An old Woven reads the resolved definition; it never sees an overlay.
        assert_eq!(plan.definition["schema_version"], 1);
        assert_eq!(plan.definition["launch"][0]["args"], json!(["--new"]));
        wait_update_needed(&world, &server, false).await;
        woven
            .send(Body::Event(Event::ServerState {
                server_id: Uuid::parse_str(&server).unwrap(),
                state: ServerRunState::Stopped,
                detail: None,
                exit_code: None,
                config_hash: None,
                console_tail: Vec::new(),
                degraded_steps: Vec::new(),
            }))
            .await;
        for _ in 0..200 {
            let (_, read) = admin(Method::GET, &path, None).await;
            if read["actual_state"] == "stopped" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        let (status, body) = admin(Method::POST, &format!("{path}/start"), None).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let sent = until(&mut woven, is_start).await;
        let config = sent.iter().any(|c| {
            matches!(c.kind, CommandKind::ConfigApply { .. })
                && serde_json::to_string(&c.kind).unwrap().contains("new")
        });
        assert!(config, "the files come with the start again: {sent:?}");
        woven.close().await;
        stop(&world, handle).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_import_and_the_upstream_write_only_their_own_games() {
    use gw_server::catalog::export::{Importer, RawBundle};
    with_each_backend(|db, _| async move {
        let world = setup(&db, &entry_definition()).await;
        let game = |slug: &str, name: &str| {
            json!({ "slug": slug, "name": name, "source_kind": "manual", "metadata": {
                "supports_linux": true }, "default_profile": { "schema_version": 1 } })
        };
        let run = async |upstream: bool, games: Value| {
            let bundle = json!({ "format": "gameweaver-catalog", "schema_version": 1,
                "generated_at": OLD, "source_instance": "test", "games": games });
            let bundle = RawBundle::parse(bundle.to_string().as_bytes(), 1 << 20).unwrap();
            let importer = Importer::from_settings(db.clone(), None, false);
            let importer = if upstream {
                importer.upstream()
            } else {
                importer
            };
            importer.import(bundle, false).await.unwrap()
        };
        let games = SqlGameRepo::new(db.clone());
        link(&world).await;
        let both = json!([game(ENTRY, "Taken"), game("fresh", "Fresh")]);
        let report = run(true, both).await;
        assert_eq!(
            (report.new.len(), report.rejected.len()),
            (1, 1),
            "a game of the catalog is never the upstream's: {report:?}"
        );
        assert_eq!(games.get(GAME).await.unwrap().name, "Block Game");
        let linked = games.linked().await.unwrap();
        let (fresh, _) = linked
            .iter()
            .find(|(_, m)| *m == GameManager::linked(MANAGED_UPSTREAM, "fresh"))
            .unwrap()
            .clone();

        let report = run(true, json!([game("fresh", "Fresher")])).await;
        assert_eq!(report.updated.len(), 1, "{report:?}");
        let report = run(false, json!([game("fresh", "Mine")])).await;
        assert_eq!(report.rejected.len(), 1, "{report:?}");
        assert_eq!(games.get(&fresh).await.unwrap().name, "Fresher");

        // Unlinked, it belongs to this instance and the upstream leaves it alone.
        let path = format!("/api/v1/games/{fresh}/catalog-link");
        assert_eq!(
            admin(&world)(Method::DELETE, &path, None).await.0,
            StatusCode::NO_CONTENT
        );
        let report = run(true, json!([game("fresh", "Back")])).await;
        assert_eq!(report.rejected.len(), 1, "{report:?}");
        let report = run(false, json!([game("fresh", "Mine")])).await;
        assert_eq!(report.updated.len(), 1, "{report:?}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_upstream_takes_over_the_games_it_brought_before_games_had_a_manager() {
    use gw_server::catalog::export::{Importer, RawBundle};
    with_each_backend(|db, _| async move {
        let world = setup(&db, &json!({ "schema_version": 1 })).await;
        let games = SqlGameRepo::new(db.clone());
        let run_for = async |slug: &str, name: &str, document: Value| {
            let bundle = json!({ "format": "gameweaver-catalog", "schema_version": 1,
                "generated_at": OLD, "source_instance": "test", "games": [{
                    "slug": slug, "name": name, "source_kind": "manual",
                    "metadata": { "supports_linux": true, "supports_windows": true },
                    "default_profile": document
                }] });
            let bundle = RawBundle::parse(bundle.to_string().as_bytes(), 1 << 20).unwrap();
            Importer::from_settings(db.clone(), None, false)
                .upstream()
                .import(bundle, false)
                .await
                .unwrap()
        };
        let run = async |name: &str| run_for(ENTRY, name, json!({ "schema_version": 1 })).await;
        // Taken over even when the upstream says what the game says already.
        let report = run("Block Game").await;
        assert_eq!(report.rejected.len(), 0, "{report:?}");
        let upstream = GameManager::linked(MANAGED_UPSTREAM, ENTRY);
        assert_eq!(games.manager(GAME).await.unwrap(), upstream);
        let report = run("Newer").await;
        assert_eq!(report.updated.len(), 1, "{report:?}");
        assert_eq!(games.get(GAME).await.unwrap().name, "Newer");

        // Taken over and changed in one go.
        let other = GameRow {
            id: gw_db::new_id(),
            slug: "other".into(),
            ..game_row()
        };
        let (repo, row) = (games.clone(), other.clone());
        db.tx(move |tx| Box::pin(async move { repo.create_in(tx, &row).await }))
            .await
            .unwrap();
        let report = run_for("other", "Other", entry_definition()).await;
        assert_eq!(report.updated.len(), 1, "{report:?}");
        assert_eq!(games.get(&other.id).await.unwrap().name, "Other");
        assert_eq!(
            games.manager(&other.id).await.unwrap(),
            GameManager::linked(MANAGED_UPSTREAM, "other")
        );

        assert_eq!(
            admin(&world)(Method::DELETE, LINK, None).await.0,
            StatusCode::NO_CONTENT
        );
        let report = run("Newest").await;
        assert_eq!(report.rejected.len(), 1, "{report:?}");
        assert_eq!(games.get(GAME).await.unwrap().name, "Newer");
        assert_eq!(games.manager(GAME).await.unwrap(), GameManager::local());
    })
    .await;
}

/// The ranges of `host`.
async fn set_ranges(db: &Db, host: &str, ranges: &str) {
    woven_support::exec(
        db,
        "UPDATE hosts SET port_ranges = ?1 WHERE id = ?2",
        "UPDATE hosts SET port_ranges = $1 WHERE id = $2",
        ranges,
        host,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn linking_gives_servers_the_ports_the_entry_adds() {
    with_each_backend(|db, _| async move {
        // The local definition knows no RCON port; the entry does.
        let mut default = entry_definition();
        default["ports"]["ports"]
            .as_array_mut()
            .unwrap()
            .truncate(1);
        let items = default["resources"][2]["items"].as_array_mut().unwrap();
        items.retain(|item| item["key"] != "rcon.port");
        let world = setup(&db, &default).await;
        let plain = json!({ "schema_version": 1 });
        let (roomy, bare) = (
            world.entities.host_own.clone(),
            world.entities.host_other.clone(),
        );
        set_ranges(&db, &roomy, "25565-25600").await;
        let with_room = insert_server(&db, &roomy, &plain, None).await;
        let without = insert_server(&db, &bare, &plain, None).await;
        let (repo, id) = (SqlGameServerRepo::new(db.clone()), with_room.clone());
        let allocations = SqlPortAllocationRepo::new(db.clone());
        let row = PortAllocation {
            host_id: roomy.clone(),
            port: 25_565,
            protocol: "tcp".into(),
            server_id: with_room.clone(),
            role: "game".into(),
        };
        db.tx(move |tx| {
            Box::pin(async move {
                assert!(allocations.insert_in(tx, &row).await?);
                let ports = Ports {
                    game: Some(25_565),
                    ..Ports::default()
                };
                repo.set_ports_in(tx, &id, ports, OLD).await
            })
        })
        .await
        .unwrap();

        let (status, seen) = admin(&world)(Method::GET, PREVIEW, None).await;
        assert_eq!(status, StatusCode::OK, "{seen}");
        let missing = seen["missing_ports"].as_array().unwrap();
        assert_eq!(missing.len(), 1, "{seen}");
        assert_eq!(missing[0]["server_id"], json!(without));
        assert_eq!(missing[0]["roles"], json!(["rcon"]));
        let server = |id: &str| {
            let (repo, id) = (SqlGameServerRepo::new(db.clone()), id.to_owned());
            async move { repo.get(&id).await.unwrap() }
        };
        assert_eq!(server(&with_room).await.rcon_port, None, "only a preview");

        link(&world).await;
        let row = server(&with_room).await;
        assert_eq!(row.game_port, Some(25_565), "a port it has stays");
        assert_eq!(row.rcon_port, Some(25_566));
        let held = SqlPortAllocationRepo::new(db.clone())
            .for_host(&roomy)
            .await
            .unwrap();
        assert_eq!(held.len(), 2, "{held:?}");
        assert_eq!(server(&without).await.rcon_port, None);
    })
    .await;
}
