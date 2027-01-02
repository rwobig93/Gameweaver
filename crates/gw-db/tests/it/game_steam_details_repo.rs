//! `SteamDetailsRepo` conformance on every available backend, and what an upgrade from 0.4.0
//! concludes about the texts of the games.
#![allow(clippy::expect_used)]

use std::collections::HashMap;

use crate::harness;
use crate::migrations::{migrate_until, run};
use crate::steam_branches_repo::add_game;

use gw_db::repo::catalog::{CatalogRepo, SqlCatalogRepo};
use gw_db::repo::game_steam_details::{SqlSteamDetailsRepo, SteamDetailsRepo, SteamDetailsRow};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::{Db, DbError, new_id};
use harness::{TestDb, with_each_backend};

/// The last migration of 0.4.0.
const LAST_OF_0_4_0: i64 = 20_261_230_130_000;
const SETUP: &str = "2026-12-20T00:00:00.000Z";
const ADDED: &str = "2026-12-21T00:00:00.000Z";
const LATER: &str = "2026-12-22T00:00:00.000Z";

fn details(game_id: &str) -> SteamDetailsRow {
    SteamDetailsRow {
        game_id: game_id.to_owned(),
        steam_app_id: i64::from(u32::MAX),
        description: "Text".into(),
        developers: r#"["Dev"]"#.into(),
        publishers: "[]".into(),
        genres: r#"["RPG"]"#.into(),
        fetched_at: Some(ADDED.into()),
        failures: 0,
        next_attempt_at: LATER.into(),
    }
}

async fn put(db: &Db, row: &SteamDetailsRow) -> Result<(), DbError> {
    let (repo, row) = (SqlSteamDetailsRepo::new(db.clone()), row.clone());
    db.tx(move |tx| Box::pin(async move { repo.put_in(tx, &row).await }))
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_row_is_replaced_and_goes_with_its_game() {
    with_each_backend(|db, _| async move {
        let repo = SqlSteamDetailsRepo::new(db.clone());
        let game = add_game(&db).await;
        let mut row = details(&game);
        put(&db, &row).await.expect("put");
        row.failures = 3;
        row.fetched_at = None;
        row.description = String::new();
        put(&db, &row).await.expect("replace");
        assert_eq!(repo.all().await.expect("all"), [row.clone()]);
        let ids = [game.clone(), "other".to_owned()];
        assert_eq!(repo.for_games(&ids).await.expect("rows"), [row.clone()]);
        assert_eq!(repo.for_games(&ids[1..]).await.expect("rows"), []);
        assert_eq!(repo.for_games(&[]).await.expect("rows"), []);
        let records = SqlCatalogRepo::new(db.clone());
        assert_eq!(records.for_games(&ids).await.expect("records"), []);

        let (read, id) = (repo.clone(), game.clone());
        let found = db
            .tx(move |tx| Box::pin(async move { read.get_in(tx, &id).await }))
            .await;
        assert_eq!(found.expect("get"), Some(row));
        assert!(put(&db, &details("nobody")).await.is_err());

        let (games, id) = (SqlGameRepo::new(db.clone()), game);
        db.tx(move |tx| Box::pin(async move { games.delete_in(tx, &id).await }))
            .await
            .expect("delete");
        assert_eq!(repo.all().await.expect("all"), []);
    })
    .await;
}

/// A database of 0.4.0 with one game per test case, each with the texts `Shown` and `["Shown"]`.
struct Old<'a> {
    db: &'a Db,
    games: i64,
}

impl Old<'_> {
    async fn event(&self, at: &str, actor: &str, action: &str, target: &str, summary: &str) {
        run(
            self.db,
            "INSERT INTO audit_events (id, at, actor_type, action, target_type, target_id, \
             outcome, summary) VALUES ($1, $2, $3, $4, 'game', $5, 'success', $6)",
            &[&new_id(), at, actor, action, target, summary],
        )
        .await
        .expect("audit event");
    }

    /// Add the game `id` that `manager` manages, with the texts `entry` of its entry.
    async fn game(&mut self, id: &str, added: &str, manager: &str, entry: Option<&str>) {
        self.games += 1;
        let list = r#"["Shown"]"#;
        let row = GameRow {
            id: id.into(),
            name: format!("Game {id}"),
            slug: id.into(),
            description: "Shown".into(),
            source_kind: "steam".into(),
            steam_app_id: Some(self.games),
            steam_server_app_id: Some(1000 + self.games),
            supports_windows: true,
            supports_linux: true,
            latest_version: String::new(),
            latest_version_checked_at: None,
            default_profile_id: None,
            cover_image_url: String::new(),
            header_image_url: String::new(),
            store_url: String::new(),
            created_at: added.into(),
            updated_at: added.into(),
            developers: list.into(),
            publishers: list.into(),
            genres: list.into(),
        };
        let games = SqlGameRepo::new(self.db.clone());
        self.db
            .tx(move |tx| Box::pin(async move { games.create_in(tx, &row).await }))
            .await
            .expect("game");
        let linked = "UPDATE games SET managed_by = $1, catalog_entry_id = id WHERE id = $2";
        if manager != "local" {
            run(self.db, linked, &[manager, id]).await.expect("manager");
        }
        if let Some(entry) = entry {
            let record = "INSERT INTO game_catalog (game_id, applied_info) VALUES ($1, $2)";
            run(self.db, record, &[id, entry]).await.expect("record");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_upgrade_takes_a_text_for_steams_only_when_nobody_can_have_written_it() {
    let backends = [
        Some(TestDb::sqlite_unmigrated().await),
        TestDb::postgres_unmigrated().await,
    ];
    for test in backends.into_iter().flatten() {
        migrate_until(&test, LAST_OF_0_4_0).await;
        let mut old = Old {
            db: &test.db,
            games: 0,
        };
        let entry = r#"{"description":"Entry","developers":"[\"Shown\"]","publishers":"[]"}"#;
        for (id, manager, record) in [
            ("untouched", "catalog", Some(entry)),
            ("unrecorded", "catalog", Some("")),
            ("local", "local", None),
            ("described", "catalog", Some(entry)),
            ("renamed", "catalog", Some(entry)),
            ("pictured", "catalog", Some(entry)),
            ("listed", "catalog", Some(entry)),
            ("vague", "catalog", Some(entry)),
            ("made", "local", None),
            ("upstream", "upstream", None),
            ("upstream-edited", "upstream", None),
        ] {
            old.game(id, ADDED, manager, record).await;
        }
        // Nothing of the time before it is left.
        old.game("pruned", "2026-12-01T00:00:00.000Z", "catalog", Some(entry))
            .await;
        old.event(SETUP, "user", "auth.login", "", "signed in")
            .await;
        for (id, summary) in [
            ("described", "changed name and description of game Game"),
            ("renamed", "changed name and store page of game Game"),
            ("renamed", "saved game Game without changes"),
            ("pictured", "uploaded the cover image of Game"),
            ("pictured", "removed the header image set for Game"),
            (
                "listed",
                "changed developers, publishers and genres of game Game",
            ),
            ("vague", "changed Game"),
            ("upstream-edited", "changed genres of game Game"),
        ] {
            old.event(LATER, "user", "game.update", id, summary).await;
        }
        old.event(ADDED, "user", "game.create", "made", "added Game (steam)")
            .await;
        old.event(LATER, "system", "catalog.import", "", "1 new")
            .await;

        test.db.migrate().await.expect("upgrade");
        let rows = SqlSteamDetailsRepo::new(test.db.clone()).all().await;
        let found: HashMap<String, [bool; 4]> = rows
            .expect("rows")
            .into_iter()
            .map(|row| {
                assert_eq!((row.fetched_at, row.failures), (None, 0));
                assert_eq!(row.next_attempt_at, "");
                let lists = [&row.developers, &row.publishers, &row.genres];
                assert!(
                    lists
                        .iter()
                        .all(|l| ["[]", r#"["Shown"]"#].contains(&l.as_str()))
                );
                let [developers, publishers, genres] = lists.map(|list| list != "[]");
                let texts = [row.description == "Shown", developers, publishers, genres];
                (row.game_id, texts)
            })
            .collect();
        for (id, expected) in [
            // The developers are those of the entry.
            ("untouched", Some([true, false, true, true])),
            ("unrecorded", Some([true; 4])),
            ("local", Some([true; 4])),
            ("described", Some([false, false, true, true])),
            ("renamed", Some([true, false, true, true])),
            ("pictured", Some([true, false, true, true])),
            ("listed", Some([true, false, false, false])),
            ("vague", Some([false; 4])),
            ("made", None),
            ("pruned", None),
            ("upstream", None),
            ("upstream-edited", None),
        ] {
            assert_eq!(found.get(id).copied(), expected, "{id}");
        }

        let records = SqlCatalogRepo::new(test.db.clone());
        for (id, genres) in [("upstream", r#"["Shown"]"#), ("upstream-edited", "[]")] {
            let record = records.game(id).await.expect("record").expect(id);
            let info: HashMap<String, String> =
                serde_json::from_str(&record.applied_info).expect("json");
            assert_eq!(info["description"], "Shown", "{id}");
            assert_eq!(info["genres"], genres, "{id}");
        }
        let kept = records.game("untouched").await.expect("record");
        assert_eq!(kept.expect("record").applied_info, entry);
        test.cleanup().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_somebody_imported_may_have_brought_any_text() {
    let backends = [
        Some(TestDb::sqlite_unmigrated().await),
        TestDb::postgres_unmigrated().await,
    ];
    for test in backends.into_iter().flatten() {
        migrate_until(&test, LAST_OF_0_4_0).await;
        let mut old = Old {
            db: &test.db,
            games: 0,
        };
        old.game("before", ADDED, "catalog", None).await;
        old.game("after", "2026-12-23T00:00:00.000Z", "catalog", None)
            .await;
        old.event(SETUP, "user", "auth.login", "", "signed in")
            .await;
        // The name that 0.1.0 gave it.
        old.event(LATER, "user", "catalogue.import", "", "1 updated")
            .await;
        test.db.migrate().await.expect("upgrade");
        let rows = SqlSteamDetailsRepo::new(test.db.clone()).all().await;
        let ids: Vec<String> = rows.expect("rows").into_iter().map(|r| r.game_id).collect();
        assert_eq!(ids, ["after"]);
        test.cleanup().await;
    }
}
