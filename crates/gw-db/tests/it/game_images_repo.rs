//! `GameImageRepo` conformance and the clean-up of the links the Steam sync used to store, on
//! every available backend.
#![allow(clippy::expect_used)]

use crate::harness;

use gw_db::repo::game_images::{
    GameImageRepo, GameImageRow, KIND_COVER, KIND_HEADER, SOURCE_CUSTOM, SOURCE_STEAM,
    SqlGameImageRepo,
};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::{Db, new_id};
use harness::with_each_backend;

const T0: &str = "2026-01-01T00:00:00.000Z";

fn game(slug: &str, steam_app_id: Option<i64>, cover: &str, header: &str) -> GameRow {
    GameRow {
        id: new_id(),
        name: slug.to_uppercase(),
        slug: slug.to_owned(),
        description: String::new(),
        source_kind: "manual".to_owned(),
        steam_app_id,
        steam_server_app_id: None,
        supports_windows: true,
        supports_linux: false,
        latest_version: String::new(),
        latest_version_checked_at: None,
        default_profile_id: None,
        cover_image_url: cover.to_owned(),
        header_image_url: header.to_owned(),
        store_url: String::new(),
        created_at: T0.to_owned(),
        updated_at: T0.to_owned(),
        developers: "[]".into(),
        publishers: "[]".into(),
        genres: "[]".into(),
    }
}

async fn add(db: &Db, row: &GameRow) {
    let (repo, row) = (SqlGameRepo::new(db.clone()), row.clone());
    db.tx(move |tx| Box::pin(async move { repo.create_in(tx, &row).await }))
        .await
        .expect("create the game");
}

fn image(game: &GameRow, kind: &str, source: &str, sha: char, size: i64) -> GameImageRow {
    GameImageRow {
        game_id: game.id.clone(),
        kind: kind.to_owned(),
        source: source.to_owned(),
        origin: "app:10".to_owned(),
        remote_url: "https://images.example.test/a.jpg".to_owned(),
        sha256: String::from(sha).repeat(64),
        size_bytes: size,
        fetched_at: Some(T0.to_owned()),
        failures: 0,
        next_attempt_at: T0.to_owned(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn image_rows_round_trip_and_go_with_their_game() {
    with_each_backend(|db, _| async move {
        let repo = SqlGameImageRepo::new(db.clone());
        let (one, two) = (game("one", Some(10), "", ""), game("two", None, "", ""));
        add(&db, &one).await;
        add(&db, &two).await;
        assert_eq!(repo.stored_bytes().await.expect("sum"), 0);

        let mut cover = image(&one, KIND_COVER, SOURCE_STEAM, 'a', 100);
        let header = image(&one, KIND_HEADER, SOURCE_CUSTOM, 'b', 30);
        // The same file for another game takes its space once.
        let shared = image(&two, KIND_COVER, SOURCE_STEAM, 'a', 100);
        for row in [&cover, &header, &shared] {
            repo.upsert(row).await.expect("insert");
        }
        assert_eq!(repo.all().await.expect("all").len(), 3);
        assert_eq!(repo.stored_bytes().await.expect("sum"), 130);
        assert_eq!(repo.for_games(&[]).await.expect("none").len(), 0);
        assert_eq!(
            repo.for_games(std::slice::from_ref(&two.id))
                .await
                .expect("rows of two"),
            [shared]
        );

        cover.sha256 = String::new();
        cover.size_bytes = 0;
        cover.failures = 2;
        cover.fetched_at = None;
        repo.upsert(&cover).await.expect("replace");
        let mut rows = repo
            .for_games(std::slice::from_ref(&one.id))
            .await
            .expect("rows of one");
        rows.sort_by(|a, b| a.kind.cmp(&b.kind));
        assert_eq!(rows, [cover, header]);

        let delete = |origin: &'static str| {
            let (repo, id) = (repo.clone(), one.id.clone());
            async move {
                repo.delete(&id, KIND_HEADER, SOURCE_CUSTOM, origin)
                    .await
                    .expect("delete")
            }
        };
        assert!(!delete("app:11").await, "a row made for something else");
        assert!(delete("app:10").await);

        let (games, id) = (SqlGameRepo::new(db.clone()), one.id.clone());
        db.tx(move |tx| Box::pin(async move { games.delete_in(tx, &id).await }))
            .await
            .expect("delete the game");
        assert_eq!(repo.all().await.expect("all").len(), 1);

        let orphan = image(&one, KIND_COVER, SOURCE_STEAM, 'c', 1);
        assert!(repo.upsert(&orphan).await.is_err(), "the game is gone");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_migration_clears_only_the_links_the_sync_stored() {
    const OWN: &str =
        "https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/10/ab/header.jpg?t=1";
    const OLD: &str = "https://cdn.cloudflare.steamstatic.com/steam/apps/10/capsule_231x87.jpg";
    const OTHER_APP: &str = "https://shared.akamai.steamstatic.com/steam/apps/100/header.jpg";
    const OTHER_HOST: &str = "https://img.example.test/steam/apps/10/header.jpg";
    const LOOKALIKE: &str =
        "https://shared.akamai.steamstatic.com.example.test/steam/apps/10/header.jpg";
    const NO_APP: &str = "https://shared.fastly.steamstatic.com/custom/art.jpg";

    with_each_backend(|db, backend| async move {
        let cases = [
            (game("own", Some(10), OLD, OWN), "", ""),
            (
                game("other", Some(10), OTHER_APP, OTHER_HOST),
                OTHER_APP,
                OTHER_HOST,
            ),
            (game("mixed", Some(10), LOOKALIKE, OWN), LOOKALIKE, ""),
            (game("path", Some(10), NO_APP, ""), NO_APP, ""),
            (game("manual", None, OWN, OLD), OWN, OLD),
        ];
        for (row, _, _) in &cases {
            add(&db, row).await;
        }
        // The migration already ran on the empty database; running its statements again on
        // these rows is what an upgrade does.
        let ran = match &db {
            Db::Sqlite(p) => sqlx::raw_sql(include_str!(
                "../../migrations/sqlite/20261225100100_default_game_images.sql"
            ))
            .execute(&p.writer)
            .await
            .map(|_| ()),
            Db::Postgres(p) => sqlx::raw_sql(include_str!(
                "../../migrations/postgres/20261225100100_default_game_images.sql"
            ))
            .execute(&p.pool)
            .await
            .map(|_| ()),
        };
        ran.expect("run the migration");
        let repo = SqlGameRepo::new(db.clone());
        for (row, cover, header) in cases {
            let now = repo.get(&row.id).await.expect("get");
            assert_eq!(
                (now.cover_image_url.as_str(), now.header_image_url.as_str()),
                (cover, header),
                "{} on {backend:?}",
                row.slug
            );
            assert_eq!(now.updated_at, T0, "the change is no edit");
        }
    })
    .await;
}
