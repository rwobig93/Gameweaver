//! The Steam catalogue sync and version check against an in-process mock of the three Steam
//! hosts: matching, exclusion of non-games, rate limit backoff, manual games and new builds.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, harness};

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use auth_support::TestApp;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::notifications::{NotificationRepo, SqlNotificationRepo};
use gw_db::repo::profiles::{ProfileRepo, SqlProfileRepo};
use gw_db::repo::steam_import_failures::{
    FailureQuery, FailureSort, SqlSteamImportFailureRepo, SteamImportFailureRepo,
};
use gw_db::{Db, new_id};
use gw_gamedef::{Definition, validate_definition};
use gw_server::catalogue::steam::SteamCatalogue;
use gw_server::catalogue::steam::client::{
    MAX_RETRIES, SteamClient, SteamEndpoints, SteamError, backoff_after,
};
use gw_server::catalogue::steam::settings::{FilterMode, SteamFilters};
use gw_server::catalogue::steam::version_job::{CheckOutcome, OwnersFuture, ServerOwners};
use gw_server::events::EventBus;
use harness::with_each_backend;
use secrecy::SecretString;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

const IMAGE: &str =
    "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/1/header.jpg";

#[derive(Clone, Default)]
struct Mock {
    hits: Arc<Mutex<HashMap<String, usize>>>,
    builds: Arc<Mutex<HashMap<i64, String>>>,
    throttle: Arc<AtomicUsize>,
    key: Arc<Mutex<String>>,
    keyless_gone: Arc<AtomicBool>,
    parents: Arc<Mutex<HashMap<i64, i64>>>,
    store_fail: Arc<AtomicBool>,
}

impl Mock {
    fn hit(&self, key: String) -> usize {
        let mut hits = self.hits.lock().unwrap();
        let count = hits.entry(key).or_default();
        *count += 1;
        *count
    }

    fn hits(&self, key: &str) -> usize {
        self.hits.lock().unwrap().get(key).copied().unwrap_or(0)
    }
}

const APPS: &[(i64, &str)] = &[
    (896_660, "Valheim"),
    (896_661, "Valheim Dedicated Server"),
    (896_662, "Valheim Soundtrack"),
    (896_663, "Valheim Demo"),
    (100, "Foo Game"),
    (101, "Foo Game Dedicated Server"),
    (300, "Baz Soundtrack"),
    (301, "Baz Dedicated Server"),
    (500, "Solo Game"),
    (600, "Dup Dedicated Server"),
    (601, "Dup One"),
    (602, "Dup Two"),
    (700, "Qux Expansion Pass"),
    (701, "Qux Dedicated Server"),
    (800, "Zap Dedicated Server"),
    (801, "Zap"),
];

/// What the games-only store list holds; the store type of the rest is not "game".
const GAMES: &[i64] = &[896_660, 100, 500, 601, 602, 801];

/// One sync runs at a time per process, so the tests that sync take turns.
static SYNC: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const PAGE: usize = 3;

async fn store_list(
    State(mock): State<Mock>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    mock.hit("store_list".into());
    if mock.store_fail.load(Ordering::SeqCst) {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    if query.get("key") != Some(&*mock.key.lock().unwrap()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let everything = query["include_dlc"] == "true";
    assert_eq!(query["include_games"], "true");
    let after: i64 = query["last_appid"].parse().unwrap();
    let mut apps: Vec<(i64, &str)> = APPS
        .iter()
        .filter(|(id, _)| *id > after && (everything || GAMES.contains(id)))
        .copied()
        .collect();
    apps.sort_by_key(|(id, _)| *id);
    let more = apps.len() > PAGE;
    apps.truncate(PAGE);
    let last = apps.last().map_or(0, |(id, _)| *id);
    let apps: Vec<Value> = apps
        .iter()
        .map(|(id, name)| json!({ "appid": id, "name": name, "last_modified": 1 }))
        .collect();
    Json(json!({ "response": { "apps": apps, "have_more_results": more, "last_appid": last } }))
        .into_response()
}

async fn app_list(State(mock): State<Mock>) -> Response {
    mock.hit("list".into());
    if mock.keyless_gone.load(Ordering::SeqCst) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let apps: Vec<Value> = APPS
        .iter()
        .map(|(id, name)| json!({ "appid": id, "name": name }))
        .collect();
    Json(json!({ "applist": { "apps": apps } })).into_response()
}

async fn details(
    State(mock): State<Mock>,
    Query(query): Query<HashMap<String, String>>,
) -> Json<Value> {
    let id: i64 = query["appids"].parse().unwrap();
    mock.hit(format!("details:{id}"));
    let (kind, name) = APPS
        .iter()
        .find(|(app, _)| *app == id)
        .map(|(_, name)| (if id == 700 { "dlc" } else { "game" }, *name))
        .unwrap();
    Json(json!({ id.to_string(): { "success": true, "data": {
        "type": kind, "name": name, "steam_appid": id,
        "short_description": "A <b>fine</b> game", "header_image": IMAGE,
        "developers": ["Dev"], "publishers": ["Pub"], "genres": [{ "description": "Survival" }],
        "platforms": { "windows": true, "mac": false, "linux": false },
    }}}))
}

async fn info(State(mock): State<Mock>, Path(id): Path<i64>) -> Response {
    mock.hit(format!("info:{id}"));
    if mock
        .throttle
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
        .is_ok()
    {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    let build = mock
        .builds
        .lock()
        .unwrap()
        .get(&id)
        .cloned()
        .unwrap_or_else(|| "111".to_owned());
    Json(json!({ "status": "success", "data": { id.to_string(): {
        "common": { "name": "Server", "type": if id == 800 { "Game" } else { "Tool" }, "oslist": "windows,linux",
            "parent": mock.parents.lock().unwrap().get(&id).map_or_default(ToString::to_string) },
        "depots": { "branches": { "public": { "buildid": build, "timeupdated": "1" } } },
    }}}))
    .into_response()
}

async fn serve(mock: &Mock) -> SteamEndpoints {
    let app = Router::new()
        .route("/ISteamApps/GetAppList/v2/", get(app_list))
        .route("/IStoreService/GetAppList/v1/", get(store_list))
        .route("/api/appdetails", get(details))
        .route("/v1/info/{id}", get(info))
        .with_state(mock.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    SteamEndpoints {
        app_list: base.clone(),
        app_info: base.clone(),
        store: base,
    }
}

async fn catalogue(db: &Db, mock: &Mock) -> SteamCatalogue {
    let client = SteamClient::for_loopback(serve(mock).await, Duration::from_secs(20))
        .unwrap()
        .with_interval(Duration::ZERO);
    SteamCatalogue::new(
        db.clone(),
        None,
        Arc::new(EventBus::default()),
        Arc::new(client),
    )
}

async fn all_games(db: &Db) -> Vec<GameRow> {
    use gw_db::repo::games::{GameQuery, GameSort};
    SqlGameRepo::new(db.clone())
        .list(&GameQuery {
            q: None,
            source_kind: None,
            windows: false,
            linux: false,
            ids: None,
            sort: GameSort::Name,
            descending: false,
            offset: 0,
            limit: 100,
        })
        .await
        .unwrap()
        .0
}

async fn failures(db: &Db) -> Vec<gw_db::repo::steam_import_failures::SteamImportFailureRow> {
    SqlSteamImportFailureRepo::new(db.clone())
        .list(&FailureQuery {
            reason: None,
            excluded: None,
            sort: FailureSort::AppId,
            descending: false,
            offset: 0,
            limit: 100,
        })
        .await
        .unwrap()
        .0
}

async fn failure_ids(db: &Db) -> Vec<(i64, String, bool)> {
    failures(db)
        .await
        .into_iter()
        .map(|r| (r.app_id, r.reason, r.excluded))
        .collect()
}

fn row(id: i64, reason: &str, excluded: bool) -> (i64, String, bool) {
    (id, reason.to_owned(), excluded)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_sync_imports_games_with_a_server_and_excludes_non_games() {
    let _one_sync = SYNC.lock().await;
    with_each_backend(|db, _| async move {
        let mock = Mock::default();
        let steam = catalogue(&db, &mock).await;
        let cancel = CancellationToken::new();

        let first = steam.sync(&cancel).await.unwrap();
        assert_eq!(
            (
                first.imported,
                first.not_game,
                first.no_server,
                first.no_match,
                first.ambiguous
            ),
            (2, 4, 1, 1, 1),
            "{first}"
        );
        let counts: Vec<(&str, usize, usize)> = first
            .stages
            .iter()
            .map(|s| (s.name, s.kept, s.rejected))
            .collect();
        assert_eq!(
            counts,
            [
                ("name match", 4, 5),
                ("server info", 3, 1),
                ("store type", 2, 1)
            ]
        );
        assert!(
            first
                .to_string()
                .contains("server info: 3 kept, 1 turned down")
        );

        let games = all_games(&db).await;
        let names: Vec<&str> = games.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names, ["Foo Game", "Valheim"]);
        let valheim = &games[1];
        assert_eq!(valheim.steam_app_id, Some(896_660));
        assert_eq!(valheim.steam_server_app_id, Some(896_661));
        assert_eq!(valheim.latest_version, "111");
        assert!(valheim.supports_windows && valheim.supports_linux);
        // The links belong to admins; the Steam images are the default without one.
        assert_eq!(
            (
                valheim.cover_image_url.as_str(),
                valheim.header_image_url.as_str()
            ),
            ("", "")
        );
        assert_eq!(valheim.description, "A <b>fine</b> game");
        assert_eq!(valheim.genres, r#"["Survival"]"#);
        // Games without a dedicated server, the DLC, soundtrack and demo never become games.
        assert!(games.iter().all(|g| {
            ![Some(500), Some(896_662), Some(896_663), Some(700)].contains(&g.steam_app_id)
        }));

        // Every imported game starts with an empty default profile.
        for game in &games {
            let id = game.default_profile_id.clone().expect("default profile");
            let profile = SqlProfileRepo::new(db.clone()).get(&id).await.unwrap();
            assert_eq!(
                (profile.game_id.as_str(), profile.kind.as_str()),
                (game.id.as_str(), "default")
            );
            let definition = Definition::from_json(&profile.definition_json).unwrap();
            validate_definition(&definition).unwrap();
        }

        assert_eq!(
            failure_ids(&db).await,
            [
                row(300, "not_game", true),
                row(301, "no_match", false),
                row(600, "ambiguous", false),
                row(700, "not_game", true),
                row(800, "no_server", true),
                row(896_662, "not_game", true),
                row(896_663, "not_game", true),
            ]
        );
        let rows = failures(&db).await;
        assert_eq!(rows[0].next_recheck_at, None);
        assert!(
            rows[4].next_recheck_at.is_some(),
            "a missing server is rechecked later"
        );
        assert_eq!(mock.hits("details:700"), 1);
        assert_eq!(
            mock.hits("details:300"),
            0,
            "excluded by name, never fetched"
        );
        assert_eq!(mock.hits("details:896662"), 0);
        assert_eq!(mock.hits("info:800"), 1);

        // Excluded apps are skipped before any fetch; imported pairs are not fetched again.
        let second = steam.sync(&cancel).await.unwrap();
        assert_eq!(
            (second.imported, second.existing, second.skipped),
            (0, 2, 5),
            "{second}"
        );
        assert_eq!(mock.hits("details:700"), 1);
        assert_eq!(mock.hits("details:896660"), 1);
        assert_eq!(mock.hits("info:896661"), 1);
        assert_eq!(mock.hits("info:800"), 1);
        assert_eq!(all_games(&db).await.len(), 2);

        // An ambiguous pair is excluded after three failures.
        steam.sync(&cancel).await.unwrap();
        let rows = failures(&db).await;
        let dup = rows.iter().find(|r| r.app_id == 600).unwrap();
        assert_eq!((dup.failure_count, dup.excluded), (3, true));
        assert!(dup.next_recheck_at.is_some());
    })
    .await;
}

fn keyed(steam: SteamCatalogue, key: &str) -> SteamCatalogue {
    steam.with_filters(SteamFilters {
        api_key: Some(SecretString::from(key.to_owned())),
        ..SteamFilters::default()
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_web_api_key_limits_the_base_games_to_the_games_list() {
    let _one_sync = SYNC.lock().await;
    with_each_backend(|db, _| async move {
        let mock = Mock::default();
        let key = format!("k{}", new_id());
        *mock.key.lock().unwrap() = key.clone();
        let steam = keyed(catalogue(&db, &mock).await, &key);
        let report = steam.sync(&CancellationToken::new()).await.unwrap();
        assert_eq!(
            (report.imported, report.games_listed, report.no_server),
            (2, GAMES.len(), 1),
            "{report}"
        );
        assert!(
            !report.to_string().contains(&key),
            "the key never reaches a report"
        );
        // Two pages of three; the DLC and soundtracks were never looked at.
        assert_eq!(mock.hits("store_list"), 2);
        assert_eq!(mock.hits("details:700"), 0);
        assert_eq!(mock.hits("details:896662"), 0);
        let names: Vec<String> = all_games(&db).await.into_iter().map(|g| g.name).collect();
        assert_eq!(names, ["Foo Game", "Valheim"]);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_keyed_list_replaces_a_missing_keyless_list() {
    let _one_sync = SYNC.lock().await;
    with_each_backend(|db, _| async move {
        let mock = Mock::default();
        mock.keyless_gone.store(true, Ordering::SeqCst);
        let key = format!("k{}", new_id());
        *mock.key.lock().unwrap() = key.clone();
        let steam = keyed(catalogue(&db, &mock).await, &key);
        let report = steam.sync(&CancellationToken::new()).await.unwrap();
        assert_eq!(report.listed, APPS.len(), "{report}");
        assert_eq!(report.imported, 2, "{report}");

        // Without a key the missing list is an error, and no error shows the key.
        let plain = catalogue(&db, &mock).await;
        assert!(plain.sync(&CancellationToken::new()).await.is_err());
        mock.store_fail.store(true, Ordering::SeqCst);
        let error = steam.sync(&CancellationToken::new()).await.unwrap_err();
        assert!(!format!("{error:?} {error}").contains(&key));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn lenient_mode_accepts_server_apps_that_are_no_tools() {
    let _one_sync = SYNC.lock().await;
    with_each_backend(|db, _| async move {
        let mock = Mock::default();
        let steam = catalogue(&db, &mock).await.with_filters(SteamFilters {
            mode: FilterMode::Lenient,
            ..SteamFilters::default()
        });
        let report = steam.sync(&CancellationToken::new()).await.unwrap();
        assert_eq!((report.imported, report.no_server), (3, 0), "{report}");
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_429_pauses_in_growing_steps_and_then_succeeds() {
    let mock = Mock::default();
    mock.throttle.store(2, Ordering::SeqCst);
    let client = SteamClient::for_loopback(serve(&mock).await, Duration::from_hours(1)).unwrap();
    let started = tokio::time::Instant::now();
    let info = client.app_info(7).await.unwrap().unwrap();
    assert_eq!(info.build_id, "111");
    assert_eq!(mock.hits("info:7"), 3);
    let waited = started.elapsed();
    assert!(waited >= Duration::from_secs(180), "{waited:?}");
    assert!(waited < Duration::from_secs(190), "{waited:?}");
}

#[tokio::test(start_paused = true)]
async fn a_client_gives_up_after_the_last_retry() {
    let mock = Mock::default();
    mock.throttle.store(usize::MAX, Ordering::SeqCst);
    let client = SteamClient::for_loopback(serve(&mock).await, Duration::from_hours(1)).unwrap();
    let started = tokio::time::Instant::now();
    let error = client.app_info(7).await.unwrap_err();
    assert!(matches!(error, SteamError::RateLimited), "{error}");
    assert_eq!(mock.hits("info:7"), MAX_RETRIES as usize + 1);
    let expected: u64 = (0..MAX_RETRIES).map(|i| backoff_after(i).as_secs()).sum();
    assert!(started.elapsed() >= Duration::from_secs(expected));
}

#[derive(Debug)]
struct Owners(Vec<String>);

impl ServerOwners for Owners {
    fn owners_of_game<'a>(&'a self, _game_id: &'a str) -> OwnersFuture<'a> {
        Box::pin(async move { Ok(self.0.clone()) })
    }
}

fn game(kind: &str, server_app: Option<i64>, version: &str) -> GameRow {
    let id = new_id();
    GameRow {
        id: id.clone(),
        name: format!("Game {kind}"),
        slug: format!("game-{}", id.to_lowercase()),
        description: String::new(),
        source_kind: kind.to_owned(),
        steam_app_id: None,
        steam_server_app_id: server_app,
        supports_windows: true,
        supports_linux: true,
        latest_version: version.to_owned(),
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

async fn add(db: &Db, row: &GameRow) {
    let (repo, row) = (SqlGameRepo::new(db.clone()), row.clone());
    db.tx(move |tx| Box::pin(async move { repo.create_in(tx, &row).await }))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_version_check_skips_manual_games_and_notifies_on_a_new_build() {
    with_each_backend(|db, _| async move {
        let app = TestApp::new(db.clone());
        let (owner, _) = app.user("owner", false).await;
        let mock = Mock::default();
        mock.builds.lock().unwrap().insert(77, "222".into());
        let steam = catalogue(&db, &mock).await;
        let steam_game = game("steam", Some(77), "111");
        let manual_game = game("manual", None, "");
        add(&db, &steam_game).await;
        add(&db, &manual_game).await;
        let with_servers = [steam_game.id.clone(), manual_game.id.clone()].into();
        let owners: Vec<Arc<dyn ServerOwners>> =
            vec![Arc::new(Owners(vec![owner.id.clone(), owner.id.clone()]))];

        let report = steam
            .check_versions(&with_servers, &owners, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!((report.checked, report.updated, report.failed), (1, 1, 0));
        assert_eq!(mock.hits("info:77"), 1);
        let hits: usize = mock.hits.lock().unwrap().values().sum();
        assert_eq!(hits, 1, "only the Steam game is looked up");

        let repo = SqlGameRepo::new(db.clone());
        let versions = repo.versions(&steam_game.id).await.unwrap();
        assert_eq!(versions.len(), 1);
        assert_eq!(
            (versions[0].version.as_str(), versions[0].source.as_str()),
            ("222", "steam")
        );
        assert!(versions[0].is_current);
        assert_eq!(
            repo.get(&steam_game.id).await.unwrap().latest_version,
            "222"
        );
        assert_eq!(repo.versions(&manual_game.id).await.unwrap().len(), 0);

        let notes = SqlNotificationRepo::new(db.clone())
            .list_for_user(&owner.id, false, None, 10)
            .await
            .unwrap();
        assert_eq!(notes.len(), 1, "one notification per owner");
        assert!(notes[0].title.starts_with("Update available"));

        // The same build again changes nothing.
        let again = steam
            .check_game(&repo.get(&steam_game.id).await.unwrap(), &owners)
            .await
            .unwrap();
        assert_eq!(again, CheckOutcome::Unchanged);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_build_is_recorded_without_a_notification() {
    with_each_backend(|db, _| async move {
        let app = TestApp::new(db.clone());
        let (owner, _) = app.user("owner", false).await;
        let mock = Mock::default();
        let steam = catalogue(&db, &mock).await;
        let fresh = game("steam", Some(78), "");
        add(&db, &fresh).await;
        let owners: Vec<Arc<dyn ServerOwners>> = vec![Arc::new(Owners(vec![owner.id.clone()]))];
        let outcome = steam.check_game(&fresh, &owners).await.unwrap();
        assert_eq!(outcome, CheckOutcome::First("111".into()));
        let notes = SqlNotificationRepo::new(db.clone())
            .list_for_user(&owner.id, false, None, 10)
            .await
            .unwrap();
        assert_eq!(notes.len(), 0);
        let manual = game("manual", None, "");
        assert!(steam.check_game(&manual, &owners).await.is_err());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn every_successful_check_records_its_time() {
    with_each_backend(|db, _| async move {
        let mock = Mock::default();
        let steam = catalogue(&db, &mock).await;
        let current = game("steam", Some(79), "111");
        add(&db, &current).await;
        let repo = SqlGameRepo::new(db.clone());
        assert_eq!(
            repo.get(&current.id)
                .await
                .unwrap()
                .latest_version_checked_at,
            None
        );
        let outcome = steam.check_game(&current, &[]).await.unwrap();
        assert_eq!(outcome, CheckOutcome::Unchanged);
        let after = repo.get(&current.id).await.unwrap();
        assert!(after.latest_version_checked_at.is_some());
        assert_eq!(after.latest_version, "111");
        assert_eq!(repo.versions(&current.id).await.unwrap().len(), 0);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_explicit_base_game_reference_beats_the_name() {
    let _one_sync = SYNC.lock().await;
    with_each_backend(|db, _| async move {
        let mock = Mock::default();
        mock.parents.lock().unwrap().insert(101, 500);
        let steam = catalogue(&db, &mock).await;
        let report = steam.sync(&CancellationToken::new()).await.unwrap();
        assert_eq!(report.imported, 2, "{report}");
        let games = all_games(&db).await;
        let paired: Vec<(Option<i64>, Option<i64>)> = games
            .iter()
            .map(|g| (g.steam_app_id, g.steam_server_app_id))
            .collect();
        assert!(paired.contains(&(Some(500), Some(101))), "{paired:?}");
        assert!(games.iter().all(|g| g.steam_app_id != Some(100)));
    })
    .await;
}
