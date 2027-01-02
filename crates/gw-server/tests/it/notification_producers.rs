//! Notification producers and personal channels: a server crash, a failed backup and a host
//! that stays offline each notify the owner and the administrators once per transition, and
//! each queues one delivery for every channel that should hear about it; a personal channel
//! only hears about its owner's entities, and only its owner can manage it.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness, woven_session, woven_support};

use std::sync::Arc;
use std::time::Duration;

use auth_support::Call;
use authz::{Case, Ctx, Relation, Who, World, authz_cases, case, insert_grant};
use axum::http::{Method, StatusCode};
use gw_db::Db;
use gw_db::repo::commands::{FAILED, SUCCEEDED};
use gw_db::repo::game_servers::{GameServerRepo, GameServerRow, SqlGameServerRepo};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::grants::{GrantPrincipal, GrantRepo, SqlGrantRepo};
use gw_db::repo::hosts::{HostTelemetryRepo, SqlHostRepo};
use gw_db::repo::notification_channels::SqlNotificationChannelRepo;
use gw_db::repo::profiles::{ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_db::repo::roles::USER_ROLE_ID;
use gw_protocol::backup::BackupSkipped;
use gw_protocol::envelope::Body;
use gw_protocol::event::{Event, ResultData, ServerRunState};
use gw_server::hosts::offline::HostOfflineNotices;
use gw_server::woven::commands::Finished;
use harness::with_each_backend;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use woven_session::{FakeWoven, Identity, WAIT, hello, serve, stop};
use woven_support::rig;

const GAME: &str = "00000000-0000-7000-8000-0000000000bb";
const OLD: &str = "2020-01-01T00:00:00.000Z";
const OWN_CHANNELS: &str = "/api/v1/me/notification-channels";
const ADMIN_CHANNELS: &str = "/api/v1/admin/notification-channels";
const SECRET: &str = "0123456789abcdef-signing";
const EVENTS: [&str; 3] = ["server_crashed", "backup_failed", "host_offline"];

fn game_row() -> GameRow {
    GameRow {
        id: GAME.to_owned(),
        name: "Notice Game".into(),
        slug: "notice-game".into(),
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

fn profile_row(id: &str, kind: &str, definition: &Value) -> ProfileRow {
    ProfileRow {
        id: id.to_owned(),
        game_id: GAME.to_owned(),
        kind: kind.to_owned(),
        name: format!("{kind} {}", &id[..8]),
        owner_id: None,
        allow_auto_delete: false,
        origin: gw_db::repo::profiles::ORIGIN_NATIVE.to_owned(),
        review_required: false,
        definition_json: definition.to_string(),
        schema_version: 1,
        version: 1,
        created_at: OLD.into(),
        updated_at: OLD.into(),
    }
}

fn server_row(id: &str, name: &str, host: &str, owner: &str) -> GameServerRow {
    GameServerRow {
        id: id.to_owned(),
        name: name.to_owned(),
        owner_id: Some(owner.to_owned()),
        host_id: host.to_owned(),
        game_id: GAME.to_owned(),
        override_profile_id: gw_db::new_id(),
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

async fn insert_server(db: &Db, row: GameServerRow) {
    let (profiles, servers) = (
        SqlProfileRepo::new(db.clone()),
        SqlGameServerRepo::new(db.clone()),
    );
    let profile = profile_row(
        &row.override_profile_id,
        "server",
        &json!({"schema_version": 1}),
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

struct Rig {
    world: World,
    db: Db,
    host: String,
    owner: String,
    alice: String,
}

impl Rig {
    /// A world with the servers feature started, a Woven host owned by the world's owner and
    /// Alice, a member who owns one server on that host.
    async fn new(db: Db) -> (Self, Identity) {
        let (mut world, _) = rig(db.clone()).await;
        let alice = world.add_user("alice", &[USER_ROLE_ID], &[]).await.0.id;
        world.add_user("bob", &[USER_ROLE_ID], &[]).await;
        world.add_user("dave", &[USER_ROLE_ID], &[]).await;
        let default = profile_row(
            &gw_db::new_id(),
            "default",
            &json!({
                "schema_version": 1,
                "resources": [{ "key": "world", "kind": "save_path_root", "content": "binary",
                                "path_linux": "world", "path_windows": "world" }]
            }),
        );
        let (games, profiles) = (
            SqlGameRepo::new(db.clone()),
            SqlProfileRepo::new(db.clone()),
        );
        db.tx(move |tx| {
            Box::pin(async move {
                games.create_in(tx, &game_row()).await?;
                profiles.create_in(tx, &default).await
            })
        })
        .await
        .unwrap();
        let identity = Identity::enroll(&world, 41).await;
        let owner = world.owner.0.id.clone();
        let host = identity.host_id.clone();
        let (hosts, id, set) = (SqlHostRepo::new(db.clone()), host.clone(), owner.clone());
        db.tx(move |tx| Box::pin(async move { hosts.set_owner_in(tx, &id, &set).await }))
            .await
            .unwrap();
        insert_server(
            &db,
            server_row(&gw_db::new_id(), "Alice Server", &host, &alice),
        )
        .await;
        world.app.state = gw_server::servers::start(world.app.state.clone()).unwrap();
        (
            Self {
                world,
                db,
                host,
                owner,
                alice,
            },
            identity,
        )
    }

    async fn send(
        &self,
        who: Who,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut call = Call::new(method, path).ip(86);
        if let Some(body) = body {
            call = call.json(body);
        }
        if let Some(cookie) = self.world.session_for(who).await {
            call = call.cookie(&cookie);
        }
        let reply = self.world.app.send(call.build()).await;
        (reply.status, reply.body)
    }

    async fn server(&self, name: &str, owner: &str) -> String {
        let id = gw_db::new_id();
        insert_server(&self.db, server_row(&id, name, &self.host, owner)).await;
        id
    }

    async fn channel(&self, who: Who, path: &str, name: &str) -> String {
        let (status, body) = self
            .send(
                who,
                Method::POST,
                path,
                Some(json!({
                    "kind": "webhook",
                    "name": name,
                    "url": "https://example.com/hook",
                    "secret": SECRET,
                    "events": EVENTS,
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["id"].as_str().unwrap().to_owned()
    }

    /// Deliveries ever queued for `channel`.
    async fn deliveries(&self, channel: &str) -> u64 {
        let counts = SqlNotificationChannelRepo::new(self.db.clone())
            .delivery_counts()
            .await
            .unwrap();
        counts
            .get(channel)
            .map_or(0, |c| c.queued + c.sent + c.failed)
    }

    async fn wait_deliveries(&self, channel: &str, expected: u64) {
        let deadline = tokio::time::Instant::now() + WAIT;
        while self.deliveries(channel).await < expected {
            assert!(
                tokio::time::Instant::now() < deadline,
                "channel {channel} did not reach {expected} deliveries"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    fn user_id(&self, name: &'static str) -> String {
        self.world.account(Who::Named(name)).unwrap().0.id.clone()
    }

    /// Give the named account a grant of `verb` on one server or host; returns the grant id.
    async fn grant(&self, name: &'static str, verb: &str, scope: &str, id: &str) -> String {
        self.grant_to(self.user_id(name), verb, scope, id).await
    }

    async fn grant_to(&self, user: String, verb: &str, scope: &str, id: &str) -> String {
        insert_grant(&self.db, GrantPrincipal::User(user), verb, scope, id).await
    }

    async fn revoke(&self, grant: String) {
        let repo = SqlGrantRepo::new(self.db.clone());
        self.db
            .tx(move |tx| Box::pin(async move { repo.delete_in(tx, &grant).await }))
            .await
            .unwrap();
    }

    /// Start (`PUT`) or stop (`DELETE`) `who` watching `kind` (`servers` or `hosts`) `id`.
    async fn watch(&self, who: Who, method: Method, kind: &str, id: &str) -> Value {
        let (status, body) = self
            .send(who, method, &format!("/api/v1/{kind}/{id}/watch"), None)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    /// Crash `server` and wait until the admin channel has heard about it.
    async fn crash(&self, woven: &mut FakeWoven, server: &str, admin: &str, deliveries: u64) {
        woven.send(report(server, ServerRunState::Running)).await;
        woven.send(report(server, ServerRunState::Crashed)).await;
        self.wait_deliveries(admin, deliveries).await;
    }

    /// Notifications of `who` whose title contains `needle`.
    async fn bell(&self, who: Who, needle: &str) -> usize {
        let (status, body) = self
            .send(who, Method::GET, "/api/v1/notifications", None)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|n| n["title"].as_str().unwrap_or_default().contains(needle))
            .count()
    }
}

fn report(server: &str, state: ServerRunState) -> Body {
    Body::Event(Event::ServerState {
        server_id: Uuid::parse_str(server).unwrap(),
        state,
        detail: Some("crash".to_owned()),
        exit_code: (state == ServerRunState::Crashed).then_some(3),
        config_hash: None,
        console_tail: Vec::new(),
        degraded_steps: Vec::new(),
    })
}

async fn stored_state(db: &Db, id: &str) -> String {
    SqlGameServerRepo::new(db.clone())
        .get(id)
        .await
        .unwrap()
        .actual_state
}

async fn wait_state(db: &Db, id: &str, state: &str) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while stored_state(db, id).await != state {
        assert!(
            tokio::time::Instant::now() < deadline,
            "{id} never reached {state}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crash_notifies_once_and_reaches_only_the_owners_channels() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let (rig, identity) = Rig::new(db.clone()).await;
            let (port, handle) = serve(&rig.world).await;
            let mut woven = FakeWoven::connect(port, &identity, hello("0.1.0")).await;
            let admin = rig.channel(Who::Admin, ADMIN_CHANNELS, "ops").await;
            let mine = rig.channel(Who::Owner, OWN_CHANNELS, "mine").await;
            let alices = rig.channel(Who::Named("alice"), OWN_CHANNELS, "hers").await;

            let first = rig.server("First", &rig.owner).await;
            woven.send(report(&first, ServerRunState::Running)).await;
            woven.send(report(&first, ServerRunState::Crashed)).await;
            rig.wait_deliveries(&admin, 1).await;
            rig.wait_deliveries(&mine, 1).await;
            assert_eq!(rig.deliveries(&alices).await, 0);
            assert_eq!(rig.bell(Who::Owner, "First crashed").await, 1);
            // The admin channel is the oversight path; an administrator who does not watch
            // gets no bell.
            assert_eq!(rig.bell(Who::Admin, "First crashed").await, 0);
            assert_eq!(rig.bell(Who::Unrelated, "First crashed").await, 0);
            assert_eq!(rig.bell(Who::Named("alice"), "First crashed").await, 0);

            // The state persists: the same report again notifies nobody. A second server
            // crashing afterward is the barrier that shows nothing else was queued.
            woven.send(report(&first, ServerRunState::Crashed)).await;
            let second = rig.server("Second", &rig.owner).await;
            woven.send(report(&second, ServerRunState::Running)).await;
            woven.send(report(&second, ServerRunState::Crashed)).await;
            wait_state(&rig.db, &second, "crashed").await;
            rig.wait_deliveries(&admin, 2).await;
            rig.wait_deliveries(&mine, 2).await;
            assert_eq!(rig.deliveries(&admin).await, 2);
            assert_eq!(rig.deliveries(&mine).await, 2);
            assert_eq!(rig.bell(Who::Owner, "crashed").await, 2);

            // After a transfer the old owner's channel stops hearing about the server.
            let third = rig.server("Third", &rig.owner).await;
            let (servers, id, alice) = (
                SqlGameServerRepo::new(rig.db.clone()),
                third.clone(),
                rig.alice.clone(),
            );
            rig.db
                .tx(move |tx| {
                    Box::pin(async move {
                        servers
                            .set_owner_in(tx, &id, &alice, "2026-12-19T10:00:00.000Z")
                            .await
                    })
                })
                .await
                .unwrap();
            woven.send(report(&third, ServerRunState::Running)).await;
            woven.send(report(&third, ServerRunState::Crashed)).await;
            rig.wait_deliveries(&alices, 1).await;
            rig.wait_deliveries(&admin, 3).await;
            assert_eq!(rig.deliveries(&mine).await, 2);
            assert_eq!(rig.bell(Who::Named("alice"), "Third crashed").await, 1);

            woven.close().await;
            stop(&rig.world, handle).await;
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_backup_notifies_once() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let (rig, _identity) = Rig::new(db.clone()).await;
            let admin = rig.channel(Who::Admin, ADMIN_CHANNELS, "ops").await;
            let mine = rig.channel(Who::Owner, OWN_CHANNELS, "mine").await;
            let alices = rig.channel(Who::Named("alice"), OWN_CHANNELS, "hers").await;
            let server = rig.server("Backed", &rig.owner).await;
            let (status, body) = rig
                .send(
                    Who::Admin,
                    Method::POST,
                    &format!("/api/v1/servers/{server}/backups"),
                    Some(json!({"note": "before"})),
                )
                .await;
            assert_eq!(status, StatusCode::ACCEPTED, "{body}");
            let command_id = gw_db::repo::backups::BackupRepo::get(
                rig.world
                    .app
                    .state
                    .servers()
                    .unwrap()
                    .backups
                    .get()
                    .unwrap()
                    .repo(),
                body["id"].as_str().unwrap(),
            )
            .await
            .unwrap()
            .unwrap()
            .command_id
            .unwrap();
            let backups = Arc::clone(
                rig.world
                    .app
                    .state
                    .servers()
                    .unwrap()
                    .backups
                    .get()
                    .unwrap(),
            );
            let done = Finished {
                command_id,
                state: FAILED,
                data: None,
            };
            backups.on_finished(&done).await.unwrap();
            rig.wait_deliveries(&admin, 1).await;
            rig.wait_deliveries(&mine, 1).await;
            assert_eq!(rig.deliveries(&alices).await, 0);
            assert_eq!(rig.bell(Who::Owner, "Backup of Backed failed").await, 1);
            assert_eq!(rig.bell(Who::Unrelated, "Backup of Backed failed").await, 0);

            // Settling the same result again changes nothing.
            backups.on_finished(&done).await.unwrap();
            assert_eq!(rig.deliveries(&admin).await, 1);
            assert_eq!(rig.bell(Who::Owner, "Backup of Backed failed").await, 1);
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_backup_without_deduplicated_files_warns_once() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let (rig, _identity) = Rig::new(db.clone()).await;
            let server = rig.server("Backed", &rig.owner).await;
            let backups = Arc::clone(
                rig.world
                    .app
                    .state
                    .servers()
                    .unwrap()
                    .backups
                    .get()
                    .unwrap(),
            );
            let needle = "Backup of Backed is incomplete";
            for (reason, warnings) in [("hard_linked", 0), ("deduplicated", 1)] {
                let (status, body) = rig
                    .send(
                        Who::Admin,
                        Method::POST,
                        &format!("/api/v1/servers/{server}/backups"),
                        Some(json!({})),
                    )
                    .await;
                assert_eq!(status, StatusCode::ACCEPTED, "{body}");
                let id = body["id"].as_str().unwrap();
                let row = gw_db::repo::backups::BackupRepo::get(backups.repo(), id)
                    .await
                    .unwrap()
                    .unwrap();
                let done = Finished {
                    command_id: row.command_id.unwrap(),
                    state: SUCCEEDED,
                    data: Some(ResultData::Backup {
                        backup_id: id.parse().unwrap(),
                        size_bytes: 1,
                        sha256: "0".repeat(64),
                        files: 1,
                        skipped: vec![BackupSkipped {
                            path: "world/level.dat".into(),
                            reason: reason.into(),
                        }],
                        skipped_total: 1,
                        unsent: Vec::new(),
                    }),
                };
                // The second time the backup is settled already.
                backups.on_finished(&done).await.unwrap();
                backups.on_finished(&done).await.unwrap();
                assert_eq!(rig.bell(Who::Owner, needle).await, warnings, "{reason}");
                let row = gw_db::repo::backups::BackupRepo::get(backups.repo(), id)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(row.status, "ready");
            }
            assert_eq!(rig.bell(Who::Unrelated, needle).await, 0);
            assert_eq!(rig.bell(Who::Owner, "Backup of Backed failed").await, 0);
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_that_stays_offline_is_announced_once() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let (rig, identity) = Rig::new(db.clone()).await;
            let (port, handle) = serve(&rig.world).await;
            let state = &rig.world.app.state;
            let notices = HostOfflineNotices::new(
                db.clone(),
                Arc::clone(state.woven.as_ref().unwrap().hub()),
                Arc::clone(&state.events),
                None,
            )
            .grace(Duration::from_millis(400));
            let watcher = Arc::new(notices).start(CancellationToken::new());
            let admin = rig.channel(Who::Admin, ADMIN_CHANNELS, "ops").await;
            let mine = rig.channel(Who::Owner, OWN_CHANNELS, "mine").await;
            let alices = rig.channel(Who::Named("alice"), OWN_CHANNELS, "hers").await;

            // A host that reconnects within the grace period is not announced.
            let woven = FakeWoven::connect(port, &identity, hello("0.1.0")).await;
            woven.close().await;
            let woven = FakeWoven::connect(port, &identity, hello("0.1.0")).await;
            woven.close().await;
            rig.wait_deliveries(&admin, 1).await;
            rig.wait_deliveries(&mine, 1).await;
            // The first loss never fired, so exactly one notice exists for the second.
            tokio::time::sleep(Duration::from_millis(900)).await;
            assert_eq!(rig.deliveries(&admin).await, 1);
            assert_eq!(rig.deliveries(&mine).await, 1);
            assert_eq!(rig.deliveries(&alices).await, 0);
            assert_eq!(rig.bell(Who::Owner, "is offline").await, 1);
            assert_eq!(rig.bell(Who::Admin, "is offline").await, 0);
            assert_eq!(rig.bell(Who::Unrelated, "is offline").await, 0);

            watcher.abort();
            stop(&rig.world, handle).await;
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crash_goes_to_the_owner_and_the_watchers_who_can_still_view() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let (rig, identity) = Rig::new(db.clone()).await;
            let (port, handle) = serve(&rig.world).await;
            let mut woven = FakeWoven::connect(port, &identity, hello("0.1.0")).await;
            let admin = rig.channel(Who::Admin, ADMIN_CHANNELS, "ops").await;

            let plain = rig.server("Plain", &rig.owner).await;
            let watched = rig.server("Watched", &rig.owner).await;
            let again = rig.server("Again", &rig.owner).await;
            for server in [&watched, &again] {
                rig.grant_to(rig.owner.clone(), "server.view", "server", server)
                    .await;
            }
            rig.grant_to(rig.owner.clone(), "server.view", "server", &plain)
                .await;
            rig.grant("bob", "server.view", "server", &plain).await;
            let lost = rig.grant("dave", "server.view", "server", &plain).await;
            rig.grant("alice", "server.view", "server", &plain).await;
            let bob = rig
                .watch(Who::Named("bob"), Method::PUT, "servers", &plain)
                .await;
            assert_eq!(
                (bob["watching"].clone(), bob["owner"].clone()),
                (json!(true), json!(false))
            );
            rig.watch(Who::Named("dave"), Method::PUT, "servers", &plain)
                .await;
            let both = rig.watch(Who::Owner, Method::PUT, "servers", &plain).await;
            assert_eq!(
                (both["watching"].clone(), both["owner"].clone()),
                (json!(true), json!(true))
            );
            rig.revoke(lost).await;

            rig.crash(&mut woven, &plain, &admin, 1).await;
            assert_eq!(
                rig.bell(Who::Owner, "Plain crashed").await,
                1,
                "owner who also watches"
            );
            assert_eq!(
                rig.bell(Who::Named("bob"), "Plain crashed").await,
                1,
                "viewer who watches"
            );
            assert_eq!(
                rig.bell(Who::Named("dave"), "Plain crashed").await,
                0,
                "watcher without access"
            );
            assert_eq!(
                rig.bell(Who::Named("alice"), "Plain crashed").await,
                0,
                "viewer who does not watch"
            );
            assert_eq!(
                rig.bell(Who::Admin, "Plain crashed").await,
                0,
                "admin who does not watch"
            );
            assert_eq!(rig.bell(Who::Unrelated, "Plain crashed").await, 0);

            // The owner is told without a watch; an admin who watches is told.
            let state = rig
                .watch(Who::Admin, Method::PUT, "servers", &watched)
                .await;
            assert_eq!(state["watching"], true);
            rig.crash(&mut woven, &watched, &admin, 2).await;
            assert_eq!(rig.bell(Who::Owner, "Watched crashed").await, 1);
            assert_eq!(rig.bell(Who::Admin, "Watched crashed").await, 1);
            assert_eq!(rig.bell(Who::Named("bob"), "Watched crashed").await, 0);

            // Unwatching stops it; owners cannot opt out.
            rig.watch(Who::Admin, Method::DELETE, "servers", &watched)
                .await;
            let owner = rig
                .watch(Who::Owner, Method::DELETE, "servers", &watched)
                .await;
            assert_eq!(
                (owner["watching"].clone(), owner["owner"].clone()),
                (json!(false), json!(true))
            );
            rig.crash(&mut woven, &again, &admin, 3).await;
            assert_eq!(rig.bell(Who::Owner, "Again crashed").await, 1);
            assert_eq!(rig.bell(Who::Admin, "Again crashed").await, 0);

            woven.close().await;
            stop(&rig.world, handle).await;
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_transfer_moves_the_owner_notice_to_the_new_owner() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let (rig, identity) = Rig::new(db.clone()).await;
            let (port, handle) = serve(&rig.world).await;
            let mut woven = FakeWoven::connect(port, &identity, hello("0.1.0")).await;
            let admin = rig.channel(Who::Admin, ADMIN_CHANNELS, "ops").await;
            let moved = rig.server("Moved", &rig.owner).await;
            let (servers, id, alice) = (
                SqlGameServerRepo::new(rig.db.clone()),
                moved.clone(),
                rig.alice.clone(),
            );
            rig.db
                .tx(move |tx| {
                    Box::pin(async move {
                        servers
                            .set_owner_in(tx, &id, &alice, "2026-12-19T10:00:00.000Z")
                            .await
                    })
                })
                .await
                .unwrap();
            rig.crash(&mut woven, &moved, &admin, 1).await;
            assert_eq!(rig.bell(Who::Named("alice"), "Moved crashed").await, 1);
            assert_eq!(rig.bell(Who::Owner, "Moved crashed").await, 0);

            woven.close().await;
            stop(&rig.world, handle).await;
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_backup_follows_the_server_rules() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let (rig, _identity) = Rig::new(db.clone()).await;
            let admin = rig.channel(Who::Admin, ADMIN_CHANNELS, "ops").await;
            let server = rig.server("Saved", &rig.owner).await;
            rig.grant("bob", "server.view", "server", &server).await;
            rig.grant("alice", "server.view", "server", &server).await;
            rig.watch(Who::Named("bob"), Method::PUT, "servers", &server)
                .await;
            let (status, body) = rig
                .send(
                    Who::Admin,
                    Method::POST,
                    &format!("/api/v1/servers/{server}/backups"),
                    Some(json!({"note": "before"})),
                )
                .await;
            assert_eq!(status, StatusCode::ACCEPTED, "{body}");
            let backups = Arc::clone(
                rig.world
                    .app
                    .state
                    .servers()
                    .unwrap()
                    .backups
                    .get()
                    .unwrap(),
            );
            let command_id =
                gw_db::repo::backups::BackupRepo::get(backups.repo(), body["id"].as_str().unwrap())
                    .await
                    .unwrap()
                    .unwrap()
                    .command_id
                    .unwrap();
            backups
                .on_finished(&Finished {
                    command_id,
                    state: FAILED,
                    data: None,
                })
                .await
                .unwrap();
            rig.wait_deliveries(&admin, 1).await;
            let needle = "Backup of Saved failed";
            assert_eq!(rig.bell(Who::Owner, needle).await, 1);
            assert_eq!(rig.bell(Who::Named("bob"), needle).await, 1);
            assert_eq!(rig.bell(Who::Named("alice"), needle).await, 0);
            assert_eq!(rig.bell(Who::Admin, needle).await, 0);
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_offline_host_goes_to_the_owner_and_the_watchers() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let (rig, identity) = Rig::new(db.clone()).await;
            let (port, handle) = serve(&rig.world).await;
            let state = &rig.world.app.state;
            let notices = HostOfflineNotices::new(
                db.clone(),
                Arc::clone(state.woven.as_ref().unwrap().hub()),
                Arc::clone(&state.events),
                None,
            )
            .grace(Duration::from_millis(200));
            let watcher = Arc::new(notices).start(CancellationToken::new());
            let admin = rig.channel(Who::Admin, ADMIN_CHANNELS, "ops").await;
            rig.grant_to(rig.owner.clone(), "host.view", "host", &rig.host)
                .await;
            rig.grant("bob", "host.view", "host", &rig.host).await;
            rig.grant("alice", "host.view", "host", &rig.host).await;
            rig.watch(Who::Named("bob"), Method::PUT, "hosts", &rig.host)
                .await;
            let owner = rig.watch(Who::Owner, Method::GET, "hosts", &rig.host).await;
            assert_eq!(
                (owner["watching"].clone(), owner["owner"].clone()),
                (json!(false), json!(true))
            );

            FakeWoven::connect(port, &identity, hello("0.1.0"))
                .await
                .close()
                .await;
            rig.wait_deliveries(&admin, 1).await;
            assert_eq!(rig.bell(Who::Owner, "is offline").await, 1);
            assert_eq!(rig.bell(Who::Named("bob"), "is offline").await, 1);
            assert_eq!(rig.bell(Who::Named("alice"), "is offline").await, 0);
            assert_eq!(rig.bell(Who::Admin, "is offline").await, 0);

            rig.watch(Who::Admin, Method::PUT, "hosts", &rig.host).await;
            FakeWoven::connect(port, &identity, hello("0.1.0"))
                .await
                .close()
                .await;
            rig.wait_deliveries(&admin, 2).await;
            assert_eq!(rig.bell(Who::Admin, "is offline").await, 1);
            assert_eq!(rig.bell(Who::Owner, "is offline").await, 2);

            watcher.abort();
            stop(&rig.world, handle).await;
        })
    })
    .await;
}

fn new_channel(ctx: &Ctx) -> Value {
    json!({
        "kind": "webhook",
        "name": format!("hook-{}", ctx.unique),
        "url": "https://example.com/hook",
        "secret": SECRET,
        "events": ["backup_failed"],
    })
}

fn rename(_: &Ctx) -> Value {
    json!({ "name": "renamed" })
}

fn route_cases() -> Vec<Case> {
    use Relation::Own;
    use Who::{Anonymous, Owner, Unrelated};
    let missing = "/api/v1/me/notification-channels/missing";
    let missing_test = "/api/v1/me/notification-channels/missing/test";
    let mut rows = vec![
        case(
            Method::GET,
            OWN_CHANNELS,
            Anonymous,
            Own,
            StatusCode::UNAUTHORIZED,
        ),
        case(Method::GET, OWN_CHANNELS, Owner, Own, StatusCode::OK),
        case(Method::GET, OWN_CHANNELS, Unrelated, Own, StatusCode::OK),
        case(
            Method::POST,
            OWN_CHANNELS,
            Anonymous,
            Own,
            StatusCode::UNAUTHORIZED,
        )
        .with_body(new_channel),
        case(Method::POST, OWN_CHANNELS, Owner, Own, StatusCode::CREATED).with_body(new_channel),
        // An account that owns nothing has nothing to be notified about.
        case(
            Method::POST,
            OWN_CHANNELS,
            Unrelated,
            Own,
            StatusCode::FORBIDDEN,
        )
        .with_body(new_channel),
    ];
    for (method, path, body) in [
        (Method::PATCH, missing, Some(rename as fn(&Ctx) -> Value)),
        (Method::DELETE, missing, None),
        (Method::POST, missing_test, None),
    ] {
        let with = |row: Case| match body {
            Some(body) => row.with_body(body),
            None => row,
        };
        rows.push(with(case(
            method.clone(),
            path,
            Anonymous,
            Own,
            StatusCode::UNAUTHORIZED,
        )));
        rows.push(with(case(
            method.clone(),
            path,
            Owner,
            Own,
            StatusCode::NOT_FOUND,
        )));
        rows.push(with(case(
            method.clone(),
            path,
            Unrelated,
            Own,
            StatusCode::NOT_FOUND,
        )));
    }
    rows
}

#[tokio::test(flavor = "multi_thread")]
async fn personal_channel_routes_allow_deny_and_hide() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let (rig, _identity) = Rig::new(db).await;
            authz_cases(&rig.world, &route_cases()).await;
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_owner_manages_a_personal_channel() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let (rig, _identity) = Rig::new(db).await;
            let mine = rig.channel(Who::Owner, OWN_CHANNELS, "mine").await;
            let one = format!("{OWN_CHANNELS}/{mine}");
            let alice = Who::Named("alice");

            // Another account sees nothing of it and cannot touch it.
            let (status, list) = rig.send(alice, Method::GET, OWN_CHANNELS, None).await;
            assert_eq!(
                (status, list.as_array().unwrap().len()),
                (StatusCode::OK, 0)
            );
            for (method, path, body) in [
                (Method::PATCH, one.clone(), Some(json!({"name": "stolen"}))),
                (Method::DELETE, one.clone(), None),
                (Method::POST, format!("{one}/test"), None),
            ] {
                let (status, reply) = rig.send(alice, method.clone(), &path, body).await;
                assert_eq!(status, StatusCode::NOT_FOUND, "{method} {reply}");
            }

            // Personal channels cannot take instance-wide events, and the cap holds.
            let (status, _) = rig
                .send(
                    Who::Owner,
                    Method::POST,
                    OWN_CHANNELS,
                    Some(json!({
                        "kind": "discord", "name": "d",
                        "url": "https://discord.com/api/webhooks/1/x",
                        "events": ["update_available"],
                    })),
                )
                .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            for n in 1..10 {
                rig.channel(Who::Owner, OWN_CHANNELS, &format!("extra {n}"))
                    .await;
            }
            let (status, _) = rig
                .send(
                    Who::Owner,
                    Method::POST,
                    OWN_CHANNELS,
                    Some(json!({
                        "kind": "webhook", "name": "one too many",
                        "url": "https://example.com/hook", "secret": SECRET,
                        "events": ["backup_failed"],
                    })),
                )
                .await;
            assert_eq!(status, StatusCode::CONFLICT);

            // An administrator lists it, may disable or delete it, and may not change or test it.
            let (status, all) = rig
                .send(Who::Admin, Method::GET, ADMIN_CHANNELS, None)
                .await;
            assert_eq!(status, StatusCode::OK);
            assert!(
                all.as_array()
                    .unwrap()
                    .iter()
                    .any(|c| c["id"] == json!(mine) && c["owner_id"] == json!(rig.owner))
            );
            let admin_one = format!("{ADMIN_CHANNELS}/{mine}");
            for (method, path, body) in [
                (Method::PATCH, admin_one.clone(), Some(json!({"name": "x"}))),
                (
                    Method::PATCH,
                    admin_one.clone(),
                    Some(json!({"enabled": true})),
                ),
                (Method::POST, format!("{admin_one}/test"), None),
            ] {
                let (status, reply) = rig.send(Who::Admin, method.clone(), &path, body).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{method} {reply}");
            }
            let (status, reply) = rig
                .send(
                    Who::Admin,
                    Method::PATCH,
                    &admin_one,
                    Some(json!({"enabled": false})),
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{reply}");
            assert_eq!(reply["enabled"], false);
            let (status, _) = rig.send(Who::Admin, Method::DELETE, &admin_one, None).await;
            assert_eq!(status, StatusCode::NO_CONTENT);
            let (status, list) = rig.send(Who::Owner, Method::GET, OWN_CHANNELS, None).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(list.as_array().unwrap().len(), 9);
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn channel_names_are_unique_per_owner_only() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let (rig, _identity) = Rig::new(db).await;
            let mine = rig.channel(Who::Owner, OWN_CHANNELS, "alerts").await;
            // An instance-wide channel may reuse the name without any hint of the other.
            let shared = rig.channel(Who::Admin, ADMIN_CHANNELS, "alerts").await;
            assert_ne!(mine, shared);

            let body = json!({
                "kind": "webhook", "name": "alerts",
                "url": "https://example.com/hook", "secret": SECRET,
                "events": ["backup_failed"],
            });
            for (who, path) in [(Who::Owner, OWN_CHANNELS), (Who::Admin, ADMIN_CHANNELS)] {
                let (status, reply) = rig.send(who, Method::POST, path, Some(body.clone())).await;
                assert_eq!(status, StatusCode::CONFLICT, "{reply}");
            }

            // Renaming onto an existing name of the same owner conflicts as well.
            rig.channel(Who::Owner, OWN_CHANNELS, "other").await;
            let (status, reply) = rig
                .send(
                    Who::Owner,
                    Method::PATCH,
                    &format!("{OWN_CHANNELS}/{mine}"),
                    Some(json!({"name": "other"})),
                )
                .await;
            assert_eq!(status, StatusCode::CONFLICT, "{reply}");
        })
    })
    .await;
}
