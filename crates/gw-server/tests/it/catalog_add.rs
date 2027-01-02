//! Games of the catalog that are added without somebody choosing each: with a sync, with "Add
//! all", at the first start and when the setting is turned on. What stays away, what happens when
//! games are removed or added at the same time, and that adding contacts nobody.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::authz::{Case, Relation, Who, World, authz_cases, case};
use crate::catalog_source::{MINECRAFT, Publish, Source, VALHEIM, built_in, document};
use crate::harness::with_each_backend;
use crate::profile_layers_api::{admin, send};
use crate::woven_support::rig;

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::{Method, StatusCode};
use gw_common::net::{Lookup, LookupFuture, NetClientBuilder, SharedAllowlist};
use gw_db::Db;
use gw_db::repo::catalog_dismissed::{DismissedRepo, DismissedRow, SqlDismissedRepo};
use gw_db::repo::games::{GameRepo, GameRow, MANAGED_CATALOG, SqlGameRepo};
use gw_db::repo::job_runs::{JobRunQuery, SqlJobRunRepo};
use gw_db::repo::profiles::{ProfileRepo, SqlProfileRepo};
use gw_server::catalog::add::{
    AUTO_ADD_SETTING, AddAllJob, Added, Adder, JOB_NAME as ADD_ALL, start_first_sync,
};
use gw_server::catalog::collection::Catalog;
use gw_server::catalog::export::{Importer, RawBundle};
use gw_server::catalog::games::every_game;
use gw_server::catalog::link::{Addition, Links};
use gw_server::catalog::manual::version_check::Fetcher;
use gw_server::catalog::profiles::ProfileRules;
use gw_server::catalog::repo_sync::{CatalogSync, JOB_NAME as SYNC};
use gw_server::catalog::steam::version_job::SteamVersionCheck;
use gw_server::error::ApiError;
use gw_server::jobs::registry::JobDeps;
use gw_server::jobs::{
    Job, JobContext, JobFuture, JobRegistry, JobReport, JobScheduler, Progress, RunView, Schedule,
    SchedulerOptions, SystemClock,
};
use jiff::tz::TimeZone;
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

const GAMES: &str = "/api/v1/games";
const LIST: &str = "/api/v1/catalog/builtins";
const ALL: &str = "/api/v1/catalog/builtins/add-all";
const SETTINGS: &str = "/api/v1/settings";
const DEADLINE: Duration = Duration::from_secs(60);

/// A server with a publish of Minecraft Java and Valheim that adds games by itself.
async fn source(db: &Db) -> Source {
    let source = Source::new(rig(db.clone()).await.0).await;
    source.set(AUTO_ADD_SETTING, json!(true)).await;
    source.publish("github", &Publish::new(1));
    source
}

async fn games(db: &Db) -> Vec<GameRow> {
    every_game(&SqlGameRepo::new(db.clone())).await.unwrap()
}

async fn slugs(db: &Db) -> Vec<String> {
    let mut slugs: Vec<String> = games(db).await.into_iter().map(|g| g.slug).collect();
    slugs.sort();
    slugs
}

async fn id_of(db: &Db, slug: &str) -> String {
    let all = games(db).await;
    all.into_iter().find(|g| g.slug == slug).unwrap().id
}

async fn dismissed(db: &Db) -> Vec<DismissedRow> {
    SqlDismissedRepo::new(db.clone()).all().await.unwrap()
}

/// Every game follows an entry of its own and has a default profile.
async fn whole(db: &Db) {
    let (repo, profiles) = (
        SqlGameRepo::new(db.clone()),
        SqlProfileRepo::new(db.clone()),
    );
    let mut entries = BTreeSet::new();
    for game in games(db).await {
        let manager = repo.manager(&game.id).await.unwrap();
        assert_eq!(manager.managed_by, MANAGED_CATALOG, "{}", game.slug);
        assert!(entries.insert(manager.catalog_entry_id), "{}", game.slug);
        let default = profiles.default_for_game(&game.id).await.unwrap();
        assert_eq!(default.map(|p| p.id), game.default_profile_id);
        assert!(game.default_profile_id.is_some(), "{}", game.slug);
    }
}

async fn remove(world: &World, slug: &str) {
    let path = format!("{GAMES}/{}", id_of(world.db(), slug).await);
    let (status, body) = admin(world)(Method::DELETE, &path, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
}

/// The entry `id` of the list of the catalog.
async fn entry(world: &World, id: &str) -> Value {
    let (status, list) = admin(world)(Method::GET, LIST, None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let list = list.as_array().unwrap();
    list.iter().find(|e| e["id"] == id).unwrap().clone()
}

/// Summaries of the audit entries of `action`, oldest first.
fn audited(source: &Source, action: &str) -> Vec<String> {
    let events = source.world.app.audit.events().into_iter();
    events
        .filter(|event| event.action == action)
        .map(|event| event.summary)
        .collect()
}

fn adder(source: &Source, cancel: &CancellationToken) -> Adder {
    let state = &source.world.app.state;
    Adder::new(
        &source.db,
        state.settings.as_deref(),
        &state.auth,
        SYNC,
        &Progress::detached(),
        cancel,
    )
    .unwrap()
}

async fn add(source: &Source, catalog: &Catalog) -> Added {
    let adder = adder(source, &CancellationToken::new());
    adder.run(catalog, None).await.unwrap()
}

fn links(db: &Db) -> Links {
    Links::new(db, ProfileRules::with_limit(1024 * 1024))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sync_adds_the_missing_games_once_and_says_so_once() {
    with_each_backend(|db, _| async move {
        let source = source(&db).await;
        let report = source.run().await;
        let added = report.added.clone().unwrap();
        assert_eq!(
            added.added,
            ["Minecraft Java Edition", "Valheim"],
            "{report}"
        );
        assert_eq!(slugs(&db).await, ["minecraft-java", "valheim"]);
        whole(&db).await;
        assert_eq!(source.notices().await, ["The catalog added 2 games"]);
        let told = audited(&source, "catalog.add_games");
        assert!(told[0].starts_with("added 2 games"), "{told:?}");

        let report = source.run().await;
        let again = report.added.clone().unwrap();
        assert_eq!((again.added.len(), again.present), (0, 2), "{report}");
        assert_eq!(source.notices().await.len(), 1);
        assert_eq!(audited(&source, "catalog.add_games").len(), 1);

        // An entry that leaves the catalog leaves its game here, and a new one comes.
        let mut next = Publish::new(2).entry(&{
            let mut entry = document(MINECRAFT);
            entry["id"] = json!("block-two");
            entry["game"]["slug"] = json!("block-two");
            entry["game"]["name"] = json!("Block Two");
            entry
        });
        next.files.remove("games/valheim/game.json");
        source.publish("github", &next);
        let report = source.run().await;
        assert_eq!(report.added.unwrap().added, ["Block Two"]);
        assert_eq!(slugs(&db).await, ["block-two", "minecraft-java", "valheim"]);
        assert_eq!(source.notices().await[0], "The catalog added a game");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_added_with_the_setting_or_the_catalog_off() {
    with_each_backend(|db, _| async move {
        let source = source(&db).await;
        source.set(AUTO_ADD_SETTING, json!(false)).await;
        let report = source.run().await;
        assert_eq!(report.added, None, "{report}");
        source.set(AUTO_ADD_SETTING, json!(true)).await;
        source.set("catalog.source", json!("off")).await;
        let report = source.run().await;
        assert_eq!(report.added, None, "{report}");
        assert_eq!(games(&db).await, []);
        assert_eq!(source.notices().await, [] as [String; 0]);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_network_the_built_in_games_are_added() {
    with_each_backend(|db, _| async move {
        let source = source(&db).await;
        source.forge.fail("github", 503);
        source.forge.fail("gitlab", 503);
        // Nothing was ever published as far as this server knows, or the run fails; either way
        // the games are there.
        let _ = source.sync().run().await;
        assert_eq!(slugs(&db).await, ["minecraft-java"]);
        whole(&db).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn games_made_here_stay_as_they_are_and_keep_an_entry_away() {
    with_each_backend(|db, _| async move {
        let source = source(&db).await;
        let create = async |body: Value| {
            let (status, body) = admin(&source.world)(Method::POST, GAMES, Some(body)).await;
            assert_eq!(status, StatusCode::CREATED, "{body}");
        };
        // The Steam server app names the same game, whatever its slug.
        create(
            json!({ "name": "My Vikings", "source_kind": "steam", "supports_linux": true,
            "steam_server_app_id": 896_660 }),
        )
        .await;
        let report = source.run().await;
        let added = report.added.clone().unwrap();
        assert_eq!((added.added.len(), added.present), (1, 1), "{report}");
        assert_eq!(slugs(&db).await, ["minecraft-java", "my-vikings"]);
        // The sync linked the empty game. Once somebody unlinked it, nothing of it changes.
        let path = format!("{GAMES}/{}/catalog-link", id_of(&db, "my-vikings").await);
        let (status, body) = admin(&source.world)(Method::DELETE, &path, None).await;
        assert!(status.is_success(), "{status} {body}");
        let before = games(&db).await;
        let report = source.run().await;
        assert_eq!(report.added.clone().unwrap().present, 2, "{report}");
        assert_eq!(games(&db).await, before);

        // Another game that only has the slug is no game for the entry, and it is named.
        remove(&source.world, "my-vikings").await;
        create(json!({ "name": "Valheim", "source_kind": "manual", "supports_linux": true })).await;
        source
            .db
            .tx({
                let repo = SqlDismissedRepo::new(db.clone());
                let keys = gw_db::repo::catalog_dismissed::EntryKeys {
                    steam_server_app_id: Some(896_660),
                    ..Default::default()
                };
                move |tx| Box::pin(async move { repo.clear_in(tx, &keys).await })
            })
            .await
            .unwrap();
        for _ in 0..2 {
            let report = source.run().await;
            let added = report.added.clone().unwrap();
            assert_eq!((added.added.len(), added.clashes.len()), (0, 1), "{report}");
            assert!(
                report.to_string().contains("has the slug valheim"),
                "{report}"
            );
        }
        assert_eq!(slugs(&db).await, ["minecraft-java", "valheim"]);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_game_stays_away_until_somebody_adds_it() {
    with_each_backend(|db, _| async move {
        let source = source(&db).await;
        let world = &source.world;
        source.run().await;
        remove(world, "valheim").await;
        let rows = dismissed(&db).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].entry_id.as_deref(), Some("valheim"));
        assert_eq!(rows[0].steam_server_app_id, Some(896_660));
        assert_eq!(rows[0].dismissed_by.as_deref(), Some(&*world.admin.0.id));
        let report = source.run().await;
        assert_eq!(report.added.clone().unwrap().removed, 1, "{report}");
        let listed = entry(world, "valheim").await;
        assert_eq!(
            (&listed["added"], &listed["removed"]),
            (&json!(false), &json!(true))
        );

        // Later versions of the entry have another slug, or another app.
        for (sequence, field, value) in [(2, "slug", json!("valheim-two")), (3, "app", json!(77))] {
            source.publish(
                "github",
                &Publish::new(sequence).edit("valheim", |e| match field {
                    "slug" => e["game"]["slug"] = value,
                    _ => e["steam_server_app_id"] = value,
                }),
            );
            let _ = source.sync().run().await;
            assert_eq!(slugs(&db).await, ["minecraft-java"], "{field}");
        }
        source.publish("github", &Publish::new(4));
        source.run().await;

        // Adding it from the catalog and making it by hand both say that it is wanted.
        let (status, body) = admin(world)(Method::POST, &format!("{LIST}/valheim"), None).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(dismissed(&db).await, []);
        remove(world, "valheim").await;
        assert_eq!(dismissed(&db).await.len(), 1);
        let (status, body) = admin(world)(
            Method::POST,
            GAMES,
            Some(
                json!({ "name": "Mine", "source_kind": "steam", "supports_linux": true,
                "steam_server_app_id": 896_660 }),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(dismissed(&db).await, []);
        assert_eq!(entry(world, "valheim").await["removed"], false);

        // A game whose row is refused was not removed.
        let (status, _) = admin(world)(Method::DELETE, &format!("{GAMES}/none"), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(dismissed(&db).await, []);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_import_by_hand_brings_a_game_back_and_the_upstream_does_not() {
    with_each_backend(|db, _| async move {
        let source = source(&db).await;
        source.run().await;
        remove(&source.world, "valheim").await;
        let bundle = || {
            let bundle = json!({ "format": "gameweaver-catalog", "schema_version": 1,
                "generated_at": "2020-01-01T00:00:00.000Z", "source_instance": "test", "games": [
                { "slug": "their-valheim", "name": "Theirs", "source_kind": "steam",
                  "steam_app_id": 892_970, "steam_server_app_id": 896_660,
                  "metadata": { "supports_linux": true },
                  "default_profile": { "schema_version": 1 } },
                { "slug": "other", "name": "Other", "source_kind": "manual",
                  "metadata": { "supports_linux": true },
                  "default_profile": { "schema_version": 1 } }
            ] });
            RawBundle::parse(bundle.to_string().as_bytes(), 1 << 20).unwrap()
        };
        let importer = || Importer::from_settings(db.clone(), None, false);
        let report = importer().upstream().import(bundle(), false).await.unwrap();
        assert_eq!(report.dismissed, ["Theirs"], "{report:?}");
        assert_eq!(report.new.len(), 1);
        assert!(report.rejected.is_empty(), "{report:?}");
        assert_eq!(slugs(&db).await, ["minecraft-java", "other"]);

        // Looking does not count as wanting it.
        importer().import(bundle(), true).await.unwrap();
        assert_eq!(dismissed(&db).await.len(), 1);
        importer().import(bundle(), false).await.unwrap();
        assert!(slugs(&db).await.contains(&"their-valheim".to_owned()));
        assert_eq!(dismissed(&db).await, []);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_game_that_cannot_be_added_leaves_nothing_and_holds_nobody_back() {
    with_each_backend(|db, _| async move {
        let source = source(&db).await;
        // Too small for the default profile of one of the two.
        let mut small = document(MINECRAFT);
        small["id"] = json!("small");
        small["game"]["slug"] = json!("small");
        small["game"]["name"] = json!("Small");
        small["definition"] = json!({ "schema_version": 1 });
        small.as_object_mut().unwrap().remove("version_check");
        source.publish("github", &Publish::new(2).entry(&small));
        source.set("profiles.max_file_bytes", json!(1024)).await;
        let reason = source.fails().await;
        assert!(reason.contains("failed: 2"), "{reason}");
        assert_eq!(slugs(&db).await, ["small"], "{reason}");
        whole(&db).await;

        source.set("profiles.max_file_bytes", json!(1 << 20)).await;
        let added = source.run().await.added.unwrap();
        assert_eq!((added.added.len(), added.present), (2, 1));
        whole(&db).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_canceled_run_leaves_whole_games_and_the_next_one_carries_on() {
    with_each_backend(|db, _| async move {
        let source = source(&db).await;
        let catalog = Catalog::built_in().unwrap();
        let total = catalog.list().len();
        let cancel = CancellationToken::new();
        let run = adder(&source, &cancel);
        let stop = async {
            while games(&db).await.len() < 3 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            cancel.cancel();
        };
        let (added, ()) = tokio::join!(run.run(&catalog, None), stop);
        let first = added.unwrap();
        assert!(first.stopped || first.added.len() == total, "{first}");
        assert_eq!(games(&db).await.len(), first.added.len());
        whole(&db).await;
        let second = add(&source, &catalog).await;
        assert!(!second.stopped);
        assert_eq!(first.added.len() + second.added.len(), total);
        assert_eq!(games(&db).await.len(), total);

        cancel.cancel();
        let none = adder(&source, &cancel).run(&catalog, None).await.unwrap();
        assert!(none.stopped && none.added.is_empty());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn two_runs_at_once_and_games_removed_meanwhile_lead_to_no_second_and_no_lost_choice() {
    with_each_backend(|db, _| async move {
        let source = source(&db).await;
        let catalog = Catalog::built_in().unwrap();
        let total = catalog.list().len();
        // Somebody removes games as soon as they appear.
        let gone: Mutex<BTreeSet<String>> = Mutex::default();
        let removing = async {
            while gone.lock().unwrap().len() < 5 {
                let Some(game) = games(&db).await.into_iter().next_back() else {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                    continue;
                };
                let path = format!("{GAMES}/{}", game.id);
                let (status, body) = admin(&source.world)(Method::DELETE, &path, None).await;
                assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
                assert!(gone.lock().unwrap().insert(game.slug), "a game came back");
            }
        };
        let (one, two, ()) = tokio::join!(add(&source, &catalog), add(&source, &catalog), removing);
        assert!(
            one.failed.is_empty() && two.failed.is_empty(),
            "{one} / {two}"
        );
        assert!(
            one.clashes.is_empty() && two.clashes.is_empty(),
            "{one} / {two}"
        );
        assert_eq!(one.added.len() + two.added.len(), total, "{one} / {two}");
        let gone = gone.into_inner().unwrap();
        let here: BTreeSet<String> = slugs(&db).await.into_iter().collect();
        assert_eq!(here.len(), total - gone.len());
        assert!(here.is_disjoint(&gone));
        whole(&db).await;
        let last = add(&source, &catalog).await;
        assert_eq!((last.added.len(), last.removed), (0, gone.len()), "{last}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_changed_since_a_run_looked_counts_when_it_adds() {
    with_each_backend(|db, _| async move {
        let source = source(&db).await;
        let catalog = built_in(1, &[document(VALHEIM)]);
        let target = catalog.get("valheim").unwrap().link_target();
        let links = links(&db);
        let Addition::Added(game) = links.add_missing(&target, None).await.unwrap() else {
            panic!("not added");
        };
        let again = links.add_missing(&target, None).await.unwrap();
        assert!(matches!(again, Addition::Here(g) if g.id == game.id && g.follows));
        let error = links.add(&target, None).await.unwrap_err();
        assert!(matches!(error, ApiError::Conflict(_)), "{error}");

        remove(&source.world, "valheim").await;
        let removed = dismissed(&db).await.remove(0);
        // Whoever asks for the removed games does not mean one that was removed after that.
        let earlier = "2020-01-01T00:00:00.000Z";
        for before in [None, Some(earlier)] {
            let found = links.add_missing(&target, before).await.unwrap();
            assert!(matches!(found, Addition::Removed(_)), "{before:?}");
        }
        assert_eq!(dismissed(&db).await, std::slice::from_ref(&removed));
        let found = links
            .add_missing(&target, Some(&removed.dismissed_at))
            .await;
        assert!(matches!(found.unwrap(), Addition::Added(_)));
        assert_eq!(dismissed(&db).await, []);
    })
    .await;
}

/// Counts the names that are looked up and knows none of them.
#[derive(Debug, Default)]
struct Counting(AtomicUsize);

impl Lookup for Counting {
    fn lookup(&self, _host: &str) -> LookupFuture {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err(std::io::Error::other("no network")) })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_whole_catalog_causes_no_check_and_no_download_until_a_game_has_a_server() {
    use crate::game_files_api::{give_server, job, run};
    with_each_backend(|db, _| async move {
        let mut source = source(&db).await;
        let state = gw_server::servers::start(source.world.app.state.clone()).unwrap();
        source.world.app.state = state;
        let catalog = Catalog::built_in().unwrap();
        let added = add(&source, &catalog).await;
        assert_eq!(added.added.len(), catalog.list().len(), "{added}");
        assert!(
            added.clashes.is_empty() && added.failed.is_empty(),
            "{added}"
        );
        whole(&db).await;

        let world = &source.world;
        let settings = world.app.state.settings.clone().unwrap();
        let asked = Arc::new(Counting::default());
        let allow = SharedAllowlist::default();
        let builder = NetClientBuilder::new(allow.clone()).lookup(asked.clone() as Arc<dyn Lookup>);
        let manual = job(world, settings).with_fetcher(Fetcher::with_builder(builder, allow));
        let count = async |sql: &'static str| -> i64 {
            match &db {
                Db::Sqlite(p) => sqlx::query_scalar(sql).fetch_one(&p.reader).await.unwrap(),
                Db::Postgres(p) => sqlx::query_scalar(sql).fetch_one(&p.pool).await.unwrap(),
            }
        };
        let checks = count("SELECT COUNT(*) FROM game_version_checks").await;
        assert!(checks > 10, "{checks} games have a check that could run");
        run(&manual).await;
        let ctx = context(Value::Null);
        let steam = SteamVersionCheck::new(&deps(&source))
            .run(&ctx)
            .await
            .unwrap();
        assert_eq!(steam.message, "no game has servers");
        assert_eq!(asked.0.load(Ordering::SeqCst), 0);
        for sql in [
            "SELECT COUNT(*) FROM game_files",
            "SELECT COUNT(*) FROM game_versions",
            "SELECT COUNT(*) FROM install_waits",
            // A license is accepted for a server, so without one there is nothing accepted.
            "SELECT COUNT(*) FROM game_servers",
        ] {
            assert_eq!(count(sql).await, 0, "{sql}");
        }

        // The same job asks for a game that has one.
        give_server(world, &id_of(&db, "minecraft-java").await).await;
        run(&manual).await;
        assert!(asked.0.load(Ordering::SeqCst) > 0);
    })
    .await;
}

fn deps(source: &Source) -> JobDeps {
    let state = &source.world.app.state;
    JobDeps::new(source.db.clone(), state.config.clone(), state.auth.clone())
        .unwrap()
        .with_settings(state.settings.clone())
        .with_events(Some(state.events.clone()))
        .with_catalog(Some(state.catalog.clone()))
}

fn context(input: Value) -> JobContext {
    JobContext {
        run_id: "test".into(),
        cancel: CancellationToken::new(),
        progress: Progress::detached(),
        input,
        clock: Arc::new(SystemClock),
    }
}

/// The sync as a job that starts once `gate` lets it.
struct GatedSync {
    sync: CatalogSync,
    gate: Arc<Semaphore>,
}

impl Job for GatedSync {
    fn name(&self) -> &'static str {
        SYNC
    }
    fn description(&self) -> &'static str {
        "test"
    }
    fn schedule(&self) -> Schedule {
        Schedule::Interval(Duration::from_hours(1000))
    }
    fn run<'a>(&'a self, ctx: &'a JobContext) -> JobFuture<'a> {
        Box::pin(async move {
            self.gate.acquire().await.unwrap().forget();
            let report = self.sync.for_run(&ctx.progress, &ctx.cancel).run().await?;
            Ok(JobReport::new(report.to_string()))
        })
    }
}

/// Runs the jobs of a server: the sync, as often as the semaphore lets it, and "Add all".
fn scheduled(source: &mut Source) -> (Arc<JobScheduler>, Arc<Semaphore>) {
    let gate = Arc::new(Semaphore::new(0));
    let mut registry = JobRegistry::new();
    registry.add(GatedSync {
        sync: source.sync(),
        gate: gate.clone(),
    });
    registry.add(AddAllJob::new(&deps(source)));
    let jobs = Arc::new(JobScheduler::new(
        registry.into_jobs().unwrap(),
        Arc::new(SqlJobRunRepo::new(source.db.clone())),
        Arc::new(SystemClock),
        TimeZone::UTC,
        CancellationToken::new(),
        SchedulerOptions::default(),
    ));
    let state = source.world.app.state.clone();
    source.world.app.state = state.with_jobs(Arc::clone(&jobs));
    (jobs, gate)
}

async fn finished(jobs: &JobScheduler, run: &str) -> RunView {
    let wait = async {
        loop {
            let view = jobs.run(run).await.unwrap();
            if view.finished_at.is_some() {
                return view;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(DEADLINE, wait).await.unwrap()
}

/// The runs of `job`, newest first.
async fn runs(jobs: &JobScheduler, job: &str) -> Vec<RunView> {
    let query = JobRunQuery {
        job: job.to_owned(),
        limit: 50,
        ..JobRunQuery::default()
    };
    jobs.runs(&query).await.unwrap().0
}

async fn ask(world: &World, include_removed: bool) -> (StatusCode, Value) {
    let body = json!({ "include_removed": include_removed });
    admin(world)(Method::POST, ALL, Some(body)).await
}

#[tokio::test(flavor = "multi_thread")]
async fn add_all_works_with_the_setting_off_and_asks_about_removed_games() {
    with_each_backend(|db, _| async move {
        let mut source = source(&db).await;
        source.set(AUTO_ADD_SETTING, json!(false)).await;
        source.set("catalog.source", json!("off")).await;
        let catalog = built_in(1, &[document(MINECRAFT), document(VALHEIM)]);
        source.restart(catalog);
        let (jobs, _) = scheduled(&mut source);
        let world = &source.world;
        let (status, started) = ask(world, false).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{started}");
        let run = finished(&jobs, started["run_id"].as_str().unwrap()).await;
        assert_eq!(run.outcome.as_str(), "success", "{}", run.message);
        assert_eq!(slugs(&db).await, ["minecraft-java", "valheim"]);
        whole(&db).await;
        assert!(source.notices().await.is_empty(), "somebody waits for it");

        remove(world, "valheim").await;
        for (include, here) in [(false, 1), (true, 2)] {
            let (_, started) = ask(world, include).await;
            let run = finished(&jobs, started["run_id"].as_str().unwrap()).await;
            assert_eq!(run.outcome.as_str(), "success", "{}", run.message);
            assert_eq!(games(&db).await.len(), here, "{}", run.message);
        }
        assert_eq!(dismissed(&db).await, []);
        let asked = audited(&source, "game.add_all");
        assert!(asked[2].contains("with the removed ones"), "{asked:?}");

        // Started like any other job it has no choice, and keeps to the careful one.
        remove(world, "valheim").await;
        let run = jobs.trigger(ADD_ALL).await.unwrap();
        finished(&jobs, &run).await;
        assert_eq!(slugs(&db).await, ["minecraft-java"]);
        let view = jobs.get(ADD_ALL).await.unwrap();
        assert_eq!((&*view.schedule, view.next_run), ("on demand", None));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn add_all_waits_for_a_sync_and_then_uses_what_it_got() {
    with_each_backend(|db, _| async move {
        let mut source = source(&db).await;
        source.set(AUTO_ADD_SETTING, json!(false)).await;
        let (jobs, gate) = scheduled(&mut source);
        let world = &source.world;
        let sync = jobs.trigger(SYNC).await.unwrap();
        let (status, started) = ask(world, false).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{started}");
        let (status, body) = ask(world, true).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        let run = started["run_id"].as_str().unwrap();
        let waiting = async {
            while jobs.run(run).await.unwrap().stage != "waiting for the catalog sync" {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(DEADLINE, waiting).await.unwrap();
        assert_eq!(games(&db).await, []);
        gate.add_permits(1);
        assert_eq!(finished(&jobs, &sync).await.outcome, "success");
        let done = finished(&jobs, run).await;
        assert_eq!(done.outcome, "success", "{}", done.message);
        // Valheim is in the publish only, not in what is compiled in.
        assert_eq!(slugs(&db).await, ["minecraft-java", "valheim"]);

        // A run that waits can be stopped.
        let sync = jobs.trigger(SYNC).await.unwrap();
        let (_, started) = ask(world, false).await;
        let run = started["run_id"].as_str().unwrap();
        jobs.cancel(run).await.unwrap();
        assert_ne!(finished(&jobs, run).await.outcome, "success");
        gate.add_permits(1);
        finished(&jobs, &sync).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn turning_the_setting_on_starts_a_sync_also_while_one_runs() {
    with_each_backend(|db, _| async move {
        let mut source = source(&db).await;
        source.set(AUTO_ADD_SETTING, json!(false)).await;
        let (jobs, gate) = scheduled(&mut source);
        let world = &source.world;
        let running = jobs.trigger(SYNC).await.unwrap();

        let change = |on: bool| Some(json!({ "catalog.auto_add": on }));
        let (status, _) = send(world, Who::Operator, Method::PATCH, SETTINGS, change(true)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        // Writing what is there already starts nothing.
        for on in [false, true] {
            let (status, body) = admin(world)(Method::PATCH, SETTINGS, change(on)).await;
            assert_eq!(status, StatusCode::OK, "{body}");
        }
        gate.add_permits(5);
        finished(&jobs, &running).await;
        let wait = async {
            while games(&db).await.len() < 2 || runs(&jobs, SYNC).await[0].finished_at.is_none() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        tokio::time::timeout(DEADLINE, wait).await.unwrap();
        let (status, body) = admin(world)(Method::PATCH, SETTINGS, change(false)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(runs(&jobs, SYNC).await.len() <= 2);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_installation_syncs_at_its_first_start_only() {
    with_each_backend(|db, _| async move {
        let mut source = source(&db).await;
        let (jobs, gate) = scheduled(&mut source);
        gate.add_permits(5);
        let settings = source.world.app.state.settings.clone().unwrap();
        let start = async || {
            start_first_sync(&db, &settings, &jobs).await;
            // Whatever it asked for is recorded before a run of another job ends.
            let run = jobs.trigger(ADD_ALL).await.unwrap();
            finished(&jobs, &run).await;
            runs(&jobs, SYNC).await.len()
        };
        for (key, off, on) in [
            (AUTO_ADD_SETTING, json!(false), json!(true)),
            ("catalog.source", json!("off"), json!("github")),
            ("catalog.source", json!("custom"), json!("github")),
        ] {
            source.set(key, off).await;
            assert_eq!(start().await, 0, "{key}");
            source.set(key, on).await;
        }
        start_first_sync(&db, &settings, &jobs).await;
        let wait = async {
            while (runs(&jobs, SYNC).await.first()).is_none_or(|run| run.finished_at.is_none()) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(DEADLINE, wait).await.unwrap();
        assert_eq!(start().await, 1, "the next start waits for the daily time");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn add_all_is_for_those_who_manage_games() {
    with_each_backend(|db, _| async move {
        let mut source = source(&db).await;
        let (jobs, _) = scheduled(&mut source);
        let row = |who: Who, status: StatusCode| -> Case {
            case(Method::POST, ALL, who, Relation::Own, status).with_body(|_| json!({}))
        };
        let cases = [
            row(Who::Operator, StatusCode::FORBIDDEN),
            row(Who::Owner, StatusCode::FORBIDDEN),
            row(Who::Unrelated, StatusCode::FORBIDDEN),
            row(Who::ServiceAccount, StatusCode::FORBIDDEN),
            row(Who::Anonymous, StatusCode::UNAUTHORIZED),
            row(Who::Disabled, StatusCode::UNAUTHORIZED),
            case(
                Method::POST,
                ALL,
                Who::Admin,
                Relation::Own,
                StatusCode::BAD_REQUEST,
            )
            .with_body(|_| json!({ "include_removed": "yes" })),
            case(
                Method::POST,
                ALL,
                Who::Admin,
                Relation::Own,
                StatusCode::BAD_REQUEST,
            )
            .with_body(|_| json!({ "accept_licenses": true })),
        ];
        authz_cases(&source.world, &cases).await;
        assert!(runs(&jobs, ADD_ALL).await.is_empty());
        authz_cases(&source.world, &[row(Who::Admin, StatusCode::ACCEPTED)]).await;
        let run = runs(&jobs, ADD_ALL).await.remove(0);
        finished(&jobs, &run.id).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_steam_sync_and_the_catalog_add_a_game_once_and_both_leave_a_removed_one() {
    use crate::steam_catalog::{Mock, catalog_with, client};
    with_each_backend(|db, _| async move {
        let source = source(&db).await;
        let mock = Mock::default();
        let catalog = built_in(1, &[document(MINECRAFT), document(VALHEIM)]);
        let steam = catalog_with(&db, client(&mock).await);
        let stop = CancellationToken::new();
        let (synced, added) = tokio::join!(steam.sync(&stop), add(&source, &catalog));
        let (synced, added) = (synced.unwrap(), added);
        assert!(
            added.failed.is_empty() && added.clashes.is_empty(),
            "{added}"
        );
        assert_eq!(synced.errors, 0, "{synced}");
        let of_valheim = async || {
            let all = games(&db).await.into_iter();
            all.filter(|g| g.steam_server_app_id == Some(896_660))
                .count()
        };
        assert_eq!(of_valheim().await, 1, "{synced} / {added}");

        let slug = games(&db).await.into_iter();
        let mut slug = slug.filter(|g| g.steam_server_app_id == Some(896_660));
        remove(&source.world, &slug.next().unwrap().slug).await;
        let asked = mock.hits("info:896660");
        let synced = steam.sync(&stop).await.unwrap();
        assert_eq!((synced.imported, synced.removed), (0, 1), "{synced}");
        assert_eq!(
            mock.hits("info:896660"),
            asked,
            "Steam is not asked about it"
        );
        assert_eq!(add(&source, &catalog).await.removed, 1);
        assert_eq!(of_valheim().await, 0);
    })
    .await;
}

/// Whatever the slug of an unlinked game is by then, it stands for the entry it followed.
#[tokio::test(flavor = "multi_thread")]
async fn an_unlinked_game_with_another_slug_gets_no_second_copy() {
    with_each_backend(|db, _| async move {
        let source = source(&db).await;
        let world = &source.world;
        source.run().await;
        let call = admin(world);
        // Minecraft has no Steam app: only the former entry tells.
        let id = id_of(&db, "minecraft-java").await;
        let (game, link) = (
            format!("{GAMES}/{id}"),
            format!("{GAMES}/{id}/catalog-link"),
        );
        let unlink = async || {
            let (status, body) = call(Method::DELETE, &link, None).await;
            assert!(status.is_success(), "{status} {body}");
        };
        unlink().await;
        let renamed = json!({ "name": "Blocks", "slug": "blocks" });
        let (status, body) = call(Method::PATCH, &game, Some(renamed)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let here = ["blocks", "valheim"];
        assert_eq!(slugs(&db).await, here);

        let stays = async || {
            let report = source.run().await;
            let added = report.added.clone().unwrap();
            assert_eq!((added.added.len(), added.present), (0, 2), "{report}");
            assert!(added.clashes.is_empty(), "{report}");
            // So it does when a run looked before somebody unlinked it.
            let catalog = source.catalog().await;
            let target = catalog.get("minecraft-java").unwrap().link_target();
            let found = links(&db).add_missing(&target, None).await.unwrap();
            assert!(matches!(found, Addition::Here(g) if g.id == id && !g.follows));
            let listed = entry(world, "minecraft-java").await;
            assert_eq!(listed["game_id"], id, "{listed}");
            assert_eq!(listed["linked"], false, "{listed}");
            assert_eq!(slugs(&db).await, here);
        };
        stays().await;
        // Nobody has to look for the entry to link the game again.
        let (status, preview) = call(Method::GET, &format!("{link}/preview"), None).await;
        assert_eq!(status, StatusCode::OK, "{preview}");
        assert_eq!(preview["entry_id"], "minecraft-java");
        let body = json!({ "entry_id": "minecraft-java",
            "default_version": preview["default_version"] });
        let (status, body) = call(Method::POST, &link, Some(body)).await;
        assert!(status.is_success(), "{status} {body}");
        assert_eq!(entry(world, "minecraft-java").await["linked"], true);
        unlink().await;
        let (status, body) = call(Method::PATCH, &game, Some(json!({ "slug": "blocks" }))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        stays().await;

        // Deleting it keeps the entry away, and adding the entry by hand brings it back.
        remove(world, "blocks").await;
        let rows = dismissed(&db).await;
        assert_eq!(rows[0].entry_id.as_deref(), Some("minecraft-java"));
        let report = source.run().await;
        assert_eq!(report.added.clone().unwrap().removed, 1, "{report}");
        assert_eq!(slugs(&db).await, ["valheim"]);
        let (status, body) = call(Method::POST, &format!("{LIST}/minecraft-java"), None).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(slugs(&db).await, ["minecraft-java", "valheim"]);
    })
    .await;
}
