//! `ProfileRepo` conformance on every available backend.
#![allow(clippy::expect_used)]

use crate::harness;

use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::profiles::{
    KIND_DEFAULT, KIND_SHARED, ProfileQuery, ProfileRepo, ProfileRow, ProfileSort, SqlProfileRepo,
};
use gw_db::{Db, DbError, new_id};
use harness::with_each_backend;

const T0: &str = "2026-01-01T00:00:00.000Z";
const T1: &str = "2026-01-02T00:00:00.000Z";

fn game(slug: &str) -> GameRow {
    GameRow {
        id: new_id(),
        name: slug.to_uppercase(),
        slug: slug.to_owned(),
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
        created_at: T0.to_owned(),
        updated_at: T0.to_owned(),
        developers: "[]".into(),
        publishers: "[]".into(),
        genres: "[]".into(),
    }
}

fn profile(game_id: &str, kind: &str, name: &str) -> ProfileRow {
    ProfileRow {
        id: new_id(),
        game_id: game_id.to_owned(),
        kind: kind.to_owned(),
        name: name.to_owned(),
        owner_id: None,
        allow_auto_delete: false,
        origin: gw_db::repo::profiles::ORIGIN_NATIVE.to_owned(),
        review_required: false,
        definition_json: r#"{"schema_version":1}"#.into(),
        schema_version: 1,
        version: 1,
        created_at: T0.to_owned(),
        updated_at: T0.to_owned(),
    }
}

fn query() -> ProfileQuery {
    ProfileQuery {
        q: None,
        game_id: None,
        kind: None,
        sort: ProfileSort::Name,
        descending: false,
    }
}

async fn add_game(db: &Db, slug: &str) -> GameRow {
    let (repo, row) = (SqlGameRepo::new(db.clone()), game(slug));
    let insert = row.clone();
    db.tx(move |tx| Box::pin(async move { repo.create_in(tx, &insert).await }))
        .await
        .expect("game");
    row
}

async fn add(db: &Db, row: &ProfileRow) -> Result<(), DbError> {
    let (repo, row) = (SqlProfileRepo::new(db.clone()), row.clone());
    db.tx(move |tx| Box::pin(async move { repo.create_in(tx, &row).await }))
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_game_has_one_default_profile_that_the_game_points_at() {
    with_each_backend(|db, _| async move {
        let game = add_game(&db, "alpha").await;
        let repo = SqlProfileRepo::new(db.clone());
        let first = profile(&game.id, KIND_DEFAULT, "Default");
        add(&db, &first).await.expect("first default");
        assert_eq!(repo.get(&first.id).await.expect("get"), first);
        assert_eq!(
            repo.default_for_game(&game.id).await.expect("default"),
            Some(first.clone())
        );
        let games = SqlGameRepo::new(db.clone());
        assert_eq!(
            games.get(&game.id).await.expect("game").default_profile_id,
            Some(first.id.clone())
        );
        assert!(matches!(
            add(&db, &profile(&game.id, KIND_DEFAULT, "Second")).await,
            Err(DbError::Conflict)
        ));
        // Other kinds repeat freely, and other games have their own default.
        add(&db, &profile(&game.id, KIND_SHARED, "One"))
            .await
            .expect("shared");
        add(&db, &profile(&game.id, KIND_SHARED, "One"))
            .await
            .expect("shared twin");
        let other = add_game(&db, "beta").await;
        add(&db, &profile(&other.id, KIND_DEFAULT, "Default"))
            .await
            .expect("other default");
        assert!(matches!(
            add(&db, &profile("no-such-game", KIND_SHARED, "Orphan")).await,
            Err(DbError::Conflict)
        ));
        // Deleting the default clears the pointer.
        let (write, id) = (repo.clone(), first.id.clone());
        db.tx(move |tx| Box::pin(async move { write.delete_in(tx, &id).await }))
            .await
            .expect("delete");
        assert_eq!(
            games.get(&game.id).await.expect("game").default_profile_id,
            None
        );
        assert!(matches!(repo.get(&first.id).await, Err(DbError::NotFound)));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn updates_need_the_current_version() {
    with_each_backend(|db, _| async move {
        let game = add_game(&db, "gamma").await;
        let repo = SqlProfileRepo::new(db.clone());
        let mut row = profile(&game.id, KIND_SHARED, "Mine");
        add(&db, &row).await.expect("create");
        row.name = "Renamed".into();
        row.updated_at = T1.into();
        let (write, edit) = (repo.clone(), row.clone());
        db.tx(move |tx| Box::pin(async move { write.update_in(tx, &edit, 1).await }))
            .await
            .expect("first update");
        let stored = repo.get(&row.id).await.expect("get");
        assert_eq!((stored.name.as_str(), stored.version), ("Renamed", 2));
        let (write, edit) = (repo.clone(), row.clone());
        let stale = db
            .tx(move |tx| Box::pin(async move { write.update_in(tx, &edit, 1).await }))
            .await;
        assert!(matches!(stale, Err(DbError::VersionConflict)));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn lists_filter_by_game_kind_and_name() {
    with_each_backend(|db, _| async move {
        let (a, b) = (add_game(&db, "delta").await, add_game(&db, "epsilon").await);
        let repo = SqlProfileRepo::new(db.clone());
        add(&db, &profile(&a.id, KIND_DEFAULT, "Base"))
            .await
            .expect("a default");
        add(&db, &profile(&a.id, KIND_SHARED, "Hard_100%"))
            .await
            .expect("a shared");
        add(&db, &profile(&b.id, KIND_SHARED, "Easy"))
            .await
            .expect("b shared");
        let names = |rows: Vec<gw_db::repo::profiles::ProfileSummaryRow>| -> Vec<String> {
            rows.into_iter().map(|r| r.name).collect()
        };
        let all = repo.list(&query()).await.expect("all");
        assert!(all.iter().all(|r| r.size_bytes > 0 && r.server_count == 0));
        assert_eq!(repo.ids_in_use().await.expect("in use").len(), 0);
        assert_eq!(names(all), ["Base", "Easy", "Hard_100%"]);
        let mut q = query();
        q.game_id = Some(a.id.clone());
        assert_eq!(
            names(repo.list(&q).await.expect("game")),
            ["Base", "Hard_100%"]
        );
        q.kind = Some(KIND_SHARED.into());
        assert_eq!(names(repo.list(&q).await.expect("kind")), ["Hard_100%"]);
        let mut q = query();
        q.q = Some("100%".into());
        assert_eq!(names(repo.list(&q).await.expect("q")), ["Hard_100%"]);
        q.q = Some("%".into());
        assert_eq!(names(repo.list(&q).await.expect("wildcard")), ["Hard_100%"]);
        let mut q = query();
        q.descending = true;
        assert_eq!(
            names(repo.list(&q).await.expect("desc")),
            ["Hard_100%", "Easy", "Base"]
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stale_auto_delete_finds_only_old_opted_in_shared_profiles() {
    with_each_backend(|db, _| async move {
        let game = add_game(&db, "zeta").await;
        let repo = SqlProfileRepo::new(db.clone());
        let mut old = profile(&game.id, KIND_SHARED, "Old");
        old.allow_auto_delete = true;
        let mut fresh = profile(&game.id, KIND_SHARED, "Fresh");
        fresh.allow_auto_delete = true;
        fresh.updated_at = T1.into();
        let keep = profile(&game.id, KIND_SHARED, "Keep");
        for row in [&old, &fresh, &keep] {
            add(&db, row).await.expect("create");
        }
        assert_eq!(
            repo.stale_auto_delete("2026-01-02T00:00:00.000Z", 10)
                .await
                .expect("stale"),
            [old.id.clone()]
        );
        // Only shared profiles may opt in.
        let mut bad = profile(&game.id, KIND_DEFAULT, "Bad");
        bad.allow_auto_delete = true;
        assert!(matches!(add(&db, &bad).await, Err(DbError::Conflict)));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_game_removes_its_profiles() {
    with_each_backend(|db, _| async move {
        let game = add_game(&db, "eta").await;
        let row = profile(&game.id, KIND_DEFAULT, "Default");
        add(&db, &row).await.expect("create");
        let (games, id) = (SqlGameRepo::new(db.clone()), game.id.clone());
        db.tx(move |tx| Box::pin(async move { games.delete_in(tx, &id).await }))
            .await
            .expect("delete game");
        assert!(matches!(
            SqlProfileRepo::new(db.clone()).get(&row.id).await,
            Err(DbError::NotFound)
        ));
    })
    .await;
}
