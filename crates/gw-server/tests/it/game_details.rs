//! Where the texts of a game come from: the entry of the catalog and the Steam store, which of
//! them wins, and what somebody wrote, against an in-process store and a catalog repository.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::auth_support::Call;
use crate::authz::Who;
use crate::catalog_export_api::import_as_upstream;
use crate::catalog_source::{Publish, Source};
use crate::harness::with_each_backend;
use crate::profile_layers_api::admin;
use crate::woven_support::rig;

use axum::Router;
use axum::extract::{Query, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use gw_common::net::{Lookup, LookupFuture};
use gw_db::repo::game_steam_details::{SqlSteamDetailsRepo, SteamDetailsRepo, SteamDetailsRow};
use gw_db::repo::games::{GameManager, GameRepo, GameRow, MANAGED_CATALOG, SqlGameRepo};
use gw_db::repo::settings::{SettingRepo, SqlSettingRepo};
use gw_db::{Db, new_id};
use gw_server::catalog::details::{Details, SOURCE_SETTING, StoredSources, Texts};
use gw_server::catalog::export::Exporter;
use gw_server::catalog::games::every_game;
use gw_server::catalog::images::GameImages;
use gw_server::catalog::images::fetch::ImageFetcher;
use gw_server::catalog::images::refresh::{RefreshReport, RefreshRun};
use gw_server::catalog::steam::client::{SteamClient, SteamEndpoints};
use gw_server::jobs::Progress;
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

const SETTINGS: &str = "/api/v1/settings";
/// The Steam app of Valheim.
const APP: i64 = 892_970;
const STORE: &str = "Steam says \"hello\" & more";
const ENTRY: &str = "The entry says hello";

/// The Steam store: pages by app, what it was asked, and whether answers wait.
struct Store {
    pages: Mutex<BTreeMap<i64, Value>>,
    status: Mutex<Option<u16>>,
    asked: Mutex<Vec<i64>>,
    /// A permit per answer that may go out.
    gate: Semaphore,
}

impl Store {
    fn page(&self, app: i64, text: &str) {
        let page = json!({ "type": "game", "name": "Store name", "steam_appid": app,
            "short_description": text, "developers": ["Store Dev"], "publishers": [],
            "genres": [{ "description": "Store Genre" }] });
        self.pages.lock().unwrap().insert(app, page);
    }

    fn fail(&self, status: Option<u16>) {
        *self.status.lock().unwrap() = status;
    }

    fn take_asked(&self) -> Vec<i64> {
        std::mem::take(&mut self.asked.lock().unwrap())
    }

    /// Hold every answer from now on until [`Self::release`].
    fn hold(&self) {
        self.gate.forget_permits(Semaphore::MAX_PERMITS);
    }

    fn release(&self) {
        self.gate.add_permits(1 << 20);
    }

    async fn until_asked(&self) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while self.asked.lock().unwrap().is_empty() {
            assert!(Instant::now() < deadline, "nobody asked the store");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

async fn page(
    State(store): State<Arc<Store>>,
    Query(query): Query<BTreeMap<String, String>>,
) -> Response {
    let app: i64 = query["appids"].parse().unwrap();
    store.asked.lock().unwrap().push(app);
    let found = store.pages.lock().unwrap().get(&app).cloned();
    let status = *store.status.lock().unwrap();
    store.gate.acquire().await.unwrap().forget();
    if let Some(status) = status {
        return StatusCode::from_u16(status).unwrap().into_response();
    }
    let answer = found.map_or_else(
        || json!({ "success": false }),
        |data| json!({ "success": true, "data": data }),
    );
    axum::Json(json!({ app.to_string(): answer })).into_response()
}

struct Here;

impl Lookup for Here {
    fn lookup(&self, _host: &str) -> LookupFuture {
        Box::pin(async { Ok(vec![[127, 0, 0, 1].into()]) })
    }
}

/// A server with a catalog of Minecraft Java, which has no Steam app, and Valheim.
struct Rig {
    source: Source,
    store: Arc<Store>,
    sequence: Mutex<u64>,
}

impl Rig {
    async fn new(db: &Db) -> Self {
        let (world, _) = Box::pin(rig(db.clone())).await;
        let mut source = Box::pin(Source::new(world)).await;
        let store = Arc::new(Store {
            pages: Mutex::default(),
            status: Mutex::default(),
            asked: Mutex::default(),
            gate: Semaphore::new(1 << 20),
        });
        store.page(APP, "Steam says &quot;hello&quot; &amp; <b>more</b>");
        let app = Router::new()
            .route("/api/appdetails", get(page))
            .route(
                "/IStoreBrowseService/GetItems/v1/",
                get(async || axum::Json(json!({ "response": { "store_items": [] } }))),
            )
            .with_state(Arc::clone(&store));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let base = format!("http://127.0.0.1:{port}");
        let endpoints = SteamEndpoints {
            api: base.clone(),
            app_info: base.clone(),
            store: base,
        };
        let steam = SteamClient::for_loopback(endpoints, Duration::from_secs(90))
            .unwrap()
            .with_interval(Duration::ZERO)
            .with_backoff(|_| Duration::from_millis(5));
        let here: Arc<dyn Lookup> = Arc::new(Here);
        let fetcher = ImageFetcher::for_tests(&here, Some(port));
        let images = GameImages::new(source.world.app.dir.path());
        source.world.app.state.game_images =
            Arc::new(images.with_network(fetcher, Arc::new(steam)));
        source.set("catalog.auto_add", json!(true)).await;
        let rig = Self {
            source,
            store,
            sequence: Mutex::new(0),
        };
        Box::pin(rig.publish(ENTRY)).await;
        rig
    }

    fn db(&self) -> &Db {
        &self.source.db
    }

    /// Publish and sync a catalog whose entry for Valheim has the description `text`.
    async fn publish(&self, text: &str) {
        let sequence = {
            let mut sequence = self.sequence.lock().unwrap();
            *sequence += 1;
            *sequence
        };
        let publish = Publish::new(sequence).edit("valheim", |entry| {
            entry["game"]["description"] = json!(text);
            entry["game"]["genres"] = json!([]);
            entry["game"]["developers"] = json!(["Entry Dev"]);
            entry["game"]["publishers"] = json!(["Entry Pub"]);
        });
        self.source.publish("github", &publish);
        Box::pin(self.source.run()).await;
    }

    async fn refresh(&self, days: i64) -> RefreshReport {
        let cancel = CancellationToken::new();
        let state = &self.source.world.app.state;
        let images = Arc::clone(&state.game_images);
        images
            .refresh(&RefreshRun {
                db: self.db(),
                settings: state.settings.as_deref(),
                cancel: &cancel,
                progress: &Progress::detached(),
                now: Timestamp::now() + SignedDuration::from_hours(24 * days),
                deadline: Instant::now() + Duration::from_mins(2),
            })
            .await
            .unwrap()
    }

    async fn row(&self, slug: &str) -> GameRow {
        let all = every_game(&SqlGameRepo::new(self.db().clone()))
            .await
            .unwrap();
        all.into_iter().find(|game| game.slug == slug).unwrap()
    }

    async fn valheim(&self) -> GameRow {
        self.row("valheim").await
    }

    async fn description(&self) -> String {
        self.valheim().await.description
    }

    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> Value {
        let (status, body) = admin(&self.source.world)(method, path, body).await;
        assert!(status.is_success(), "{path}: {status} {body}");
        body
    }

    async fn patch(&self, body: Value) -> Value {
        let path = format!("/api/v1/games/{}", self.valheim().await.id);
        self.call(Method::PATCH, &path, Some(body)).await
    }

    async fn prefer(&self, source: &str) {
        let body = json!({ SOURCE_SETTING: source });
        self.call(Method::PATCH, SETTINGS, Some(body)).await;
        self.settled().await;
    }

    /// Wait until every game shows what its sources and the setting say.
    async fn settled(&self) {
        let (db, settings) = (self.db(), self.source.world.app.state.settings.as_deref());
        let prefer = Details::new(db, settings).preference();
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let repo = SqlGameRepo::new(db.clone());
            let linked = repo.linked().await.unwrap();
            let rows = every_game(&repo).await.unwrap();
            let sources = StoredSources::load(db, None).await.unwrap();
            let done = (rows.iter())
                .filter(|row| linked.iter().any(|(id, _)| *id == row.id))
                .all(|row| {
                    let (of, mut next) = (sources.of(&row.id), row.clone());
                    of.follow(&of, &mut next, prefer);
                    next == *row
                });
            if done {
                return;
            }
            assert!(Instant::now() < deadline, "a game shows an old text");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn steam(&self) -> Option<SteamDetailsRow> {
        let id = self.valheim().await.id;
        let rows = SqlSteamDetailsRepo::new(self.db().clone());
        rows.for_games(&[id]).await.unwrap().pop()
    }

    /// Write `change` to the game behind the server's back.
    async fn write(&self, change: impl FnOnce(&mut GameRow)) {
        self.write_to("valheim", change).await;
    }

    async fn write_to(&self, slug: &str, change: impl FnOnce(&mut GameRow)) {
        let (games, mut row) = (SqlGameRepo::new(self.db().clone()), self.row(slug).await);
        change(&mut row);
        let db = self.db();
        db.tx(move |tx| Box::pin(async move { games.update_in(tx, &row).await }))
            .await
            .unwrap();
    }

    async fn put_steam(&self, row: SteamDetailsRow) {
        let repo = SqlSteamDetailsRepo::new(self.db().clone());
        let db = self.db();
        db.tx(move |tx| Box::pin(async move { repo.put_in(tx, &row).await }))
            .await
            .unwrap();
    }
}

fn origin(game: &Value, field: &str) -> Value {
    game["text_origins"][field].clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn steam_wins_by_default_and_the_setting_changes_that_at_once() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(&db).await;
        let before = rig.valheim().await;
        assert_eq!(before.description, ENTRY, "until Steam answered");
        let report = rig.refresh(0).await;
        assert_eq!((report.details, report.unanswered), (1, false), "{report}");
        assert_eq!(rig.store.take_asked(), [APP], "the other game has no Steam app");

        let game = rig.valheim().await;
        assert_eq!(game.description, STORE, "plain text");
        assert_eq!(game.developers, r#"["Store Dev"]"#);
        assert_eq!(game.genres, r#"["Store Genre"]"#);
        assert_eq!(game.publishers, r#"["Entry Pub"]"#, "Steam names none");
        assert_eq!((&game.name, &game.slug), (&before.name, &before.slug));
        assert_eq!(game.store_url, before.store_url);
        let path = format!("/api/v1/games/{}", game.id);
        let view = rig.call(Method::GET, &path, None).await;
        assert_eq!(
            view["text_origins"],
            json!({ "description": "steam", "developers": "steam", "publishers": "catalog", "genres": "steam" })
        );

        rig.prefer("catalog").await;
        let game = rig.valheim().await;
        assert_eq!(game.description, ENTRY);
        assert_eq!(game.developers, r#"["Entry Dev"]"#);
        assert_eq!(game.genres, r#"["Store Genre"]"#, "the entry names none");
        let view = rig.call(Method::GET, &path, None).await;
        assert_eq!(origin(&view, "description"), "catalog");
        assert_eq!(origin(&view, "genres"), "steam");
        rig.prefer("steam").await;
        assert_eq!(rig.description().await, STORE);
        assert_eq!(rig.store.take_asked(), [0_i64; 0], "both texts are stored");

        // The daily run asks again after 30 days only.
        rig.store.page(APP, "Newer");
        rig.refresh(29).await;
        assert_eq!(rig.store.take_asked(), [0_i64; 0]);
        rig.refresh(31).await;
        assert_eq!(rig.store.take_asked(), [APP]);
        assert_eq!(rig.description().await, "Newer");
        rig.publish("The entry changed").await;
        assert_eq!(rig.description().await, "Newer");
        rig.prefer("catalog").await;
        assert_eq!(rig.description().await, "The entry changed");
        rig.publish("And again").await;
        assert_eq!(rig.description().await, "And again");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_edit_survives_both_sources_until_it_is_cleared() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(&db).await;
        rig.refresh(0).await;
        let view = rig
            .patch(json!({ "description": "Mine", "genres": ["Own"] }))
            .await;
        assert_eq!(origin(&view, "description"), "edited");
        for (at, source) in ["catalog", "steam", "catalog", "steam"].iter().enumerate() {
            rig.prefer(source).await;
            rig.publish(&format!("Entry {at}")).await;
            rig.store.page(APP, &format!("Store {at}"));
            rig.refresh(31 * (i64::try_from(at).unwrap() + 1)).await;
            let game = rig.valheim().await;
            assert_eq!(game.description, "Mine", "{source}");
            assert_eq!(game.genres, r#"["Own"]"#);
        }
        // Another field does not touch it.
        let view = rig.patch(json!({ "name": "My Valheim" })).await;
        assert_eq!(view["description"], "Mine");
        rig.store.take_asked();

        let view = rig.patch(json!({ "description": "", "genres": [] })).await;
        assert_eq!(view["description"], "Store 3");
        assert_eq!(view["genres"], json!(["Store Genre"]));
        rig.patch(json!({ "description": "Mine" })).await;
        rig.prefer("catalog").await;
        let view = rig.patch(json!({ "description": "" })).await;
        assert_eq!(view["description"], "Entry 3");
        assert_eq!(rig.store.take_asked(), [0_i64; 0]);
        assert_eq!(rig.valheim().await.name, "My Valheim");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn texts_of_an_earlier_release_are_told_apart_from_edits() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(&db).await;
        // What the upgrade took for a text of Steam, as it was stored then.
        let old = "Once <b>Steam</b> said &quot;hi&quot;";
        rig.write(|game| old.clone_into(&mut game.description))
            .await;
        rig.put_steam(SteamDetailsRow {
            game_id: rig.valheim().await.id,
            steam_app_id: APP,
            description: old.to_owned(),
            developers: "[]".into(),
            publishers: "[]".into(),
            genres: "[]".into(),
            fetched_at: None,
            failures: 0,
            next_attempt_at: String::new(),
        })
        .await;
        rig.store.fail(Some(503));
        rig.refresh(0).await;
        assert_eq!(rig.description().await, "Once Steam said \"hi\"");
        rig.store.fail(None);
        rig.refresh(1).await;
        assert_eq!(rig.description().await, STORE);

        // Without evidence a text stays, unless Steam says the same.
        for (shown, after) in [
            ("Somebody wrote this", "Somebody wrote this"),
            ("Steam says &quot;hello&quot; &amp; more", STORE),
        ] {
            rig.write(|game| shown.clone_into(&mut game.description))
                .await;
            rig.refresh(40).await;
            assert_eq!(rig.description().await, after);
            rig.prefer("catalog").await;
            let kept = rig.description().await;
            assert_eq!(kept == shown, after == shown, "{kept}");
            rig.prefer("steam").await;
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_games_that_follow_a_catalog_are_asked_about_and_only_when_it_is_allowed() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(&db).await;
        let local = json!({ "name": "Local", "source_kind": "steam", "supports_linux": true,
            "steam_app_id": 10, "steam_server_app_id": 11, "description": "Local text" });
        let local = rig.call(Method::POST, "/api/v1/games", Some(local)).await;
        assert_eq!(local["text_origins"], Value::Null);
        rig.store.page(10, "Of the store");

        rig.source.set("steam.images_enabled", json!(false)).await;
        rig.refresh(0).await;
        assert_eq!(rig.store.take_asked(), [0_i64; 0], "turned off");
        rig.source.set("steam.images_enabled", json!(true)).await;
        rig.refresh(0).await;
        assert_eq!(rig.store.take_asked(), [APP]);
        assert_eq!(rig.row("local").await.description, "Local text");

        // A game somebody unlinks keeps what it shows.
        let path = format!("/api/v1/games/{}/catalog-link", rig.valheim().await.id);
        rig.call(Method::DELETE, &path, None).await;
        rig.store.page(APP, "Newer");
        rig.refresh(31).await;
        rig.prefer("catalog").await;
        assert_eq!(rig.store.take_asked(), [0_i64; 0]);
        assert_eq!(rig.description().await, STORE);
        assert_eq!(
            rig.patch(json!({ "description": "" })).await["description"],
            ""
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_store_that_refuses_or_has_no_page_is_asked_again_later() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(&db).await;
        rig.store.fail(Some(429));
        let report = rig.refresh(0).await;
        assert!(report.unanswered && report.trouble.is_some(), "{report}");
        let asked = rig.store.take_asked().len();
        assert!((1..=5).contains(&asked), "{asked}");
        assert_eq!(rig.description().await, ENTRY);
        // Within the pause nobody asks; the run after an hour does.
        rig.refresh(0).await;
        assert_eq!(rig.store.take_asked(), [0_i64; 0]);
        rig.store.fail(None);
        rig.refresh(1).await;
        assert_eq!(rig.store.take_asked(), [APP]);
        assert_eq!(rig.description().await, STORE);

        // A page that is gone takes nothing away.
        let page = rig.store.pages.lock().unwrap().remove(&APP).unwrap();
        let report = rig.refresh(40).await;
        assert_eq!((report.details, report.unanswered), (0, false), "{report}");
        assert_eq!(rig.description().await, STORE);
        assert_eq!(rig.steam().await.unwrap().failures, 1);
        // Neither does a page that is too large to read.
        let mut large = page.clone();
        large["junk"] = json!("x".repeat(3 * 1024 * 1024));
        rig.store.pages.lock().unwrap().insert(APP, large);
        rig.refresh(50).await;
        assert_eq!(rig.steam().await.unwrap().failures, 2);
        assert_eq!(rig.description().await, STORE);
        let mut long = page;
        long["short_description"] = json!("y".repeat(10_000));
        rig.store.pages.lock().unwrap().insert(APP, long);
        rig.refresh(90).await;
        assert_eq!(rig.description().await.len(), 4000);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn games_of_one_app_share_one_question_and_an_app_that_changed_gets_its_own() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(&db).await;
        let twin = |entry: &mut Value| {
            entry["id"] = json!("twin");
            entry["game"]["slug"] = json!("twin");
            entry["game"]["name"] = json!("Twin");
            entry["steam_server_app_id"] = json!(5);
        };
        let publish = Publish::new(2);
        let mut entry: Value =
            serde_json::from_slice(&publish.files["games/valheim/game.json"]).unwrap();
        entry["steam_app_id"] = json!(77);
        let moved = publish.entry(&entry);
        twin(&mut entry);
        rig.store.page(77, "Of the new app");

        rig.refresh(0).await;
        assert_eq!(rig.store.take_asked(), [APP]);
        rig.source.publish("github", &moved.entry(&entry));
        rig.source.run().await;
        // The text of the old app is no answer for the new one.
        let game = rig.valheim().await;
        assert_eq!(game.steam_app_id, Some(77));
        assert_ne!(game.description, STORE);
        let report = rig.refresh(0).await;
        assert_eq!(report.details, 1, "{report}");
        assert_eq!(rig.store.take_asked(), [77]);
        for slug in ["valheim", "twin"] {
            assert_eq!(rig.row(slug).await.description, "Of the new app");
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_somebody_saves_while_steam_answers_stays() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(&db).await;
        rig.store.hold();
        let (_, ()) = tokio::join!(rig.refresh(0), async {
            rig.store.until_asked().await;
            rig.patch(json!({ "description": "Mine" })).await;
            rig.store.release();
        });
        let game = rig.valheim().await;
        assert_eq!(game.description, "Mine");
        assert_eq!(game.genres, r#"["Store Genre"]"#);

        // Clearing it meanwhile leads to the new text.
        rig.store.page(APP, "Newer");
        rig.store.take_asked();
        rig.store.hold();
        let (_, ()) = tokio::join!(rig.refresh(31), async {
            rig.store.until_asked().await;
            let view = rig.patch(json!({ "description": "" })).await;
            assert_eq!(view["description"], STORE);
            rig.store.release();
        });
        assert_eq!(rig.description().await, "Newer");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_setting_or_an_entry_that_changes_while_steam_answers_counts() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(&db).await;
        rig.store.hold();
        let (_, ()) = tokio::join!(rig.refresh(0), async {
            rig.store.until_asked().await;
            rig.prefer("catalog").await;
            rig.publish("A newer entry").await;
            rig.store.release();
        });
        let game = rig.valheim().await;
        assert_eq!(game.description, "A newer entry");
        assert_eq!(game.genres, r#"["Store Genre"]"#);
        rig.prefer("steam").await;
        assert_eq!(rig.description().await, STORE);

        // A game that somebody unlinks meanwhile is left alone.
        rig.store.page(APP, "Newer");
        rig.store.take_asked();
        rig.store.hold();
        let path = format!("/api/v1/games/{}/catalog-link", rig.valheim().await.id);
        let (_, ()) = tokio::join!(rig.refresh(31), async {
            rig.store.until_asked().await;
            rig.call(Method::DELETE, &path, None).await;
            rig.store.release();
        });
        assert_eq!(rig.description().await, STORE);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn whatever_runs_at_once_the_game_ends_with_the_text_of_the_setting() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(&db).await;
        rig.refresh(0).await;
        for round in 0..8 {
            let (entry, store) = (format!("Entry {round}"), format!("Store {round}"));
            let prefer = if round % 2 == 0 { "catalog" } else { "steam" };
            rig.store.page(APP, &store);
            let genre = json!({ "genres": [format!("Own {round}")] });
            let days = 31 * (i64::from(round) + 1);
            tokio::join!(
                rig.prefer(prefer),
                rig.publish(&entry),
                rig.refresh(days),
                rig.patch(genre.clone())
            );
            rig.settled().await;
            let game = rig.valheim().await;
            let wanted = if prefer == "steam" { &store } else { &entry };
            assert_eq!(&game.description, wanted, "round {round}");
            assert_eq!(game.genres, genre["genres"].to_string(), "round {round}");
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shared_catalog_has_the_entry_and_the_edits_but_no_text_of_steam() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(&db).await;
        rig.refresh(0).await;
        rig.patch(json!({ "publishers": ["Own"] })).await;
        let bundle = Exporter::new(db.clone()).export(None).await.unwrap();
        let bundle = serde_json::to_value(bundle).unwrap();
        let games = bundle["games"].as_array().unwrap();
        let shared = games.iter().find(|g| g["slug"] == "valheim").unwrap();
        assert_eq!(shared["metadata"]["description"], ENTRY);
        assert_eq!(shared["metadata"]["developers"], json!(["Entry Dev"]));
        assert_eq!(shared["metadata"]["genres"], json!([]));
        assert_eq!(shared["metadata"]["publishers"], json!(["Own"]));
        assert!(!bundle.to_string().contains("Store"), "{bundle}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_game_of_an_upstream_follows_the_same_rule() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(&db).await;
        let game = |text: &str| {
            json!({ "slug": "shared", "name": "Shared", "source_kind": "steam",
                "steam_app_id": 10, "steam_server_app_id": 11,
                "metadata": { "supports_linux": true, "description": text, "developers": ["Up"] } })
        };
        let settings = rig.source.world.app.state.settings.as_deref();
        let import = async |text: &str| import_as_upstream(&db, settings, &[game(text)]).await;
        import("Upstream").await;
        rig.store.page(10, "Of Steam");
        assert_eq!(rig.row("shared").await.description, "Upstream");
        rig.refresh(0).await;
        let shown = rig.row("shared").await;
        assert_eq!(shown.description, "Of Steam");
        assert_eq!(shown.genres, r#"["Store Genre"]"#);

        // News of the upstream count although the game goes on to show the text of Steam.
        let report = import("Upstream 2").await;
        assert_eq!(report.unchanged.len(), 1);
        let after = rig.row("shared").await;
        assert_eq!(after.description, "Of Steam");
        assert!(after.updated_at > shown.updated_at);
        rig.prefer("catalog").await;
        assert_eq!(rig.row("shared").await.description, "Upstream 2");

        let path = format!("/api/v1/games/{}", after.id);
        let mine = json!({ "description": "Mine" });
        rig.call(Method::PATCH, &path, Some(mine)).await;
        import("Upstream 3").await;
        assert_eq!(rig.row("shared").await.description, "Mine");
        rig.call(Method::PATCH, &path, Some(json!({ "description": "" })))
            .await;
        assert_eq!(rig.row("shared").await.description, "Upstream 3");
        let report = import("Upstream 3").await;
        assert_eq!(report.unchanged.len(), 1);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_setting_that_changed_while_the_server_was_off_counts_from_the_next_run() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(&db).await;
        rig.refresh(0).await;
        // Without the route nothing tells the games.
        rig.source.set(SOURCE_SETTING, json!("catalog")).await;
        assert_eq!(rig.description().await, STORE);
        rig.refresh(0).await;
        assert_eq!(rig.description().await, ENTRY);
        let settings = rig.source.world.app.state.settings.as_deref();
        let again = Details::new(&db, settings).settle_all(|| false).await;
        assert_eq!(again.unwrap().changed, 0, "nothing is written twice");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_game_that_is_deleted_while_steam_answers_stays_away() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(&db).await;
        let path = format!("/api/v1/games/{}", rig.valheim().await.id);
        rig.store.hold();
        let (report, ()) = tokio::join!(rig.refresh(0), async {
            rig.store.until_asked().await;
            rig.call(Method::DELETE, &path, None).await;
            rig.store.release();
        });
        assert_eq!(report.trouble, None);
        let left = every_game(&SqlGameRepo::new(db.clone())).await.unwrap();
        assert!(left.iter().all(|game| game.slug != "valheim"));
        let rows = SqlSteamDetailsRepo::new(db.clone()).all().await.unwrap();
        assert_eq!(rows, []);
    })
    .await;
}

/// Add `count` games that follow entries of the catalog.
async fn add_linked(db: &Db, like: &GameRow, count: i64) {
    let games = SqlGameRepo::new(db.clone());
    let like = like.clone();
    db.tx(move |tx| {
        Box::pin(async move {
            for at in 1..=count {
                let slug = format!("more-{at}");
                let game = GameRow {
                    id: new_id(),
                    name: slug.clone(),
                    steam_app_id: Some(5_000_000 + at),
                    steam_server_app_id: Some(6_000_000 + at),
                    default_profile_id: None,
                    slug,
                    ..like.clone()
                };
                let manager = GameManager::linked(MANAGED_CATALOG, &game.slug);
                games.create_in(tx, &game).await?;
                games
                    .set_manager_in(tx, &game.id, &manager, &game.updated_at)
                    .await?;
            }
            Ok(())
        })
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_setting_is_recorded_and_takes_effect_without_its_request() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(&db).await;
        rig.refresh(0).await;
        add_linked(&db, &rig.valheim().await, 30).await;
        // A run of the images job is under way all the time.
        rig.store.page(APP, "Newer");
        rig.store.take_asked();
        rig.store.hold();
        let world = &rig.source.world;
        let (_, ()) = tokio::join!(rig.refresh(31), async {
            rig.store.until_asked().await;
            let body =
                json!({ SOURCE_SETTING: "catalog", "net.allowed_private_hosts": ["127.0.0.1"] });
            let session = world.session_for(Who::Admin).await.unwrap();
            let call = Call::new(Method::PATCH, SETTINGS).ip(80).cookie(&session);
            let (router, call) = (world.app.router(), call.json(body).build());
            let request = tokio::spawn(async move { router.oneshot(call).await });
            // The browser goes away as soon as the choice is stored.
            let stored = SqlSettingRepo::new(db.clone());
            while stored.list().await.unwrap().iter().all(|row| {
                row.key != SOURCE_SETTING || row.value_json.as_deref() != Some("\"catalog\"")
            }) {
                assert!(!request.is_finished(), "the request was refused");
                tokio::task::yield_now().await;
            }
            request.abort();
            let deadline = Instant::now() + Duration::from_secs(60);
            while rig.description().await != ENTRY {
                assert!(Instant::now() < deadline, "the game shows the old text");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let recorded = || {
                let events = world.app.audit.events();
                let keys = events.into_iter().filter_map(|event| Some(event.target?.1));
                keys.filter(|key| key == SOURCE_SETTING).count() == 1
            };
            while !recorded() || rig.source.notices().await.is_empty() {
                assert!(Instant::now() < deadline, "the change left no trace");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            rig.store.release();
        });
        assert_eq!(rig.description().await, ENTRY);
    })
    .await;
}

/// Let every write to `slug` fail, or work again.
async fn refuse_writes(source: &Source, refused: bool) {
    let sql = match (&source.db, refused) {
        (Db::Sqlite(_), true) => {
            "CREATE TRIGGER refuse BEFORE UPDATE ON games WHEN OLD.slug = 'more-1' \
             BEGIN SELECT RAISE(ABORT, 'refused'); END"
        }
        (Db::Sqlite(_), false) => "DROP TRIGGER refuse",
        (Db::Postgres(_), true) => {
            "ALTER TABLE games ADD CONSTRAINT refuse \
             CHECK (slug <> 'more-1' OR description <> 'Theirs') NOT VALID"
        }
        (Db::Postgres(_), false) => "ALTER TABLE games DROP CONSTRAINT refuse",
    };
    source.sql(sql).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_game_that_cannot_be_written_does_not_hold_the_others_back() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(&db).await;
        rig.refresh(0).await;
        add_linked(&db, &rig.valheim().await, 1).await;
        let details = Details::new(&db, None);
        let id = rig.row("more-1").await.id;
        let text = Texts {
            description: "Theirs".to_owned(),
            ..Texts::default()
        };
        let game = id.clone();
        db.tx(move |tx| Box::pin(async move { details.record_entry_in(tx, &game, &text).await }))
            .await
            .unwrap();
        rig.write_to("more-1", |game| game.description.clear())
            .await;
        refuse_writes(&rig.source, true).await;

        // The setting changed while the server was off: both games have another text to show.
        rig.source.set(SOURCE_SETTING, json!("catalog")).await;
        rig.store.page(5_000_001, "Of the store");
        let report = rig.refresh(0).await;
        assert_eq!(report.unsettled, 1, "{report}");
        assert!(report.to_string().contains("texts of 1 games"), "{report}");
        assert_eq!(rig.description().await, ENTRY, "{report}");
        assert_eq!(rig.row("more-1").await.description, "");

        refuse_writes(&rig.source, false).await;
        let report = rig.refresh(0).await;
        assert_eq!(report.unsettled, 0, "{report}");
        assert_eq!(rig.row("more-1").await.description, "Theirs");

        // A run that is canceled leaves the rest to the next one.
        rig.source.set(SOURCE_SETTING, json!("steam")).await;
        let settings = rig.source.world.app.state.settings.as_deref();
        let details = Details::new(&db, settings);
        assert_eq!(details.settle_all(|| true).await.unwrap().changed, 0);
        assert_eq!(rig.description().await, ENTRY);
    })
    .await;
}
