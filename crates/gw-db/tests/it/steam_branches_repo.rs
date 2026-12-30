//! `SteamBranchRepo` conformance on every available backend.
#![allow(clippy::expect_used)]

use crate::harness;

use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::steam_branches::{SqlSteamBranchRepo, SteamBranchRepo, SteamBranchRow};
use gw_db::{Db, DbError, new_id};
use harness::with_each_backend;

const T0: &str = "2026-01-01T00:00:00.000Z";

pub async fn add_game(db: &Db) -> String {
    let id = new_id();
    let row = GameRow {
        id: id.clone(),
        name: "Game".into(),
        slug: "game".into(),
        description: String::new(),
        source_kind: "steam".into(),
        steam_app_id: None,
        steam_server_app_id: Some(1),
        supports_windows: true,
        supports_linux: true,
        latest_version: String::new(),
        latest_version_checked_at: None,
        default_profile_id: None,
        cover_image_url: String::new(),
        header_image_url: String::new(),
        store_url: String::new(),
        created_at: T0.into(),
        updated_at: T0.into(),
        developers: "[]".into(),
        publishers: "[]".into(),
        genres: "[]".into(),
    };
    let repo = SqlGameRepo::new(db.clone());
    db.tx(move |tx| Box::pin(async move { repo.create_in(tx, &row).await }))
        .await
        .expect("game");
    id
}

#[tokio::test(flavor = "multi_thread")]
async fn branches_are_kept_per_system_and_go_with_the_game() {
    with_each_backend(|db, _| async move {
        let repo = SqlSteamBranchRepo::new(db.clone());
        let game = add_game(&db).await;
        let row = |os: &str, build: &str, at: Option<&str>| SteamBranchRow {
            game_id: game.clone(),
            os: os.to_owned(),
            branch: "evrima".into(),
            build_id: build.to_owned(),
            checked_at: at.map(str::to_owned),
        };
        repo.note(&game, "windows", "evrima").await.expect("note");
        assert_eq!(
            repo.list(&game).await.expect("list"),
            [row("windows", "", None)]
        );
        repo.record(&row("windows", "7", Some(T0)))
            .await
            .expect("record");
        repo.record(&row("linux", "8", Some(T0)))
            .await
            .expect("record");
        // A build that is known stays when the branch is used again.
        repo.note(&game, "windows", "evrima").await.expect("note");
        assert_eq!(
            repo.list(&game).await.expect("list"),
            [row("linux", "8", Some(T0)), row("windows", "7", Some(T0))]
        );
        assert!(matches!(
            repo.note(&new_id(), "linux", "evrima").await,
            Err(DbError::Conflict)
        ));

        let games = SqlGameRepo::new(db.clone());
        let id = game.clone();
        db.tx(move |tx| Box::pin(async move { games.delete_in(tx, &id).await }))
            .await
            .expect("delete");
        assert_eq!(repo.list(&game).await.expect("list"), []);
    })
    .await;
}
