//! What a host has installed next to what its game says now: archives and profiles that only a
//! newer Woven can use.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use axum::http::{Method, StatusCode};
use gw_db::Db;
use gw_db::repo::game_files::{GameFileRepo, GameFileRow, SqlGameFileRepo};
use serde_json::json;

use crate::authz::World;
use crate::catalog_updates::{Host, linked, plain};
use crate::harness::with_each_backend;
use crate::profile_layers_api::{GAME, admin, insert_server};

async fn refused(world: &World, server: &str, action: &str) -> String {
    let path = format!("/api/v1/servers/{server}/{action}");
    let (status, body) = admin(world)(Method::POST, &path, None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{action}: {body}");
    body["code"].as_str().unwrap().to_owned()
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
