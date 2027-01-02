//! The server's own copies of game art against an in-process stub of Steam and the image
//! hosts: defaults, admin images, the rules for what is fetched and stored, and serving.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness, woven_support};

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Cursor;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use auth_support::{Call, NoNames, TestApp};
use authz::{Relation, Who, World, authz_cases, case};
use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Method, Request, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use gw_common::net::{Lookup, LookupFuture, NetClientBuilder, SharedAllowlist};
use gw_db::repo::game_images::{GameImageRepo, GameImageRow, SqlGameImageRepo};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::{Db, DbConfig};
use gw_server::catalog::export::{Exporter, Importer, RawBundle};
use gw_server::catalog::games::{GameUsage, GameUsages, UsageFuture};
use gw_server::catalog::images::GameImages;
use gw_server::catalog::images::fetch::{ImageError, ImageFetcher};
use gw_server::catalog::images::refresh::{RefreshReport, RefreshRun};
use gw_server::catalog::steam::client::{SteamClient, SteamEndpoints};
use gw_server::settings::Settings;
use gw_server::updates::db_snapshot::{self, PgAccess};
use harness::with_each_backend;
use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;
use woven_support::rig;

const GAMES: &str = "/api/v1/games";
const STEAM_HOST: &str = "shared.akamai.steamstatic.com";
const ART: &str = "https://art.example.test";
/// Sizes of the pictures Steam has in these tests; small, because decoding is slow in a test build.
const COVER: (u32, u32) = (60, 90);
const HEADER: (u32, u32) = (92, 43);
/// What the client waits after an answer that says it asks too often: longer than any test.
const PAUSE: Duration = Duration::from_mins(30);
const RED: [u8; 3] = [200, 0, 0];
const GREEN: [u8; 3] = [0, 200, 0];
const BLUE: [u8; 3] = [0, 0, 200];

/// What the stub answers for one address.
#[derive(Clone)]
enum Answer {
    Bytes(Vec<u8>),
    Redirect(String),
    Hang,
    Status(u16),
}

#[derive(Default)]
struct Stub {
    /// Store assets by app id.
    assets: Mutex<HashMap<i64, Value>>,
    /// Parent game of server apps.
    parents: Mutex<HashMap<i64, i64>>,
    /// Answers by `host/path`, without the query.
    files: Mutex<HashMap<String, Answer>>,
    /// Every request as `host/path`; lookups as `store` and `info/<id>`.
    seen: Mutex<Vec<String>>,
    /// Every address answers that it cannot.
    down: AtomicBool,
    /// Every question to Steam is one too many.
    busy: AtomicBool,
}

impl Stub {
    fn file(&self, address: &str, answer: Answer) {
        let key = address.trim_start_matches("https://").to_owned();
        self.files.lock().unwrap().insert(key, answer);
    }

    /// Give `app` store images: file name and picture per asset field.
    fn app(&self, app: i64, assets: &[(&str, &str, Vec<u8>)]) {
        let mut fields =
            json!({ "asset_url_format": format!("steam/apps/{app}/${{FILENAME}}?t=7") });
        for (field, name, bytes) in assets {
            fields[*field] = json!(name);
            self.file(
                &format!("{STEAM_HOST}/store_item_assets/steam/apps/{app}/{name}"),
                Answer::Bytes(bytes.clone()),
            );
        }
        self.assets.lock().unwrap().insert(app, fields);
    }

    /// The requests since the last call.
    fn take_seen(&self) -> Vec<String> {
        std::mem::take(&mut self.seen.lock().unwrap())
    }
}

async fn answer(State(stub): State<Arc<Stub>>, headers: HeaderMap, uri: Uri) -> Response {
    if stub.down.load(Ordering::SeqCst) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let host = headers[header::HOST].to_str().unwrap();
    let host = host.split(':').next().unwrap();
    let path = uri.path();
    let steam = path.starts_with("/IStoreBrowseService/") || path.starts_with("/v1/info/");
    if steam && stub.busy.load(Ordering::SeqCst) {
        stub.seen.lock().unwrap().push("busy".to_owned());
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    if path.starts_with("/IStoreBrowseService/") {
        stub.seen.lock().unwrap().push("store".to_owned());
        let query: HashMap<String, String> = url_pairs(uri.query().unwrap_or_default())
            .into_iter()
            .collect();
        let input: Value = serde_json::from_str(&query["input_json"]).unwrap();
        assert_eq!(input["data_request"]["include_assets"], true);
        let known = stub.assets.lock().unwrap();
        let items: Vec<Value> = input["ids"]
            .as_array()
            .unwrap()
            .iter()
            .map(|id| {
                let id = id["appid"].as_i64().unwrap();
                match known.get(&id) {
                    Some(assets) => json!({ "id": id, "success": 1, "assets": assets }),
                    None => json!({ "id": id, "success": 15 }),
                }
            })
            .collect();
        return axum::Json(json!({ "response": { "store_items": items } })).into_response();
    }
    if let Some(id) = path.strip_prefix("/v1/info/") {
        stub.seen.lock().unwrap().push(format!("info/{id}"));
        let parent = stub
            .parents
            .lock()
            .unwrap()
            .get(&id.parse().unwrap())
            .copied();
        let common = json!({ "name": "Server", "type": "Tool",
            "parent": parent.map_or_default(|p| p.to_string()) });
        return axum::Json(json!({ "status": "success", "data": { id: { "common": common } } }))
            .into_response();
    }
    let key = format!("{host}{path}");
    stub.seen.lock().unwrap().push(key.clone());
    let found = stub.files.lock().unwrap().get(&key).cloned();
    match found {
        // A wrong content type must not matter: only the bytes decide.
        Some(Answer::Bytes(bytes)) => {
            ([(header::CONTENT_TYPE, "text/html")], bytes).into_response()
        }
        Some(Answer::Redirect(to)) => (StatusCode::FOUND, [(header::LOCATION, to)]).into_response(),
        Some(Answer::Hang) => std::future::pending().await,
        Some(Answer::Status(code)) => StatusCode::from_u16(code).unwrap().into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn url_pairs(query: &str) -> Vec<(String, String)> {
    gw_common::net::Url::parse(&format!("http://x/?{query}"))
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect()
}

/// Resolves every name to one address.
struct Fixed(IpAddr);

impl Lookup for Fixed {
    fn lookup(&self, _host: &str) -> LookupFuture {
        let ip = self.0;
        Box::pin(async move { Ok(vec![ip]) })
    }
}

fn fixed(ip: [u8; 4]) -> Arc<dyn Lookup> {
    Arc::new(Fixed(ip.into()))
}

/// Source, size and main color of a shown image.
type Look = (String, (u32, u32), usize);

fn encoded((width, height): (u32, u32), color: [u8; 3], format: ImageFormat) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    DynamicImage::ImageRgb8(RgbImage::from_pixel(width, height, Rgb(color)))
        .write_to(&mut out, format)
        .unwrap();
    out.into_inner()
}

fn jpeg(size: (u32, u32), color: [u8; 3]) -> Vec<u8> {
    encoded(size, color, ImageFormat::Jpeg)
}

/// Size and main color (0 red, 1 green, 2 blue) of a stored image.
fn looks(bytes: &[u8]) -> ((u32, u32), usize) {
    assert!(bytes.starts_with(&[0xFF, 0xD8, 0xFF]), "not a JPEG");
    let picture = image::load_from_memory(bytes).unwrap().to_rgb8();
    let pixel = picture
        .get_pixel(picture.width() / 2, picture.height() / 2)
        .0;
    let main = (0..3).max_by_key(|i| pixel[*i]).unwrap();
    (picture.dimensions(), main)
}

/// The stub serving on a local port, and an image store that sends everything to it.
async fn stubbed(dir: &std::path::Path) -> (Arc<Stub>, GameImages) {
    let stub = Arc::new(Stub::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = Router::new().fallback(answer).with_state(Arc::clone(&stub));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let base = format!("http://127.0.0.1:{port}");
    let steam = SteamClient::for_loopback(
        SteamEndpoints {
            api: base.clone(),
            app_info: base.clone(),
            store: base,
        },
        Duration::from_secs(10),
    )
    .unwrap()
    .with_interval(Duration::ZERO)
    .with_backoff(|_| PAUSE);
    let fetcher = ImageFetcher::for_tests(&fixed([127, 0, 0, 1]), Some(port));
    (
        stub,
        GameImages::new(dir).with_network(fetcher, Arc::new(steam)),
    )
}

/// A world whose images come from the stub, with [`ART`] as an allowed image host.
async fn rigged(db: Db) -> (World, Arc<Settings>, Arc<Stub>) {
    let (mut world, settings) = rig(db).await;
    let (stub, images) = stubbed(world.app.dir.path()).await;
    world.app.state.game_images = Arc::new(images);
    set(
        &settings,
        "ui.allowed_image_hosts",
        json!(["art.example.test", "cdn.example.test"]),
    )
    .await;
    (world, settings, stub)
}

async fn set(settings: &Settings, key: &str, value: Value) {
    let change = BTreeMap::from([(key.to_owned(), value)]);
    let prepared = settings.prepare(&change).map_err(|_| ()).unwrap();
    settings.apply(prepared, None).await.unwrap();
}

async fn refresh_at(app: &TestApp, settings: Option<&Settings>, now: Timestamp) -> RefreshReport {
    let cancel = CancellationToken::new();
    app.state
        .game_images
        .refresh(&RefreshRun {
            db: &app.db,
            settings,
            cancel: &cancel,
            progress: &gw_server::jobs::Progress::detached(),
            now,
            deadline: Instant::now() + Duration::from_mins(1),
        })
        .await
        .unwrap()
}

async fn refresh(world: &World, settings: &Settings) -> RefreshReport {
    refresh_at(&world.app, Some(settings), Timestamp::now()).await
}

fn in_days(days: i64) -> Timestamp {
    Timestamp::now() + SignedDuration::from_hours(24 * days)
}

async fn send(world: &World, who: Who, method: Method, path: &str, body: Option<Value>) -> Value {
    let mut call = Call::new(method, path).ip(80);
    if let Some(cookie) = world.session_for(who).await {
        call = call.cookie(&cookie);
    }
    if let Some(body) = body {
        call = call.json(body);
    }
    let reply = world.app.send(call.build()).await;
    assert!(
        reply.status.is_success(),
        "{path}: {} {}",
        reply.status,
        reply.body
    );
    reply.body
}

async fn create(world: &World, body: Value) -> String {
    let game = send(world, Who::Admin, Method::POST, GAMES, Some(body)).await;
    game["id"].as_str().unwrap().to_owned()
}

async fn game(world: &World, id: &str) -> Value {
    send(
        world,
        Who::Unrelated,
        Method::GET,
        &format!("{GAMES}/{id}"),
        None,
    )
    .await
}

async fn patch(world: &World, id: &str, body: Value) -> Value {
    send(
        world,
        Who::Admin,
        Method::PATCH,
        &format!("{GAMES}/{id}"),
        Some(body),
    )
    .await
}

/// Load `path` like a browser of an ordinary user.
async fn load(world: &World, path: &str, etag: Option<&str>) -> (StatusCode, HeaderMap, Vec<u8>) {
    let cookie = world.session_for(Who::Unrelated).await.unwrap();
    let mut request = Call::get(path).ip(80).cookie(&cookie).build();
    if let Some(etag) = etag {
        request
            .headers_mut()
            .insert(header::IF_NONE_MATCH, etag.parse().unwrap());
    }
    let response = world.app.router().oneshot(request).await.unwrap();
    let (status, headers) = (response.status(), response.headers().clone());
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, headers, body.to_vec())
}

/// Source and look of an image of `game`; `None` when it has none.
async fn shown(world: &World, game: &Value, field: &str) -> Option<Look> {
    let view = &game[field];
    let url = view["url"].as_str()?;
    let (status, _, bytes) = load(world, url, None).await;
    assert_eq!(status, StatusCode::OK, "{url}");
    let (size, color) = looks(&bytes);
    Some((view["source"].as_str().unwrap().to_owned(), size, color))
}

async fn rows(world: &World) -> Vec<GameImageRow> {
    SqlGameImageRepo::new(world.app.db.clone())
        .all()
        .await
        .unwrap()
}

#[allow(clippy::unnecessary_wraps)]
fn steam(size: (u32, u32), color: usize) -> Option<Look> {
    Some(("steam".to_owned(), size, color))
}

#[allow(clippy::unnecessary_wraps)]
fn custom(size: (u32, u32), color: usize) -> Option<Look> {
    Some(("custom".to_owned(), size, color))
}

/// A Steam game with both images under a hashed and a plain name.
fn stock(stub: &Stub, app: i64) {
    stub.app(
        app,
        &[
            (
                "library_capsule",
                "0ab1/library_600x900.jpg",
                jpeg(COVER, RED),
            ),
            ("header", "header.jpg", jpeg(HEADER, GREEN)),
        ],
    );
}

fn steam_game(name: &str, app: i64) -> Value {
    json!({ "name": name, "source_kind": "steam", "supports_linux": true, "steam_app_id": app, "steam_server_app_id": app + 1 })
}

#[tokio::test(flavor = "multi_thread")]
async fn games_get_their_steam_images_by_default() {
    with_each_backend(|db, _| async move {
        let (world, settings, stub) = rigged(db).await;
        stock(&stub, 10);
        // No header: the wide hero is cut to the header shape.
        stub.app(20, &[("library_hero", "ff/library_hero.jpg", jpeg((130, 43), BLUE))]);
        stub.parents.lock().unwrap().insert(31, 10);
        let both = create(&world, steam_game("Both", 10)).await;
        // A second server of the same game, and a game that is its own server app.
        let mut second = steam_game("Second", 10);
        second["steam_server_app_id"] = json!(12);
        let second = create(&world, second).await;
        let mut itself = steam_game("Itself", 10);
        itself["steam_server_app_id"] = json!(10);
        let itself = create(&world, itself).await;
        let hero = create(&world, steam_game("Hero", 20)).await;
        let server_only = |name: &str, id: i64| json!({ "name": name, "source_kind": "steam", "supports_linux": true, "steam_server_app_id": id });
        let with_parent = create(&world, server_only("Parent", 31)).await;
        let without_parent = create(&world, server_only("Orphan", 41)).await;
        let unknown = create(&world, steam_game("Unknown", 50)).await;
        let manual = create(&world, json!({ "name": "Manual", "source_kind": "manual", "supports_linux": true })).await;
        for id in [&both, &hero, &with_parent, &without_parent, &unknown, &manual] {
            let game = game(&world, id).await;
            let none = json!({ "url": null, "source": null, "custom_type": null });
            assert_eq!((&game["cover_image"], &game["header_image"]), (&none, &none));
        }

        let report = refresh(&world, &settings).await;
        assert_eq!((report.stored, report.absent, report.failed), (9, 5, 0), "{report}");
        assert_eq!(report.trouble, None);
        for id in [&both, &second, &itself, &with_parent] {
            let game = game(&world, id).await;
            assert_eq!(shown(&world, &game, "cover_image").await, steam(COVER, 0));
            assert_eq!(shown(&world, &game, "header_image").await, steam(HEADER, 1));
            assert_eq!(game["cover_image_url"], "", "the link is the admin's");
        }
        let view = game(&world, &hero).await;
        assert_eq!(shown(&world, &view, "header_image").await, steam(HEADER, 2));
        assert_eq!(shown(&world, &view, "cover_image").await, None);
        for id in [&without_parent, &unknown, &manual] {
            let view = game(&world, id).await;
            assert_eq!(shown(&world, &view, "cover_image").await, None);
            assert_eq!(shown(&world, &view, "header_image").await, None);
        }
        let listed = send(&world, Who::Unrelated, Method::GET, &format!("{GAMES}?q=both"), None).await;
        assert_eq!(listed["items"][0]["cover_image"], game(&world, &both).await["cover_image"]);

        // Nothing is due again, neither the stored nor the missing images.
        stub.take_seen();
        refresh(&world, &settings).await;
        assert_eq!(stub.take_seen(), Vec::<String>::new());
        // A day later Steam is asked again about the missing ones only.
        refresh_at(&world.app, Some(&settings), in_days(1)).await;
        assert_eq!(stub.take_seen(), ["store", "info/41"]);
        // After a month the copies are checked; the same address is not loaded again.
        let report = refresh_at(&world.app, Some(&settings), in_days(31)).await;
        assert_eq!((report.unchanged, report.stored), (9, 0), "{report}");
        assert!(stub.take_seen().iter().all(|hit| !hit.contains("steamstatic")));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn images_are_served_with_an_etag_and_a_versioned_address() {
    with_each_backend(|db, _| async move {
        let (world, settings, stub) = rigged(db).await;
        stock(&stub, 10);
        let id = create(&world, steam_game("Served", 10)).await;
        refresh(&world, &settings).await;
        let url = game(&world, &id).await["cover_image"]["url"]
            .as_str()
            .unwrap()
            .to_owned();
        let plain = format!("{GAMES}/{id}/images/cover");
        assert!(url.starts_with(&format!("{plain}?v=")), "{url}");

        let (status, headers, bytes) = load(&world, &url, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_TYPE], "image/jpeg");
        assert_eq!(
            headers
                .get_all(header::X_CONTENT_TYPE_OPTIONS)
                .iter()
                .count(),
            1
        );
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(
            headers[header::CACHE_CONTROL],
            "private, max-age=31536000, immutable"
        );
        assert_ne!(bytes, [0_u8; 0]);
        let etag = headers[header::ETAG].to_str().unwrap().to_owned();

        for path in [plain.clone(), format!("{plain}?v=0000000000000000")] {
            let (status, headers, again) = load(&world, &path, None).await;
            assert_eq!((status, again.len()), (StatusCode::OK, bytes.len()));
            assert_eq!(
                headers[header::CACHE_CONTROL],
                "private, no-cache",
                "{path}"
            );
        }
        for sent in [etag.clone(), format!("\"x\", W/{etag}"), "*".to_owned()] {
            let (status, headers, body) = load(&world, &plain, Some(&sent)).await;
            assert_eq!(
                (status, body.len()),
                (StatusCode::NOT_MODIFIED, 0),
                "{sent}"
            );
            assert_eq!(headers[header::ETAG], etag.as_str());
        }
        let (status, ..) = load(&world, &plain, Some("\"other\"")).await;
        assert_eq!(status, StatusCode::OK);

        // A lost file is no server error, and the next run brings it back.
        let dir = world.app.dir.path().join("game-images");
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(load(&world, &plain, None).await.0, StatusCode::NOT_FOUND);
        assert_eq!(refresh(&world, &settings).await.stored, 2);
        assert_eq!(load(&world, &plain, None).await.2, bytes);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_image_route_allows_denies_and_hides() {
    with_each_backend(|db, _| async move {
        let (world, settings, stub) = rigged(db).await;
        stock(&stub, 10);
        let id = create(&world, steam_game("Guarded", 10)).await;
        let bare = create(
            &world,
            json!({ "name": "Bare", "source_kind": "manual", "supports_linux": true }),
        )
        .await;
        refresh(&world, &settings).await;
        let leak = |path: String| -> &'static str { Box::leak(path.into_boxed_str()) };
        let row = |path, who, expect| case(Method::GET, path, who, Relation::Own, expect);
        let mut cases = Vec::new();
        for kind in ["cover", "header"] {
            let path = leak(format!("{GAMES}/{id}/images/{kind}"));
            for (who, expect) in [
                (Who::Admin, StatusCode::OK),
                (Who::Operator, StatusCode::OK),
                (Who::Unrelated, StatusCode::OK),
                (Who::ServiceAccount, StatusCode::OK),
                (Who::Anonymous, StatusCode::UNAUTHORIZED),
                (Who::Disabled, StatusCode::UNAUTHORIZED),
            ] {
                cases.push(row(path, who, expect));
            }
        }
        for path in [
            format!("{GAMES}/{id}/images/hero"),
            format!("{GAMES}/{bare}/images/cover"),
            format!("{GAMES}/00000000-0000-7000-8000-00000000dead/images/cover"),
            format!("{GAMES}/{id}/images/..%2F..%2Fgameweaver.db"),
        ] {
            cases.push(row(leak(path), Who::Admin, StatusCode::NOT_FOUND));
        }
        authz_cases(&world, &cases).await;

        // An account without a role cannot see games, so not their images either.
        let (user, password) = world.app.user_with_roles("no-role", &[]).await;
        let (_, cookie) = world.app.login(&user.username, &password, 81).await;
        let cookie = cookie.unwrap();
        let mut answers = Vec::new();
        for path in [
            format!("{GAMES}/{id}"),
            format!("{GAMES}/{id}/images/cover"),
        ] {
            let call = Call::get(&path).ip(81).cookie(&cookie);
            answers.push(world.app.send(call.build()).await.status);
        }
        assert_eq!(answers, [StatusCode::FORBIDDEN; 2]);
    })
    .await;
}

fn bundle_game(slug: &str, app: i64, cover: &str, header: &str) -> Value {
    json!({
        "name": slug, "slug": slug, "source_kind": "steam",
        "steam_app_id": app, "steam_server_app_id": app + 1,
        "metadata": { "supports_linux": true, "cover_image_url": cover, "header_image_url": header },
    })
}

async fn import(world: &World, settings: &Settings, games: &[Value]) {
    let bundle = json!({
        "format": "gameweaver-catalog", "schema_version": 1,
        "generated_at": "2026-01-01T00:00:00.000Z", "source_instance": "test", "games": games,
    });
    let raw = RawBundle::parse(bundle.to_string().as_bytes(), 1 << 20).unwrap();
    // The upstream job and the import of the old format end in this same importer.
    let report = Importer::from_settings(world.app.db.clone(), Some(settings), false)
        .import(raw, false)
        .await
        .unwrap();
    assert!(report.rejected.is_empty(), "{report:?}");
}

async fn stored(world: &World, id: &str) -> GameRow {
    SqlGameRepo::new(world.app.db.clone())
        .get(id)
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_admins_image_wins_until_it_is_cleared() {
    with_each_backend(|db, _| async move {
        let (world, settings, stub) = rigged(db).await;
        stock(&stub, 10);
        let id = create(&world, steam_game("override", 10)).await;
        refresh(&world, &settings).await;
        let default = game(&world, &id).await["cover_image"].clone();

        let link = format!("{ART}/mine.png?size=big");
        stub.file(
            &format!("{ART}/mine.png"),
            Answer::Bytes(encoded((610, 20), BLUE, ImageFormat::Png)),
        );
        let saved = patch(&world, &id, json!({ "cover_image_url": link })).await;
        assert_eq!(saved["image_warnings"], json!([]));
        assert_eq!(
            shown(&world, &saved, "cover_image").await,
            custom((600, 20), 2)
        );
        assert_eq!(
            shown(&world, &saved, "header_image").await,
            steam(HEADER, 1)
        );

        // The link broke since: the copy stays.
        let picture = stub
            .files
            .lock()
            .unwrap()
            .remove("art.example.test/mine.png");
        let report = refresh_at(&world.app, Some(&settings), in_days(31)).await;
        assert_eq!((report.failed, report.removed), (1, 0), "{report}");
        let view = game(&world, &id).await;
        assert_eq!(
            shown(&world, &view, "cover_image").await,
            custom((600, 20), 2)
        );
        stub.file(&format!("{ART}/mine.png"), picture.unwrap());

        // Neither a refresh nor an import with or without a link touches it.
        refresh_at(&world.app, Some(&settings), in_days(31)).await;
        let other = format!("{ART}/other.png");
        for cover in ["", other.as_str()] {
            import(&world, &settings, &[bundle_game("override", 10, cover, "")]).await;
            refresh(&world, &settings).await;
            assert_eq!(stored(&world, &id).await.cover_image_url, link);
            let view = game(&world, &id).await;
            assert_eq!(
                shown(&world, &view, "cover_image").await,
                custom((600, 20), 2)
            );
        }

        stub.take_seen();
        let cleared = patch(&world, &id, json!({ "cover_image_url": "" })).await;
        assert_eq!(
            cleared["cover_image"], default,
            "back to the Steam image at once"
        );
        assert_eq!(stub.take_seen(), Vec::<String>::new());
        refresh(&world, &settings).await;
        assert!(rows(&world).await.iter().all(|row| row.source == "steam"));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn imports_take_a_link_only_when_the_game_has_none() {
    with_each_backend(|db, _| async move {
        let (world, settings, _stub) = rigged(db).await;
        let (link, other) = (format!("{ART}/a.png"), format!("{ART}/b.png"));
        let default =
            format!("https://{STEAM_HOST}/store_item_assets/steam/apps/10/header.jpg?t=1");
        import(&world, &settings, &[bundle_game("one", 10, "", &default)]).await;
        let find = |slug: &'static str| {
            let world = &world;
            async move {
                let list = send(
                    world,
                    Who::Admin,
                    Method::GET,
                    &format!("{GAMES}?q={slug}"),
                    None,
                )
                .await;
                let id = list["items"][0]["id"].as_str().unwrap().to_owned();
                stored(world, &id).await
            }
        };
        let links = |row: GameRow| (row.cover_image_url, row.header_image_url);
        let none = String::new;
        assert_eq!(
            links(find("one").await),
            (none(), none()),
            "the default is no link"
        );

        import(
            &world,
            &settings,
            &[bundle_game("one", 10, &link, &default)],
        )
        .await;
        assert_eq!(links(find("one").await), (link.clone(), none()));
        import(&world, &settings, &[bundle_game("one", 10, &other, &other)]).await;
        assert_eq!(links(find("one").await), (link.clone(), other.clone()));
        import(&world, &settings, &[bundle_game("one", 10, "", "")]).await;
        assert_eq!(links(find("one").await), (link.clone(), other.clone()));

        // Exports carry these links and never the server's own addresses.
        let exported = Exporter::new(world.app.db.clone())
            .changes("")
            .await
            .unwrap();
        let text = serde_json::to_string(&exported).unwrap();
        assert!(text.contains(&link) && text.contains(&other));
        assert!(!text.contains("/images/"), "{text}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_cannot_be_stored_is_saved_with_a_warning() {
    with_each_backend(|db, _| async move {
        let (world, settings, stub) = rigged(db).await;
        stock(&stub, 10);
        let id = create(&world, steam_game("Warned", 10)).await;
        refresh(&world, &settings).await;
        let before = game(&world, &id).await;
        let art = |path: &str| format!("{ART}/{path}");
        let good = jpeg((20, 20), BLUE);

        let mut oversized = good.clone();
        oversized.resize(9 * 1024 * 1024, 0);
        stub.file(&art("big.jpg"), Answer::Bytes(oversized));
        stub.file(
            &art("page.jpg"),
            Answer::Bytes(b"<html><script>alert(1)</script>".to_vec()),
        );
        stub.file(
            &art("vector.jpg"),
            Answer::Bytes(b"<svg xmlns='http://www.w3.org/2000/svg'/>".to_vec()),
        );
        stub.file(
            &art("cut.jpg"),
            Answer::Bytes(good[..good.len() / 3].to_vec()),
        );
        stub.file(
            &art("bomb.png"),
            Answer::Bytes(encoded((8200, 8), RED, ImageFormat::Png)),
        );
        stub.file("evil.test/a.jpg", Answer::Bytes(good.clone()));
        stub.file(&format!("{STEAM_HOST}/a.jpg"), Answer::Bytes(good.clone()));
        stub.file("cdn.example.test/a.jpg", Answer::Bytes(good));
        for (from, to) in [
            ("away", "https://evil.test/a.jpg".to_owned()),
            ("steam", format!("https://{STEAM_HOST}/a.jpg")),
            ("plain", "http://art.example.test/page.jpg".to_owned()),
            ("port", "https://art.example.test:8443/page.jpg".to_owned()),
            ("user", "https://a:b@art.example.test/page.jpg".to_owned()),
            ("address", "https://169.254.169.254/latest".to_owned()),
            ("scheme", "file:///etc/passwd".to_owned()),
            ("loop", art("loop")),
        ] {
            stub.file(&art(from), Answer::Redirect(to));
        }
        stub.take_seen();
        for (path, code) in [
            ("missing.jpg", "http_status"),
            ("big.jpg", "too_large"),
            ("page.jpg", "not_an_image"),
            ("vector.jpg", "not_an_image"),
            ("cut.jpg", "not_an_image"),
            ("bomb.png", "too_many_pixels"),
            ("away", "refused"),
            ("steam", "refused"),
            ("plain", "refused"),
            ("port", "refused"),
            ("user", "refused"),
            ("address", "refused"),
            ("scheme", "refused"),
            ("loop", "refused"),
        ] {
            let link = art(path);
            let saved = patch(&world, &id, json!({ "header_image_url": link })).await;
            let warnings = saved["image_warnings"].as_array().unwrap();
            assert_eq!(warnings.len(), 1, "{path}: {saved}");
            assert_eq!(
                (&warnings[0]["kind"], &warnings[0]["code"]),
                (&json!("header"), &json!(code)),
                "{path}"
            );
            assert_ne!(warnings[0]["message"], "");
            assert_eq!(saved["header_image_url"], link.as_str(), "the link is kept");
            assert_eq!(
                saved["header_image"], before["header_image"],
                "{path}: the default stays"
            );
            assert!(
                load(
                    &world,
                    before["header_image"]["url"].as_str().unwrap(),
                    None
                )
                .await
                .0
                .is_success()
            );
        }
        let seen = stub.take_seen();
        assert!(
            seen.iter().all(|hit| hit.starts_with("art.example.test/")),
            "{seen:?}"
        );

        // Within the allowed hosts a redirect is followed, and creating a game warns as well.
        stub.file(
            &art("moved"),
            Answer::Redirect("https://cdn.example.test/a.jpg".to_owned()),
        );
        let saved = patch(&world, &id, json!({ "header_image_url": art("moved") })).await;
        assert_eq!(saved["image_warnings"], json!([]));
        assert_eq!(
            shown(&world, &saved, "header_image").await,
            custom((20, 20), 2)
        );
        let created = send(
            &world,
            Who::Admin,
            Method::POST,
            GAMES,
            Some(json!({
                "name": "New", "source_kind": "manual", "supports_linux": true,
                "cover_image_url": art("missing.jpg"), "header_image_url": art("moved"),
            })),
        )
        .await;
        assert_eq!(
            created["image_warnings"],
            json!([{
                "kind": "cover", "code": "http_status", "message": "the host answered HTTP 404",
            }])
        );
        assert_eq!(created["header_image"]["source"], "custom");
        assert_eq!(
            created["cover_image"],
            json!({ "url": null, "source": null, "custom_type": null })
        );
    })
    .await;
}

/// The world's images over names that resolve to `ip`, or to nothing.
fn resolving_to(world: &mut World, ip: Option<&str>) {
    let lookup: Arc<dyn Lookup> = match ip {
        Some(ip) => Arc::new(Fixed(ip.parse().unwrap())),
        None => Arc::new(NoNames),
    };
    let net = NetClientBuilder::new(SharedAllowlist::default())
        .lookup(Arc::clone(&lookup))
        .build()
        .unwrap();
    world.app.state.game_images = Arc::new(GameImages::new(world.app.dir.path()).with_network(
        ImageFetcher::for_tests(&lookup, None).with_timeout(Duration::from_secs(2)),
        Arc::new(SteamClient::with_net(net, SteamEndpoints::default())),
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn links_to_private_addresses_are_refused() {
    with_each_backend(|db, _| async move {
        let (mut world, settings, _) = rigged(db).await;
        let id = create(
            &world,
            json!({ "name": "Inner", "source_kind": "manual", "supports_linux": true }),
        )
        .await;
        for ip in [
            "10.0.0.5",
            "127.0.0.1",
            "169.254.169.254",
            "::1",
            "::ffff:192.168.1.1",
        ] {
            resolving_to(&mut world, Some(ip));
            let saved = patch(
                &world,
                &id,
                json!({ "cover_image_url": format!("{ART}/a.jpg") }),
            )
            .await;
            assert_eq!(
                saved["image_warnings"][0]["code"], "refused",
                "{ip}: {saved}"
            );
        }
        // The allow-list for private hosts opens private addresses, never metadata services.
        set(
            &settings,
            "net.allowed_private_hosts",
            json!(["art.example.test"]),
        )
        .await;
        resolving_to(&mut world, Some("169.254.169.254"));
        let saved = patch(
            &world,
            &id,
            json!({ "cover_image_url": format!("{ART}/a.jpg") }),
        )
        .await;
        assert_eq!(saved["image_warnings"][0]["code"], "refused");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn steam_images_ignore_the_private_host_allow_list() {
    with_each_backend(|db, _| async move {
        let (_, settings) = rig(db).await;
        set(&settings, "net.allowed_private_hosts", json!([STEAM_HOST])).await;
        let fetcher = ImageFetcher::for_tests(&fixed([127, 0, 0, 1]), None)
            .with_timeout(Duration::from_secs(5));
        let url = format!("https://{STEAM_HOST}/a.jpg");
        // For the links of admins a listed host may be private: this gets as far as connecting.
        let custom = fetcher.custom(Some(&settings), &url).await;
        assert_eq!(custom, Err(ImageError::Unreachable));
        assert_eq!(fetcher.steam(&url).await, Err(ImageError::Refused));
        // And only Steam's own image hosts serve the defaults.
        for other in [
            "https://art.example.test/a.jpg",
            "https://steamstatic.com/a.jpg",
        ] {
            assert_eq!(
                fetcher.steam(other).await,
                Err(ImageError::Refused),
                "{other}"
            );
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_network_the_copies_stay_and_nothing_fails() {
    with_each_backend(|db, _| async move {
        let (mut world, settings, stub) = rigged(db).await;
        stock(&stub, 10);
        let id = create(&world, steam_game("Kept", 10)).await;
        refresh(&world, &settings).await;
        let before = game(&world, &id).await;
        create(&world, steam_game("New", 60)).await;
        create(
            &world,
            json!({ "name": "Tool", "source_kind": "steam", "supports_linux": true, "steam_server_app_id": 71 }),
        )
        .await;

        resolving_to(&mut world, None);
        let report = refresh_at(&world.app, Some(&settings), in_days(31)).await;
        assert!(
            report.trouble.as_deref().unwrap().contains("Steam"),
            "{report}"
        );
        assert_eq!(
            (report.stored, report.absent, report.removed),
            (0, 0, 0),
            "{report}"
        );
        let after = game(&world, &id).await;
        assert_eq!(after, before);
        assert_eq!(shown(&world, &after, "cover_image").await, steam(COVER, 0));
        // No row was written for what could not be asked, so the next run tries again.
        assert_eq!(rows(&world).await.len(), 2);
        let saved = patch(
            &world,
            &id,
            json!({ "cover_image_url": format!("{ART}/a.jpg") }),
        )
        .await;
        assert_eq!(saved["image_warnings"][0]["code"], "unreachable");
        assert_eq!(saved["cover_image"], before["cover_image"]);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn hosts_that_never_answer_end_the_run() {
    with_each_backend(|db, _| async move {
        let (mut world, settings, _) = rigged(db).await;
        let stub = Arc::new(Stub::default());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = Router::new().fallback(answer).with_state(Arc::clone(&stub));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let base = format!("http://127.0.0.1:{port}");
        let client = SteamClient::for_loopback(
            SteamEndpoints {
                api: base.clone(),
                app_info: base.clone(),
                store: base,
            },
            Duration::from_secs(10),
        )
        .unwrap();
        let fetcher = ImageFetcher::for_tests(&fixed([127, 0, 0, 1]), Some(port))
            .with_timeout(Duration::from_millis(300));
        world.app.state.game_images =
            Arc::new(GameImages::new(world.app.dir.path()).with_network(fetcher, Arc::new(client)));
        for n in 0..10_i64 {
            let app = 100 + 10 * n;
            stock(&stub, app);
            for name in ["0ab1/library_600x900.jpg", "header.jpg"] {
                stub.file(
                    &format!("{STEAM_HOST}/store_item_assets/steam/apps/{app}/{name}"),
                    Answer::Hang,
                );
            }
            create(&world, steam_game(&format!("Slow {n}"), app)).await;
        }
        let report = refresh(&world, &settings).await;
        assert!(
            report.trouble.as_deref().unwrap().contains("do not answer"),
            "{report}"
        );
        let asked = stub
            .take_seen()
            .iter()
            .filter(|hit| hit.contains("steamstatic"))
            .count();
        assert!((3..=6).contains(&asked), "{asked} of 20 images were tried");
        // Waiting is no verdict about an image: the next day tries again without a longer pause.
        assert!(rows(&world).await.iter().all(|row| row.failures == 0));
        for n in 0..10_i64 {
            stock(&stub, 100 + 10 * n);
        }
        let report = refresh_at(&world.app, Some(&settings), in_days(1)).await;
        assert_eq!((report.stored, report.trouble), (20, None));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn turning_steam_images_off_stops_requests_and_keeps_the_copies() {
    with_each_backend(|db, _| async move {
        let (world, settings, stub) = rigged(db).await;
        stock(&stub, 10);
        stock(&stub, 20);
        let id = create(&world, steam_game("Old", 10)).await;
        refresh(&world, &settings).await;
        set(&settings, "steam.images_enabled", json!(false)).await;
        create(&world, steam_game("Later", 20)).await;
        stub.take_seen();
        let report = refresh_at(&world.app, Some(&settings), in_days(31)).await;
        assert_eq!(report, RefreshReport::default());
        assert_eq!(stub.take_seen(), Vec::<String>::new());
        let view = game(&world, &id).await;
        assert_eq!(shown(&world, &view, "cover_image").await, steam(COVER, 0));

        // Links of admins are their own decision and still work.
        stub.file(&format!("{ART}/a.jpg"), Answer::Bytes(jpeg((20, 30), BLUE)));
        let saved = patch(
            &world,
            &id,
            json!({ "cover_image_url": format!("{ART}/a.jpg") }),
        )
        .await;
        assert_eq!(
            shown(&world, &saved, "cover_image").await,
            custom((20, 30), 2)
        );
    })
    .await;
}

#[derive(Debug)]
struct Served(Mutex<BTreeSet<String>>);

impl GameUsage for Served {
    fn game_ids_with_servers(&self) -> UsageFuture<'_> {
        Box::pin(async move { Ok(self.0.lock().unwrap().iter().cloned().collect()) })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_store_serves_the_games_with_servers_first() {
    let served = Arc::new(Served(Mutex::default()));
    GameUsages::register(Arc::clone(&served) as Arc<dyn GameUsage>);
    with_each_backend(|db, _| {
        let served = Arc::clone(&served);
        async move {
            let (mut world, settings, _) = rigged(db).await;
            let (stub, images) = stubbed(world.app.dir.path()).await;
            let mut ids = Vec::new();
            for app in [10, 20, 30, 40] {
                stock(&stub, app);
                ids.push(create(&world, steam_game(&format!("Game {app}"), app)).await);
            }
            served.0.lock().unwrap().insert(ids[2].clone());
            // Room for the two images of one game and a little more.
            let one = {
                world.app.state.game_images = Arc::new(images);
                let run = refresh(&world, &settings).await;
                assert_eq!(run.stored, 8);
                let rows = rows(&world).await;
                rows.iter()
                    .filter(|r| r.game_id == ids[0])
                    .map(|r| r.size_bytes)
                    .sum::<i64>()
            };
            for row in rows(&world).await {
                SqlGameImageRepo::new(world.app.db.clone())
                    .delete(&row.game_id, &row.kind, &row.source, &row.origin)
                    .await
                    .unwrap();
            }
            // Different pictures per game, so equal files do not share their space.
            let (stub, images) = stubbed(world.app.dir.path()).await;
            for (n, app) in [10_u8, 20, 30, 40].into_iter().enumerate() {
                let shade = [100 + 20 * u8::try_from(n).unwrap(), 0, 0];
                stub.app(
                    i64::from(app),
                    &[
                        ("library_capsule", "c.jpg", jpeg(COVER, shade)),
                        ("header", "h.jpg", jpeg(HEADER, shade)),
                    ],
                );
            }
            let limit = u64::try_from(one).unwrap() + 200;
            world.app.state.game_images = Arc::new(images.with_max_bytes(limit));
            let report = refresh(&world, &settings).await;
            assert!(
                report.trouble.as_deref().unwrap().contains("limit"),
                "{report}"
            );
            assert_eq!(report.stored, 2, "{report}");
            let seen = stub.take_seen();
            assert!(
                seen[1].contains("/apps/30/") && seen[2].contains("/apps/30/"),
                "{seen:?}"
            );
            for (n, id) in ids.iter().enumerate() {
                let view = game(&world, id).await;
                assert_eq!(view["cover_image"]["url"].is_string(), n == 2, "{view}");
            }
            let used = SqlGameImageRepo::new(world.app.db.clone())
                .stored_bytes()
                .await
                .unwrap();
            assert!(used <= limit, "{used} of {limit}");
            served.0.lock().unwrap().clear();
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn images_of_changed_and_deleted_games_go_away() {
    with_each_backend(|db, _| async move {
        let (world, settings, stub) = rigged(db).await;
        stock(&stub, 10);
        stub.app(20, &[("library_capsule", "c.jpg", jpeg(COVER, BLUE))]);
        let moved = create(&world, steam_game("Moved", 10)).await;
        refresh(&world, &settings).await;
        // Another app id: the old picture is wrong at once, before the refresh ran.
        let changed = patch(&world, &moved, json!({ "steam_app_id": 20 })).await;
        assert_eq!(
            changed["cover_image"],
            json!({ "url": null, "source": null, "custom_type": null })
        );
        let report = refresh(&world, &settings).await;
        assert_eq!((report.stored, report.removed), (1, 2), "{report}");
        let view = game(&world, &moved).await;
        assert_eq!(shown(&world, &view, "cover_image").await, steam(COVER, 2));

        // The files of the old pictures are kept for an hour, then removed.
        let dir = world.app.dir.path().join("game-images");
        let files = || std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path());
        assert_eq!(files().count(), 3);
        for file in files() {
            let old = SystemTime::now() - Duration::from_hours(2);
            let handle = std::fs::File::options().write(true).open(&file).unwrap();
            handle.set_modified(old).unwrap();
        }
        assert_eq!(refresh(&world, &settings).await.removed, 2);
        assert_eq!(files().count(), 1);

        send(
            &world,
            Who::Admin,
            Method::DELETE,
            &format!("{GAMES}/{moved}"),
            None,
        )
        .await;
        assert_eq!(rows(&world).await.len(), 0);
        assert_eq!(refresh(&world, &settings).await.removed, 1);
        assert_eq!(files().count(), 0);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn adding_a_steam_game_starts_the_job() {
    with_each_backend(|db, _| async move {
        let (mut world, _settings, stub) = rigged(db).await;
        stock(&stub, 10);
        let (state, scheduler) = gw_server::jobs::start(world.app.state.clone())
            .await
            .unwrap();
        world.app.state = state;
        let id = create(&world, steam_game("Fresh", 10)).await;
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let view = game(&world, &id).await;
            if view["cover_image"]["source"] == "steam" && view["header_image"]["source"] == "steam"
            {
                break;
            }
            assert!(Instant::now() < deadline, "no images: {view}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        world.app.state.shutdown.cancel();
        scheduler.join().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_image_host_that_limits_requests_is_left_alone_for_a_while() {
    with_each_backend(|db, _| async move {
        let (world, settings, stub) = rigged(db).await;
        for n in 0..10_i64 {
            let app = 100 + 10 * n;
            stock(&stub, app);
            for name in ["0ab1/library_600x900.jpg", "header.jpg"] {
                stub.file(
                    &format!("{STEAM_HOST}/store_item_assets/steam/apps/{app}/{name}"),
                    Answer::Status(429),
                );
            }
            create(&world, steam_game(&format!("Limited {n}"), app)).await;
        }
        stub.take_seen();
        let report = refresh(&world, &settings).await;
        assert!(report.unanswered, "{report}");
        let seen = stub.take_seen();
        let asked = seen.iter().filter(|hit| hit.contains("steamstatic"));
        assert!(asked.count() <= 3, "{seen:?}");
        for n in 0..10_i64 {
            stock(&stub, 100 + 10 * n);
        }
        // All of them, also those that got the answer, are due when the run is repeated.
        let later = Timestamp::now() + SignedDuration::from_mins(60);
        let report = refresh_at(&world.app, Some(&settings), later).await;
        assert_eq!((report.stored, report.unanswered), (20, false), "{report}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_without_an_answer_is_repeated_a_few_times_by_itself() {
    with_each_backend(|db, _| async move {
        let (mut world, _settings) = rig(db).await;
        let (stub, images) = stubbed(world.app.dir.path()).await;
        let images = images.with_retry_pause(Duration::from_millis(50));
        world.app.state.game_images = Arc::new(images);
        stock(&stub, 10);
        let (state, scheduler) = gw_server::jobs::start(world.app.state.clone())
            .await
            .unwrap();
        world.app.state = state;
        let runs = async || {
            let query = gw_db::repo::job_runs::JobRunQuery {
                job: "games.images".to_owned(),
                limit: 50,
                ..Default::default()
            };
            let (runs, _) = scheduler.runs(&query).await.unwrap();
            runs.iter().filter(|run| run.finished_at.is_some()).count()
        };
        let wait_for = async |count: usize| {
            let deadline = Instant::now() + Duration::from_secs(60);
            while runs().await < count {
                assert!(Instant::now() < deadline, "{} runs", runs().await);
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        stub.down.store(true, Ordering::SeqCst);
        let id = create(&world, steam_game("Patient", 10)).await;
        // The first one and six more.
        wait_for(7).await;
        stub.down.store(false, Ordering::SeqCst);
        scheduler.request("games.images", None);
        wait_for(8).await;
        assert_eq!(runs().await, 8);
        let view = game(&world, &id).await;
        assert_eq!(view["cover_image"]["source"], "steam", "{view}");
        world.app.state.shutdown.cancel();
        scheduler.join().await;
    })
    .await;
}

const BOUNDARY: &str = "gw-test-boundary";

/// A form with `fields` as (name, content); every file claims to be a PNG of a hostile name.
fn form(fields: &[(&str, &[u8])]) -> Vec<u8> {
    let mut body = Vec::new();
    for (name, bytes) in fields {
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"; filename=\"../../GWNAME.png\"\r\nContent-Type: image/png\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(bytes);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
    body
}

/// A form upload as an admin.
async fn put_request(world: &World, id: &str, kind: &str, body: Body) -> Request<Body> {
    let cookie = world.session_for(Who::Admin).await.unwrap();
    let (mut parts, _) = Call::new(Method::PUT, &format!("{GAMES}/{id}/images/{kind}"))
        .ip(82)
        .cookie(&cookie)
        .build()
        .into_parts();
    parts.headers.insert(
        header::CONTENT_TYPE,
        format!("multipart/form-data; boundary={BOUNDARY}")
            .parse()
            .unwrap(),
    );
    Request::from_parts(parts, body)
}

async fn put_form(world: &World, id: &str, kind: &str, body: Vec<u8>) -> (StatusCode, Value) {
    let length = body.len();
    let mut request = put_request(world, id, kind, Body::from(body)).await;
    request
        .headers_mut()
        .insert(header::CONTENT_LENGTH, length.into());
    let reply = world.app.send(request).await;
    (reply.status, reply.body)
}

/// Upload an accepted picture and return the game.
async fn upload(world: &World, id: &str, kind: &str, picture: &[u8]) -> Value {
    let (status, body) = put_form(world, id, kind, form(&[("file", picture)])).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

async fn reset(world: &World, id: &str, kind: &str) -> Value {
    let path = format!("{GAMES}/{id}/images/{kind}");
    send(world, Who::Admin, Method::DELETE, &path, None).await
}

async fn upload_count(world: &World) -> usize {
    SqlGameImageRepo::new(world.app.db.clone())
        .uploads()
        .await
        .unwrap()
        .len()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_and_a_link_replace_each_other() {
    with_each_backend(|db, _| async move {
        let (world, settings, stub) = rigged(db).await;
        stock(&stub, 10);
        let id = create(&world, steam_game("Swapped", 10)).await;
        refresh(&world, &settings).await;
        let default = game(&world, &id).await;
        let link = format!("{ART}/mine.jpg");
        stub.file(&link, Answer::Bytes(jpeg((30, 40), GREEN)));
        let as_link = patch(&world, &id, json!({ "cover_image_url": link })).await;
        assert_eq!(as_link["cover_image"]["custom_type"], "link");

        let as_file = upload(
            &world,
            &id,
            "cover",
            &encoded((700, 70), BLUE, ImageFormat::WebP),
        )
        .await;
        assert_eq!(
            shown(&world, &as_file, "cover_image").await,
            custom((600, 60), 2)
        );
        assert_eq!(as_file["cover_image"]["custom_type"], "file");
        assert_eq!(as_file["cover_image_url"], "", "the link is gone");
        assert_eq!(
            as_file["header_image"], default["header_image"],
            "one kind only"
        );
        assert_eq!(as_file, game(&world, &id).await);
        assert!(as_file["updated_at"].as_str() > as_link["updated_at"].as_str());

        // Another upload takes the place of the first under a new address.
        let again = upload(
            &world,
            &id,
            "cover",
            &encoded((20, 30), RED, ImageFormat::Png),
        )
        .await;
        assert_eq!(
            shown(&world, &again, "cover_image").await,
            custom((20, 30), 0)
        );
        assert_ne!(again["cover_image"]["url"], as_file["cover_image"]["url"]);
        assert_eq!(upload_count(&world).await, 1);

        // Saving other fields or an empty link leaves the file alone.
        let kept = patch(&world, &id, json!({ "name": "New", "cover_image_url": "" })).await;
        assert_eq!(kept["cover_image"], again["cover_image"]);

        // A link takes over, even one that cannot be fetched.
        let linked = patch(&world, &id, json!({ "cover_image_url": link })).await;
        assert_eq!(linked["cover_image"], as_link["cover_image"]);
        assert_eq!(upload_count(&world).await, 0);
        upload(&world, &id, "cover", &jpeg((20, 30), RED)).await;
        let missing = format!("{ART}/missing.jpg");
        let broken = patch(&world, &id, json!({ "cover_image_url": missing })).await;
        assert_eq!(broken["image_warnings"][0]["code"], "http_status");
        assert_eq!(broken["cover_image"], default["cover_image"]);

        // Reset removes whichever there is, at once and without a request.
        stub.take_seen();
        for file in [true, false] {
            if file {
                upload(&world, &id, "cover", &jpeg((20, 30), RED)).await;
            } else {
                patch(&world, &id, json!({ "cover_image_url": link })).await;
                stub.take_seen();
            }
            for _ in 0..2 {
                let back = reset(&world, &id, "cover").await;
                assert_eq!(back["cover_image"], default["cover_image"]);
                assert_eq!(back["cover_image_url"], "");
            }
        }
        assert_eq!(stub.take_seen(), Vec::<String>::new());
        assert_eq!(upload_count(&world).await, 0);

        // Without an image from Steam there is none.
        let manual = create(
            &world,
            json!({ "name": "Manual", "source_kind": "manual", "supports_linux": true }),
        )
        .await;
        let view = upload(&world, &manual, "header", &jpeg((30, 20), GREEN)).await;
        assert_eq!(
            shown(&world, &view, "header_image").await,
            custom((30, 20), 1)
        );
        let back = reset(&world, &manual, "header").await;
        assert_eq!(
            back["header_image"],
            json!({ "url": null, "source": null, "custom_type": null })
        );

        let events = world.app.audit.events();
        let logged: Vec<&str> = events
            .iter()
            .filter(|e| e.target == Some(("game", manual.clone())) && e.action == "game.update")
            .map(|e| e.summary.as_str())
            .collect();
        assert_eq!(
            logged,
            [
                "uploaded the header image of Manual",
                "removed the header image set for Manual"
            ]
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn uploads_outlive_refreshes_imports_and_a_full_store() {
    with_each_backend(|db, _| async move {
        let (mut world, settings, stub) = rigged(db).await;
        stock(&stub, 10);
        let id = create(&world, steam_game("kept", 10)).await;
        refresh(&world, &settings).await;
        let default = game(&world, &id).await;

        // Copies filled the store: a link finds no room, an upload does not need any.
        let (_, images) = stubbed(world.app.dir.path()).await;
        world.app.state.game_images = Arc::new(images.with_max_bytes(1));
        let repo = SqlGameImageRepo::new(world.app.db.clone());
        let used = repo.stored_bytes().await.unwrap();
        let mine = upload(&world, &id, "cover", &jpeg((40, 60), BLUE)).await;
        let own = custom((40, 60), 2);
        assert_eq!(shown(&world, &mine, "cover_image").await, own);
        assert_eq!(repo.stored_bytes().await.unwrap(), used);

        // Nothing of the upload is among the files, and nothing there is needed for it.
        std::fs::remove_dir_all(world.app.dir.path().join("game-images")).unwrap();
        let other = format!("{ART}/other.jpg");
        for days in [0, 31, 400] {
            for cover in ["", other.as_str()] {
                // The upstream catalog ends in this importer too.
                import(&world, &settings, &[bundle_game("kept", 10, cover, "")]).await;
                refresh_at(&world.app, Some(&settings), in_days(days)).await;
                let view = game(&world, &id).await;
                assert_eq!(shown(&world, &view, "cover_image").await, own);
                assert_eq!(view["cover_image_url"], "");
            }
        }
        // An import that only offers another image changes nothing, so the game does not count
        // as changed every day.
        let before = stored(&world, &id).await;
        import(&world, &settings, &[bundle_game("kept", 10, &other, "")]).await;
        assert_eq!(stored(&world, &id).await, before);

        let bundle = Exporter::new(world.app.db.clone())
            .export(None)
            .await
            .unwrap();
        let text = serde_json::to_string(&bundle).unwrap();
        assert!(text.contains("\"cover_image_url\":\"\""), "{text}");
        assert!(!text.contains("/images/"), "{text}");

        // Steam's copy was kept up to date behind it.
        let (_, images) = stubbed(world.app.dir.path()).await;
        world.app.state.game_images = Arc::new(images);
        assert_eq!(
            default["cover_image"],
            reset(&world, &id, "cover").await["cover_image"]
        );

        upload(&world, &id, "header", &jpeg((40, 20), BLUE)).await;
        send(
            &world,
            Who::Admin,
            Method::DELETE,
            &format!("{GAMES}/{id}"),
            None,
        )
        .await;
        assert_eq!(upload_count(&world).await, 0);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_backup_holds_the_uploads() {
    let dir = tempfile::tempdir().unwrap();
    let config = auth_support::test_config(dir.path());
    let db = gw_server::database::open(&config).await.unwrap();
    let (world, _settings) = rig(db.clone()).await;
    let id = create(
        &world,
        json!({ "name": "Saved", "source_kind": "manual", "supports_linux": true }),
    )
    .await;
    upload(&world, &id, "cover", &jpeg((40, 60), BLUE)).await;
    let file = dir.path().join("backup.sqlite3");
    let access = PgAccess::new(&config.database_url(), None);
    db_snapshot::take(&db, &file, &access).await.unwrap();

    let url = format!("sqlite://{}", file.display());
    let copy = SqlGameImageRepo::new(Db::connect(&DbConfig::new(url)).await.unwrap());
    let [upload] = &copy.uploads().await.unwrap()[..] else {
        panic!("one upload")
    };
    let bytes = copy
        .upload_bytes(&id, "cover", &upload.sha256)
        .await
        .unwrap();
    assert_eq!(looks(&bytes.unwrap()), ((40, 60), 2));
}

#[tokio::test(flavor = "multi_thread")]
async fn hostile_uploads_are_refused_and_change_nothing() {
    with_each_backend(|db, _| async move {
        let (world, _settings, _) = rigged(db).await;
        let id = create(
            &world,
            json!({ "name": "Target", "source_kind": "manual", "supports_linux": true }),
        )
        .await;
        let good = jpeg((20, 30), GREEN);
        let before = upload(&world, &id, "cover", &good).await;

        let mut long = good.clone();
        long.resize(8 * 1024 * 1024 + 1, 0);
        let cut = &encoded((40, 40), RED, ImageFormat::Png)[..60];
        let wide = encoded((8200, 8), RED, ImageFormat::Png);
        // 20 million pixels within the side limit, in a small file.
        let mut bomb = Cursor::new(Vec::new());
        DynamicImage::new_luma8(8000, 2500)
            .write_to(&mut bomb, ImageFormat::Png)
            .unwrap();
        // Only the header is real: 60,000 pixels per side.
        let mut claimed = encoded((10, 10), RED, ImageFormat::Png);
        claimed[16..20].copy_from_slice(&60_000_u32.to_be_bytes());
        claimed[20..24].copy_from_slice(&60_000_u32.to_be_bytes());
        let script = b"<svg xmlns='http://www.w3.org/2000/svg'><script>alert(1)</script></svg>";
        for (what, bytes, status, code) in [
            ("svg", &script[..], 400, "not_an_image"),
            (
                "html",
                b"<!doctype html><script>1</script>",
                400,
                "not_an_image",
            ),
            ("gif", b"GIF89a\x01\0\x01\0\0\0\0;", 400, "not_an_image"),
            ("empty", b"", 400, "not_an_image"),
            ("cut", cut, 400, "not_an_image"),
            ("wide", &wide, 400, "too_many_pixels"),
            ("bomb", bomb.get_ref(), 400, "too_many_pixels"),
            ("long", &long, 413, "too_large"),
        ] {
            let (got, body) = put_form(&world, &id, "cover", form(&[("file", bytes)])).await;
            assert_eq!(
                (got.as_u16(), &body["code"]),
                (status, &json!(code)),
                "{what}: {body}"
            );
            assert_ne!(body["message"], "", "{what}");
        }
        let (status, _) = put_form(&world, &id, "cover", form(&[("file", &claimed)])).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        // The limit holds while reading, so a body of unknown length cannot pass it.
        let chunks = form(&[("file", &long)])
            .chunks(1 << 20)
            .map(|chunk| Ok::<_, std::io::Error>(chunk.to_vec()))
            .collect::<Vec<_>>();
        let body = Body::from_stream(futures_util::stream::iter(chunks));
        let request = put_request(&world, &id, "cover", body).await;
        let reply = world.app.send(request).await;
        assert_eq!(
            (reply.status, &reply.body["code"]),
            (StatusCode::PAYLOAD_TOO_LARGE, &json!("too_large"))
        );
        // Far too long is refused by its declared length alone.
        long.resize(9 * 1024 * 1024, 0);
        let (status, _) = put_form(&world, &id, "cover", form(&[("file", &long)])).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);

        for (what, body) in [
            ("no field", form(&[])),
            ("another name", form(&[("image", &good)])),
            ("two files", form(&[("file", &good), ("file", &good)])),
            ("no form", b"plain".to_vec()),
        ] {
            let (status, body) = put_form(&world, &id, "cover", body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{what}: {body}");
        }
        assert_eq!(game(&world, &id).await, before);
        assert_eq!(upload_count(&world).await, 1);

        // Neither the name nor anything besides the pixels is stored.
        let mut marked = good.clone();
        let payload = b"Exif\0\0GWMARKER";
        let mut exif = vec![0xFF, 0xE1];
        exif.extend_from_slice(&u16::try_from(payload.len() + 2).unwrap().to_be_bytes());
        exif.extend_from_slice(payload);
        marked.splice(2..2, exif);
        marked.extend_from_slice(b"GWMARKER<script>");
        let view = upload(&world, &id, "cover", &marked).await;
        assert!(!view.to_string().contains("GWNAME"));
        let url = view["cover_image"]["url"].as_str().unwrap();
        let (_, headers, bytes) = load(&world, url, None).await;
        assert_eq!(headers[header::CONTENT_TYPE], "image/jpeg");
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert!(!bytes.windows(8).any(|w| w == b"GWMARKER"));
        assert_eq!(looks(&bytes), ((20, 30), 1));
        let etag = headers[header::ETAG].to_str().unwrap();
        assert_eq!(
            load(&world, url, Some(etag)).await.0,
            StatusCode::NOT_MODIFIED
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_catalog_managers_change_images_and_never_across_sites() {
    with_each_backend(|db, _| async move {
        let (world, _settings, _) = rigged(db).await;
        let id = create(
            &world,
            json!({ "name": "Guarded", "source_kind": "manual", "supports_linux": true }),
        )
        .await;
        let before = upload(&world, &id, "cover", &jpeg((20, 30), GREEN)).await;
        let leak = |path: String| -> &'static str { Box::leak(path.into_boxed_str()) };
        let path = leak(format!("{GAMES}/{id}/images/cover"));
        let row = |method, path, who, expect| case(method, path, who, Relation::Own, expect);
        let mut cases = Vec::new();
        for (who, expect) in [
            (Who::Operator, StatusCode::FORBIDDEN),
            (Who::Owner, StatusCode::FORBIDDEN),
            (Who::Unrelated, StatusCode::FORBIDDEN),
            (Who::ServiceAccount, StatusCode::FORBIDDEN),
            (Who::Anonymous, StatusCode::UNAUTHORIZED),
            (Who::Disabled, StatusCode::UNAUTHORIZED),
            // The harness sends JSON, so an admin gets past the gate and is told to send a form.
            (Who::Admin, StatusCode::BAD_REQUEST),
        ] {
            cases.push(row(Method::PUT, path, who, expect).with_body(|_| json!({})));
            if who != Who::Admin {
                cases.push(row(Method::DELETE, path, who, expect));
            }
        }
        for path in [
            format!("{GAMES}/{id}/images/hero"),
            format!("{GAMES}/{id}/images/..%2Fcover"),
            format!("{GAMES}/00000000-0000-7000-8000-00000000dead/images/cover"),
        ] {
            let path = leak(path);
            for method in [Method::PUT, Method::DELETE] {
                let missing = row(method, path, Who::Admin, StatusCode::NOT_FOUND);
                cases.push(missing.with_body(|_| json!({})));
            }
        }
        authz_cases(&world, &cases).await;

        // A page of another site can send a form, but not the header, and its origin shows.
        let body = || Body::from(form(&[("file", &jpeg((20, 30), RED))]));
        for (remove, add) in [
            (Some("x-gw-csrf"), None),
            (None, Some((header::ORIGIN, "https://evil.example.test"))),
            (
                None,
                Some(("sec-fetch-site".parse().unwrap(), "cross-site")),
            ),
        ] {
            for method in [Method::PUT, Method::DELETE] {
                let mut request = put_request(&world, &id, "cover", body()).await;
                *request.method_mut() = method.clone();
                if let Some(name) = remove {
                    request.headers_mut().remove(name);
                }
                if let Some((name, value)) = &add {
                    request
                        .headers_mut()
                        .insert(name.clone(), value.parse().unwrap());
                }
                let reply = world.app.send(request).await;
                assert_eq!(
                    reply.status,
                    StatusCode::FORBIDDEN,
                    "{method} {remove:?} {add:?}"
                );
            }
        }
        assert_eq!(game(&world, &id).await, before);
        let back = reset(&world, &id, "cover").await;
        assert_eq!(back["cover_image"]["url"], Value::Null);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pause_that_steam_wants_ends_with_the_run_and_counts_as_no_answer() {
    with_each_backend(|db, _| async move {
        let (world, settings, stub) = rigged(db).await;
        stub.app(10, &[("header", "header.jpg", jpeg(HEADER, RED))]);
        stub.parents.lock().unwrap().insert(21, 10);
        // A game with a Steam app, and one where only its server is known.
        for app in [Some(10), None] {
            let name = format!("Game {app:?}");
            let server = app.map_or(21, |_| 11);
            let id = create(
                &world,
                json!({ "name": name, "source_kind": "steam", "supports_linux": true,
                    "steam_app_id": app, "steam_server_app_id": server }),
            )
            .await;
            stub.take_seen();
            stub.busy.store(true, Ordering::SeqCst);
            let run = async |wait: Duration| {
                let cancel = CancellationToken::new();
                let progress = gw_server::jobs::Progress::detached();
                let refresh = RefreshRun {
                    db: &world.app.db,
                    settings: Some(&settings),
                    cancel: &cancel,
                    progress: &progress,
                    now: Timestamp::now(),
                    deadline: Instant::now() + wait,
                };
                let images = &world.app.state.game_images;
                tokio::time::timeout(Duration::from_mins(1), images.refresh(&refresh))
                    .await
                    .expect("the run ends at its deadline")
                    .unwrap()
            };
            let report = run(Duration::from_secs(2)).await;
            assert!(report.unanswered, "{app:?}: {report}");
            assert_eq!(stub.take_seen(), ["busy"], "{app:?}");

            stub.busy.store(false, Ordering::SeqCst);
            let report = run(Duration::from_mins(1)).await;
            assert!(!report.unanswered, "{app:?}: {report}");
            let shown = game(&world, &id).await;
            assert_ne!(shown["header_image"], Value::Null, "{app:?}");
            let path = format!("{GAMES}/{id}");
            send(&world, Who::Admin, Method::DELETE, &path, None).await;
        }
    })
    .await;
}
