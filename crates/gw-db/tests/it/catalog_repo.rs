//! `CatalogRepo` conformance on every available backend.
#![allow(clippy::expect_used)]

use crate::harness::with_each_backend;

use gw_db::repo::catalog::{CatalogRepo, CatalogTrustRow, GameCatalogRow, SqlCatalogRepo};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::{Db, DbError, new_id};

const T0: &str = "2026-01-01T00:00:00.000Z";
const T1: &str = "2026-01-02T00:00:00.000Z";

fn trust(scope: &str, key: char, sequence: i64) -> CatalogTrustRow {
    CatalogTrustRow {
        scope: scope.to_owned(),
        key_id: key.to_string().repeat(16),
        sequence,
        digest: format!("{sequence:064}"),
        accepted_at: T0.to_owned(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_accepted_number_never_goes_down_and_counts_per_source_and_key() {
    with_each_backend(|db, _| async move {
        let repo = SqlCatalogRepo::new(db);
        assert!(repo.accept(&trust("official", 'A', 5)).await.expect("new"));
        for lower in [4, 5] {
            assert!(
                !repo
                    .accept(&trust("official", 'A', lower))
                    .await
                    .expect("lower"),
                "{lower}"
            );
        }
        assert!(repo.accept(&trust("official", 'A', 6)).await.expect("up"));
        assert!(repo.accept(&trust("official", 'B', 1)).await.expect("key"));
        assert!(repo.accept(&trust("custom", 'A', 900)).await.expect("own"));
        let rows = repo.trust("official").await.expect("rows");
        assert_eq!(rows, [trust("official", 'A', 6), trust("official", 'B', 1)]);
        assert_eq!(repo.trust("other").await.expect("none"), []);
        assert!(matches!(
            repo.accept(&trust("official", 'C', 0)).await,
            Err(DbError::Conflict)
        ));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_state_of_the_sync_is_one_document() {
    with_each_backend(|db, _| async move {
        let repo = SqlCatalogRepo::new(db);
        assert_eq!(repo.sync_state().await.expect("none"), None);
        repo.set_sync_state("{}", T0).await.expect("first");
        repo.set_sync_state(r#"{"a":1}"#, T1).await.expect("second");
        let stored = repo.sync_state().await.expect("state");
        assert_eq!(stored.as_deref(), Some(r#"{"a":1}"#));
    })
    .await;
}

async fn game(db: &Db) -> String {
    let id = new_id();
    let row = GameRow {
        id: id.clone(),
        name: "Game".into(),
        slug: "game".into(),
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
        created_at: T0.into(),
        updated_at: T0.into(),
        developers: "[]".into(),
        publishers: "[]".into(),
        genres: "[]".into(),
    };
    let games = SqlGameRepo::new(db.clone());
    db.tx(move |tx| Box::pin(async move { games.create_in(tx, &row).await }))
        .await
        .expect("game");
    id
}

#[tokio::test(flavor = "multi_thread")]
async fn a_game_has_one_row_that_goes_with_it() {
    with_each_backend(|db, _| async move {
        let repo = SqlCatalogRepo::new(db.clone());
        let id = game(&db).await;
        let mut row = GameCatalogRow {
            game_id: id.clone(),
            applied_digest: "a".into(),
            held_details: "[]".into(),
            ..GameCatalogRow::default()
        };
        for step in 0..2 {
            row.paths_revision = step;
            row.held_reason = if step == 0 { "" } else { "new_issues" }.to_owned();
            row.held_at = (step == 1).then(|| T1.to_owned());
            let (write, put) = (repo.clone(), row.clone());
            db.tx(move |tx| {
                Box::pin(async move {
                    write.put_game_in(tx, &put).await?;
                    assert_eq!(write.game_in(tx, &put.game_id).await?, Some(put));
                    Ok(())
                })
            })
            .await
            .expect("put");
            assert_eq!(repo.game(&id).await.expect("get"), Some(row.clone()));
        }
        assert_eq!(repo.games().await.expect("list"), [row]);

        let (games, gone) = (SqlGameRepo::new(db.clone()), id.clone());
        db.tx(move |tx| Box::pin(async move { games.delete_in(tx, &gone).await }))
            .await
            .expect("delete");
        assert_eq!(repo.game(&id).await.expect("gone"), None);
    })
    .await;
}
