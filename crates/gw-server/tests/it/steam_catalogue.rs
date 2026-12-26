//! The Steam catalogue sync and version check against an in-process mock of the Steam hosts:
//! the shipped list and its filters, failures an admin sees, rate limit backoff, manual games
//! and new builds.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness, woven_support};

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use auth_support::{Call, TestApp};
use authz::Who;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::job_runs::SqlJobRunRepo;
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
use gw_server::catalogue::steam::matcher::MatchRules;
use gw_server::catalogue::steam::servers::ServerList;
use gw_server::catalogue::steam::settings::{FilterMode, SteamFilters};
use gw_server::catalogue::steam::sync_job::{MAX_FAILED_IN_A_ROW, SteamSync};
use gw_server::catalogue::steam::version_job::{CheckOutcome, OwnersFuture, ServerOwners};
use gw_server::events::EventBus;
use gw_server::jobs::{JobDeps, JobRegistry, JobScheduler, SchedulerOptions, SystemClock};
use harness::with_each_backend;
use jiff::tz::TimeZone;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

const IMAGE: &str =
    "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/1/header.jpg";

#[derive(Clone, Default)]
struct Mock {
    hits: Arc<Mutex<HashMap<String, usize>>>,
    builds: Arc<Mutex<HashMap<i64, String>>>,
    throttle: Arc<AtomicUsize>,
    /// The store answers 500 while set.
    store_down: Arc<AtomicBool>,
    /// Apps whose info the mirror answers with 500.
    broken_info: Arc<Mutex<Vec<i64>>>,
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

/// Apps the store knows; 700 is a DLC to it.
const APPS: &[(i64, &str)] = &[
    (892_970, "Valheim"),
    (100, "Foo Game"),
    (700, "Qux Expansion Pass"),
    (801, "Zap"),
    (901, "Trailer Park"),
];

/// Server id, server name, game id, game name.
type Entry = (i64, &'static str, i64, &'static str);

const SERVERS: &[Entry] = &[
    (101, "Foo Game Dedicated Server", 100, "Foo Game"),
    (301, "Baz Beta Dedicated Server", 300, "Baz"),
    (701, "Qux Dedicated Server", 700, "Qux Expansion Pass"),
    (800, "Zap Dedicated Server", 801, "Zap"),
    (900, "Trailer Park Dedicated Server", 901, "Trailer Park"),
    (896_660, "Valheim Dedicated Server", 892_970, "Valheim"),
];

fn list(servers: &[Entry]) -> ServerList {
    let servers: Vec<Value> = servers
        .iter()
        .map(|(server, server_name, game, game_name)| {
            json!({ "server_app_id": server, "server_name": server_name,
                "game_app_id": game, "game_name": game_name })
        })
        .collect();
    ServerList::parse(&json!({ "schema_version": 1, "servers": servers }).to_string()).unwrap()
}

async fn details(
    State(mock): State<Mock>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let id: i64 = query["appids"].parse().unwrap();
    mock.hit(format!("details:{id}"));
    if mock.store_down.load(Ordering::SeqCst) {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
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
    .into_response()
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
    if mock.broken_info.lock().unwrap().contains(&id) {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    // Steam calls the server of Zap a plain game, as it does for Rust.
    let kind = match id {
        800 => "Game",
        900 => "Demo",
        _ => "Tool",
    };
    let build = mock
        .builds
        .lock()
        .unwrap()
        .get(&id)
        .cloned()
        .unwrap_or_else(|| "111".to_owned());
    Json(json!({ "status": "success", "data": { id.to_string(): {
        "common": { "name": "Server", "type": kind, "oslist": "windows,linux", "parent": "4242" },
        "depots": { "branches": { "public": { "buildid": build, "timeupdated": "1" } } },
    }}}))
    .into_response()
}

async fn serve(mock: &Mock) -> SteamEndpoints {
    let app = Router::new()
        .route("/api/appdetails", get(details))
        .route("/v1/info/{id}", get(info))
        .with_state(mock.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    SteamEndpoints {
        api: base.clone(),
        app_info: base.clone(),
        store: base,
    }
}

async fn client(mock: &Mock) -> Arc<SteamClient> {
    let client = SteamClient::for_loopback(serve(mock).await, Duration::from_secs(20)).unwrap();
    Arc::new(client.with_interval(Duration::ZERO))
}

async fn catalogue(db: &Db, mock: &Mock) -> SteamCatalogue {
    SteamCatalogue::new(
        db.clone(),
        None,
        Arc::new(EventBus::default()),
        client(mock).await,
    )
    .with_servers(list(SERVERS))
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
async fn the_sync_imports_the_listed_games_and_excludes_non_games() {
    with_each_backend(|db, _| async move {
        let mock = Mock::default();
        let steam = catalogue(&db, &mock).await;
        let cancel = CancellationToken::new();

        let first = steam.sync(&cancel).await.unwrap();
        assert_eq!(
            (first.listed, first.filtered, first.imported, first.not_game),
            (6, 1, 3, 1),
            "{first}"
        );
        assert_eq!((first.no_server, first.errors), (1, 0), "{first}");
        let counts: Vec<(&str, usize, usize)> = first
            .stages
            .iter()
            .map(|s| (s.name, s.kept, s.rejected))
            .collect();
        assert_eq!(counts, [("server info", 4, 1), ("store type", 3, 1)]);
        assert!(
            first
                .to_string()
                .contains("server info: 4 kept, 1 turned down")
        );

        let games = all_games(&db).await;
        let names: Vec<&str> = games.iter().map(|g| g.name.as_str()).collect();
        // Zap's server is no tool app to Steam, yet the list vouches for it.
        assert_eq!(names, ["Foo Game", "Valheim", "Zap"]);
        let valheim = &games[1];
        // The pair on the list counts, not the parent the third-party mirror names.
        assert_eq!(valheim.steam_app_id, Some(892_970));
        assert_eq!(valheim.steam_server_app_id, Some(896_660));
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
            [row(700, "not_game", true), row(900, "no_server", true)]
        );
        let rows = failures(&db).await;
        assert_eq!(rows[0].next_recheck_at, None);
        assert!(
            rows[1].next_recheck_at.is_some(),
            "a missing server is rechecked later"
        );
        assert_eq!(mock.hits("info:301"), 0, "left out by name, never fetched");

        // Excluded and imported apps are not fetched again.
        let requests = || mock.hits.lock().unwrap().values().sum::<usize>();
        let before = requests();
        let second = steam.sync(&cancel).await.unwrap();
        assert_eq!(
            (second.imported, second.existing, second.skipped),
            (0, 3, 2),
            "{second}"
        );
        assert_eq!(requests(), before);
        assert_eq!(all_games(&db).await.len(), 3);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_filter_settings_narrow_the_list() {
    with_each_backend(|db, _| async move {
        let mock = Mock::default();
        let steam = catalogue(&db, &mock).await.with_filters(SteamFilters {
            rules: MatchRules::new(&["zap dedicated".to_owned(), "trailer".to_owned()], &[]),
            mode: FilterMode::Lenient,
        });
        let report = steam.sync(&CancellationToken::new()).await.unwrap();
        // Lenient mode takes the server that Steam calls a demo.
        assert_eq!(
            (report.imported, report.filtered, report.no_server),
            (2, 4, 0),
            "{report}"
        );
        let names: Vec<String> = all_games(&db).await.into_iter().map(|g| g.name).collect();
        assert_eq!(names, ["Trailer Park", "Zap"]);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_single_failed_lookup_skips_only_that_game() {
    with_each_backend(|db, _| async move {
        let mock = Mock::default();
        mock.broken_info.lock().unwrap().push(101);
        let steam = catalogue(&db, &mock).await;
        let report = steam.sync(&CancellationToken::new()).await.unwrap();
        assert_eq!((report.imported, report.errors), (2, 1), "{report}");
        assert_eq!(failure_ids(&db).await[0], row(101, "error", false));

        // The next run tries it again.
        mock.broken_info.lock().unwrap().clear();
        let report = steam.sync(&CancellationToken::new()).await.unwrap();
        assert_eq!((report.imported, report.errors), (1, 0), "{report}");
        assert!(failure_ids(&db).await.iter().all(|(id, ..)| *id != 101));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn apps_that_always_fail_do_not_stop_every_run() {
    with_each_backend(|db, _| async move {
        let mock = Mock::default();
        let failing = i64::try_from(MAX_FAILED_IN_A_ROW).unwrap();
        let mut servers: Vec<Entry> = (1..=failing)
            .map(|i| (i, "Bad Dedicated Server", i + 1000, "Bad"))
            .collect();
        servers.push((896_660, "Valheim Dedicated Server", 892_970, "Valheim"));
        mock.broken_info.lock().unwrap().extend(1..=failing);
        let steam = catalogue(&db, &mock).await.with_servers(list(&servers));
        for _ in 0..3 {
            let error = steam.sync(&CancellationToken::new()).await.unwrap_err();
            assert!(error.to_string().contains("api.steamcmd.net"), "{error}");
            assert_eq!(all_games(&db).await.len(), 0);
        }
        // After three failures the apps are left out for a while and the rest gets its turn.
        let report = steam.sync(&CancellationToken::new()).await.unwrap();
        assert_eq!(
            (report.imported, report.skipped),
            (1, MAX_FAILED_IN_A_ROW),
            "{report}"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_breaks_off_keeps_what_it_has() {
    with_each_backend(|db, _| async move {
        let mock = Mock::default();
        let failing = i64::try_from(MAX_FAILED_IN_A_ROW).unwrap();
        let mut servers: Vec<Entry> = vec![(101, "Foo Game Dedicated Server", 100, "Foo Game")];
        servers.extend((1..=failing).map(|i| (i + 1000, "Bad Dedicated Server", i + 2000, "Bad")));
        servers.push((896_660, "Valheim Dedicated Server", 892_970, "Valheim"));
        mock.broken_info
            .lock()
            .unwrap()
            .extend((1..=failing).map(|i| i + 1000));
        let steam = catalogue(&db, &mock).await.with_servers(list(&servers));
        let error = steam.sync(&CancellationToken::new()).await.unwrap_err();
        assert!(
            error.to_string().contains("added before that: 1"),
            "{error}"
        );
        let names: Vec<String> = all_games(&db).await.into_iter().map(|g| g.name).collect();
        assert_eq!(names, ["Foo Game"]);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_started_sync_that_fails_shows_why_in_the_job_runs() {
    with_each_backend(|db, _| async move {
        let mock = Mock::default();
        mock.store_down.store(true, Ordering::SeqCst);
        let (mut world, settings) = woven_support::rig(db.clone()).await;
        let on = [("steam.sync_enabled".to_owned(), json!(true))].into();
        settings
            .apply(settings.prepare(&on).unwrap(), None)
            .await
            .unwrap();
        let state = world.app.state.clone();
        let deps = JobDeps::new(db.clone(), state.config.clone(), state.auth.clone())
            .unwrap()
            .with_settings(Some(settings));
        let mut registry = JobRegistry::new();
        registry.add(SteamSync::new(&deps).with_client(client(&mock).await));
        let scheduler = Arc::new(JobScheduler::new(
            registry.into_jobs().unwrap(),
            Arc::new(SqlJobRunRepo::new(db)),
            Arc::new(SystemClock),
            TimeZone::UTC,
            CancellationToken::new(),
            SchedulerOptions::default(),
        ));
        world.app.state = state.with_jobs(Arc::clone(&scheduler));

        let cookie = world.session_for(Who::Admin).await.unwrap();
        let start = Call::post("/api/v1/catalogue/steam/sync")
            .ip(84)
            .cookie(&cookie)
            .build();
        let reply = world.app.send(start).await;
        assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.body);

        let run = tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let jobs = Call::get("/api/v1/jobs").ip(84).cookie(&cookie).build();
                let run = world.app.send(jobs).await.body[0]["last_run"].clone();
                if run["finished_at"].is_string() {
                    return run;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(run["outcome"], "failed", "{run}");
        assert_eq!(run["trigger"], "manual");
        let message = run["message"].as_str().unwrap();
        for part in ["store.steampowered.com", "HTTP 500", "added before that: 0"] {
            assert!(message.contains(part), "{message}");
        }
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
