//! What a host has installed next to what its game says now: another folder of the archive, a
//! file per operating system, and archives that only a newer Woven unpacks.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use axum::http::{Method, StatusCode};
use gw_db::Db;
use gw_db::repo::game_files::{GameFileRepo, GameFileRow, SqlGameFileRepo};
use gw_db::repo::games::{GameRepo, GameVersionRow, SqlGameRepo};
use gw_protocol::command::CommandKind;
use gw_protocol::event::Outcome;
use gw_server::catalog::repo_sync::apply::HeldReason;
use serde_json::{Value, json};

use crate::authz::World;
use crate::catalog_updates::{
    Host, UPDATE, changed, effective, linked, plain, profile_in, wait_until_current,
};
use crate::harness::with_each_backend;
use crate::profile_layers_api::{GAME, admin, insert_server, until};

const fn is_update(kind: &CommandKind) -> bool {
    matches!(kind, CommandKind::ServerUpdate { .. })
}

async fn refused(world: &World, server: &str, action: &str) -> String {
    let path = format!("/api/v1/servers/{server}/{action}");
    let (status, body) = admin(world)(Method::POST, &path, None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{action}: {body}");
    body["code"].as_str().unwrap().to_owned()
}

/// Run an update of the stopped `server` that ends as `outcome`.
async fn update(world: &World, host: &mut Host, server: &str, outcome: Outcome) {
    host.act(world, server, "update").await;
    loop {
        let command = host.woven.command().await;
        host.woven.ack(command.command_id).await;
        if is_update(&command.kind) {
            host.woven.result(command.command_id, outcome).await;
            break;
        }
        host.woven
            .result(command.command_id, Outcome::Succeeded)
            .await;
    }
    let path = format!("/api/v1/servers/{server}/activity");
    let _ = admin(world)(Method::GET, &path, None).await;
    let repo = gw_db::repo::game_servers::SqlGameServerRepo::new(world.db().clone());
    for _ in 0..300 {
        use gw_db::repo::game_servers::GameServerRepo;
        let known = repo.host_profile(server).await.unwrap();
        if known.sent_profile_command_id.is_none() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    }
    panic!("the update never ended");
}

#[tokio::test(flavor = "multi_thread")]
async fn another_folder_of_the_archive_waits_for_somebody_and_then_for_an_update() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let source = linked(&db).await;
            let world = &source.world;
            let mut host = Host::connect(world, "0.3.0", true).await;
            let server = insert_server(&db, &host.id, &plain(), None).await;
            host.start(world, &server).await;
            wait_until_current(world, &server).await;

            let folder = |name: &'static str| {
                move |entry: &mut Value| {
                    entry["definition"]["archive_folder"] =
                        json!({ "linux": name, "windows": name });
                }
            };
            source.publish("github", &changed(2, folder("srv")));
            let report = source.run().await;
            assert_eq!(report.applied.held.len(), 1, "{report}");
            let held = &report.applied.held[0];
            assert_eq!(held.reason, HeldReason::PathsChanged);
            assert!(held.details[0].problems[0].contains("srv"), "{held:?}");
            let accept = json!({ "digest": held.digest });
            let (status, body) = admin(world)(Method::POST, UPDATE, Some(accept)).await;
            assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

            // The files are those of the whole archive, so the next start keeps the old way.
            let config = effective(world, &server).await;
            assert_eq!(config["update_needed"], true, "{config}");
            assert_eq!(config["applies_at_start"], false, "{config}");
            let (before, start) = host.start(world, &server).await;
            assert_eq!(before, [], "nothing of the new profile");
            assert!(profile_in(&start).is_none());

            // An update of a running server would start it again before the files are looked at.
            assert_eq!(
                refused(world, &server, "update").await,
                "stop_before_update"
            );
            host.act(world, &server, "stop").await;
            until(&mut host.woven, |k| {
                matches!(k, CommandKind::ServerStop { .. })
            })
            .await;

            // A failed update leaves the old files and the old profile.
            let failed = Outcome::Failed {
                code: "saves_in_old_folder".into(),
                message: "no".into(),
            };
            update(world, &mut host, &server, failed).await;
            assert_eq!(effective(world, &server).await["update_needed"], true);
            let (_, start) = host.start(world, &server).await;
            assert!(profile_in(&start).is_none());
            host.act(world, &server, "stop").await;
            until(&mut host.woven, |k| {
                matches!(k, CommandKind::ServerStop { .. })
            })
            .await;

            update(world, &mut host, &server, Outcome::Succeeded).await;
            wait_until_current(world, &server).await;
            let (_, start) = host.start(world, &server).await;
            let profile = profile_in(&start).expect("the whole profile");
            assert_eq!(profile.definition["archive_folder"]["linux"], "srv");
            // The files kept for a rollback have the old layout, the stored profile the new one.
            assert_eq!(
                refused(world, &server, "rollback").await,
                "rollback_layout_changed"
            );
            host.close(world).await;
        })
    })
    .await;
}

/// The game finds its settings and saves elsewhere, but its program files stay: no update.
async fn another_profile_folder(version: &'static str, whole: bool) {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let source = linked(&db).await;
            let world = &source.world;
            let mut host = Host::connect(world, version, whole).await;
            let server = insert_server(&db, &host.id, &plain(), None).await;
            host.start(world, &server).await;
            if whole {
                wait_until_current(world, &server).await;
            }

            let name = "home";
            let folder = json!({ "linux": name, "windows": name });
            source.publish(
                "github",
                &changed(2, |entry| {
                    entry["definition"]["profile_folder"] = folder;
                }),
            );
            let report = source.run().await;
            assert_eq!(report.applied.held.len(), 1, "{report}");
            let held = &report.applied.held[0];
            assert_eq!(held.reason, HeldReason::PathsChanged);
            assert!(held.details[0].problems[0].contains(name), "{held:?}");
            let accept = json!({ "digest": held.digest });
            let (status, body) = admin(world)(Method::POST, UPDATE, Some(accept)).await;
            assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

            let config = effective(world, &server).await;
            assert_eq!(config["applies_at_start"], whole, "{config}");
            assert_eq!(config["update_needed"], !whole, "{config}");
            let (before, start) = host.start(world, &server).await;
            assert_eq!(before, [], "nothing goes ahead of the start");
            if whole {
                let profile = profile_in(&start).expect("the whole profile");
                assert_eq!(profile.definition["profile_folder"]["linux"], name);
                wait_until_current(world, &server).await;
            } else {
                // It would not know the folder, so it keeps its older profile.
                assert!(profile_in(&start).is_none());
                assert_eq!(refused(world, &server, "update").await, "woven_too_old");
            }
            host.close(world).await;
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn another_profile_folder_waits_for_somebody_and_comes_with_the_next_start() {
    another_profile_folder("0.3.0", true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn another_profile_folder_is_not_sent_to_an_older_woven() {
    another_profile_folder("0.2.0", false).await;
}

async fn file(db: &Db, version: &str, os: &str, format: &str) {
    let id = gw_db::new_id();
    let row = GameFileRow {
        id: id.clone(),
        game_id: GAME.to_owned(),
        version: version.to_owned(),
        os: os.to_owned(),
        filename: format!("server-{version}"),
        format: format.to_owned(),
        size: 1024,
        sha256: "cd".repeat(32),
        storage_path: format!("files/{GAME}/{id}"),
        uploaded_by: None,
        created_at: "2026-01-01T00:00:00.000Z".into(),
        is_current: true,
        notes: String::new(),
    };
    let repo = SqlGameFileRepo::new(db.clone());
    db.tx(move |tx| {
        Box::pin(async move {
            repo.create_in(tx, &row).await?;
            repo.set_current_in(tx, &row.game_id, &row.id).await
        })
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_is_compared_with_the_file_for_the_system_of_its_host() {
    with_each_backend(|db, _| async move {
        let source = linked(&db).await;
        let world = &source.world;
        let host = Host::connect(world, "0.3.0", true).await;
        let server = insert_server(&db, &host.id, &plain(), None).await;
        let available = async || {
            let path = format!("/api/v1/servers/{server}");
            let (status, body) = admin(world)(Method::GET, &path, None).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            body["available_version"].clone()
        };
        // The file for all systems, then the one for the system of the host.
        assert_eq!(available().await, "1.0.0");
        file(&db, "1.5", "windows", "zip").await;
        assert_eq!(available().await, "1.0.0");
        file(&db, "1.4", "linux", "zip").await;
        assert_eq!(available().await, "1.4");
        // What a version check found is no file yet.
        let games = SqlGameRepo::new(db.clone());
        db.tx(move |tx| {
            Box::pin(async move {
                games
                    .record_version_in(
                        tx,
                        &GameVersionRow {
                            id: gw_db::new_id(),
                            game_id: GAME.to_owned(),
                            version: "2.0".into(),
                            build_id: String::new(),
                            detected_at: "2026-01-02T00:00:00.000Z".into(),
                            source: "manual_url".into(),
                            notes: String::new(),
                            is_current: true,
                        },
                    )
                    .await
            })
        })
        .await
        .unwrap();
        assert_eq!(available().await, "1.4");
        host.close(world).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_older_woven_is_not_asked_to_unpack_what_it_cannot() {
    with_each_backend(|db, _| async move {
        let source = linked(&db).await;
        let world = &source.world;
        let host = Host::connect(world, "0.2.0", false).await;
        let server = insert_server(&db, &host.id, &plain(), None).await;
        host.act(world, &server, "update").await;
        file(&db, "3", "linux", "tar_xz").await;
        for action in ["update", "install"] {
            assert_eq!(refused(world, &server, action).await, "woven_too_old");
        }
        host.close(world).await;
    })
    .await;
}

/// A server can use what no catalog entry says: a game that follows none, or a profile.
#[tokio::test(flavor = "multi_thread")]
async fn a_profile_with_newer_parts_is_not_sent_to_an_older_woven() {
    with_each_backend(|db, _| async move {
        let source = linked(&db).await;
        let world = &source.world;
        let host = Host::connect(world, "0.2.0", false).await;
        let own = json!({ "schema_version": 2, "launch": [{ "step": "server", "program": {
            "executable": "server.dll", "interpreter": "dotnet", "interpreter_args": []
        } }] });
        let server = insert_server(&db, &host.id, &own, None).await;
        for action in ["update", "install"] {
            assert_eq!(refused(world, &server, action).await, "woven_too_old");
        }
        host.close(world).await;
    })
    .await;
}
