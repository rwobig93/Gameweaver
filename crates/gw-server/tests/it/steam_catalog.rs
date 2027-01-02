//! The Steam catalog sync and version check against an in-process mock of the Steam hosts:
//! the shipped list, games with several servers, catalogs of earlier syncs, failures an admin
//! sees, rate limit backoff, manual games and new builds.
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
use gw_db::repo::game_steam_details::{SqlSteamDetailsRepo, SteamDetailsRepo};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::job_runs::SqlJobRunRepo;
use gw_db::repo::notifications::{NotificationRepo, SqlNotificationRepo};
use gw_db::repo::profiles::{ProfileRepo, SqlProfileRepo};
use gw_db::repo::steam_import_failures::{
    FailureQuery, FailureSort, SqlSteamImportFailureRepo, SteamImportFailureRepo,
};
use gw_db::{Db, new_id};
use gw_gamedef::{Definition, validate_definition};
use gw_server::catalog::steam::SteamCatalog;
use gw_server::catalog::steam::client::{
    MAX_RETRIES, SteamClient, SteamEndpoints, SteamError, backoff_after,
};
use gw_server::catalog::steam::matcher::Matcher;
use gw_server::catalog::steam::servers::ServerList;
use gw_server::catalog::steam::sync_job::{MAX_FAILED_IN_A_ROW, SteamSync};
use gw_server::catalog::steam::version_job::{CheckOutcome, OwnersFuture, ServerOwners};
use gw_server::events::EventBus;
use gw_server::jobs::{JobDeps, JobRegistry, JobScheduler, SchedulerOptions, SystemClock};
use harness::with_each_backend;
use jiff::tz::TimeZone;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

const IMAGE: &str =
    "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/1/header.jpg";

#[derive(Clone, Default)]
pub struct Mock {
    hits: Arc<Mutex<HashMap<String, usize>>>,
    builds: Arc<Mutex<HashMap<i64, String>>>,
    /// More branches of every app: their build and whether they have a password.
    branches: Arc<Mutex<HashMap<String, (String, bool)>>>,
    throttle: Arc<AtomicUsize>,
    /// The store answers 500 while set.
    store_down: Arc<AtomicBool>,
    /// Apps whose info the mirror answers with 500.
    broken_info: Arc<Mutex<Vec<i64>>>,
    /// Apps whose page the store answers with 500.
    broken_pages: Arc<Mutex<Vec<i64>>>,
}

impl Mock {
    fn hit(&self, key: String) -> usize {
        let mut hits = self.hits.lock().unwrap();
        let count = hits.entry(key).or_default();
        *count += 1;
        *count
    }

    pub fn hits(&self, key: &str) -> usize {
        self.hits.lock().unwrap().get(key).copied().unwrap_or(0)
    }
}

/// Apps with a store page; 700 is a DLC to the store.
const APPS: &[(i64, &str)] = &[
    (892_970, "Valheim™"),
    (100, "Foo Game"),
    (700, "Qux"),
    (730, "Counter-Strike 2"),
    (1250, "Killing Floor"),
];
/// The store shows the page of another app for this one.
const ODD_PAGE: i64 = 901;

/// Server id, game id, name of the entry, systems.
type Entry = (i64, i64, &'static str, &'static [&'static str]);

const BOTH: &[&str] = &["windows", "linux"];
const LINUX: &[&str] = &["linux"];
const WINDOWS: &[&str] = &["windows"];

const SERVERS: &[Entry] = &[
    (101, 100, "Foo Game", WINDOWS),
    (701, 700, "Qux", BOTH),
    (730, 730, "Counter-Strike 2", BOTH),
    (800, 801, "No Store Page", LINUX),
    (900, 901, "Odd Store Page", LINUX),
    (215_350, 1250, "Killing Floor (Windows)", WINDOWS),
    (215_360, 1250, "Killing Floor (Linux)", LINUX),
    (896_660, 892_970, "Valheim", BOTH),
];

fn list(servers: &[Entry]) -> ServerList {
    let servers: Vec<Value> = servers
        .iter()
        .map(|(server, game, name, systems)| {
            json!({ "server_app_id": server, "server_name": format!("{name} Dedicated Server"),
                "game_app_id": game, "game_name": name.split(" (").next().unwrap(),
                "systems": systems, "name": name })
        })
        .collect();
    ServerList::parse(&json!({ "schema_version": 2, "servers": servers }).to_string()).unwrap()
}

async fn details(
    State(mock): State<Mock>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let id: i64 = query["appids"].parse().unwrap();
    mock.hit(format!("details:{id}"));
    if mock.store_down.load(Ordering::SeqCst) || mock.broken_pages.lock().unwrap().contains(&id) {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    if id == ODD_PAGE {
        let other = json!({ "type": "game", "name": "Other", "steam_appid": 1 });
        return Json(json!({ id.to_string(): { "success": true, "data": other } })).into_response();
    }
    let Some((_, name)) = APPS.iter().find(|(app, _)| *app == id) else {
        return Json(json!({ id.to_string(): { "success": false } })).into_response();
    };
    let kind = if id == 700 { "dlc" } else { "game" };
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
    let build = mock
        .builds
        .lock()
        .unwrap()
        .get(&id)
        .cloned()
        .unwrap_or_else(|| "111".to_owned());
    let mut branches = json!({ "public": { "buildid": build, "timeupdated": "1" } });
    for (name, (build, password)) in mock.branches.lock().unwrap().iter() {
        branches[name] = json!({ "buildid": build });
        if *password {
            branches[name]["pwdrequired"] = json!("1");
        }
    }
    Json(json!({ "status": "success", "data": { id.to_string(): {
        "common": { "name": "Server", "oslist": "windows,linux", "parent": "4242" },
        "depots": { "branches": branches },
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

pub async fn client(mock: &Mock) -> Arc<SteamClient> {
    let client = SteamClient::for_loopback(serve(mock).await, Duration::from_secs(20)).unwrap();
    Arc::new(client.with_interval(Duration::ZERO))
}

async fn catalog(db: &Db, mock: &Mock) -> SteamCatalog {
    catalog_with(db, client(mock).await)
}

/// The sync of [`SERVERS`] through `client`.
pub fn catalog_with(db: &Db, client: Arc<SteamClient>) -> SteamCatalog {
    SteamCatalog::new(db.clone(), None, Arc::new(EventBus::default()), client)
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

async fn failure_ids(db: &Db) -> Vec<(i64, bool)> {
    failures(db)
        .await
        .into_iter()
        .map(|r| (r.app_id, r.excluded))
        .collect()
}

/// Name, slug, server app and systems (Windows, Linux) of every game, by name.
async fn entries(db: &Db) -> Vec<(String, String, Option<i64>, bool, bool)> {
    all_games(db)
        .await
        .into_iter()
        .map(|g| {
            (
                g.name,
                g.slug,
                g.steam_server_app_id,
                g.supports_windows,
                g.supports_linux,
            )
        })
        .collect()
}

fn entry(
    name: &str,
    slug: &str,
    server: i64,
    windows: bool,
    linux: bool,
) -> (String, String, Option<i64>, bool, bool) {
    (name.into(), slug.into(), Some(server), windows, linux)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_game_with_a_catalog_entry_follows_it_and_the_list_comes_from_the_catalog() {
    use crate::catalog_source::{SERVER, VALHEIM, built_in, document};
    use gw_db::repo::games::{GameManager, MANAGED_CATALOG};
    use gw_server::catalog::collection::Catalog;
    use gw_server::catalog::repo_sync::store::CatalogStore;
    with_each_backend(|db, _| async move {
        let mock = Mock::default();
        let dir = tempfile::tempdir().unwrap();
        let one = built_in(1, &[document(VALHEIM)]);
        let two: Vec<Entry> = SERVERS
            .iter()
            .filter(|(id, ..)| matches!(id, 101 | 896_660))
            .copied()
            .collect();
        let whole = Catalog::new(
            one.list().to_vec(),
            Vec::new(),
            Some(list(&two)),
            one.edition().clone(),
        );
        let store = CatalogStore::new(dir.path()).with_build(SERVER, whole);
        let steam = SteamCatalog::new(
            db.clone(),
            None,
            Arc::new(EventBus::default()),
            client(&mock).await,
        )
        .with_catalog(Some(Arc::new(store)));
        let report = steam.sync(&CancellationToken::new()).await.unwrap();
        assert_eq!((report.listed, report.imported), (2, 2), "{report}");

        let games = SqlGameRepo::new(db.clone());
        for game in all_games(&db).await {
            let manager = games.manager(&game.id).await.unwrap();
            let default = SqlProfileRepo::new(db.clone())
                .default_for_game(&game.id)
                .await
                .unwrap()
                .unwrap();
            let definition = Definition::from_json(&default.definition_json).unwrap();
            if game.slug == "valheim" {
                assert_eq!(manager, GameManager::linked(MANAGED_CATALOG, "valheim"));
                assert_eq!(definition.launch.len(), 2);
            } else {
                assert!(!manager.is_linked());
                assert_eq!(definition.launch.len(), 0);
            }
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_catalog_that_is_off_links_no_game_by_itself() {
    use crate::catalog_source::{SERVER, VALHEIM, built_in, document};
    use gw_server::catalog::repo_sync::store::CatalogStore;
    with_each_backend(|db, _| async move {
        let mock = Mock::default();
        let dir = tempfile::tempdir().unwrap();
        let (_world, settings) = woven_support::rig(db.clone()).await;
        let off = [("catalog.source".to_owned(), json!("off"))].into();
        settings
            .apply(settings.prepare(&off).unwrap(), None)
            .await
            .unwrap();
        let store =
            CatalogStore::new(dir.path()).with_build(SERVER, built_in(1, &[document(VALHEIM)]));
        let valheim: Vec<Entry> = SERVERS
            .iter()
            .filter(|(id, ..)| *id == 896_660)
            .copied()
            .collect();
        let steam = SteamCatalog::new(
            db.clone(),
            Some(settings),
            Arc::new(EventBus::default()),
            client(&mock).await,
        )
        .with_servers(list(&valheim))
        .with_catalog(Some(Arc::new(store)));
        let report = steam.sync(&CancellationToken::new()).await.unwrap();
        assert_eq!(report.imported, 1, "{report}");

        let games = SqlGameRepo::new(db.clone());
        let game = all_games(&db).await.remove(0);
        assert_eq!(game.slug, "valheim");
        assert!(!games.manager(&game.id).await.unwrap().is_linked());
        assert!(!games.unlinked().await.unwrap().contains(&game.id));
        assert!(game.default_profile_id.is_some(), "it has an editable one");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_sync_adds_one_game_per_listed_server() {
    with_each_backend(|db, _| async move {
        let mock = Mock::default();
        let steam = catalog(&db, &mock).await;
        let cancel = CancellationToken::new();

        let first = steam.sync(&cancel).await.unwrap();
        assert_eq!(
            (first.listed, first.imported, first.errors),
            (8, 8, 0),
            "{first}"
        );
        // The list says what an entry is called and where it runs, whatever the store and the
        // mirror answer; a missing or odd store page or another type turns nothing down.
        assert_eq!(
            entries(&db).await,
            [
                entry("Counter-Strike 2", "counter-strike-2", 730, true, true),
                entry("Foo Game", "foo-game", 101, true, false),
                entry(
                    "Killing Floor (Linux)",
                    "killing-floor-linux",
                    215_360,
                    false,
                    true
                ),
                entry(
                    "Killing Floor (Windows)",
                    "killing-floor-windows",
                    215_350,
                    true,
                    false
                ),
                entry("No Store Page", "no-store-page", 800, false, true),
                entry("Odd Store Page", "odd-store-page", 900, false, true),
                entry("Qux", "qux", 701, true, true),
                entry("Valheim", "valheim", 896_660, true, true),
            ]
        );
        assert_eq!(
            mock.hits("details:1250"),
            1,
            "both servers share the answer"
        );

        let games = all_games(&db).await;
        // So the next run of `games.images` need not ask about them.
        let asked = SqlSteamDetailsRepo::new(db.clone()).all().await.unwrap();
        let of = |name: &str| games.iter().find(|g| g.name == name).unwrap();
        let hosted = of("Counter-Strike 2");
        assert_eq!(hosted.steam_app_id, hosted.steam_server_app_id);
        for name in [
            "Killing Floor (Linux)",
            "Killing Floor (Windows)",
            "Valheim",
        ] {
            let game = of(name);
            assert_eq!(game.description, "A fine game", "plain text");
            assert!(asked.iter().any(|row| row.game_id == game.id), "{name}");
            assert_eq!(game.genres, r#"["Survival"]"#);
            assert_eq!(game.latest_version, "111");
            // The links belong to admins; the Steam images are the default without one.
            assert_eq!(
                (
                    game.cover_image_url.as_str(),
                    game.header_image_url.as_str()
                ),
                ("", "")
            );
            let store = format!(
                "https://store.steampowered.com/app/{}",
                game.steam_app_id.unwrap()
            );
            assert_eq!(game.store_url, store);
        }
        assert_eq!(of("No Store Page").store_url, "");

        // Every new game starts with an empty default profile.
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
        assert_eq!(failure_ids(&db).await, []);

        // Nothing is fetched or added again.
        let requests = || mock.hits.lock().unwrap().values().sum::<usize>();
        let before = requests();
        let second = steam.sync(&cancel).await.unwrap();
        assert_eq!((second.imported, second.existing), (0, 8), "{second}");
        assert_eq!((second.completed, second.differing), (0, 0), "{second}");
        assert_eq!(requests(), before);
        assert_eq!(all_games(&db).await.len(), 8);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_catalog_of_an_earlier_sync_stays_and_gets_the_missing_servers() {
    with_each_backend(|db, _| async move {
        let mock = Mock::default();
        // An earlier sync kept one server per game, under the name of the game.
        let mut floor = game("steam", Some(215_350), "110");
        floor.name = "Killing Floor".into();
        floor.slug = "killing-floor".into();
        floor.steam_app_id = Some(1250);
        // It knew no system for some, and took those of the game's client for others.
        let mut valheim = game("steam", Some(896_660), "");
        valheim.name = "Valheim, ours".into();
        valheim.slug = "valheim".into();
        valheim.description = "Edited".into();
        (valheim.supports_windows, valheim.supports_linux) = (false, false);
        // Somebody else's game has the slug an entry of the list would get.
        let mut taken = game("manual", None, "");
        taken.name = "Taken".into();
        taken.slug = "qux".into();
        for row in [&floor, &valheim, &taken] {
            add(&db, row).await;
        }

        let steam = catalog(&db, &mock).await;
        let report = steam.sync(&CancellationToken::new()).await.unwrap();
        assert_eq!((report.existing, report.imported), (2, 6), "{report}");
        assert_eq!((report.completed, report.differing), (1, 1), "{report}");
        let text = report.to_string();
        assert!(
            text.contains("1 name other operating systems than the list"),
            "{text}"
        );

        let repo = SqlGameRepo::new(db.clone());
        assert_eq!(repo.get(&floor.id).await.unwrap(), floor, "untouched");
        let after = repo.get(&valheim.id).await.unwrap();
        assert!(after.supports_windows && after.supports_linux);
        assert_eq!(
            (after.name, after.description),
            (valheim.name, valheim.description)
        );
        let found = entries(&db).await;
        let added = |name: &str| found.iter().find(|e| e.0 == name).cloned();
        assert_eq!(
            added("Killing Floor (Linux)"),
            Some(entry(
                "Killing Floor (Linux)",
                "killing-floor-linux",
                215_360,
                false,
                true
            ))
        );
        assert_eq!(
            added("Killing Floor (Windows)"),
            None,
            "it is there as Killing Floor"
        );
        assert_eq!(added("Qux"), Some(entry("Qux", "qux-701", 701, true, true)));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_name_patterns_leave_entries_out() {
    with_each_backend(|db, _| async move {
        let mock = Mock::default();
        let patterns = ["windows".to_owned(), "store page".to_owned()];
        let steam = catalog(&db, &mock)
            .await
            .with_matcher(Matcher::new(&patterns));
        let report = steam.sync(&CancellationToken::new()).await.unwrap();
        assert_eq!((report.imported, report.filtered), (5, 3), "{report}");
        assert_eq!(mock.hits("info:215350"), 0, "left out before any request");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mirror_that_does_not_answer_holds_nothing_up() {
    with_each_backend(|db, _| async move {
        let mock = Mock::default();
        let ids = SERVERS.iter().map(|(server, ..)| *server);
        mock.broken_info.lock().unwrap().extend(ids);
        let steam = catalog(&db, &mock).await;
        let report = steam.sync(&CancellationToken::new()).await.unwrap();
        assert_eq!((report.imported, report.errors), (8, 0), "{report}");
        assert!(report.to_string().contains("api.steamcmd.net"), "{report}");
        let asked: usize = SERVERS
            .iter()
            .map(|e| mock.hits(&format!("info:{}", e.0)))
            .sum();
        assert_eq!(asked, MAX_FAILED_IN_A_ROW, "it is not asked for every app");
        assert!(
            all_games(&db)
                .await
                .iter()
                .all(|g| g.latest_version.is_empty())
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_single_failed_lookup_skips_only_that_game() {
    with_each_backend(|db, _| async move {
        let mock = Mock::default();
        mock.broken_pages.lock().unwrap().push(1250);
        let steam = catalog(&db, &mock).await;
        let report = steam.sync(&CancellationToken::new()).await.unwrap();
        // One failure for the game, not one for each of its servers.
        assert_eq!((report.imported, report.errors), (6, 1), "{report}");
        assert_eq!(mock.hits("details:1250"), 1);
        assert_eq!(failure_ids(&db).await, [(1250, false)]);

        mock.broken_pages.lock().unwrap().clear();
        let report = steam.sync(&CancellationToken::new()).await.unwrap();
        assert_eq!((report.imported, report.errors), (2, 0), "{report}");
        assert_eq!(failure_ids(&db).await, [], "forgotten once it worked");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_breaks_off_keeps_what_it_has() {
    with_each_backend(|db, _| async move {
        let mock = Mock::default();
        let failing = i64::try_from(MAX_FAILED_IN_A_ROW).unwrap();
        let names: Vec<&'static str> = (1..=failing)
            .map(|i| &*Box::leak(format!("Bad {i}").into_boxed_str()))
            .collect();
        let mut servers: Vec<Entry> = vec![(101, 100, "Foo Game", LINUX)];
        servers.extend(
            (1..=failing)
                .zip(names)
                .map(|(i, name)| (i + 1000, i + 2000, name, LINUX)),
        );
        servers.push((896_660, 892_970, "Valheim", LINUX));
        let broken = (1..=failing).map(|i| i + 2000);
        mock.broken_pages.lock().unwrap().extend(broken);
        let steam = catalog(&db, &mock).await.with_servers(list(&servers));
        let error = steam.sync(&CancellationToken::new()).await.unwrap_err();
        assert!(
            error.to_string().contains("added before that: 1"),
            "{error}"
        );
        let names: Vec<String> = all_games(&db).await.into_iter().map(|g| g.name).collect();
        assert_eq!(names, ["Foo Game"]);
        // Apps that keep failing are left out for a while, so a later run reaches the rest.
        for _ in 0..2 {
            steam.sync(&CancellationToken::new()).await.unwrap_err();
        }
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
        let start = Call::post("/api/v1/catalog/steam/sync")
            .ip(84)
            .cookie(&cookie)
            .build();
        let reply = world.app.send(start).await;
        assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.body);
        let run_id = reply.body["run_id"].clone();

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
        assert_eq!(run["id"], run_id);
        assert_eq!(run["stage"], "adding games");
        let log = scheduler
            .log(run_id.as_str().unwrap(), 0, 1000)
            .await
            .unwrap();
        for part in [
            "servers on the list",
            "server info: ",
            "store details: ",
            ": Steam answered HTTP 500",
        ] {
            let found = log.lines.iter().any(|line| line.text.contains(part));
            assert!(found, "{part}: {log:?}");
        }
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
        let steam = catalog(&db, &mock).await;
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

/// Gives `game` a default profile whose servers on Windows come from `branch`.
async fn set_branch(db: &Db, game: &GameRow, branch: Option<&str>) {
    use gw_db::repo::profiles::{KIND_DEFAULT, ProfileRow};

    let mut definition = json!({ "schema_version": 1 });
    if let Some(branch) = branch {
        definition["steam_branch"] = json!({ "windows": branch });
    }
    let repo = SqlProfileRepo::new(db.clone());
    let current = SqlGameRepo::new(db.clone()).get(&game.id).await.unwrap();
    let row = ProfileRow {
        id: current.default_profile_id.clone().unwrap_or_else(new_id),
        game_id: game.id.clone(),
        name: "Default".into(),
        kind: KIND_DEFAULT.into(),
        origin: "native".into(),
        owner_id: None,
        schema_version: 1,
        definition_json: definition.to_string(),
        version: 1,
        review_required: false,
        allow_auto_delete: false,
        created_at: "2026-01-01T00:00:00.000Z".into(),
        updated_at: "2026-01-01T00:00:00.000Z".into(),
    };
    db.tx(move |tx| {
        Box::pin(async move {
            if current.default_profile_id.is_some() {
                let version = repo.get_in(tx, &row.id).await?.version;
                repo.update_in(tx, &row, version).await.map(drop)
            } else {
                repo.create_in(tx, &row).await
            }
        })
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_build_of_a_branch_is_what_its_servers_can_get() {
    use gw_gamedef::Os;
    use gw_server::catalog::steam::branches::SteamBranches;

    with_each_backend(|db, _| async move {
        let app = TestApp::new(db.clone());
        let (owner, _) = app.user("owner", false).await;
        let mock = Mock::default();
        let set = |branch: &str, build: &str, password: bool| {
            let mut branches = mock.branches.lock().unwrap();
            branches.insert(branch.to_owned(), (build.to_owned(), password));
        };
        set("evrima", "500", false);
        let steam = catalog(&db, &mock).await;
        let game = game("steam", Some(80), "111");
        add(&db, &game).await;
        set_branch(&db, &game, Some("evrima")).await;
        let games = SqlGameRepo::new(db.clone());
        let owners: Vec<Arc<dyn ServerOwners>> = vec![Arc::new(Owners(vec![owner.id.clone()]))];
        let check = async || {
            let game = games.get(&game.id).await.unwrap();
            steam.check_game(&game, &owners).await
        };
        let newest = async |os: Os| {
            let game = games.get(&game.id).await.unwrap();
            let branches = SteamBranches::of(&db, &game).await.unwrap();
            branches.newest(os, &game.latest_version).await.unwrap()
        };
        let notes = async || {
            let notes = SqlNotificationRepo::new(db.clone());
            let notes = notes.list_for_user(&owner.id, false, None, 10).await;
            let mut bodies: Vec<String> = notes.unwrap().into_iter().map(|n| n.body).collect();
            bodies.sort();
            bodies
        };

        assert_eq!(newest(Os::Windows).await, None, "no check found it yet");
        assert_eq!(check().await.unwrap(), CheckOutcome::Unchanged);
        assert_eq!(newest(Os::Windows).await.as_deref(), Some("500"));
        assert_eq!(newest(Os::Linux).await.as_deref(), Some("111"));
        assert_eq!(notes().await, Vec::<String>::new());

        set("evrima", "501", false);
        assert!(matches!(
            check().await.unwrap(),
            CheckOutcome::BranchUpdated(_)
        ));
        assert_eq!(newest(Os::Windows).await.as_deref(), Some("501"));
        assert_eq!(games.get(&game.id).await.unwrap().latest_version, "111");
        assert_eq!(notes().await.len(), 1);
        assert!(
            notes().await[0].contains("branch evrima"),
            "{:?}",
            notes().await
        );

        // Nobody can install a branch with a password, and one that is gone has no build.
        for branch in ["closed", "gone"] {
            set("closed", "9", true);
            set_branch(&db, &game, Some(branch)).await;
            let error = check().await.unwrap_err();
            assert!(
                matches!(error.downcast_ref(), Some(SteamError::Branch(b)) if b == branch),
                "{error}"
            );
            assert_eq!(newest(Os::Windows).await, None);
        }

        // Only a system that ever had a branch has to be told to leave it.
        let install = async |os: Os| {
            let game = games.get(&game.id).await.unwrap();
            let branches = SteamBranches::of(&db, &game).await.unwrap();
            branches.for_install(os).await.unwrap()
        };
        set_branch(&db, &game, Some("evrima")).await;
        assert_eq!(install(Os::Windows).await.as_deref(), Some("evrima"));
        assert_eq!(install(Os::Linux).await, None);
        set_branch(&db, &game, None).await;
        assert_eq!(install(Os::Windows).await.as_deref(), Some("public"));
        assert_eq!(install(Os::Linux).await, None);
        assert_eq!(newest(Os::Windows).await.as_deref(), Some("111"));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_build_is_recorded_without_a_notification() {
    with_each_backend(|db, _| async move {
        let app = TestApp::new(db.clone());
        let (owner, _) = app.user("owner", false).await;
        let mock = Mock::default();
        let steam = catalog(&db, &mock).await;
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
        let steam = catalog(&db, &mock).await;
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
