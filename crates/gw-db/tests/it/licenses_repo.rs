//! `GameLicenseRepo` conformance on every available backend.
#![allow(clippy::expect_used)]

use crate::harness;
use crate::steam_branches_repo::add_game;

use gw_db::repo::games::{GameRepo, SqlGameRepo};
use gw_db::repo::licenses::{GameLicenseRepo, SqlGameLicenseRepo};
use gw_db::{Db, DbError, new_id};
use harness::with_each_backend;

async fn set(db: &Db, game: &str, url: Option<&'static str>) -> Result<(), DbError> {
    let (repo, game) = (SqlGameLicenseRepo::new(db.clone()), game.to_owned());
    db.tx(move |tx| Box::pin(async move { repo.set_in(tx, &game, url).await }))
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_license_is_replaced_and_goes_with_the_game() {
    with_each_backend(|db, _| async move {
        let repo = SqlGameLicenseRepo::new(db.clone());
        let game = add_game(&db).await;
        assert_eq!(repo.url(&game).await.expect("url"), None);
        for url in ["https://a.example/1", "https://a.example/2"] {
            set(&db, &game, Some(url)).await.expect("set");
            assert_eq!(repo.url(&game).await.expect("url").as_deref(), Some(url));
        }
        assert_eq!(repo.all().await.expect("all").len(), 1);
        set(&db, &game, None).await.expect("clear");
        assert_eq!(repo.url(&game).await.expect("url"), None);
        assert!(matches!(
            set(&db, &new_id(), Some("https://a.example/1")).await,
            Err(DbError::Conflict)
        ));

        set(&db, &game, Some("https://a.example/1"))
            .await
            .expect("set");
        let (games, id) = (SqlGameRepo::new(db.clone()), game.clone());
        db.tx(move |tx| Box::pin(async move { games.delete_in(tx, &id).await }))
            .await
            .expect("delete");
        assert!(repo.all().await.expect("all").is_empty());
    })
    .await;
}
