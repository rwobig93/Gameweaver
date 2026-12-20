//! `DiscoveryReportRepo` conformance on every available backend.
#![allow(clippy::expect_used)]

#[path = "harness.rs"]
mod harness;

use gw_db::repo::discovery_reports::{
    DiscoveryReportRepo, DiscoveryReportRow, KEEP_RESOLVED, STATE_ACCEPTED, STATE_DISMISSED,
    STATE_PENDING, SqlDiscoveryReportRepo,
};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::{Db, new_id};
use harness::with_each_backend;

fn game() -> GameRow {
    GameRow {
        id: new_id(),
        name: "Alpha".into(),
        slug: "alpha".into(),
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
        created_at: "2026-01-01T00:00:00.000Z".into(),
        updated_at: "2026-01-01T00:00:00.000Z".into(),
        developers: "[]".into(),
        publishers: "[]".into(),
        genres: "[]".into(),
    }
}

fn report(game_id: &str, minute: u32) -> DiscoveryReportRow {
    DiscoveryReportRow {
        id: new_id(),
        game_id: game_id.to_owned(),
        server_id: None,
        host_os: "linux".into(),
        files_json: "[]".into(),
        truncated: false,
        skipped: 0,
        state: STATE_PENDING.into(),
        created_at: format!("2026-01-01T00:{minute:02}:00.000Z"),
        resolved_at: None,
        resolved_by: None,
    }
}

async fn add_game(db: &Db) -> GameRow {
    let (repo, row) = (SqlGameRepo::new(db.clone()), game());
    let insert = row.clone();
    db.tx(move |tx| Box::pin(async move { repo.create_in(tx, &insert).await }))
        .await
        .expect("game");
    row
}

#[tokio::test(flavor = "multi_thread")]
async fn a_report_is_decided_once() {
    with_each_backend(|db, _| async move {
        let game = add_game(&db).await;
        let repo = SqlDiscoveryReportRepo::new(db.clone());
        let row = report(&game.id, 1);
        repo.insert(&row).await.expect("insert");
        assert_eq!(repo.get(&row.id).await.expect("get"), Some(row.clone()));
        assert!(
            repo.resolve(&row.id, STATE_ACCEPTED, None, "2026-01-02T00:00:00.000Z")
                .await
                .expect("resolve")
        );
        assert!(
            !repo
                .resolve(&row.id, STATE_DISMISSED, None, "2026-01-03T00:00:00.000Z")
                .await
                .expect("again")
        );
        let stored = repo.get(&row.id).await.expect("get").expect("row");
        assert_eq!(stored.state, STATE_ACCEPTED);
        let pending = repo
            .for_game(&game.id, Some(STATE_PENDING), 10)
            .await
            .expect("pending");
        assert_eq!(pending.len(), 0);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_newest_decided_reports_are_kept() {
    with_each_backend(|db, _| async move {
        let game = add_game(&db).await;
        let repo = SqlDiscoveryReportRepo::new(db.clone());
        let count = u32::try_from(KEEP_RESOLVED).expect("count") + 3;
        for minute in 0..count {
            let row = report(&game.id, minute);
            repo.insert(&row).await.expect("insert");
            repo.resolve(&row.id, STATE_DISMISSED, None, &row.created_at)
                .await
                .expect("resolve");
        }
        let pending = report(&game.id, 59);
        repo.insert(&pending).await.expect("pending");
        let all = repo.for_game(&game.id, None, 100).await.expect("list");
        assert_eq!(all.len(), usize::try_from(KEEP_RESOLVED).expect("n") + 1);
        assert_eq!(all[0].id, pending.id, "newest first");
    })
    .await;
}
