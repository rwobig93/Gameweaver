//! `GameRepo` conformance on every available backend.
#![allow(clippy::expect_used)]

#[path = "harness.rs"]
mod harness;

use gw_db::repo::games::{GameQuery, GameRepo, GameRow, GameSort, GameVersionRow, SqlGameRepo};
use gw_db::{Db, DbError, new_id};
use harness::with_each_backend;

const T0: &str = "2026-01-01T00:00:00.000Z";
const T1: &str = "2026-01-02T00:00:00.000Z";

fn game(slug: &str, kind: &str) -> GameRow {
    GameRow {
        id: new_id(),
        name: slug.to_uppercase(),
        slug: slug.to_owned(),
        description: String::new(),
        source_kind: kind.to_owned(),
        steam_app_id: None,
        steam_server_app_id: (kind == "steam").then_some(42),
        supports_windows: true,
        supports_linux: false,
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
        genres: r#"["RPG"]"#.into(),
    }
}

fn query() -> GameQuery {
    GameQuery {
        q: None,
        source_kind: None,
        windows: false,
        linux: false,
        ids: None,
        sort: GameSort::Name,
        descending: false,
        offset: 0,
        limit: 50,
    }
}

async fn add(db: &Db, row: &GameRow) -> Result<(), DbError> {
    let (repo, row) = (SqlGameRepo::new(db.clone()), row.clone());
    db.tx(move |tx| Box::pin(async move { repo.create_in(tx, &row).await }))
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn games_round_trip_with_their_metadata() {
    with_each_backend(|db, _| async move {
        let repo = SqlGameRepo::new(db.clone());
        let mut row = game("alpha", "manual");
        add(&db, &row).await.expect("create");
        assert_eq!(repo.get(&row.id).await.expect("get"), row);
        assert!(matches!(
            add(&db, &game("alpha", "manual")).await,
            Err(DbError::Conflict)
        ));
        row.name = "Alpha 2".into();
        row.genres = r#"["Action"]"#.into();
        row.updated_at = T1.into();
        let (write, update) = (repo.clone(), row.clone());
        db.tx(move |tx| Box::pin(async move { write.update_in(tx, &update).await }))
            .await
            .expect("update");
        assert_eq!(repo.get(&row.id).await.expect("get"), row);
        assert!(matches!(repo.get("missing").await, Err(DbError::NotFound)));
        let (write, id) = (repo.clone(), row.id.clone());
        db.tx(move |tx| Box::pin(async move { write.delete_in(tx, &id).await }))
            .await
            .expect("delete");
        assert!(matches!(repo.get(&row.id).await, Err(DbError::NotFound)));
        let (write, id) = (repo.clone(), row.id.clone());
        let again = db
            .tx(move |tx| Box::pin(async move { write.delete_in(tx, &id).await }))
            .await;
        assert!(matches!(again, Err(DbError::NotFound)));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_steam_game_without_a_server_app_id_is_refused() {
    with_each_backend(|db, _| async move {
        let mut row = game("steamless", "steam");
        row.steam_server_app_id = None;
        assert!(matches!(add(&db, &row).await, Err(DbError::Conflict)));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn list_filters_and_pages() {
    with_each_backend(|db, _| async move {
        let repo = SqlGameRepo::new(db.clone());
        let mut linux = game("bravo", "manual");
        linux.supports_windows = false;
        linux.supports_linux = true;
        let rows = [game("alpha", "steam"), linux, game("c_100", "manual")];
        for row in &rows {
            add(&db, row).await.expect("create");
        }
        let slugs = |rows: Vec<GameRow>| rows.into_iter().map(|r| r.slug).collect::<Vec<_>>();
        let run = |q: GameQuery| {
            let repo = repo.clone();
            async move {
                let (rows, total) = repo.list(&q).await.expect("list");
                assert!(total >= rows.len() as u64);
                (slugs(rows), total)
            }
        };
        assert_eq!(
            run(query()).await,
            (vec!["alpha".into(), "bravo".into(), "c_100".into()], 3)
        );
        let by = |f: &dyn Fn(&mut GameQuery)| {
            let mut q = query();
            f(&mut q);
            q
        };
        assert_eq!(
            run(by(&|q| q.source_kind = Some("steam".into()))).await.0,
            ["alpha"]
        );
        assert_eq!(run(by(&|q| q.windows = true)).await.0, ["alpha", "c_100"]);
        assert_eq!(run(by(&|q| q.linux = true)).await.0, ["bravo"]);
        assert_eq!(run(by(&|q| q.q = Some("RAV".into()))).await.0, ["bravo"]);
        assert_eq!(run(by(&|q| q.q = Some("_".into()))).await.0, ["c_100"]);
        assert_eq!(run(by(&|q| q.q = Some("%".into()))).await, (vec![], 0));
        assert_eq!(
            run(by(&|q| q.descending = true)).await.0,
            ["c_100", "bravo", "alpha"]
        );
        assert_eq!(
            run(by(&|q| {
                q.offset = 1;
                q.limit = 1;
            }))
            .await,
            (vec!["bravo".into()], 3)
        );
        let keep = vec![rows[0].id.clone(), rows[2].id.clone()];
        let kept = keep.clone();
        assert_eq!(
            run(by(&move |q| q.ids = Some((true, kept.clone()))))
                .await
                .0,
            ["alpha", "c_100"]
        );
        assert_eq!(
            run(by(&|q| q.ids = Some((true, vec![])))).await.0,
            Vec::<String>::new()
        );
        assert_eq!(run(by(&|q| q.ids = Some((false, vec![])))).await.1, 3);
        let dropped = keep;
        assert_eq!(
            run(by(&move |q| q.ids = Some((false, dropped.clone()))))
                .await
                .0,
            ["bravo"]
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn recording_a_version_moves_the_current_mark() {
    with_each_backend(|db, _| async move {
        let repo = SqlGameRepo::new(db.clone());
        let row = game("versions", "manual");
        add(&db, &row).await.expect("create");
        for (version, at) in [("1.0", T0), ("1.1", T1)] {
            let v = GameVersionRow {
                id: new_id(),
                game_id: row.id.clone(),
                version: version.into(),
                build_id: "b".into(),
                detected_at: at.into(),
                source: "manual".into(),
                notes: String::new(),
                is_current: true,
            };
            let write = repo.clone();
            db.tx(move |tx| Box::pin(async move { write.record_version_in(tx, &v).await }))
                .await
                .expect("record");
        }
        let versions = repo.versions(&row.id).await.expect("versions");
        let listed: Vec<_> = versions
            .iter()
            .map(|v| (v.version.as_str(), v.is_current))
            .collect();
        assert_eq!(listed, [("1.1", true), ("1.0", false)]);
        let game = repo.get(&row.id).await.expect("get");
        assert_eq!(
            (
                game.latest_version.as_str(),
                game.latest_version_checked_at.as_deref()
            ),
            ("1.1", Some(T1))
        );
        let orphan = GameVersionRow {
            id: new_id(),
            game_id: new_id(),
            version: "1".into(),
            build_id: String::new(),
            detected_at: T0.into(),
            source: "manual".into(),
            notes: String::new(),
            is_current: true,
        };
        let write = repo.clone();
        let result = db
            .tx(move |tx| Box::pin(async move { write.record_version_in(tx, &orphan).await }))
            .await;
        assert!(matches!(result, Err(DbError::Conflict | DbError::NotFound)));
        let (write, id) = (repo.clone(), row.id.clone());
        db.tx(move |tx| Box::pin(async move { write.delete_in(tx, &id).await }))
            .await
            .expect("delete");
        assert_eq!(repo.versions(&row.id).await.expect("versions"), vec![]);
    })
    .await;
}
