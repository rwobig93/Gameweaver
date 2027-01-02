//! `DismissedRepo` conformance on every available backend, and the upgrade of a database that
//! 0.4.0 left.
#![allow(clippy::expect_used)]

use crate::harness;
use crate::migrations::{migrate_until, run};
use crate::steam_branches_repo::add_game;

use gw_db::repo::catalog_dismissed::{
    DismissedRepo, DismissedRow, EntryKeys, ExistingGame, SqlDismissedRepo,
};
use gw_db::repo::games::{GameManager, GameRepo, MANAGED_CATALOG, MANAGED_UPSTREAM, SqlGameRepo};
use gw_db::{Db, new_id};
use harness::{TestDb, with_each_backend};

const T0: &str = "2027-01-01T00:00:00.000Z";
const T1: &str = "2027-01-02T00:00:00.000Z";
/// The last migration of 0.4.0.
const LAST_OF_0_4_0: i64 = 20_261_230_130_000;

fn row(entry: Option<&str>, app: Option<i64>, slug: &str, at: &str) -> DismissedRow {
    DismissedRow {
        id: new_id(),
        entry_id: entry.map(str::to_owned),
        steam_server_app_id: app,
        slug: slug.to_owned(),
        name: slug.to_uppercase(),
        dismissed_at: at.to_owned(),
        dismissed_by: None,
    }
}

fn keys(entry: Option<&str>, app: Option<i64>, slug: Option<&str>) -> EntryKeys {
    EntryKeys {
        entry_id: entry.map(str::to_owned),
        steam_server_app_id: app,
        slug: slug.map(str::to_owned),
    }
}

async fn insert(db: &Db, row: &DismissedRow) {
    let (repo, row) = (SqlDismissedRepo::new(db.clone()), row.clone());
    db.tx(move |tx| {
        Box::pin(async move {
            repo.lock_in(tx).await?;
            repo.insert_in(tx, &row).await
        })
    })
    .await
    .expect("insert");
}

async fn find(db: &Db, keys: &EntryKeys) -> Option<String> {
    let (repo, keys) = (SqlDismissedRepo::new(db.clone()), keys.clone());
    db.tx(move |tx| Box::pin(async move { repo.find_in(tx, &keys).await }))
        .await
        .expect("find")
        .map(|row| row.slug)
}

async fn clear(db: &Db, keys: &EntryKeys) -> u64 {
    let (repo, keys) = (SqlDismissedRepo::new(db.clone()), keys.clone());
    db.tx(move |tx| Box::pin(async move { repo.clear_in(tx, &keys).await }))
        .await
        .expect("clear")
}

async fn game_for(db: &Db, by: &'static str, keys: &EntryKeys) -> Option<ExistingGame> {
    let (repo, keys) = (SqlDismissedRepo::new(db.clone()), keys.clone());
    db.tx(move |tx| Box::pin(async move { repo.existing_in(tx, by, &keys).await }))
        .await
        .expect("existing")
}

async fn existing(db: &Db, keys: &EntryKeys) -> Option<(String, bool)> {
    let found = game_for(db, MANAGED_CATALOG, keys).await;
    found.map(|game| (game.id, game.follows))
}

async fn manage(db: &Db, game: &str, manager: GameManager) {
    let (games, id) = (SqlGameRepo::new(db.clone()), game.to_owned());
    db.tx(move |tx| Box::pin(async move { games.set_manager_in(tx, &id, &manager, T0).await }))
        .await
        .expect("manager");
}

async fn former_of(db: &Db, game: &str) -> Option<GameManager> {
    let (games, id) = (SqlGameRepo::new(db.clone()), game.to_owned());
    db.tx(move |tx| Box::pin(async move { games.former_in(tx, &id).await }))
        .await
        .expect("former")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_game_is_known_by_each_of_its_keys_until_it_is_wanted_again() {
    with_each_backend(|db, _| async move {
        let repo = SqlDismissedRepo::new(db.clone());
        let (linked, local) = (
            row(Some("alpha"), Some(10), "my-alpha", T0),
            row(None, None, "beta", T1),
        );
        insert(&db, &linked).await;
        insert(&db, &local).await;
        assert_eq!(
            repo.all().await.expect("all"),
            [local.clone(), linked.clone()]
        );

        for (named, hit) in [
            (keys(Some("alpha"), None, None), Some("my-alpha")),
            (
                keys(Some("renamed"), Some(10), Some("renamed")),
                Some("my-alpha"),
            ),
            (
                keys(Some("other"), Some(11), Some("my-alpha")),
                Some("my-alpha"),
            ),
            (keys(Some("beta"), None, Some("beta")), Some("beta")),
            // Two rows fit: the latest one counts.
            (keys(Some("alpha"), None, Some("beta")), Some("beta")),
            (keys(Some("other"), Some(11), Some("other")), None),
            (EntryKeys::default(), None),
        ] {
            assert_eq!(find(&db, &named).await.as_deref(), hit, "{named:?}");
            let covers = [&linked, &local].iter().any(|row| row.covers(&named));
            assert_eq!(covers, hit.is_some(), "{named:?}");
        }

        assert_eq!(clear(&db, &EntryKeys::default()).await, 0);
        assert_eq!(clear(&db, &keys(None, Some(10), Some("alpha"))).await, 1);
        assert_eq!(repo.all().await.expect("all"), [local]);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_entry_is_here_by_what_follows_it_its_app_or_its_slug() {
    with_each_backend(|db, _| async move {
        // Steam server app 1, slug `game`.
        let game = add_game(&db).await;
        for (named, here) in [
            (keys(Some("entry"), Some(1), Some("entry")), true),
            (keys(Some("game"), None, Some("game")), true),
            (keys(Some("entry"), Some(2), Some("entry")), false),
            (EntryKeys::default(), false),
        ] {
            let found = existing(&db, &named).await;
            assert_eq!(found, here.then(|| (game.clone(), false)), "{named:?}");
        }
        for (by, here) in [(MANAGED_CATALOG, true), (MANAGED_UPSTREAM, false)] {
            manage(&db, &game, GameManager::linked(by, "entry")).await;
            let named = keys(Some("entry"), Some(2), Some("entry"));
            let found = existing(&db, &named).await;
            assert_eq!(found, here.then(|| (game.clone(), true)), "{by}");
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_database_of_0_4_0_starts_without_removed_games_and_keeps_its_own() {
    let sqlite = Some(TestDb::sqlite_unmigrated().await);
    for test in [sqlite, TestDb::postgres_unmigrated().await]
        .into_iter()
        .flatten()
    {
        migrate_until(&test, LAST_OF_0_4_0).await;
        run(
            &test.db,
            "INSERT INTO games (id, name, slug, source_kind, supports_linux, created_at, \
             updated_at) VALUES ('g1', 'Mine', 'mine', 'manual', TRUE, $1, $1)",
            &[T0],
        )
        .await
        .expect("game");
        run(
            &test.db,
            "INSERT INTO game_metadata (game_id) VALUES ($1)",
            &["g1"],
        )
        .await
        .expect("metadata");

        test.db.migrate().await.expect("upgrade");
        let removed = SqlDismissedRepo::new(test.db.clone()).all().await;
        assert_eq!(removed.expect("all"), []);
        let named = keys(None, None, Some("mine"));
        let found = existing(&test.db, &named).await;
        assert_eq!(found, Some(("g1".to_owned(), false)));
        insert(&test.db, &row(None, None, "gone", T1)).await;
        assert_eq!(
            find(&test.db, &keys(None, None, Some("gone"))).await,
            Some("gone".to_owned())
        );
        test.cleanup().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unlinked_game_keeps_standing_for_the_entry_it_followed() {
    with_each_backend(|db, _| async move {
        let repo = SqlGameRepo::new(db.clone());
        // Neither its app nor its slug is that of an entry below.
        let game = add_game(&db).await;
        assert_eq!(former_of(&db, &game).await, None);
        // A game that never followed anything has no former entry, whatever is done to it.
        manage(&db, &game, GameManager::local()).await;
        assert_eq!(repo.former().await.expect("former"), []);

        for (by, other, entry) in [
            (MANAGED_CATALOG, MANAGED_UPSTREAM, "first"),
            (MANAGED_UPSTREAM, MANAGED_CATALOG, "second"),
        ] {
            let manager = GameManager::linked(by, entry);
            manage(&db, &game, manager.clone()).await;
            assert_eq!(former_of(&db, &game).await, None, "a link forgets it");
            // Unlinking a game twice keeps the entry too.
            for _ in 0..2 {
                manage(&db, &game, GameManager::local()).await;
                assert_eq!(former_of(&db, &game).await.as_ref(), Some(&manager));
                let all = repo.former().await.expect("former");
                assert_eq!(all, [(game.clone(), manager.clone())]);
            }
            let named = keys(Some(entry), Some(2), Some(entry));
            let found = game_for(&db, by, &named).await.expect("the game");
            assert!(found.id == game && found.followed && !found.follows, "{by}");
            assert!(game_for(&db, other, &named).await.is_none(), "{by}");
        }
        // Only the last one counts.
        let named = keys(Some("first"), None, Some("first"));
        assert!(game_for(&db, MANAGED_CATALOG, &named).await.is_none());
    })
    .await;
}

/// 0.4.0 did not keep the entry of an unlinked game, so its slug has to do.
#[tokio::test(flavor = "multi_thread")]
async fn a_game_unlinked_in_0_4_0_stands_for_the_entry_its_slug_names() {
    let sqlite = Some(TestDb::sqlite_unmigrated().await);
    for test in [sqlite, TestDb::postgres_unmigrated().await]
        .into_iter()
        .flatten()
    {
        migrate_until(&test, LAST_OF_0_4_0).await;
        for (id, unlinked) in [("catalog", true), ("upstream", true), ("mine", false)] {
            let sql = format!(
                "INSERT INTO games (id, name, slug, source_kind, supports_linux, unlinked, \
                 created_at, updated_at) VALUES ($1, $1, $1, 'manual', TRUE, {unlinked}, $2, $2)"
            );
            run(&test.db, &sql, &[id, T0]).await.expect("game");
            let sql = "INSERT INTO game_metadata (game_id) VALUES ($1)";
            run(&test.db, sql, &[id]).await.expect("metadata");
        }
        run(
            &test.db,
            "INSERT INTO game_catalog (game_id, applied_digest, applied_at) \
             VALUES ('catalog', $1, $2)",
            &[&"ab".repeat(32), T0],
        )
        .await
        .expect("applied");

        test.db.migrate().await.expect("upgrade");
        let former = SqlGameRepo::new(test.db.clone()).former().await;
        assert_eq!(
            former.expect("former"),
            [
                (
                    "catalog".to_owned(),
                    GameManager::linked(MANAGED_CATALOG, "catalog")
                ),
                (
                    "upstream".to_owned(),
                    GameManager::linked(MANAGED_UPSTREAM, "upstream")
                ),
            ]
        );
        test.cleanup().await;
    }
}
