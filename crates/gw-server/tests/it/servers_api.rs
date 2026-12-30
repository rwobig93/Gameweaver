//! The game servers API: create with its guards and effects, actions and desired state,
//! settings with optimistic concurrency, write-only passwords, favorites, private servers,
//! deletion through Woven, state reports from Woven, and the allow, deny and not-found rows of
//! every route.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness, woven_session, woven_support};

use std::sync::{Arc, Mutex};
use std::time::Duration;

use auth_support::Call;
use authz::Relation::{Other, Own, Unknown};
use authz::{Case, Relation, Who, World, authz_cases, case, mint_token};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use gw_db::Db;
use gw_db::Tx;
use gw_db::repo::commands::{self as states, CommandRepo};
use gw_db::repo::game_servers::{
    GameServerQuery, GameServerRepo, GameServerRow, SqlGameServerRepo,
};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::grants::{GrantPrincipal, GrantRepo, SqlGrantRepo};
use gw_db::repo::hosts::{HostHello, HostTelemetryRepo, SqlHostRepo};
use gw_db::repo::licenses::{GameLicenseRepo, SqlGameLicenseRepo};
use gw_db::repo::profiles::{ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_protocol::browser::EventPayload;
use gw_protocol::command::CommandKind;
use gw_protocol::envelope::Body;
use gw_protocol::event::{Event, Outcome, ServerRunState};
use gw_server::catalog::games::GameUsage;
use gw_server::catalog::profiles::ProfileUsage;
use gw_server::error::ApiError;
use gw_server::events::Topic;
use gw_server::rbac::Level;
use gw_server::servers::ServerService;
use gw_server::servers::create::{
    CreateContext, CreateEffect, CreateGuard, GuardOutcome, HookError, HookFuture,
    ORDER_HOST_SYSTEM, Replay,
};
use gw_server::servers::desired_state::DesiredStateSource;
use gw_server::servers::service::{ServerRemoval, ServerSources};
use gw_server::woven::commands::CommandService;
use gw_server::woven::downloads::DownloadGate;
use harness::with_each_backend;
use serde_json::{Value, json};
use uuid::Uuid;
use woven_session::{FakeWoven, Identity, WAIT, hello, serve, stop};
use woven_support::rig;

const SERVERS: &str = "/api/v1/servers";
pub(crate) const GAME: &str = "00000000-0000-7000-8000-0000000000bb";
const OLD: &str = "2020-01-01T00:00:00.000Z";

pub(crate) fn default_definition() -> Value {
    json!({
        "schema_version": 1,
        "resources": [{
            "key": "game-ini", "kind": "config_file", "content": "ini",
            "path_windows": "Config/Game.ini", "path_linux": "Config/Game.ini",
            "items": [
                { "category": "Server", "key": "Name", "value": "{{gw.server_name}}" },
                { "category": "Server", "key": "Password", "value": "{{gw.password}}" }
            ]
        }],
        "launch": [{ "key": "server", "executable": "bin/server", "args": ["-port", "{{gw.game_port}}"] }],
        "ports": { "ports": [{ "role": "game", "protocol": "udp" }] }
    })
}

fn game_row() -> GameRow {
    GameRow {
        id: GAME.to_owned(),
        name: "Server Game".into(),
        slug: "server-game".into(),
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

/// A rigged world with the game, its default profile, the servers feature started, and the
/// world's own and other servers stored on its own and other hosts.
pub(crate) async fn setup(db: Db) -> World {
    let (mut world, _) = rig(db.clone()).await;
    let (games, profiles) = (
        SqlGameRepo::new(db.clone()),
        SqlProfileRepo::new(db.clone()),
    );
    let default = profile_row(&gw_db::new_id(), "default", &default_definition());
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
        insert_server(&db, server_row(&id, &host, &owner, &gw_db::new_id())).await;
    }
    woven_support::add_game_file(&db, GAME).await;
    world.app.state = gw_server::servers::start(world.app.state.clone()).unwrap();
    world
}

async fn insert_server(db: &Db, row: GameServerRow) {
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

async fn set_os(db: &Db, host: &str, os: &str) {
    let hello = HostHello {
        os,
        arch: "x86_64",
        woven_version: "0.3.0",
        failed_versions: "[]",
        capabilities: "[]",
    };
    SqlHostRepo::new(db.clone())
        .set_hello(host, &hello)
        .await
        .unwrap();
}

fn service(world: &World) -> Arc<ServerService> {
    Arc::clone(world.app.state.servers.as_ref().unwrap())
}

fn commands(world: &World) -> Arc<CommandService> {
    Arc::clone(world.app.state.woven.as_ref().unwrap().commands())
}

pub(crate) async fn send_with(
    world: &World,
    who: Who,
    method: Method,
    path: &str,
    body: Option<Value>,
    headers: &[(header::HeaderName, &str)],
) -> (StatusCode, Value, HeaderMap) {
    let mut call = Call::new(method, path).ip(82);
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

pub(crate) async fn send(
    world: &World,
    who: Who,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (status, body, _) = send_with(world, who, method, path, body, &[]).await;
    (status, body)
}

fn server_path(id: &str) -> String {
    format!("{SERVERS}/{id}")
}

/// A random value that stands in for a password.
fn fresh_value() -> String {
    Uuid::new_v4().simple().to_string()
}

fn create_body(name: &str, host: &str) -> Value {
    json!({ "name": name, "host_id": host, "game_id": GAME })
}

/// Rows a create writes, to prove a refused or failed create wrote none of them.
#[derive(Debug, PartialEq, Eq)]
struct Footprint {
    servers: usize,
    server_profiles: usize,
    grants: usize,
    installs: usize,
}

async fn footprint(world: &World, user: &str) -> Footprint {
    let db = world.db().clone();
    let servers = SqlGameServerRepo::new(db.clone())
        .list(&GameServerQuery::all())
        .await
        .unwrap();
    let mut server_profiles = 0;
    for row in &servers {
        if SqlProfileRepo::new(db.clone())
            .get(&row.override_profile_id)
            .await
            .is_ok()
        {
            server_profiles += 1;
        }
    }
    let grants = SqlGrantRepo::new(db.clone())
        .for_principal(&GrantPrincipal::User(user.to_owned()))
        .await
        .unwrap()
        .len();
    let installs = commands(world)
        .repo()
        .open_of_kind(&world.entities.host_own, "server_install")
        .await
        .unwrap()
        .len();
    Footprint {
        servers: servers.len(),
        server_profiles,
        grants,
        installs,
    }
}

#[derive(Debug)]
struct Recorded {
    order: u32,
    name: &'static str,
    log: Arc<Mutex<Vec<&'static str>>>,
    outcome: Step,
}

#[derive(Debug, Clone)]
enum Step {
    Pass,
    Refuse,
    Replay(Replay),
}

impl Recorded {
    fn new(
        order: u32,
        name: &'static str,
        log: &Arc<Mutex<Vec<&'static str>>>,
        outcome: Step,
    ) -> Arc<Self> {
        Arc::new(Self {
            order,
            name,
            log: Arc::clone(log),
            outcome,
        })
    }

    fn run(&self) -> Result<(), HookError> {
        self.log.lock().unwrap().push(self.name);
        match self.outcome {
            Step::Refuse => Err(HookError::Reject(ApiError::Conflict(format!(
                "{} refused",
                self.name
            )))),
            _ => Ok(()),
        }
    }
}

impl CreateGuard for Recorded {
    fn order(&self) -> u32 {
        self.order
    }

    fn name(&self) -> &'static str {
        self.name
    }

    fn check<'a>(
        &'a self,
        _tx: &'a mut Tx,
        _ctx: &'a CreateContext,
    ) -> HookFuture<'a, GuardOutcome> {
        Box::pin(async move {
            self.run()?;
            Ok(match &self.outcome {
                Step::Replay(replay) => GuardOutcome::Replay(replay.clone()),
                _ => GuardOutcome::Proceed,
            })
        })
    }
}

impl CreateEffect for Recorded {
    fn order(&self) -> u32 {
        self.order
    }

    fn name(&self) -> &'static str {
        self.name
    }

    fn apply<'a>(
        &'a self,
        _tx: &'a mut Tx,
        _ctx: &'a CreateContext,
        _server: &'a GameServerRow,
    ) -> HookFuture<'a, ()> {
        Box::pin(async move { self.run() })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn creating_queues_an_install_and_makes_the_creator_owner() {
    with_each_backend(|db, _| async move {
        let world = setup(db).await;
        let join = fresh_value();
        let mut body = create_body("Fresh", &world.entities.host_own);
        body["password"] = json!(join);
        let (status, created) =
            send(&world, Who::Operator, Method::POST, SERVERS, Some(body)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{created}");
        let server = created["server"].clone();
        let id = server["id"].as_str().unwrap().to_owned();
        assert_eq!(server["owner_id"], world.operator.0.id);
        assert_eq!(server["desired_state"], "stopped");
        assert_eq!(server["actual_state"], "not_installed");
        assert_eq!(server["password_set"], true);
        assert_eq!(
            server["rcon_password_set"], true,
            "an RCON password is generated"
        );
        assert_eq!(server["admin_password_set"], false);
        assert!(!created.to_string().contains(&join));
        assert!(!created.to_string().contains("secret_id"));

        let install = commands(&world)
            .get(created["activity_id"].as_str().unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(install.kind, "server_install");
        assert_eq!(install.state, states::QUEUED);
        assert_eq!(install.host_id, world.entities.host_own);
        assert_eq!(install.server_id.as_deref(), Some(id.as_str()));

        let owner = SqlGrantRepo::new(world.db().clone())
            .owner_of("server", &id)
            .await
            .unwrap();
        assert_eq!(owner.as_deref(), Some(world.operator.0.id.as_str()));
        let (status, read, headers) = send_with(
            &world,
            Who::Operator,
            Method::GET,
            &server_path(&id),
            None,
            &[],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{read}");
        assert_eq!(headers[header::ETAG], "\"1\"");
        assert!(!read.to_string().contains(&join));

        world.app.state.shutdown.cancel();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_acceptance_counts_only_for_a_game_with_a_license() {
    with_each_backend(|db, _| async move {
        let world = setup(db).await;
        let mut body = create_body("Free", &world.entities.host_own);
        body["eula_accepted"] = json!(true);
        let (status, created) =
            send(&world, Who::Operator, Method::POST, SERVERS, Some(body)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{created}");
        let path = server_path(created["server"]["id"].as_str().unwrap());
        let nobody = |server: &Value| {
            assert_eq!(server["eula_accepted_at"], Value::Null, "{server}");
            assert_eq!(server["eula_accepted_by"], Value::Null, "{server}");
        };
        nobody(&created["server"]);
        let accept = async |version: i64| {
            let body = json!({ "expected_version": version, "eula_accepted": true });
            let (status, server) =
                send(&world, Who::Operator, Method::PATCH, &path, Some(body)).await;
            assert_eq!(status, StatusCode::OK, "{server}");
            server
        };
        let server = accept(1).await;
        nobody(&server);

        // The game gets a license later, and nobody has accepted that one.
        let repo = SqlGameLicenseRepo::new(world.db().clone());
        world
            .db()
            .tx(move |tx| {
                Box::pin(async move {
                    let url = Some("https://example.com/license");
                    repo.set_in(tx, GAME, url).await
                })
            })
            .await
            .unwrap();
        let start = format!("{path}/start");
        let (status, refused) = send(&world, Who::Operator, Method::POST, &start, None).await;
        assert_eq!(status, StatusCode::CONFLICT, "{refused}");
        assert_eq!(refused["code"], "acceptance_required");
        let server = accept(server["version"].as_i64().unwrap()).await;
        assert_eq!(server["eula_accepted_by"], world.operator.0.id);
        world.app.state.shutdown.cancel();
    })
    .await;
}

/// Whether the host may make a new world for the start or restart that `activity` queued.
async fn may_make_a_world(world: &World, activity: &Value) -> bool {
    let row = commands(world)
        .get(activity["activity_id"].as_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    match gw_server::woven::commands::stored_kind(&row) {
        Some(
            CommandKind::ServerStart { first_start, .. }
            | CommandKind::ServerRestart { first_start, .. },
        ) => first_start,
        other => panic!("not a start: {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn only_a_signed_in_person_asks_for_a_new_world() {
    with_each_backend(|db, _| async move {
        let world = setup(db).await;
        let path = server_path(&world.entities.server_own);
        let (_, token) = mint_token(
            world.db(),
            &world.owner.0.id,
            &["server.view", "server.start", "server.stop"],
        )
        .await;
        for action in ["start", "restart"] {
            let path = format!("{path}/{action}");
            let (status, body) = send(&world, Who::Owner, Method::POST, &path, None).await;
            assert_eq!(status, StatusCode::ACCEPTED, "{body}");
            assert!(may_make_a_world(&world, &body).await, "{action}");

            let call = Call::new(Method::POST, &path).ip(82).bearer(&token);
            let reply = world.app.send(call.build()).await;
            assert_eq!(reply.status, StatusCode::ACCEPTED, "{reply:?}");
            assert!(!may_make_a_world(&world, &reply.body).await, "{action}");
        }
        world.app.state.shutdown.cancel();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn guards_and_effects_run_in_order_and_failures_write_nothing() {
    with_each_backend(|db, _| async move {
        let world = setup(db).await;
        let servers = service(&world);
        let user = world.operator.0.id.clone();
        let before = footprint(&world, &user).await;
        let body = || Some(create_body("Hooked", &world.entities.host_own));

        // A refusing guard: nothing is written.
        let log = Arc::new(Mutex::new(Vec::new()));
        servers.update_hooks(|hooks| hooks.guard(Recorded::new(250, "refuse", &log, Step::Refuse)));
        let (status, refused) = send(&world, Who::Operator, Method::POST, SERVERS, body()).await;
        assert_eq!(status, StatusCode::CONFLICT, "{refused}");
        assert_eq!(footprint(&world, &user).await, before);
        servers.update_hooks(|hooks| *hooks = hooks_without_tests(hooks));

        // An effect failing after the owner grant was written rolls the whole create back.
        servers.update_hooks(|hooks| hooks.effect(Recorded::new(250, "fail", &log, Step::Refuse)));
        let (status, failed) = send(&world, Who::Operator, Method::POST, SERVERS, body()).await;
        assert_eq!(status, StatusCode::CONFLICT, "{failed}");
        assert_eq!(footprint(&world, &user).await, before);
        servers.update_hooks(|hooks| *hooks = hooks_without_tests(hooks));

        // Hooks run in ascending order whatever the registration order.
        log.lock().unwrap().clear();
        servers.update_hooks(|hooks| {
            hooks.effect(Recorded::new(300, "effect-300", &log, Step::Pass));
            hooks.guard(Recorded::new(400, "guard-400", &log, Step::Pass));
            hooks.effect(Recorded::new(150, "effect-150", &log, Step::Pass));
            hooks.guard(Recorded::new(50, "guard-50", &log, Step::Pass));
        });
        let (status, created) = send(&world, Who::Operator, Method::POST, SERVERS, body()).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{created}");
        assert_eq!(
            *log.lock().unwrap(),
            ["guard-50", "guard-400", "effect-150", "effect-300"]
        );
        servers.update_hooks(|hooks| *hooks = hooks_without_tests(hooks));

        // A replaying guard answers with the earlier result and writes nothing.
        let after_one = footprint(&world, &user).await;
        let replay = Replay {
            server_id: created["server"]["id"].as_str().unwrap().to_owned(),
            activity_id: created["activity_id"].as_str().unwrap().to_owned(),
        };
        servers.update_hooks(|hooks| {
            hooks.guard(Recorded::new(
                100,
                "replay",
                &log,
                Step::Replay(replay.clone()),
            ));
        });
        let (status, again, _) = send_with(
            &world,
            Who::Operator,
            Method::POST,
            SERVERS,
            body(),
            &[(
                header::HeaderName::from_static("idempotency-key"),
                "create-once",
            )],
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{again}");
        assert_eq!(again["activity_id"], created["activity_id"]);
        assert_eq!(again["server"]["id"], created["server"]["id"]);
        assert_eq!(footprint(&world, &user).await, after_one);
        world.app.state.shutdown.cancel();
    })
    .await;
}

/// The registered hooks without the ones these tests add (whose names they choose).
fn hooks_without_tests(
    hooks: &gw_server::servers::create::CreateHooks,
) -> gw_server::servers::create::CreateHooks {
    let mut kept = gw_server::servers::create::CreateHooks::new();
    let ours = |name: &str| {
        ["refuse", "fail", "replay"].contains(&name)
            || name.starts_with("guard-")
            || name.starts_with("effect-")
    };
    for guard in hooks.guards() {
        if !ours(guard.name()) {
            kept.guard(Arc::clone(guard));
        }
    }
    for effect in hooks.effects() {
        if !ours(effect.name()) {
            kept.effect(Arc::clone(effect));
        }
    }
    kept
}

async fn desired(world: &World, host: &str, server: &str) -> bool {
    ServerSources::new(world.db().clone())
        .host_servers(host)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.server_id.to_string() == server)
        .unwrap()
        .running
}

#[tokio::test(flavor = "multi_thread")]
async fn actions_set_the_desired_state_and_queue_commands() {
    with_each_backend(|db, _| async move {
        let world = setup(db).await;
        let (id, host) = (
            world.entities.server_own.clone(),
            world.entities.host_own.clone(),
        );
        let commands = commands(&world);
        let act = |action: &'static str, who: Who| {
            let (world, path) = (&world, format!("{}/{action}", server_path(&id)));
            async move { send(world, who, Method::POST, &path, None).await }
        };

        let (status, started) = act("start", Who::Owner).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{started}");
        let row = commands
            .get(started["activity_id"].as_str().unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.kind, "server_start");
        assert!(desired(&world, &host, &id).await);
        let (_, read) = send(&world, Who::Owner, Method::GET, &server_path(&id), None).await;
        assert_eq!(read["desired_state"], "running");
        assert_eq!(
            read["version"], 1,
            "the desired state does not bump the version"
        );

        let (status, stopped) = act("stop", Who::Granted(Level::Stop)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{stopped}");
        let row = commands
            .get(stopped["activity_id"].as_str().unwrap())
            .await
            .unwrap()
            .unwrap();
        assert!(row.payload_json.contains("\"graceful_timeout_secs\""));
        assert!(!desired(&world, &host, &id).await);

        let (status, restarted) = act("restart", Who::Granted(Level::Edit)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{restarted}");
        assert!(desired(&world, &host, &id).await);
        let (status, _) = act("kill", Who::Operator).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        assert!(
            !desired(&world, &host, &id).await,
            "a killed server stays down"
        );

        let (status, updated) = send(
            &world,
            Who::Granted(Level::Configure),
            Method::POST,
            &format!("{}/update?validate=true", server_path(&id)),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{updated}");
        let row = commands
            .get(updated["activity_id"].as_str().unwrap())
            .await
            .unwrap()
            .unwrap();
        let Some(CommandKind::ServerUpdate { validate, .. }) =
            gw_server::woven::commands::stored_kind(&row)
        else {
            panic!("expected an update: {row:?}");
        };
        assert!(validate);

        let (status, refused) = act("start", Who::Granted(Level::View)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
        world.app.state.shutdown.cancel();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_queued_kill_cannot_be_canceled() {
    with_each_backend(|db, _| async move {
        let world = setup(db).await;
        let path = format!("{}/kill", server_path(&world.entities.server_own));
        let (status, killed) = send(&world, Who::Operator, Method::POST, &path, None).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{killed}");
        let cancel = format!(
            "/api/v1/activity/{}/cancel",
            killed["activity_id"].as_str().unwrap()
        );
        for who in [Who::Operator, Who::Granted(Level::Stop), Who::Owner] {
            let (status, body) = send(&world, who, Method::POST, &cancel, None).await;
            assert_eq!(status, StatusCode::CONFLICT, "{who:?}: {body}");
        }
        world.app.state.shutdown.cancel();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn patch_needs_the_current_version_and_effective_config_hides_passwords() {
    with_each_backend(|db, _| async move {
        let world = setup(db).await;
        let path = server_path(&world.entities.server_own);
        let rename = json!({ "name": "Renamed" });

        let (status, body) =
            send(&world, Who::Owner, Method::PATCH, &path, Some(rename.clone())).await;
        assert_eq!(status, StatusCode::PRECONDITION_REQUIRED, "{body}");
        assert_eq!(body["code"], "precondition_required");

        let (status, saved, headers) = send_with(
            &world,
            Who::Owner,
            Method::PATCH,
            &path,
            Some(rename.clone()),
            &[(header::IF_MATCH, "\"1\"")],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        assert_eq!(saved["name"], "Renamed");
        assert_eq!(headers[header::ETAG], "\"2\"");

        let (status, stale, _) = send_with(
            &world,
            Who::Owner,
            Method::PATCH,
            &path,
            Some(json!({ "name": "Late" })),
            &[(header::IF_MATCH, "\"1\"")],
        )
        .await;
        assert_eq!(status, StatusCode::PRECONDITION_FAILED, "{stale}");
        assert_eq!(stale["code"], "version_conflict");
        assert_eq!(stale["current"]["name"], "Renamed");
        assert_eq!(stale["current"]["version"], 2);

        let overlay = json!({
            "schema_version": 1,
            "resources": [{
                "key": "game-ini",
                "items": [{ "category": "Server", "key": "Name", "value": "Mine {{gw.server_name}}" }]
            }]
        });
        let (status, saved) = send(
            &world,
            Who::Granted(Level::Configure),
            Method::PATCH,
            &path,
            Some(json!({ "override": overlay, "expected_version": 2 })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        assert_eq!(saved["config_revision"], 1);

        let join = fresh_value();
        let (status, _) = send(
            &world,
            Who::Owner,
            Method::PUT,
            &format!("{path}/secrets/password"),
            Some(json!({ "value": join })),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, effective) = send(
            &world,
            Who::Granted(Level::View),
            Method::GET,
            &format!("{path}/effective-config"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{effective}");
        let text = effective.to_string();
        assert!(!text.contains(&join));
        assert!(text.contains("{{gw.password}}"));
        assert!(text.contains("server_override"));
        assert!(effective["issues"].as_array().unwrap().is_empty(), "{effective}");
        world.app.state.shutdown.cancel();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn passwords_are_write_only_and_checked() {
    with_each_backend(|db, _| async move {
        let world = setup(db).await;
        let path = server_path(&world.entities.server_own);
        let secret = |kind: &str| format!("{path}/secrets/{kind}");
        let value = fresh_value();

        let (status, _) = send(
            &world,
            Who::Owner,
            Method::PUT,
            &secret("admin_password"),
            Some(json!({ "value": value })),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, read) = send(&world, Who::Owner, Method::GET, &path, None).await;
        assert_eq!(read["admin_password_set"], true);
        assert!(!read.to_string().contains(&value));
        let stored = SqlGameServerRepo::new(world.db().clone())
            .get(&world.entities.server_own)
            .await
            .unwrap();
        assert!(stored.admin_password_secret_id.is_some());

        for bad in [
            json!({ "value": format!("-{value}") }),
            json!({ "value": "" }),
        ] {
            let (status, body) = send(
                &world,
                Who::Owner,
                Method::PUT,
                &secret("password"),
                Some(bad),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        }
        let (status, _) = send(
            &world,
            Who::Owner,
            Method::PUT,
            &secret("other"),
            Some(json!({ "value": null })),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let (status, _) = send(
            &world,
            Who::Owner,
            Method::PUT,
            &secret("admin_password"),
            Some(json!({ "value": null })),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, read) = send(&world, Who::Owner, Method::GET, &path, None).await;
        assert_eq!(read["admin_password_set"], false);
        world.app.state.shutdown.cancel();
    })
    .await;
}

fn ids(page: &Value) -> Vec<String> {
    page["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn favorites_and_private_servers_in_lists() {
    with_each_backend(|db, _| async move {
        let world = setup(db).await;
        let own = world.entities.server_own.clone();
        let viewer = Who::Granted(Level::View);

        let (status, _) = send(
            &world,
            viewer,
            Method::POST,
            &format!("{}/favorite", server_path(&own)),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, page) = send(
            &world,
            viewer,
            Method::GET,
            &format!("{SERVERS}?filter[favorite]=true"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert_eq!(
            ids(&page),
            std::slice::from_ref(&own),
            "a favorite the caller does not own"
        );
        assert_eq!(page["items"][0]["favorite"], true);
        let (_, page) = send(
            &world,
            viewer,
            Method::GET,
            &format!("{SERVERS}?filter[owned]=true"),
            None,
        )
        .await;
        assert_eq!(ids(&page).len(), 0);
        let (_, page) = send(
            &world,
            Who::Owner,
            Method::GET,
            &format!("{SERVERS}?filter[owned]=true"),
            None,
        )
        .await;
        assert_eq!(ids(&page), std::slice::from_ref(&own));

        // Private: hidden from lists of callers whose server.view is only global.
        let (status, body) = send(
            &world,
            Who::Owner,
            Method::PATCH,
            &server_path(&own),
            Some(json!({ "is_private": true, "expected_version": 1 })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        for (who, listed) in [
            (Who::Admin, true),
            (Who::Owner, true),
            (viewer, true),
            (Who::Operator, false),
            (Who::ServiceAccount, false),
            (Who::Unrelated, false),
        ] {
            let mut call = Call::get(SERVERS).ip(83);
            if let Some(cookie) = world.session_for(who).await {
                call = call.cookie(&cookie);
            }
            if who == Who::ServiceAccount {
                call = call.bearer(&world.service_token);
            }
            let reply = world.app.send(call.build()).await;
            assert_eq!(reply.status, StatusCode::OK, "{who:?}");
            assert_eq!(ids(&reply.body).contains(&own), listed, "{who:?}");
        }

        let (status, _) = send(
            &world,
            viewer,
            Method::DELETE,
            &format!("{}/favorite", server_path(&own)),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, page) = send(
            &world,
            viewer,
            Method::GET,
            &format!("{SERVERS}?filter[favorite]=true"),
            None,
        )
        .await;
        assert_eq!(ids(&page).len(), 0);
        world.app.state.shutdown.cancel();
    })
    .await;
}

#[derive(Debug, Default)]
struct Removals(Mutex<Vec<(String, bool)>>);

impl ServerRemoval for Removals {
    fn removed<'a>(
        &'a self,
        server: &'a GameServerRow,
        delete_backups: bool,
    ) -> HookFuture<'a, ()> {
        Box::pin(async move {
            self.0
                .lock()
                .unwrap()
                .push((server.id.clone(), delete_backups));
            Ok(())
        })
    }
}

/// Answer every command as succeeded until the uninstall of `server` is answered.
async fn answer_until_uninstalled(woven: &mut FakeWoven, server: &str) {
    loop {
        let command = woven.command().await;
        woven.ack(command.command_id).await;
        woven.result(command.command_id, Outcome::Succeeded).await;
        if let CommandKind::ServerUninstall {
            server_id,
            delete_data,
        } = command.kind
            && server_id.to_string() == server
        {
            assert!(delete_data);
            return;
        }
    }
}

async fn gone(world: &World, id: &str) {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let (status, _) = send(world, Who::Admin, Method::GET, &server_path(id), None).await;
        if status == StatusCode::NOT_FOUND {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the server was never removed"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_uninstalls_first_and_keeps_backups_by_default() {
    with_each_backend(|db, _| async move {
        let world = setup(db).await;
        let removals = Arc::new(Removals::default());
        service(&world).register_removal(Arc::clone(&removals) as Arc<dyn ServerRemoval>);
        let (port, handle) = serve(&world).await;
        let identity = Identity::enroll(&world, 31).await;
        let mut woven = FakeWoven::connect(port, &identity, hello("0.1.0")).await;

        for (query, keep) in [("", true), ("?delete_backups=true", false)] {
            let (status, created) = send(
                &world,
                Who::Admin,
                Method::POST,
                SERVERS,
                Some(create_body("Doomed", &identity.host_id)),
            )
            .await;
            assert_eq!(status, StatusCode::ACCEPTED, "{created}");
            let id = created["server"]["id"].as_str().unwrap().to_owned();
            let (status, deleting) = send(
                &world,
                Who::Admin,
                Method::DELETE,
                &format!("{}{query}", server_path(&id)),
                None,
            )
            .await;
            assert_eq!(status, StatusCode::ACCEPTED, "{deleting}");
            let (_, read) = send(&world, Who::Admin, Method::GET, &server_path(&id), None).await;
            assert_eq!(read["deleting"], true);
            assert_eq!(read["desired_state"], "stopped");
            let (status, _) = send(
                &world,
                Who::Admin,
                Method::POST,
                &format!("{}/start", server_path(&id)),
                None,
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT, "no actions while deleting");

            answer_until_uninstalled(&mut woven, &id).await;
            gone(&world, &id).await;
            // The row goes before the removal hooks run, so wait for the hook.
            let deadline = tokio::time::Instant::now() + WAIT;
            while !removals.0.lock().unwrap().contains(&(id.clone(), !keep)) {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "removal hook never ran: {:?}",
                    removals.0.lock().unwrap()
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let grants = SqlGrantRepo::new(world.db().clone())
                .for_scope("server", &id)
                .await
                .unwrap();
            assert_eq!(grants.len(), 0);
        }
        woven.close().await;
        stop(&world, handle).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn reported_states_are_stored_published_and_notified() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let world = setup(db).await;
            let (port, handle) = serve(&world).await;
            let identity = Identity::enroll(&world, 32).await;
            let mut woven = FakeWoven::connect(port, &identity, hello("0.1.0")).await;
            let (status, created) = send(
                &world,
                Who::Operator,
                Method::POST,
                SERVERS,
                Some(create_body("Watched", &identity.host_id)),
            )
            .await;
            assert_eq!(status, StatusCode::ACCEPTED, "{created}");
            let id = created["server"]["id"].as_str().unwrap().to_owned();
            let server_id = Uuid::parse_str(&id).unwrap();
            let mut live = world
                .app
                .state
                .events
                .subscribe(&Topic::server(&id), None)
                .unwrap()
                .events;
            let report = |state: ServerRunState, detail: &str| {
                Body::Event(Event::ServerState {
                    server_id,
                    state,
                    detail: Some(detail.to_owned()),
                    exit_code: (state == ServerRunState::Crashed).then_some(3),
                    config_hash: None,
                    console_tail: Vec::new(),
                    degraded_steps: Vec::new(),
                })
            };
            let stored = |world: &World| {
                let repo = SqlGameServerRepo::new(world.db().clone());
                let id = id.clone();
                async move { repo.get(&id).await.unwrap() }
            };

            woven.send(report(ServerRunState::Running, "user")).await;
            assert_eq!(
                next_state(&mut live).await,
                ("running".to_owned(), Some("user".to_owned()))
            );
            woven.send(report(ServerRunState::Crashed, "crash")).await;
            let published = next_state(&mut live).await;
            let row = stored(&world).await;
            assert_eq!(
                published,
                (row.actual_state.clone(), row.state_reason.clone())
            );
            assert_eq!(row.actual_state, "crashed");

            // A report from another host is ignored.
            let intruder = Identity::enroll(&world, 33).await;
            let mut other = FakeWoven::connect(port, &intruder, hello("0.1.0")).await;
            other
                .send(report(ServerRunState::Running, "reconcile"))
                .await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(stored(&world).await.actual_state, "crashed");

            // The owner hears about the crash once; a second crash soon after is throttled.
            woven
                .send(report(ServerRunState::Running, "reconcile"))
                .await;
            next_state(&mut live).await;
            woven.send(report(ServerRunState::Crashed, "crash")).await;
            next_state(&mut live).await;
            let (status, notes) = send(
                &world,
                Who::Operator,
                Method::GET,
                "/api/v1/notifications",
                None,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{notes}");
            let crashed: Vec<&Value> = notes["items"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|n| n["title"].as_str().unwrap_or_default().contains("crashed"))
                .collect();
            assert_eq!(crashed.len(), 1, "{notes}");
            assert_eq!(crashed[0]["level"], "warning");

            other.close().await;
            woven.close().await;
            stop(&world, handle).await;
        })
    })
    .await;
}

fn create_case(ctx: &authz::Ctx) -> Value {
    json!({ "name": format!("authz {}", ctx.unique), "host_id": ctx.host, "game_id": GAME })
}

fn stale_patch(_: &authz::Ctx) -> Value {
    json!({ "name": "Stale", "expected_version": 0 })
}

fn stale_limits(_: &authz::Ctx) -> Value {
    json!({ "max_players": 20, "memory_max_mb": 2048, "expected_version": 0 })
}

fn clear_secret(_: &authz::Ctx) -> Value {
    json!({ "value": null })
}

fn new_owner(ctx: &authz::Ctx) -> Value {
    json!({ "user_id": ctx.member })
}

#[tokio::test(flavor = "multi_thread")]
async fn server_routes_allow_deny_and_hide() {
    with_each_backend(|db, _| async move {
        let world = setup(db).await;
        // An older Woven gets no rollback without a record of an earlier version.
        set_os(world.db(), &world.entities.host_own, "linux").await;
        let (ok, accepted, none, unauth, forbidden, hidden, stale) = (
            StatusCode::OK,
            StatusCode::ACCEPTED,
            StatusCode::NO_CONTENT,
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
            StatusCode::NOT_FOUND,
            StatusCode::PRECONDITION_FAILED,
        );
        let one = "/api/v1/servers/{server}";
        let mut cases: Vec<Case> = Vec::new();
        let mut rows = |m: Method, p: &'static str, rows: &[(Who, Relation, StatusCode)]| {
            for (who, rel, expect) in rows {
                cases.push(case(m.clone(), p, *who, *rel, *expect));
            }
        };

        rows(
            Method::GET,
            SERVERS,
            &[
                (Who::Admin, Own, ok),
                (Who::Operator, Own, ok),
                (Who::Owner, Own, ok),
                (Who::Unrelated, Own, ok),
                (Who::ServiceAccount, Own, ok),
                (Who::Anonymous, Own, unauth),
                (Who::Disabled, Own, unauth),
            ],
        );
        let reads: &[(Who, Relation, StatusCode)] = &[
            (Who::Admin, Own, ok),
            (Who::Operator, Own, ok),
            (Who::Owner, Own, ok),
            (Who::Granted(Level::View), Own, ok),
            (Who::ServiceAccount, Own, ok),
            (Who::Unrelated, Own, hidden),
            (Who::Owner, Other, hidden),
            (Who::Admin, Unknown, hidden),
            (Who::Anonymous, Own, unauth),
            (Who::Disabled, Own, unauth),
        ];
        rows(Method::GET, one, reads);
        rows(
            Method::GET,
            "/api/v1/servers/{server}/effective-config",
            reads,
        );
        let edits: &[(Who, Relation, StatusCode)] = &[
            (Who::Admin, Own, stale),
            (Who::Owner, Own, stale),
            (Who::Operator, Own, stale),
            (Who::Granted(Level::Configure), Own, stale),
            (Who::Granted(Level::View), Own, forbidden),
            (Who::ServiceAccount, Own, forbidden),
            (Who::Unrelated, Own, hidden),
            (Who::Owner, Other, hidden),
            (Who::Admin, Unknown, hidden),
            (Who::Anonymous, Own, unauth),
        ];
        let mut patch_rows = Vec::new();
        for (who, rel, expect) in edits {
            patch_rows.push(case(Method::PATCH, one, *who, *rel, *expect).with_body(stale_patch));
            patch_rows.push(case(Method::PATCH, one, *who, *rel, *expect).with_body(stale_limits));
        }
        cases.extend(patch_rows);
        let edit_ok = |rows: &[(Who, Relation, StatusCode)],
                       ok: StatusCode|
         -> Vec<(Who, Relation, StatusCode)> {
            rows.iter()
                .map(|(w, r, s)| (*w, *r, if *s == stale { ok } else { *s }))
                .collect()
        };
        for (who, rel, expect) in edit_ok(edits, none) {
            cases.push(
                case(
                    Method::PUT,
                    "/api/v1/servers/{server}/secrets/password",
                    who,
                    rel,
                    expect,
                )
                .with_body(clear_secret),
            );
        }
        // Nothing was generated for the server, so whoever may look gets told that.
        for (who, rel, expect) in edit_ok(edits, StatusCode::CONFLICT) {
            cases.push(case(
                Method::POST,
                "/api/v1/servers/{server}/secrets/rcon_password/reveal",
                who,
                rel,
                expect,
            ));
        }
        let mut rows = |m: Method, p: &'static str, rows: &[(Who, Relation, StatusCode)]| {
            for (who, rel, expect) in rows {
                cases.push(case(m.clone(), p, *who, *rel, *expect));
            }
        };
        let install_rows = edit_ok(edits, accepted);
        rows(
            Method::POST,
            "/api/v1/servers/{server}/install",
            &install_rows,
        );
        rows(
            Method::POST,
            "/api/v1/servers/{server}/update",
            &install_rows,
        );
        rows(
            Method::POST,
            "/api/v1/servers/{server}/rollback",
            &install_rows,
        );
        rows(
            Method::POST,
            "/api/v1/servers/{server}/start",
            &[
                (Who::Owner, Own, accepted),
                (Who::Operator, Own, accepted),
                (Who::Granted(Level::Start), Own, accepted),
                (Who::Granted(Level::Stop), Own, forbidden),
                (Who::Granted(Level::View), Own, forbidden),
                (Who::Unrelated, Own, hidden),
                (Who::Admin, Unknown, hidden),
                (Who::Anonymous, Own, unauth),
            ],
        );
        for path in [
            "/api/v1/servers/{server}/stop",
            "/api/v1/servers/{server}/kill",
        ] {
            rows(
                Method::POST,
                path,
                &[
                    (Who::Owner, Own, accepted),
                    (Who::Operator, Own, accepted),
                    (Who::Granted(Level::Stop), Own, accepted),
                    (Who::Granted(Level::Start), Own, forbidden),
                    (Who::Granted(Level::View), Own, forbidden),
                    (Who::Unrelated, Own, hidden),
                    (Who::Admin, Unknown, hidden),
                    (Who::Anonymous, Own, unauth),
                ],
            );
        }
        rows(
            Method::POST,
            "/api/v1/servers/{server}/restart",
            &[
                (Who::Owner, Own, accepted),
                (Who::Granted(Level::Edit), Own, accepted),
                (Who::Granted(Level::Start), Own, forbidden),
                (Who::Granted(Level::Stop), Own, forbidden),
                (Who::Unrelated, Own, hidden),
                (Who::Admin, Unknown, hidden),
                (Who::Anonymous, Own, unauth),
            ],
        );
        for method in [Method::POST, Method::DELETE] {
            rows(
                method,
                "/api/v1/servers/{server}/favorite",
                &[
                    (Who::Owner, Own, none),
                    (Who::Granted(Level::View), Own, none),
                    (Who::Operator, Own, none),
                    (Who::Unrelated, Own, hidden),
                    (Who::Owner, Other, hidden),
                    (Who::Admin, Unknown, hidden),
                    (Who::Anonymous, Own, unauth),
                ],
            );
        }
        for method in [Method::GET, Method::PUT, Method::DELETE] {
            rows(
                method,
                "/api/v1/servers/{server}/watch",
                &[
                    (Who::Admin, Own, ok),
                    (Who::Owner, Own, ok),
                    (Who::Granted(Level::View), Own, ok),
                    (Who::Operator, Own, ok),
                    (Who::Unrelated, Own, hidden),
                    (Who::Owner, Other, hidden),
                    (Who::Admin, Unknown, hidden),
                    (Who::Anonymous, Own, unauth),
                ],
            );
        }
        // Creates: on a host the caller sees with server.create there or globally.
        for (who, rel, expect) in [
            (Who::Admin, Own, accepted),
            (Who::Operator, Own, accepted),
            (Who::Owner, Own, accepted),
            (Who::Owner, Other, hidden),
            (Who::ServiceAccount, Own, forbidden),
            (Who::Unrelated, Own, hidden),
            (Who::Granted(Level::Admin), Own, hidden),
            (Who::Admin, Unknown, hidden),
            (Who::Anonymous, Own, unauth),
            (Who::Disabled, Own, unauth),
        ] {
            cases.push(case(Method::POST, SERVERS, who, rel, expect).with_body(create_case));
        }
        // Deletion and ownership change the world's servers, so they come last.
        for (who, rel, expect) in [
            (Who::Operator, Own, forbidden),
            (Who::Granted(Level::Edit), Own, forbidden),
            (Who::Granted(Level::View), Own, forbidden),
            (Who::Unrelated, Own, hidden),
            (Who::Admin, Unknown, hidden),
            (Who::Anonymous, Own, unauth),
            (Who::Admin, Other, accepted),
            (Who::Owner, Own, accepted),
        ] {
            cases.push(case(Method::DELETE, one, who, rel, expect));
        }
        for (who, rel, expect) in [
            (Who::Granted(Level::Edit), Own, forbidden),
            (Who::Operator, Own, forbidden),
            (Who::Unrelated, Own, hidden),
            (Who::Admin, Unknown, hidden),
            (Who::Anonymous, Own, unauth),
            (Who::Admin, Other, none),
            (Who::Owner, Own, none),
        ] {
            cases.push(
                case(
                    Method::POST,
                    "/api/v1/servers/{server}/owner",
                    who,
                    rel,
                    expect,
                )
                .with_body(new_owner),
            );
        }
        authz_cases(&world, &cases).await;

        let moved = SqlGameServerRepo::new(world.db().clone())
            .get(&world.entities.server_own)
            .await
            .unwrap();
        assert_ne!(moved.owner_id.as_deref(), Some(world.owner.0.id.as_str()));
        world.app.state.shutdown.cancel();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_closed_database_answers_nothing_to_the_process_wide_registries() {
    let test = harness::TestDb::sqlite_unmigrated().await;
    test.db.migrate().await.unwrap();
    let db = test.db.clone();
    let sources = ServerSources::new(db.clone());
    db.close().await;
    assert_eq!(sources.game_ids_with_servers().await.unwrap().len(), 0);
    assert_eq!(sources.profile_ids_in_use().await.unwrap().len(), 0);
    assert!(!sources.allows("host", "game").await.unwrap());
}

/// The next server state published on `live`.
async fn next_state(
    live: &mut tokio::sync::broadcast::Receiver<Arc<gw_server::events::Stamped>>,
) -> (String, Option<String>) {
    loop {
        let event = tokio::time::timeout(WAIT, live.recv())
            .await
            .expect("no server event")
            .unwrap();
        if let EventPayload::ServerState { state, reason, .. } = &event.payload {
            return (state.clone(), reason.clone());
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repeated_create_with_the_same_key_answers_once() {
    with_each_backend(|db, _| async move {
        let world = setup(db).await;
        let user = world.operator.0.id.clone();
        let key = [(
            header::HeaderName::from_static("idempotency-key"),
            "wizard-1",
        )];
        let create = |name: &'static str| {
            let (world, key) = (&world, &key);
            async move {
                send_with(
                    world,
                    Who::Operator,
                    Method::POST,
                    SERVERS,
                    Some(create_body(name, &world.entities.host_own)),
                    key,
                )
                .await
            }
        };
        let before = footprint(&world, &user).await;
        let (status, first, _) = create("Once").await;
        assert_eq!(status, StatusCode::ACCEPTED, "{first}");
        let after_one = footprint(&world, &user).await;
        assert_eq!(after_one.servers, before.servers + 1);

        let (status, again, _) = create("Once").await;
        assert_eq!(status, StatusCode::ACCEPTED, "{again}");
        assert_eq!(again["server"]["id"], first["server"]["id"]);
        assert_eq!(again["activity_id"], first["activity_id"]);
        assert_eq!(footprint(&world, &user).await, after_one);

        let (status, reused, _) = create("Another").await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reused}");
        assert_eq!(reused["code"], "idempotency_key_reused");
        assert_eq!(footprint(&world, &user).await, after_one);

        // Another account may use the same key for its own create.
        let (status, other, _) = send_with(
            &world,
            Who::Admin,
            Method::POST,
            SERVERS,
            Some(create_body("Once", &world.entities.host_own)),
            &key,
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{other}");
        assert_ne!(other["server"]["id"], first["server"]["id"]);
        world.app.state.shutdown.cancel();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn create_options_list_hosts_with_reasons_and_preview_ports() {
    with_each_backend(|db, _| async move {
        let world = setup(db).await;
        let path = format!(
            "{SERVERS}/create-options?game_id={GAME}&host_id={}",
            world.entities.host_own
        );
        let (status, options) = send(&world, Who::Operator, Method::GET, &path, None).await;
        assert_eq!(status, StatusCode::OK, "{options}");
        let hosts = options["hosts"].as_array().unwrap();
        let own = hosts
            .iter()
            .find(|h| h["id"] == world.entities.host_own.as_str())
            .expect("the operator sees the host");
        assert_eq!(own["eligible"], false);
        assert_eq!(own["reason"], "offline");
        assert_eq!(options["acceptances"], json!([]));
        assert_eq!(options["settings"].as_array().unwrap().len(), 0);

        let (status, _) = send(&world, Who::Anonymous, Method::GET, &path, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let unknown = format!("{SERVERS}/create-options?game_id=missing");
        let (status, _) = send(&world, Who::Operator, Method::GET, &unknown, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let (status, other) = send(&world, Who::Unrelated, Method::GET, &path, None).await;
        if status == StatusCode::OK {
            assert!(
                other["hosts"].as_array().unwrap().is_empty(),
                "an account without a host sees none: {other}"
            );
        }
        world.app.state.shutdown.cancel();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn degraded_steps_are_stored_and_cleared_by_the_next_report() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let world = setup(db).await;
            let (port, handle) = serve(&world).await;
            let identity = Identity::enroll(&world, 34).await;
            let mut woven = FakeWoven::connect(port, &identity, hello("0.1.0")).await;
            let (status, created) = send(
                &world,
                Who::Operator,
                Method::POST,
                SERVERS,
                Some(create_body("Stepped", &identity.host_id)),
            )
            .await;
            assert_eq!(status, StatusCode::ACCEPTED, "{created}");
            let id = created["server"]["id"].as_str().unwrap().to_owned();
            assert_eq!(created["server"]["degraded_steps"], json!([]));
            let mut live = world
                .app
                .state
                .events
                .subscribe(&Topic::server(&id), None)
                .unwrap()
                .events;
            let report = |state: ServerRunState, steps: &[&str]| {
                Body::Event(Event::ServerState {
                    server_id: Uuid::parse_str(&id).unwrap(),
                    state,
                    detail: None,
                    exit_code: None,
                    config_hash: None,
                    console_tail: Vec::new(),
                    degraded_steps: steps.iter().map(|step| (*step).to_owned()).collect(),
                })
            };
            let steps_of = || {
                let world = &world;
                let path = format!("{SERVERS}/{id}");
                async move {
                    let (status, server) =
                        send(world, Who::Operator, Method::GET, &path, None).await;
                    assert_eq!(status, StatusCode::OK, "{server}");
                    server["degraded_steps"].clone()
                }
            };

            woven
                .send(report(ServerRunState::Running, &["db", "proxy"]))
                .await;
            next_state(&mut live).await;
            assert_eq!(steps_of().await, json!(["db", "proxy"]));

            woven.send(report(ServerRunState::Running, &[])).await;
            next_state(&mut live).await;
            assert_eq!(steps_of().await, json!([]));

            woven.close().await;
            stop(&world, handle).await;
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_game_keeps_the_system_its_servers_run_on() {
    with_each_backend(|db, _| async move {
        let world = setup(db.clone()).await;
        let (status, created) = send(
            &world,
            Who::Operator,
            Method::POST,
            SERVERS,
            Some(create_body("Stays", &world.entities.host_own)),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{created}");

        let path = format!("/api/v1/games/{GAME}");
        let change = |body: Value| send(&world, Who::Admin, Method::PATCH, &path, Some(body));
        let (status, refused) = change(json!({ "supports_linux": false })).await;
        assert_eq!(status, StatusCode::CONFLICT, "{refused}");
        assert_eq!(refused["code"], "game_system_in_use");

        // An import, and so the upstream job, is held to the same rule.
        let bundle = |windows: bool, linux: bool| {
            json!({
                "format": "gameweaver-catalog", "schema_version": 1,
                "generated_at": OLD, "source_instance": "test",
                "games": [{ "slug": "server-game", "name": "Server Game", "source_kind": "manual",
                    "metadata": { "supports_windows": windows, "supports_linux": linux } }],
            })
        };
        for dry in ["?dry_run=true", ""] {
            let import = format!("/api/v1/catalog/import{dry}");
            let (_, report) = send(
                &world,
                Who::Admin,
                Method::POST,
                &import,
                Some(bundle(true, false)),
            )
            .await;
            let reason = report["rejected"][0]["reasons"][0].as_str().unwrap();
            assert!(reason.contains("run on linux hosts"), "{report}");
        }
        let kept = SqlGameRepo::new(db.clone()).get(GAME).await.unwrap();
        assert!(kept.supports_linux);

        // A system no server uses can go.
        let (status, game) = change(json!({ "supports_windows": false })).await;
        assert_eq!(status, StatusCode::OK, "{game}");
        world.app.state.shutdown.cancel();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_of_another_system_gets_no_files() {
    with_each_backend(|db, _| async move {
        let world = setup(db.clone()).await;
        let body = || Some(create_body("Stays", &world.entities.host_own));
        let (status, created) = send(&world, Who::Operator, Method::POST, SERVERS, body()).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{created}");
        let games = SqlGameRepo::new(db.clone());
        let mut game = games.get(GAME).await.unwrap();
        game.supports_windows = false;
        let write = games.clone();
        db.tx(move |tx| Box::pin(async move { write.update_in(tx, &game).await }))
            .await
            .unwrap();

        // The host comes back on another system: neither its server nor a new one is installed.
        set_os(&db, &world.entities.host_own, "windows").await;
        let id = created["server"]["id"].as_str().unwrap();
        let install = format!("{}/install", server_path(id));
        for (path, body) in [(install.as_str(), None), (SERVERS, body())] {
            let (status, refused) = send(&world, Who::Operator, Method::POST, path, body).await;
            assert_eq!(status, StatusCode::CONFLICT, "{path}: {refused}");
            assert_eq!(refused["code"], "unsupported_os");
        }
        world.app.state.shutdown.cancel();
    })
    .await;
}

/// Takes Linux away from a game without servers after the service looked at it.
#[derive(Debug)]
struct Narrow(GameRow, SqlGameRepo);

impl CreateGuard for Narrow {
    fn order(&self) -> u32 {
        ORDER_HOST_SYSTEM - 1
    }

    fn name(&self) -> &'static str {
        "narrow"
    }

    fn check<'a>(&'a self, tx: &'a mut Tx, _: &'a CreateContext) -> HookFuture<'a, GuardOutcome> {
        Box::pin(async move {
            let mut game = self.0.clone();
            game.supports_linux = false;
            self.1.update_in(tx, &game).await?;
            Ok(GuardOutcome::Proceed)
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_of_the_systems_during_a_create_is_not_missed() {
    with_each_backend(|db, _| async move {
        let world = setup(db.clone()).await;
        let game = GameRow {
            id: gw_db::new_id(),
            slug: "unused-game".into(),
            ..game_row()
        };
        let mut profile = profile_row(&gw_db::new_id(), "default", &default_definition());
        profile.game_id.clone_from(&game.id);
        let (games, profiles) = (
            SqlGameRepo::new(db.clone()),
            SqlProfileRepo::new(db.clone()),
        );
        let (writer, row) = (games.clone(), game.clone());
        db.tx(move |tx| {
            Box::pin(async move {
                writer.create_in(tx, &row).await?;
                profiles.create_in(tx, &profile).await
            })
        })
        .await
        .unwrap();
        woven_support::add_game_file(&db, &game.id).await;
        let mut body = create_body("Late", &world.entities.host_own);
        body["game_id"] = json!(game.id);
        service(&world).update_hooks(|hooks| hooks.guard(Arc::new(Narrow(game, games))));
        let (status, refused) =
            send(&world, Who::Operator, Method::POST, SERVERS, Some(body)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{refused}");
        assert_eq!(refused["code"], "unsupported_os");
        world.app.state.shutdown.cancel();
    })
    .await;
}
