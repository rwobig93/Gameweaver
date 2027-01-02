//! Backups: a backup is queued with the definition's plan and settled from the host's result;
//! rows survive their server and then belong to the recorded owner and Admins only; restores
//! need `server.backup` on source and target; retention keeps `keep_last` scheduled backups and
//! every manual one; settings are validated.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness, woven_support};

use std::future::Future;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use auth_support::Call;
use authz::{Who, World};
use axum::http::{Method, StatusCode};
use gw_db::Db;
use gw_db::repo::backups::{BackupRepo, BackupRow, BackupScheduleRow, SqlBackupRepo};
use gw_db::repo::commands::{CommandRepo, SUCCEEDED, SqlCommandRepo};
use gw_db::repo::game_servers::{GameServerRepo, GameServerRow, SqlGameServerRepo};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::hosts::{HostHello, HostTelemetryRepo, SqlHostRepo};
use gw_db::repo::profiles::{ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_protocol::command::CommandKind;
use gw_protocol::event::ResultData;
use gw_server::jobs::{JobContext, Progress, SystemClock};
use gw_server::rbac::Level;
use gw_server::servers::backups::BackupService;
use gw_server::woven::commands::Finished;
use harness::with_each_backend;
use serde_json::{Value, json};
use woven_support::{exec, rig};

const GAME: &str = "00000000-0000-7000-8000-0000000000bb";
const OLD: &str = "2020-01-01T00:00:00.000Z";
const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn game_row(source_kind: &str) -> GameRow {
    GameRow {
        id: GAME.to_owned(),
        name: "Backup Game".into(),
        slug: "backup-game".into(),
        description: String::new(),
        source_kind: source_kind.into(),
        steam_app_id: None,
        steam_server_app_id: (source_kind == "steam").then_some(1_000),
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

fn server_row(id: &str, host: &str, owner: &str) -> GameServerRow {
    GameServerRow {
        id: id.to_owned(),
        name: format!("server {}", &id[..8]),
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

/// A world save, a config file, a log and Minecraft-style quiesce commands.
fn definition() -> Value {
    json!({
        "schema_version": 1,
        "resources": [
            { "key": "world", "kind": "save_path_root", "content": "binary",
              "path_linux": "world", "path_windows": "world" },
            { "key": "props", "kind": "config_file", "content": "raw",
              "path_linux": "server.properties", "path_windows": "server.properties" },
            { "key": "logs", "kind": "log_path_root", "content": "ignore",
              "path_linux": "logs", "path_windows": "logs" }
        ],
        "backup": {
            "exclude_globs": ["session.lock"],
            "quiesce": { "before": ["save-off", "save-all flush"], "after": ["save-on"],
                         "wait_secs": 2 }
        }
    })
}

struct Rig {
    world: World,
    db: Db,
    /// A server on the `own` host that the owner cannot see.
    third: String,
}

impl Rig {
    async fn new(db: Db) -> Self {
        Self::with_game(db, "manual").await
    }

    async fn with_game(db: Db, source_kind: &str) -> Self {
        let (mut world, _) = rig(db.clone()).await;
        let games = SqlGameRepo::new(db.clone());
        let profiles = SqlProfileRepo::new(db.clone());
        let default = profile_row(&gw_db::new_id(), "default", &definition());
        let kind = source_kind.to_owned();
        db.tx(move |tx| {
            Box::pin(async move {
                games.create_in(tx, &game_row(&kind)).await?;
                profiles.create_in(tx, &default).await
            })
        })
        .await
        .unwrap();
        let third = gw_db::new_id();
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
            (
                third.clone(),
                world.entities.host_own.clone(),
                world.other_owner.0.id.clone(),
            ),
        ] {
            insert_server(&db, server_row(&id, &host, &owner)).await;
        }
        world.app.state = gw_server::servers::start(world.app.state.clone()).unwrap();
        Self { world, db, third }
    }

    fn backups(&self) -> Arc<BackupService> {
        Arc::clone(
            self.world
                .app
                .state
                .servers()
                .unwrap()
                .backups
                .get()
                .unwrap(),
        )
    }

    async fn send(
        &self,
        who: Who,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut call = Call::new(method, path).ip(85);
        if let Some(body) = body {
            call = call.json(body);
        }
        if let Some(cookie) = self.world.session_for(who).await {
            call = call.cookie(&cookie);
        }
        let reply = self.world.app.send(call.build()).await;
        (reply.status, reply.body)
    }

    /// Store a ready backup of `server` owned by `owner`.
    async fn ready(&self, server: &str, owner: &str, kind: &str, minute: u32) -> BackupRow {
        let host = SqlGameServerRepo::new(self.db.clone())
            .get(server)
            .await
            .unwrap()
            .host_id;
        let id = gw_db::new_id();
        let row = BackupRow {
            id: id.clone(),
            server_id: Some(server.to_owned()),
            source_server_id: server.to_owned(),
            owner_id: Some(owner.to_owned()),
            server_name_snapshot: format!("server {}", &server[..8]),
            host_id: host,
            game_id: GAME.to_owned(),
            kind: kind.to_owned(),
            status: "ready".into(),
            size: 10,
            sha256: SHA.into(),
            path_on_woven: format!("{server}/{id}.tar.zst"),
            include_json: r#"["server.properties","world"]"#.into(),
            files: 2,
            skipped_json: "[]".into(),
            skipped_total: 0,
            unsent_json: "[]".into(),
            note: String::new(),
            error: None,
            command_id: None,
            created_at: format!("2021-01-01T00:{minute:02}:00.000Z"),
            updated_at: OLD.into(),
        };
        let (repo, stored) = (SqlBackupRepo::new(self.db.clone()), row.clone());
        self.db
            .tx(move |tx| Box::pin(async move { repo.insert_in(tx, &stored).await }))
            .await
            .unwrap();
        row
    }

    async fn command(&self, id: &str) -> CommandKind {
        let row = SqlCommandRepo::new(self.db.clone())
            .get(id)
            .await
            .unwrap()
            .unwrap();
        serde_json::from_str(&row.payload_json).unwrap()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_backup_is_planned_from_the_definition_and_settled_from_the_result() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let rig = Rig::new(db.clone()).await;
            let own = rig.world.entities.server_own.clone();
            let path = format!("/api/v1/servers/{own}/backups");
            let (status, body) = rig
                .send(
                    Who::Granted(Level::Edit),
                    Method::POST,
                    &path,
                    Some(json!({"note": "before"})),
                )
                .await;
            assert_eq!(status, StatusCode::ACCEPTED, "{body}");
            assert_eq!(body["status"], "pending");
            assert_eq!(body["kind"], "manual");
            assert_eq!(body["owner_id"], json!(rig.world.owner.0.id));
            assert_eq!(body["include"], json!(["server.properties", "world"]));
            let id = body["id"].as_str().unwrap().to_owned();

            let backups = rig.backups();
            let row = backups.repo().get(&id).await.unwrap().unwrap();
            let command_id = row.command_id.clone().unwrap();
            match rig.command(&command_id).await {
                CommandKind::BackupCreate {
                    backup_id, plan, ..
                } => {
                    assert_eq!(backup_id.to_string(), id);
                    assert_eq!(plan.include, ["server.properties", "world"]);
                    assert_eq!(plan.exclude, ["session.lock"]);
                    let quiesce = plan.quiesce.unwrap();
                    assert_eq!(quiesce.before, ["save-off", "save-all flush"]);
                    assert_eq!(quiesce.after, ["save-on"]);
                }
                other => panic!("unexpected {other:?}"),
            }

            backups
                .on_finished(&Finished {
                    command_id,
                    state: SUCCEEDED,
                    data: Some(ResultData::Backup {
                        backup_id: uuid::Uuid::parse_str(&id).unwrap(),
                        size_bytes: 1234,
                        sha256: SHA.into(),
                        files: 3,
                        skipped: vec![gw_protocol::backup::BackupSkipped {
                            path: "world/linked.dat".into(),
                            reason: "hard_linked".into(),
                        }],
                        skipped_total: 1,
                        unsent: vec![gw_protocol::backup::BackupUnsent {
                            step: "game".into(),
                            command: "save-all flush".into(),
                            reason: "not_running".into(),
                        }],
                    }),
                })
                .await
                .unwrap();
            let (status, body) = rig
                .send(
                    Who::Owner,
                    Method::GET,
                    &format!("/api/v1/backups/{id}"),
                    None,
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["status"], "ready");
            assert_eq!(body["size"], 1234);
            assert_eq!(body["sha256"], SHA);
            assert_eq!(body["skipped"][0]["reason"], "hard_linked");
            // The archive is there, but a save command did not reach the game.
            assert_eq!(
                body["unsent"],
                json!([{ "step": "game", "command": "save-all flush", "reason": "not_running" }])
            );
            assert_eq!(body["note"], "before");

            // A viewer may not back up; a server the caller cannot see stays hidden.
            let (status, _) = rig
                .send(
                    Who::Granted(Level::View),
                    Method::POST,
                    &path,
                    Some(json!({})),
                )
                .await;
            assert_eq!(status, StatusCode::FORBIDDEN);
            let (status, _) = rig
                .send(Who::Unrelated, Method::POST, &path, Some(json!({})))
                .await;
            assert_eq!(status, StatusCode::NOT_FOUND);
            assert!(rig.world.app.audit.actions().contains(&"backup.create"));
            rig.world.app.state.shutdown.cancel();
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn orphaned_backups_belong_to_the_recorded_owner_and_admins() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let rig = Rig::new(db.clone()).await;
            let own = rig.world.entities.server_own.clone();
            let owner = rig.world.owner.0.id.clone();
            let backup = rig.ready(&own, &owner, "manual", 1).await;
            let one = format!("/api/v1/backups/{}", backup.id);
            let grantee = Who::Granted(Level::Edit);
            for who in [Who::Owner, grantee, Who::Admin] {
                let (status, body) = rig.send(who, Method::GET, &one, None).await;
                assert_eq!(status, StatusCode::OK, "{who:?}: {body}");
            }
            let (status, _) = rig.send(Who::Unrelated, Method::GET, &one, None).await;
            assert_eq!(status, StatusCode::NOT_FOUND);

            // The server goes; the row stays with its owner.
            let servers = SqlGameServerRepo::new(db.clone());
            let id = own.clone();
            db.tx(move |tx| Box::pin(async move { servers.delete_in(tx, &id).await }))
                .await
                .unwrap();
            let row = rig.backups().repo().get(&backup.id).await.unwrap().unwrap();
            assert_eq!(row.server_id, None);
            assert_eq!(row.owner_id.as_deref(), Some(owner.as_str()));
            assert_eq!(row.source_server_id, own);

            for who in [Who::Owner, Who::Admin] {
                let (status, body) = rig.send(who, Method::GET, &one, None).await;
                assert_eq!(status, StatusCode::OK, "{who:?}: {body}");
                let (_, list) = rig.send(who, Method::GET, "/api/v1/backups", None).await;
                assert!(
                    list["items"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|b| b["id"] == json!(backup.id))
                );
            }
            let target = rig.third.clone();
            for who in [grantee, Who::Unrelated, Who::Operator] {
                let (_, list) = rig.send(who, Method::GET, "/api/v1/backups", None).await;
                assert!(
                    !list["items"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|b| b["id"] == json!(backup.id)),
                    "{who:?} lists it"
                );
                for (method, path, body) in [
                    (Method::GET, one.clone(), None),
                    (Method::GET, format!("{one}/download"), None),
                    (
                        Method::POST,
                        format!("{one}/restore"),
                        Some(json!({"target_server_id": target})),
                    ),
                    (Method::DELETE, one.clone(), None),
                ] {
                    let (status, reply) = rig.send(who, method.clone(), &path, body).await;
                    assert_eq!(
                        status,
                        StatusCode::NOT_FOUND,
                        "{who:?} {method} {path}: {reply}"
                    );
                }
            }

            // The recorded owner can still delete it; the host confirms and the row goes.
            let (status, body) = rig.send(Who::Owner, Method::DELETE, &one, None).await;
            assert_eq!(status, StatusCode::ACCEPTED, "{body}");
            let row = rig.backups().repo().get(&backup.id).await.unwrap().unwrap();
            assert_eq!(row.status, "deleting");
            let command_id = row.command_id.unwrap();
            assert!(matches!(
                rig.command(&command_id).await,
                CommandKind::BackupDelete { server_id, .. } if server_id.to_string() == own
            ));
            rig.backups()
                .on_finished(&Finished {
                    command_id,
                    state: SUCCEEDED,
                    data: None,
                })
                .await
                .unwrap();
            assert!(
                rig.backups()
                    .repo()
                    .get(&backup.id)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(rig.world.app.audit.actions().contains(&"backup.delete"));
            rig.world.app.state.shutdown.cancel();
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restore_leaves_out_the_paths_the_backup_did_not_find() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let rig = Rig::new(db.clone()).await;
            let own = rig.world.entities.server_own.clone();
            let owner = rig.world.owner.0.id.clone();
            let into_own = json!({"target_server_id": own});
            let backup = async |minute: u32, skipped: Value| {
                let row = rig.ready(&own, &owner, "manual", minute).await;
                woven_support::exec(
                    &db,
                    "UPDATE backups SET skipped_json = ?1 WHERE id = ?2",
                    "UPDATE backups SET skipped_json = $1 WHERE id = $2",
                    &skipped.to_string(),
                    &row.id,
                )
                .await;
                format!("/api/v1/backups/{}/restore", row.id)
            };
            // A host replaces what it is told to restore, also by nothing.
            let path = backup(
                1,
                json!([
                    { "path": "world", "reason": "missing" },
                    { "path": "server.properties/x", "reason": "hard_linked" }
                ]),
            )
            .await;
            let (status, body) = rig
                .send(Who::Owner, Method::POST, &path, Some(into_own.clone()))
                .await;
            assert_eq!(status, StatusCode::ACCEPTED, "{body}");
            let activity = body["activity_id"].as_str().unwrap().to_owned();
            let CommandKind::BackupRestore { include, .. } = rig.command(&activity).await else {
                panic!("a restore");
            };
            assert_eq!(include, ["server.properties"]);

            let path = backup(
                2,
                json!([
                    { "path": "world", "reason": "missing" },
                    { "path": "server.properties", "reason": "missing" }
                ]),
            )
            .await;
            let (status, body) = rig
                .send(Who::Owner, Method::POST, &path, Some(into_own.clone()))
                .await;
            assert_eq!(status, StatusCode::CONFLICT, "{body}");
            assert_eq!(body["code"], "backup_empty");
            rig.world.app.state.shutdown.cancel();
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restore_needs_backup_rights_on_source_and_target() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let rig = Rig::new(db.clone()).await;
            let own = rig.world.entities.server_own.clone();
            let other_owner = rig.world.other_owner.0.id.clone();
            // A backup of a server the grantee and owner of `own` cannot see.
            let foreign = rig.ready(&rig.third, &other_owner, "manual", 1).await;
            let restore = |id: &str| format!("/api/v1/backups/{id}/restore");
            let into_own = json!({"target_server_id": own});
            // The grantee holds `server.backup` on the target only. (The owner of `own` also
            // owns its host and so may act on every server there.)
            for who in [Who::Granted(Level::Edit)] {
                let (status, body) = rig
                    .send(
                        who,
                        Method::POST,
                        &restore(&foreign.id),
                        Some(into_own.clone()),
                    )
                    .await;
                assert_eq!(status, StatusCode::NOT_FOUND, "{who:?}: {body}");
            }
            let (status, body) = rig
                .send(
                    Who::Admin,
                    Method::POST,
                    &restore(&foreign.id),
                    Some(into_own.clone()),
                )
                .await;
            assert_eq!(status, StatusCode::ACCEPTED, "{body}");
            let activity = body["activity_id"].as_str().unwrap().to_owned();
            match rig.command(&activity).await {
                CommandKind::BackupRestore {
                    server_id,
                    source_server_id,
                    sha256,
                    include,
                    ..
                } => {
                    assert_eq!(server_id.to_string(), own);
                    assert_eq!(
                        source_server_id.map(|s| s.to_string()),
                        Some(rig.third.clone())
                    );
                    assert_eq!(sha256, SHA);
                    assert_eq!(include, ["server.properties", "world"]);
                }
                other => panic!("unexpected {other:?}"),
            }

            // Its own backup restores into its own server; a viewer of the target cannot.
            let mine = rig.ready(&own, &rig.world.owner.0.id, "manual", 2).await;
            let (status, body) = rig
                .send(
                    Who::Granted(Level::Edit),
                    Method::POST,
                    &restore(&mine.id),
                    Some(into_own.clone()),
                )
                .await;
            assert_eq!(status, StatusCode::ACCEPTED, "{body}");
            let activity = body["activity_id"].as_str().unwrap().to_owned();
            assert!(matches!(
                rig.command(&activity).await,
                CommandKind::BackupRestore {
                    source_server_id: None,
                    ..
                }
            ));
            // Into a server the caller cannot see: 404; onto another host: 409.
            let (status, _) = rig
                .send(
                    Who::Granted(Level::Edit),
                    Method::POST,
                    &restore(&mine.id),
                    Some(json!({"target_server_id": rig.third})),
                )
                .await;
            assert_eq!(status, StatusCode::NOT_FOUND);
            let other = rig.world.entities.server_other.clone();
            let (status, body) = rig
                .send(
                    Who::Admin,
                    Method::POST,
                    &restore(&mine.id),
                    Some(json!({"target_server_id": other})),
                )
                .await;
            assert_eq!(status, StatusCode::CONFLICT, "{body}");
            assert_eq!(body["code"], "backup_other_host");
            assert!(rig.world.app.audit.actions().contains(&"backup.restore"));
            rig.world.app.state.shutdown.cancel();
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn retention_keeps_the_newest_scheduled_and_every_manual_backup() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let rig = Rig::new(db.clone()).await;
            let own = rig.world.entities.server_own.clone();
            let owner = rig.world.owner.0.id.clone();
            let settings = format!("/api/v1/servers/{own}/backup-settings");
            let (status, body) = rig.send(Who::Owner, Method::GET, &settings, None).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["keep_last"], 7);
            assert_eq!(body["cron"], Value::Null);
            for bad in [
                json!({"cron": "not a cron", "keep_last": 3}),
                json!({"cron": "0 4 * * *", "keep_last": 0}),
                json!({"keep_last": 1001}),
            ] {
                let (status, body) = rig
                    .send(Who::Owner, Method::PUT, &settings, Some(bad.clone()))
                    .await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
            }
            let (status, body) = rig
                .send(
                    Who::Owner,
                    Method::PUT,
                    &settings,
                    Some(json!({"cron": "0 4 * * *", "keep_last": 3, "pre_update": true})),
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert!(body["next_run_at"].is_string());

            let mut scheduled = Vec::new();
            for minute in 0..6 {
                scheduled.push(rig.ready(&own, &owner, "scheduled", minute).await);
            }
            let mut manual = Vec::new();
            for minute in 10..12 {
                manual.push(rig.ready(&own, &owner, "manual", minute).await);
            }
            manual.push(rig.ready(&own, &owner, "pre_update", 12).await);
            let queued = rig.backups().apply_retention(&own).await.unwrap();
            assert_eq!(queued, 3);
            let repo = rig.backups().repo().clone();
            for (index, row) in scheduled.iter().enumerate() {
                let now = repo.get(&row.id).await.unwrap().unwrap();
                let expected = if index < 3 { "deleting" } else { "ready" };
                assert_eq!(now.status, expected, "scheduled backup {index}");
            }
            for row in &manual {
                assert_eq!(repo.get(&row.id).await.unwrap().unwrap().status, "ready");
            }
            rig.world.app.state.shutdown.cancel();
        })
    })
    .await;
}

async fn turn_on_pre_update(rig: &Rig, server: &str) {
    let (status, body) = rig
        .send(
            Who::Owner,
            Method::PUT,
            &format!("/api/v1/servers/{server}/backup-settings"),
            Some(json!({"pre_update": true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pre_update_backup_is_queued_before_the_update() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let rig = Rig::with_game(db.clone(), "steam").await;
            let own = rig.world.entities.server_own.clone();
            turn_on_pre_update(&rig, &own).await;
            let (status, body) = rig
                .send(
                    Who::Admin,
                    Method::POST,
                    &format!("/api/v1/servers/{own}/update"),
                    None,
                )
                .await;
            assert_eq!(status, StatusCode::ACCEPTED, "{body}");
            let rows = rig.backups().repo().for_source(&own).await.unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].kind, "pre_update");
            let backup_command = rows[0].command_id.clone().unwrap();
            let update_command = body["activity_id"].as_str().unwrap();
            assert!(
                backup_command.as_str() < update_command,
                "the backup is queued first"
            );
            rig.world.app.state.shutdown.cancel();
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_update_queues_no_pre_update_backup() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            // A manual game without a current file cannot be updated.
            let rig = Rig::new(db.clone()).await;
            let own = rig.world.entities.server_own.clone();
            turn_on_pre_update(&rig, &own).await;
            let (status, body) = rig
                .send(
                    Who::Admin,
                    Method::POST,
                    &format!("/api/v1/servers/{own}/update"),
                    None,
                )
                .await;
            assert_eq!(status, StatusCode::CONFLICT, "{body}");
            assert_eq!(body["code"], "no_game_file");
            assert_eq!(
                rig.backups().repo().for_source(&own).await.unwrap().len(),
                0
            );
            rig.world.app.state.shutdown.cancel();
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pending_backup_of_a_deleted_server_is_canceled_and_removed() {
    use gw_db::repo::hosts::{HostRepo, SqlHostRepo};
    with_each_backend(|db, _| {
        Box::pin(async move {
            let rig = Rig::new(db.clone()).await;
            let own = rig.world.entities.server_own.clone();
            let host = rig.world.entities.host_own.clone();
            let (status, body) = rig
                .send(
                    Who::Admin,
                    Method::POST,
                    &format!("/api/v1/servers/{own}/backups"),
                    Some(json!({})),
                )
                .await;
            assert_eq!(status, StatusCode::ACCEPTED, "{body}");
            let id = body["id"].as_str().unwrap().to_owned();
            let command = rig
                .backups()
                .repo()
                .get(&id)
                .await
                .unwrap()
                .unwrap()
                .command_id
                .unwrap();

            // A host that is off takes the server's row at once.
            let hosts = SqlHostRepo::new(db.clone());
            db.tx(move |tx| Box::pin(async move { hosts.set_enabled_in(tx, &host, false).await }))
                .await
                .unwrap();
            let (status, body) = rig
                .send(
                    Who::Admin,
                    Method::DELETE,
                    &format!("/api/v1/servers/{own}?delete_backups=true"),
                    None,
                )
                .await;
            assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

            assert!(
                rig.backups().repo().get(&id).await.unwrap().is_none(),
                "the pending backup row is gone"
            );
            let row = SqlCommandRepo::new(db.clone())
                .get(&command)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(row.state, "canceled");
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_save_commands_of_named_steps_need_a_woven_that_knows_them() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let rig = Rig::new(db.clone()).await;
            let mut game = definition();
            game["launch"] = json!([
                { "key": "caves", "executable": "s", "priority": 1 },
                { "key": "surface", "executable": "s", "priority": 2 },
                { "key": "surface-windows", "executable": "s.exe", "os": "windows", "priority": 3 }
            ]);
            game["backup"]["quiesce"]["steps"] = json!(["surface-windows", "surface", "caves"]);
            let profiles = SqlProfileRepo::new(db.clone());
            let mut row = profiles.default_for_game(GAME).await.unwrap().unwrap();
            row.definition_json = game.to_string();
            db.tx(move |tx| Box::pin(async move { profiles.update_in(tx, &row, 1).await }))
                .await
                .unwrap();
            let path = format!("/api/v1/servers/{}/backups", rig.world.entities.server_own);
            for version in ["0.2.0", "0.3.0"] {
                let hello = HostHello {
                    os: "linux",
                    arch: "x86_64",
                    woven_version: version,
                    failed_versions: "[]",
                    capabilities: "[]",
                };
                let hosts = SqlHostRepo::new(db.clone());
                let host = &rig.world.entities.host_own;
                hosts.set_hello(host, &hello).await.unwrap();
                let body = Some(json!({}));
                let (status, body) = rig.send(Who::Owner, Method::POST, &path, body).await;
                if version == "0.2.0" {
                    assert_eq!(status, StatusCode::CONFLICT, "{body}");
                    assert_eq!(body["code"], "woven_too_old");
                    continue;
                }
                assert_eq!(status, StatusCode::ACCEPTED, "{body}");
                let id = body["id"].as_str().unwrap();
                let row = rig.backups().repo().get(id).await.unwrap().unwrap();
                let CommandKind::BackupCreate { plan, .. } =
                    rig.command(&row.command_id.unwrap()).await
                else {
                    panic!("a backup command");
                };
                assert_eq!(plan.quiesce.unwrap().steps, ["caves", "surface"]);
            }
            rig.world.app.state.shutdown.cancel();
        })
    })
    .await;
}

/// Run `work` for at most `steps` steps and then drop it, as the end of a process does.
async fn stop_after<T>(steps: usize, work: impl Future<Output = T>) -> Option<T> {
    let mut work = std::pin::pin!(work);
    let mut left = steps;
    std::future::poll_fn(|cx| {
        if left == 0 {
            return Poll::Ready(None);
        }
        left -= 1;
        match work.as_mut().poll(cx) {
            Poll::Ready(done) => Poll::Ready(Some(done)),
            Poll::Pending if left == 0 => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    })
    .await
}

fn schedule_due(server: &str, due: &str) -> BackupScheduleRow {
    BackupScheduleRow {
        server_id: server.to_owned(),
        cron: Some("0 4 * * *".into()),
        keep_last: 7,
        pre_update: false,
        next_run_at: Some(due.to_owned()),
        last_run_at: None,
        updated_at: OLD.into(),
    }
}

fn job() -> JobContext {
    JobContext {
        run_id: "test".into(),
        cancel: tokio_util::sync::CancellationToken::new(),
        progress: Progress::detached(),
        input: Value::Null,
        clock: Arc::new(SystemClock),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_at_any_point_neither_loses_nor_repeats_a_scheduled_backup() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let rig = Rig::new(db.clone()).await;
            let own = rig.world.entities.server_own.clone();
            let (backups, repo) = (rig.backups(), SqlBackupRepo::new(db.clone()));
            let servers = Arc::clone(rig.world.app.state.servers().unwrap());
            let (mut before, mut stopped_early) = (0, 0);
            for steps in 1..1000 {
                let due = format!("2021-01-01T00:00:00.{steps:03}Z");
                repo.put_schedule(&schedule_due(&own, &due)).await.unwrap();
                let job = job();
                let run = Box::pin(backups.run_due(&servers, &job));
                let done = stop_after(steps, run).await;
                // A commit that was sent can still arrive.
                let mut tries = 0;
                let (queued, open) = loop {
                    let schedule = repo.schedule(&own).await.unwrap().unwrap();
                    let open = schedule.next_run_at.as_deref() == Some(due.as_str());
                    let queued = repo.for_source(&own).await.unwrap().len() - before;
                    if queued == usize::from(!open) || tries == 20 {
                        break (queued, open);
                    }
                    tries += 1;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                };
                assert_eq!(queued, usize::from(!open), "stopped after {steps} steps");
                before += queued;
                if let Some(done) = done {
                    assert_eq!((done.unwrap(), open), (1, false));
                    assert!(stopped_early > 0);
                    return;
                }
                stopped_early += 1;
            }
            panic!("the run never ends");
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn two_runs_at_once_queue_a_scheduled_backup_once() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let rig = Rig::new(db.clone()).await;
            let own = rig.world.entities.server_own.clone();
            let (backups, repo) = (rig.backups(), SqlBackupRepo::new(db.clone()));
            let servers = Arc::clone(rig.world.app.state.servers().unwrap());
            for round in 1..=5 {
                repo.put_schedule(&schedule_due(&own, OLD)).await.unwrap();
                let (one, two) = (job(), job());
                let (one, two) = tokio::join!(
                    backups.run_due(&servers, &one),
                    backups.run_due(&servers, &two)
                );
                assert_eq!(one.unwrap() + two.unwrap(), 1, "round {round}");
                assert_eq!(repo.for_source(&own).await.unwrap().len(), round);
            }

            // One that cannot be queued is over as well.
            let other = rig.world.entities.server_other.clone();
            let sql = "UPDATE game_servers SET actual_state = $1 WHERE id = $2";
            exec(&db, sql, sql, "not_installed", &other).await;
            repo.put_schedule(&schedule_due(&other, OLD)).await.unwrap();
            assert_eq!(backups.run_due(&servers, &job()).await.unwrap(), 0);
            let schedule = repo.schedule(&other).await.unwrap().unwrap();
            assert_ne!(schedule.next_run_at.as_deref(), Some(OLD));
            assert!(schedule.last_run_at.is_some());
        })
    })
    .await;
}
