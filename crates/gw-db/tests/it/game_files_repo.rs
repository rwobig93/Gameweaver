//! `GameFileRepo` conformance on every available backend.
#![allow(clippy::expect_used)]

use crate::harness::{self, TestDb};
use crate::migrations::{migrate_until, run};

use gw_db::repo::game_files::{GameFileRepo, GameFileRow, SqlGameFileRepo, VersionCheckRow};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::mods::{ModRepo, SqlModRepo};
use gw_db::{Db, DbError, new_id};
use harness::with_each_backend;

const T0: &str = "2026-01-01T00:00:00.000Z";
const T1: &str = "2026-01-02T00:00:00.000Z";

async fn add_game(db: &Db, slug: &str) -> String {
    let id = new_id();
    let row = GameRow {
        id: id.clone(),
        name: slug.to_uppercase(),
        slug: slug.to_owned(),
        description: String::new(),
        source_kind: "manual".into(),
        steam_app_id: None,
        steam_server_app_id: None,
        supports_windows: false,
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

fn file(game_id: &str, version: &str, at: &str, current: bool) -> GameFileRow {
    let id = new_id();
    GameFileRow {
        storage_path: format!("files/{game_id}/{id}"),
        id,
        game_id: game_id.to_owned(),
        version: version.to_owned(),
        os: String::new(),
        filename: "server.zip".into(),
        format: "zip".into(),
        size: 12,
        sha256: "ab".repeat(32),
        uploaded_by: None,
        created_at: at.to_owned(),
        is_current: current,
        notes: String::new(),
    }
}

async fn add(db: &Db, row: &GameFileRow) -> Result<(), DbError> {
    let (repo, row) = (SqlGameFileRepo::new(db.clone()), row.clone());
    db.tx(move |tx| Box::pin(async move { repo.create_in(tx, &row).await }))
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn files_round_trip_and_list_newest_first() {
    with_each_backend(|db, _| async move {
        let game = add_game(&db, "alpha").await;
        let repo = SqlGameFileRepo::new(db.clone());
        let (old, new) = (file(&game, "1.0", T0, false), file(&game, "1.1", T1, false));
        add(&db, &old).await.expect("add");
        add(&db, &new).await.expect("add");
        assert_eq!(repo.get(&game, &old.id).await.expect("get"), old);
        assert_eq!(repo.get_any(&new.id).await.expect("get"), new);
        assert!(matches!(
            repo.get("other", &old.id).await,
            Err(DbError::NotFound)
        ));
        let listed = repo.list(&game).await.expect("list");
        assert_eq!(
            listed
                .iter()
                .map(|f| f.version.as_str())
                .collect::<Vec<_>>(),
            ["1.1", "1.0"]
        );
        let (write, id, game_id) = (repo.clone(), old.id.clone(), game.clone());
        db.tx(move |tx| {
            Box::pin(async move { write.update_in(tx, &game_id, &id, "1.0.1", "fixed").await })
        })
        .await
        .expect("update");
        let changed = repo.get(&game, &old.id).await.expect("get");
        assert_eq!(
            (changed.version.as_str(), changed.notes.as_str()),
            ("1.0.1", "fixed")
        );
        let (write, id, game_id) = (repo.clone(), old.id.clone(), game.clone());
        db.tx(move |tx| Box::pin(async move { write.delete_in(tx, &game_id, &id).await }))
            .await
            .expect("delete");
        assert!(matches!(
            repo.get_any(&old.id).await,
            Err(DbError::NotFound)
        ));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_one_file_per_game_is_current() {
    with_each_backend(|db, _| async move {
        let game = add_game(&db, "alpha").await;
        let other = add_game(&db, "bravo").await;
        let repo = SqlGameFileRepo::new(db.clone());
        let (a, b) = (file(&game, "1", T0, true), file(&game, "2", T1, false));
        let elsewhere = file(&other, "1", T0, true);
        for row in [&a, &b, &elsewhere] {
            add(&db, row).await.expect("add");
        }
        assert!(matches!(
            add(&db, &file(&game, "3", T1, true)).await,
            Err(DbError::Conflict)
        ));
        let (write, id, game_id) = (repo.clone(), b.id.clone(), game.clone());
        db.tx(move |tx| Box::pin(async move { write.set_current_in(tx, &game_id, &id).await }))
            .await
            .expect("set current");
        let current: Vec<_> = repo
            .list(&game)
            .await
            .expect("list")
            .into_iter()
            .filter(|f| f.is_current)
            .map(|f| f.id)
            .collect();
        assert_eq!(current, std::slice::from_ref(&b.id));
        assert!(
            repo.get(&other, &elsewhere.id)
                .await
                .expect("get")
                .is_current
        );
        let (write, game_id) = (repo.clone(), game.clone());
        let missing = db
            .tx(move |tx| {
                Box::pin(async move { write.set_current_in(tx, &game_id, "missing").await })
            })
            .await;
        assert!(matches!(missing, Err(DbError::NotFound)));
        assert!(
            repo.get(&game, &b.id).await.expect("get").is_current,
            "a failed flip keeps the current file"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn version_checks_store_config_and_outcome() {
    with_each_backend(|db, _| async move {
        let game = add_game(&db, "alpha").await;
        let repo = SqlGameFileRepo::new(db.clone());
        assert_eq!(repo.check(&game).await.expect("check"), None);
        let mut row = VersionCheckRow {
            game_id: game.clone(),
            enabled: true,
            auto_fetch: false,
            config_json: r#"{"url":"https://example.com/v"}"#.into(),
            allowed_download_hosts: r#"["example.com"]"#.into(),
            configured_by: None,
            updated_at: T0.into(),
            last_checked_at: None,
            last_error: String::new(),
        };
        let (write, put) = (repo.clone(), row.clone());
        db.tx(move |tx| Box::pin(async move { write.put_check_in(tx, &put).await }))
            .await
            .expect("put");
        assert_eq!(repo.check(&game).await.expect("check"), Some(row.clone()));
        let (write, id) = (repo.clone(), game.clone());
        db.tx(move |tx| {
            Box::pin(async move { write.record_check_in(tx, &id, T1, "no answer").await })
        })
        .await
        .expect("record");
        row.last_checked_at = Some(T1.into());
        row.last_error = "no answer".into();
        assert_eq!(repo.check(&game).await.expect("check"), Some(row.clone()));
        row.auto_fetch = true;
        row.enabled = false;
        let (write, put) = (repo.clone(), row.clone());
        db.tx(move |tx| Box::pin(async move { write.put_check_in(tx, &put).await }))
            .await
            .expect("replace");
        let stored = repo.check(&game).await.expect("check").expect("row");
        assert!(stored.auto_fetch && !stored.enabled);
        assert_eq!(
            stored.last_error, "no answer",
            "the outcome survives a replace"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_game_removes_its_files_and_check() {
    with_each_backend(|db, _| async move {
        let game = add_game(&db, "alpha").await;
        let repo = SqlGameFileRepo::new(db.clone());
        let row = file(&game, "1", T0, false);
        add(&db, &row).await.expect("add");
        let games = SqlGameRepo::new(db.clone());
        let id = game.clone();
        db.tx(move |tx| Box::pin(async move { games.delete_in(tx, &id).await }))
            .await
            .expect("delete game");
        assert!(matches!(
            repo.get_any(&row.id).await,
            Err(DbError::NotFound)
        ));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn each_system_has_its_own_current_file() {
    with_each_backend(|db, _| async move {
        let game = add_game(&db, "alpha").await;
        let repo = SqlGameFileRepo::new(db.clone());
        let on = |os: &str, version: &str| GameFileRow {
            os: os.to_owned(),
            ..file(&game, version, T0, false)
        };
        let rows = [
            on("", "all 1"),
            on("windows", "windows 1"),
            on("linux", "linux 1"),
            on("linux", "linux 2"),
            on("", "all 2"),
        ];
        for row in &rows {
            add(&db, row).await.expect("add");
        }
        assert!(add(&db, &on("macos", "x")).await.is_err());
        for (at, expected) in [
            (0, &["all 1"][..]),
            (1, &["all 1", "windows 1"]),
            (2, &["all 1", "linux 1", "windows 1"]),
            (3, &["all 1", "linux 2", "windows 1"]),
            (4, &["all 2"]),
        ] {
            let (write, id, game_id) = (repo.clone(), rows[at].id.clone(), game.clone());
            db.tx(move |tx| Box::pin(async move { write.set_current_in(tx, &game_id, &id).await }))
                .await
                .expect("set current");
            let mut current: Vec<_> = (repo.list(&game).await.expect("list").into_iter())
                .filter(|f| f.is_current)
                .map(|f| f.version)
                .collect();
            current.sort();
            assert_eq!(current, expected);
        }
        let (write, game_id) = (repo.clone(), game.clone());
        let missing = db
            .tx(move |tx| Box::pin(async move { write.set_current_in(tx, &game_id, "none").await }))
            .await;
        assert!(matches!(missing, Err(DbError::NotFound)));
    })
    .await;
}

/// A file, and a mod that is made from it, from before xz archives.
async fn older_files_stay(test: TestDb) {
    let db = test.db.clone();
    migrate_until(&test, 20_261_229_110_000).await;
    let (game, stored, module) = (new_id(), new_id(), new_id());
    let insert = |format: &'static str, id: String| {
        let (db, game) = (db.clone(), game.clone());
        async move {
            run(
                &db,
                "INSERT INTO game_files (id, game_id, version, filename, format, size, sha256, \
                 storage_path, created_at, is_current, notes) \
                 VALUES ($1, $2, '1.0', 'mod.zip', $3, 12, $4, 'files/x', $5, FALSE, 'kept')",
                &[&id, &game, format, &"ab".repeat(32), T0],
            )
            .await
        }
    };
    run(
        &db,
        "INSERT INTO games (id, name, slug, source_kind, created_at, updated_at) \
         VALUES ($1, 'Old', 'old', 'manual', $2, $2)",
        &[&game, T0],
    )
    .await
    .expect("game");
    insert("zip", stored.clone()).await.expect("file");
    assert!(insert("tar_xz", new_id()).await.is_err());
    run(
        &db,
        "INSERT INTO mods (id, game_id, source, external_id, name, file_id, created_at, \
         updated_at) VALUES ($1, $2, 'manual', 'mod.zip', 'mod', $3, $4, $4)",
        &[&module, &game, &stored, T0],
    )
    .await
    .expect("mod");

    db.migrate().await.expect("migrates");

    let files = SqlGameFileRepo::new(db.clone());
    let kept = files.get(&game, &stored).await.expect("file");
    assert_eq!(
        (&*kept.format, &*kept.notes, kept.size),
        ("zip", "kept", 12)
    );
    assert_eq!(kept.os, "");
    let mods = SqlModRepo::new(db.clone());
    let row = mods.get(&module).await.expect("mods").expect("mod");
    assert_eq!(row.file_id.as_deref(), Some(&*stored));
    insert("tar_xz", new_id()).await.expect("an xz archive");
    assert!(insert("rar", new_id()).await.is_err());
    // The mod still follows its file.
    run(&db, "DELETE FROM game_files WHERE id = $1", &[&stored])
        .await
        .expect("delete");
    let row = mods.get(&module).await.expect("mods").expect("mod");
    assert_eq!(row.file_id, None);
    test.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn files_and_their_mods_survive_the_new_archive_format() {
    older_files_stay(TestDb::sqlite_unmigrated().await).await;
    if let Some(pg) = TestDb::postgres_unmigrated().await {
        older_files_stay(pg).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stored_file_fills_a_missing_current_one_and_replaces_none() {
    with_each_backend(|db, _| async move {
        let game = add_game(&db, "alpha").await;
        let repo = SqlGameFileRepo::new(db.clone());
        let fill = |file: &GameFileRow, os: &'static str| {
            let (db, repo) = (db.clone(), repo.clone());
            let (game, id) = (game.clone(), file.id.clone());
            async move {
                db.tx(move |tx| {
                    Box::pin(async move { repo.fill_current_in(tx, &game, &id, os).await })
                })
                .await
                .expect("fill")
            }
        };
        let current = async || {
            let listed = repo.list(&game).await.expect("list");
            let current = listed.into_iter().filter(|file| file.is_current);
            let mut ids: Vec<String> = current.map(|file| file.id).collect();
            ids.sort();
            ids
        };
        let of = |os: &str, version: &str| GameFileRow {
            os: os.to_owned(),
            ..file(&game, version, T0, false)
        };
        let (linux, windows, all) = (of("linux", "1.0"), of("windows", "1.0"), of("", "2.0"));
        for file in [&linux, &windows, &all] {
            add(&db, file).await.expect("add");
        }
        assert!(!fill(&windows, "linux").await, "it is no file for Linux");
        assert!(fill(&linux, "linux").await);
        assert_eq!(current().await, std::slice::from_ref(&linux.id));
        // The file that somebody chose for Linux stays, also beside one for every system.
        assert!(!fill(&all, "linux").await);
        assert!(fill(&all, "windows").await);
        let mut both = [linux.id.clone(), all.id.clone()];
        both.sort();
        assert_eq!(current().await, both);
        assert!(
            !fill(&windows, "windows").await,
            "the file for every system is used"
        );
    })
    .await;
}
