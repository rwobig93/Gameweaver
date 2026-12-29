//! What a host holds of a server's profile while an install or update runs, fails or is
//! repeated: which starts are refused, and which paths a backup takes.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::profile_layers_api::{
    GAME, admin, finish, insert_profile, insert_server, profile_row, send, setup, until,
};
use crate::{authz, harness, woven_session};

use std::time::Duration;

use authz::World;
use axum::http::{Method, StatusCode};
use gw_db::Db;
use gw_db::repo::commands::CommandRepo;
use gw_db::repo::game_servers::{GameServerRepo, HostProfile, SqlGameServerRepo};
use gw_protocol::command::{Command, CommandKind};
use gw_protocol::event::Outcome;
use gw_server::woven::listener::ListenerHandle;
use harness::with_each_backend;
use serde_json::{Value, json};
use uuid::Uuid;
use woven_session::{FakeWoven, Identity, hello, serve, stop};

/// A game with one world, one configuration file and one program.
fn definition() -> Value {
    json!({
        "schema_version": 1,
        "resources": [
            { "key": "saves", "kind": "save_path_root", "content": "ignore",
              "path_linux": "world", "path_windows": "world" },
            { "key": "server-properties", "kind": "config_file", "content": "ini",
              "path_linux": "server.properties", "path_windows": "server.properties",
              "items": [{ "key": "motd", "value": "{{gw.server_name}}" }] },
            { "key": "logs", "kind": "log_path_root", "content": "ignore",
              "path_linux": "logs", "path_windows": "logs" }
        ],
        "launch": [{ "key": "server", "executable": "server.jar", "interpreter": "java",
                     "args": ["--nogui"] }]
    })
}

fn plain() -> Value {
    json!({ "schema_version": 1 })
}

fn arguments(arg: &str) -> Value {
    json!({ "schema_version": 2, "launch": [{ "step": "server", "args": [arg] }] })
}

fn saves_at(path: &str) -> Value {
    json!({ "schema_version": 2, "resources": [{
        "key": "saves", "path_linux": path, "path_windows": path
    }] })
}

const fn is_update(kind: &CommandKind) -> bool {
    matches!(kind, CommandKind::ServerUpdate { .. })
}

const fn is_backup(kind: &CommandKind) -> bool {
    matches!(kind, CommandKind::BackupCreate { .. })
}

const fn is_start(kind: &CommandKind) -> bool {
    matches!(kind, CommandKind::ServerStart { .. })
}

fn failed() -> Outcome {
    Outcome::Failed {
        code: "install_failed".into(),
        message: "no".into(),
    }
}

/// A connected host and one server on it.
struct Rig {
    db: Db,
    world: World,
    handle: ListenerHandle,
    woven: FakeWoven,
    host: String,
    server: String,
    path: String,
}

impl Rig {
    async fn new(db: Db) -> Self {
        let world = setup(&db, &definition()).await;
        let (port, handle) = serve(&world).await;
        let identity = Identity::enroll(&world, 44).await;
        let woven = FakeWoven::connect(port, &identity, hello("0.1.0")).await;
        let host = identity.host_id.clone();
        let server = insert_server(&db, &host, &plain(), None).await;
        let path = format!("/api/v1/servers/{server}");
        Self {
            db,
            world,
            handle,
            woven,
            host,
            server,
            path,
        }
    }

    /// Go on with `server`.
    fn turn_to(&mut self, server: &str) {
        self.path = format!("/api/v1/servers/{server}");
        server.clone_into(&mut self.server);
    }

    async fn close(self) {
        self.woven.close().await;
        stop(&self.world, self.handle).await;
    }

    async fn patch(&self, field: &str, value: Value) {
        let admin = admin(&self.world);
        let (_, row) = admin(Method::GET, &self.path, None).await;
        let mut body = json!({ "expected_version": row["version"] });
        body[field] = value;
        let (status, body) = admin(Method::PATCH, &self.path, Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    async fn act(&self, action: &str) -> (StatusCode, Value) {
        let path = format!("{}/{action}", self.path);
        admin(&self.world)(Method::POST, &path, None).await
    }

    async fn accepted(&self, action: &str) -> String {
        let (status, body) = self.act(action).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{action}: {body}");
        body["activity_id"].as_str().unwrap().to_owned()
    }

    async fn refused(&self, action: &str) -> (String, String) {
        let (status, body) = self.act(action).await;
        assert_eq!(status, StatusCode::CONFLICT, "{action}: {body}");
        let text = |name: &str| body[name].as_str().unwrap().to_owned();
        (text("code"), text("message"))
    }

    /// Finish every command before the first that `wanted` accepts, and answer with that one,
    /// which now runs.
    async fn running(&mut self, wanted: fn(&CommandKind) -> bool) -> Command {
        loop {
            let command = self.woven.command().await;
            if wanted(&command.kind) {
                self.woven.ack(command.command_id).await;
                return command;
            }
            finish(&mut self.woven, command.command_id).await;
        }
    }

    async fn known(&self) -> HostProfile {
        SqlGameServerRepo::new(self.db.clone())
            .host_profile(&self.server)
            .await
            .unwrap()
    }

    /// Wait until what is known about the host is as `wanted` says.
    async fn wait(&self, what: &str, wanted: impl Fn(&HostProfile) -> bool) {
        for _ in 0..300 {
            if wanted(&self.known().await) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        panic!("never {what}: {:?}", self.known().await);
    }

    /// End `command` and wait until the server drew its conclusion.
    async fn end(&mut self, command: Uuid, outcome: Outcome) {
        self.woven.result(command, outcome).await;
        self.wait("settled", |host| host.sent_profile_command_id.is_none())
            .await;
    }

    async fn update(&mut self, outcome: Outcome) {
        self.accepted("update").await;
        let update = self.running(is_update).await.command_id;
        self.end(update, outcome).await;
    }

    /// The paths of a backup asked for now. While something else runs on the server it waits.
    async fn backup(&mut self, queued: bool) -> Value {
        let path = format!("{}/backups", self.path);
        let (status, body) = admin(&self.world)(Method::POST, &path, Some(json!({}))).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        if !queued {
            let backup = self.running(is_backup).await.command_id;
            self.woven.result(backup, failed()).await;
        }
        body["include"].clone()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_backup_takes_the_paths_the_host_holds() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let mut rig = Rig::new(db).await;
            assert_eq!(
                rig.backup(false).await,
                json!(["server.properties", "world"])
            );
            // Never updated since the paths are recorded, the host has those of the game.
            rig.patch("override", saves_at("world-b")).await;
            assert_eq!(
                rig.backup(false).await,
                json!(["server.properties", "world"])
            );
            rig.update(Outcome::Succeeded).await;
            assert_eq!(
                rig.backup(false).await,
                json!(["server.properties", "world-b"])
            );
            rig.patch("override", saves_at("world-c")).await;
            assert_eq!(
                rig.backup(false).await,
                json!(["server.properties", "world-b"]),
                "neither the path to come nor the one long gone"
            );

            // While the update runs, and after it failed, the files are at one or the other.
            rig.accepted("update").await;
            let update = rig.running(is_update).await.command_id;
            let either = json!(["server.properties", "world-b", "world-c"]);
            assert_eq!(rig.backup(true).await, either);
            rig.end(update, failed()).await;
            rig.running(is_backup).await;
            rig.close().await;
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_after_an_update_that_did_not_succeed_asks_for_another() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let mut rig = Rig::new(db).await;
            for (n, outcome) in [failed(), Outcome::Canceled].into_iter().enumerate() {
                rig.patch("override", arguments(&format!("--{n}"))).await;
                rig.accepted("update").await;
                let update = rig.running(is_update).await.command_id;
                assert_eq!(rig.refused("start").await.0, "profile_update_running");
                rig.end(update, outcome.clone()).await;
                let (code, message) = rig.refused("start").await;
                assert_eq!(code, "profile_update_needed", "{outcome:?}");
                assert!(message.contains("run the update again"), "{message}");
                assert_eq!(rig.refused("restart").await.0, "profile_update_needed");
            }
            // Going back to the old profile does not tell what the host has either.
            rig.patch("override", plain()).await;
            assert_eq!(rig.refused("start").await.0, "profile_update_needed");
            rig.update(Outcome::Succeeded).await;
            rig.accepted("start").await;
            assert!(until(&mut rig.woven, is_start).await.len() > 1);
            rig.close().await;
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_late_result_of_an_update_still_counts() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let mut rig = Rig::new(db).await;
            rig.patch("override", arguments("--late")).await;
            let id = rig.accepted("update").await;
            let update = rig.running(is_update).await.command_id;
            let commands =
                std::sync::Arc::clone(rig.world.app.state.woven.as_ref().unwrap().commands());
            commands
                .expire_leases(time::OffsetDateTime::now_utc() + time::Duration::days(30))
                .await
                .unwrap();
            let row = commands.repo().get(&id).await.unwrap().unwrap();
            assert_eq!(row.state, "expired");
            rig.wait("unknown", |host| host.host_profile_hash == "?")
                .await;
            assert_eq!(rig.refused("start").await.0, "profile_update_needed");
            rig.woven.result(update, Outcome::Succeeded).await;
            rig.wait("known again", |host| host.host_profile_hash != "?")
                .await;
            rig.accepted("start").await;
            rig.close().await;
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_update_the_host_never_got_changes_nothing() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let mut rig = Rig::new(db).await;
            rig.patch("override", arguments("--queued")).await;
            // A running backup keeps the update in the queue.
            let path = format!("{}/backups", rig.path);
            let (status, body) = admin(&rig.world)(Method::POST, &path, Some(json!({}))).await;
            assert_eq!(status, StatusCode::ACCEPTED, "{body}");
            let backup = rig.running(is_backup).await.command_id;
            let id = rig.accepted("update").await;
            let cancel = format!("/api/v1/activity/{id}/cancel");
            let (status, body) = admin(&rig.world)(Method::POST, &cancel, None).await;
            assert!(status.is_success(), "{status} {body}");
            rig.wait("settled", |host| host.sent_profile_command_id.is_none())
                .await;
            assert_eq!(rig.known().await.host_profile_hash, "");
            rig.woven.result(backup, failed()).await;
            rig.accepted("start").await;
            assert_eq!(until(&mut rig.woven, is_start).await.len(), 1);
            rig.close().await;
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_of_two_updates_is_not_forgotten() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let mut rig = Rig::new(db).await;
            rig.patch("override", arguments("--one")).await;
            rig.accepted("update").await;
            let first = rig.running(is_update).await.command_id;
            // Back to what the host had before, with the first update still running.
            rig.patch("override", plain()).await;
            rig.accepted("update").await;
            rig.woven.result(first, Outcome::Succeeded).await;
            let second = rig.running(is_update).await.command_id;
            rig.end(second, failed()).await;
            assert_eq!(rig.refused("start").await.0, "profile_update_needed");
            rig.update(Outcome::Succeeded).await;
            rig.accepted("start").await;
            rig.close().await;
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_counts_as_configured_once_its_host_has_the_files() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let mut rig = Rig::new(db.clone()).await;
            let host = rig.host.clone();
            for succeeds in [false, true] {
                let server = insert_server(&db, &host, &plain(), None).await;
                rig.turn_to(&server);
                let (repo, id) = (SqlGameServerRepo::new(db.clone()), server.clone());
                db.tx(move |tx| {
                    Box::pin(async move {
                        repo.set_host_profile_in(tx, &id, &HostProfile::default())
                            .await
                    })
                })
                .await
                .unwrap();
                rig.accepted("start").await;
                loop {
                    let command = rig.woven.command().await;
                    rig.woven.ack(command.command_id).await;
                    let sent = matches!(
                        command.kind,
                        CommandKind::ConfigApply { .. } | CommandKind::LaunchValuesSet { .. }
                    );
                    let outcome = if sent && !succeeds {
                        failed()
                    } else {
                        Outcome::Succeeded
                    };
                    rig.woven.result(command.command_id, outcome).await;
                    if is_start(&command.kind) {
                        break;
                    }
                }
                rig.patch("override", arguments("--new")).await;
                if succeeds {
                    rig.wait("configured", |host| host.host_configured).await;
                    rig.accepted("start").await;
                    assert_eq!(until(&mut rig.woven, is_start).await.len(), 1);
                } else {
                    assert_eq!(rig.refused("start").await.0, "profile_update_needed");
                }
            }
            rig.close().await;
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_first_install_needs_no_stop() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let mut rig = Rig::new(db.clone()).await;
            crate::woven_support::exec(
                &db,
                "UPDATE game_servers SET actual_state = ?1, desired_state = 'running' WHERE id = ?2",
                "UPDATE game_servers SET actual_state = $1, desired_state = 'running' WHERE id = $2",
                "not_installed",
                &rig.server,
            )
            .await;
            rig.patch("override", arguments("--first")).await;
            rig.accepted("install").await;
            let install = rig
                .running(|kind| matches!(kind, CommandKind::ServerInstall { .. }))
                .await;
            let CommandKind::ServerInstall {
                manual: Some(plan), ..
            } = &install.kind
            else {
                panic!("an install with a plan: {install:?}");
            };
            assert_eq!(plan.definition["launch"][0]["args"], json!(["--first"]));
            rig.close().await;
        })
    })
    .await;
}

/// The resources an admin named for the backups stay in them.
#[tokio::test(flavor = "multi_thread")]
async fn an_editor_cannot_take_a_resource_out_of_the_backups() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let world = setup(&db, &definition()).await;
            let host = world.entities.host_own.clone();
            let editor = crate::profile_layers_api::EDITOR;
            let named = json!({ "schema_version": 2, "backup": { "include": ["logs", "saves"] } });
            let without = json!({ "schema_version": 1, "resources": [
                { "key": "logs", "remove": true }
            ] });
            let own = {
                let mut both = named.clone();
                both["resources"] = without["resources"].clone();
                both
            };

            // In a server below the profile that names it, in that profile, and in a shared
            // profile below a server that names it.
            let shared = insert_profile(&db, &profile_row("shared", &named)).await;
            let inherits = insert_server(&db, &host, &plain(), Some(&shared)).await;
            let empty = insert_profile(&db, &profile_row("shared", &plain())).await;
            insert_server(&db, &host, &named, Some(&empty)).await;
            let removes = insert_profile(&db, &profile_row("shared", &without)).await;
            let naming = insert_server(&db, &host, &named, None).await;
            for (path, field, value) in [
                (
                    format!("/api/v1/servers/{inherits}"),
                    "override",
                    without.clone(),
                ),
                (
                    format!("/api/v1/profiles/{shared}"),
                    "definition",
                    json!(own),
                ),
                (
                    format!("/api/v1/profiles/{empty}"),
                    "definition",
                    without.clone(),
                ),
                (
                    format!("/api/v1/servers/{naming}"),
                    "shared_profile_id",
                    json!(removes),
                ),
            ] {
                let mut body = json!({ "expected_version": 1 });
                body[field] = value;
                let (status, refused) =
                    send(&world, editor, Method::PATCH, &path, Some(body.clone())).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{path} {field}: {refused}");
                assert!(refused.to_string().contains("logs"), "{refused}");
                let (status, body) = admin(&world)(Method::PATCH, &path, Some(body)).await;
                assert_eq!(status, StatusCode::OK, "{path} {field}: {body}");
            }

            // Without a backup that names it, the resource is the editor's to remove.
            let server = insert_server(&db, &host, &plain(), None).await;
            let path = format!("/api/v1/servers/{server}");
            let body = json!({ "expected_version": 1, "override": without });
            let (status, body) = send(&world, editor, Method::PATCH, &path, Some(body)).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let body = json!({ "game_id": GAME, "name": "New", "definition": without });
            let (status, body) =
                send(&world, editor, Method::POST, "/api/v1/profiles", Some(body)).await;
            assert_eq!(status, StatusCode::CREATED, "{body}");
        })
    })
    .await;
}
