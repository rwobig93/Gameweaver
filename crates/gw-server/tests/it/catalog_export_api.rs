//! Catalog sharing: the changes window, partial export, import with per-game rejection and
//! dry run, extra-argument stripping, the upstream job's signature handling and the allow and
//! deny rows of every route.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::servers_manual_install::insert_server;
use crate::{auth_support, authz, harness, woven_support};

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use auth_support::Call;
use authz::{Case, Ctx, Relation, Who, World, authz_cases, case};
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};
use axum::Router;
use axum::extract::State;
use axum::http::{Method, StatusCode};
use axum::routing::get;
use gw_common::net::{HostAllowlist, NetClientBuilder, SharedAllowlist};
use gw_db::Db;
use gw_db::repo::games::{GameManager, GameQuery, GameRepo, GameRow, GameSort, SqlGameRepo};
use gw_db::repo::profiles::{ProfileRepo, SqlProfileRepo};
use gw_server::auth::{now, timestamp};
use gw_server::catalog::export::{Exporter, ImportReport, Importer, RawBundle};
use gw_server::catalog::upstream_job::{MinisignKey, UpstreamError, UpstreamSync};
use gw_server::notifications::Notifier;
use gw_server::settings::Settings;
use harness::with_each_backend;
use serde_json::{Value, json};
use woven_support::rig;

const BASE: &str = "/api/v1/catalog";
const OLD: &str = "2020-01-01T00:00:00.000Z";

fn definition() -> Value {
    json!({
        "schema_version": 1,
        "resources": [{
            "key": "game-ini", "kind": "config_file", "content": "ini",
            "path_linux": "Config/Game.ini",
            "items": [{ "category": "Server", "key": "Name", "value": "{{gw.server_name}}" }]
        }],
        "launch": [{ "key": "server", "executable": "bin/server", "args": ["-port", "{{gw.game_port}}"] }],
        "ports": { "ports": [{ "role": "game", "protocol": "udp" }] }
    })
}

fn with_extra_args(extra: &[&str]) -> Value {
    let mut document = definition();
    document["launch"][0]["extra_args"] = json!(extra);
    document
}

fn manual(slug: &str, name: &str, profile: Option<&Value>) -> Value {
    json!({
        "slug": slug, "name": name, "source_kind": "manual",
        "metadata": { "description": "Shared", "supports_linux": true, "genres": ["Survival"] },
        "default_profile": profile,
    })
}

/// One of several servers of the game 1250, on one system.
fn sibling(slug: &str, name: &str, server_app_id: i64, system: &str) -> Value {
    let mut game = steam(slug, name, server_app_id);
    game["steam_app_id"] = json!(1250);
    game["metadata"] = json!({ format!("supports_{system}"): true });
    game
}

fn steam(slug: &str, name: &str, server_app_id: i64) -> Value {
    json!({
        "slug": slug, "name": name, "source_kind": "steam",
        "steam_app_id": server_app_id - 1, "steam_server_app_id": server_app_id,
        "metadata": { "supports_windows": true, "supports_linux": true },
    })
}

fn bundle(games: &[Value]) -> Value {
    json!({
        "format": "gameweaver-catalog", "schema_version": 1,
        "generated_at": "2026-01-01T00:00:00.000Z", "source_instance": "test", "games": games,
    })
}

fn row(slug: &str, updated_at: &str) -> GameRow {
    GameRow {
        id: gw_db::new_id(),
        name: slug.to_owned(),
        slug: slug.to_owned(),
        description: String::new(),
        source_kind: "manual".to_owned(),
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
        created_at: updated_at.to_owned(),
        updated_at: updated_at.to_owned(),
        developers: "[]".to_owned(),
        publishers: "[]".to_owned(),
        genres: "[]".to_owned(),
    }
}

async fn insert(db: &Db, game: GameRow) {
    let repo = SqlGameRepo::new(db.clone());
    db.tx(move |tx| Box::pin(async move { repo.create_in(tx, &game).await }))
        .await
        .unwrap();
}

async fn games(db: &Db) -> Vec<GameRow> {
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

async fn call(
    world: &World,
    who: Who,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut call = Call::new(method, path).ip(91);
    if let Some(cookie) = world.session_for(who).await {
        call = call.cookie(&cookie);
    }
    if let Some(body) = body {
        call = call.json(body);
    }
    let reply = world.app.send(call.build()).await;
    (reply.status, reply.body)
}

fn slugs(body: &Value) -> Vec<String> {
    body["games"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["slug"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn changes_default_to_the_last_26_hours() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        insert(&db, row("ancient", OLD)).await;
        insert(
            &db,
            row("recent", &timestamp(now() - time::Duration::hours(2))),
        )
        .await;
        insert(
            &db,
            row("edge", &timestamp(now() - time::Duration::hours(30))),
        )
        .await;
        let (status, body) = call(
            &world,
            Who::Admin,
            Method::GET,
            &format!("{BASE}/changes"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["format"], "gameweaver-catalog");
        assert_eq!(body["schema_version"], 1);
        assert_eq!(slugs(&body), ["recent"]);
        let (_, wide) = call(
            &world,
            Who::Admin,
            Method::GET,
            &format!("{BASE}/changes?since=2019-01-01T00:00:00Z"),
            None,
        )
        .await;
        assert_eq!(slugs(&wide), ["ancient", "edge", "recent"]);
        let (status, _) = call(
            &world,
            Who::Admin,
            Method::GET,
            &format!("{BASE}/changes?since=yesterday"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (_, some) = call(
            &world,
            Who::Admin,
            Method::GET,
            &format!("{BASE}/export?games=edge,missing"),
            None,
        )
        .await;
        assert_eq!(slugs(&some), ["edge"]);
        let (_, all) = call(
            &world,
            Who::Admin,
            Method::GET,
            &format!("{BASE}/export"),
            None,
        )
        .await;
        assert_eq!(slugs(&all).len(), 3);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_invalid_definition_rejects_only_its_game() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        let mut broken = definition();
        broken["resources"][0]["path_linux"] = json!("../outside.ini");
        let upload = bundle(&[
            steam("steam-one", "Steam One", 101),
            manual("with-profile", "With Profile", Some(&definition())),
            manual("broken", "Broken", Some(&broken)),
            json!({ "slug": "Not A Slug", "name": "Bad", "source_kind": "manual" }),
        ]);
        let dry = format!("{BASE}/import?dry_run=true");
        let (status, report) =
            call(&world, Who::Admin, Method::POST, &dry, Some(upload.clone())).await;
        assert_eq!(status, StatusCode::OK, "{report}");
        let names = |key: &str| -> Vec<String> {
            report[key]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| e["slug"].as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(report["dry_run"], true);
        assert_eq!(names("new"), ["steam-one", "with-profile"]);
        assert_eq!(names("rejected"), ["broken", "Not A Slug"]);
        assert!(
            report["rejected"][0]["reasons"][0]
                .as_str()
                .unwrap()
                .contains("default_profile")
        );
        assert!(games(&db).await.is_empty(), "a dry run writes nothing");

        let (status, report) = call(
            &world,
            Who::Admin,
            Method::POST,
            &format!("{BASE}/import"),
            Some(upload.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{report}");
        assert_eq!(report["new"].as_array().unwrap().len(), 2);
        let stored = games(&db).await;
        assert_eq!(stored.len(), 2);
        let with = stored.iter().find(|g| g.slug == "with-profile").unwrap();
        assert!(with.default_profile_id.is_some());

        let (_, again) = call(
            &world,
            Who::Admin,
            Method::POST,
            &format!("{BASE}/import"),
            Some(upload),
        )
        .await;
        assert_eq!(again["unchanged"].as_array().unwrap().len(), 2, "{again}");
        assert_eq!(again["new"], json!([]));

        let changed = bundle(&[
            steam("renamed-slug", "Steam Renamed", 101),
            manual("with-profile", "With Profile", Some(&with_extra_args(&[]))),
        ]);
        let (_, report) = call(
            &world,
            Who::Admin,
            Method::POST,
            &format!("{BASE}/import"),
            Some(changed),
        )
        .await;
        assert_eq!(
            report["updated"][0]["slug"], "steam-one",
            "matched by steam ids: {report}"
        );
        assert_eq!(report["updated"][0]["changed"], json!(["name"]));
        assert_eq!(report["unchanged"][0]["slug"], "with-profile");
        let names: Vec<String> = games(&db).await.into_iter().map(|g| g.name).collect();
        assert_eq!(names, ["Steam Renamed", "With Profile"]);

        let wrong_format = json!({ "format": "other", "schema_version": 1, "games": [] });
        let (status, _) = call(
            &world,
            Who::Admin,
            Method::POST,
            &format!("{BASE}/import"),
            Some(wrong_format),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    })
    .await;
}

async fn stored_definition(db: &Db, slug: &str) -> Value {
    let game = games(db)
        .await
        .into_iter()
        .find(|g| g.slug == slug)
        .unwrap();
    let profile = SqlProfileRepo::new(db.clone())
        .default_for_game(&game.id)
        .await
        .unwrap()
        .unwrap();
    serde_json::from_str(&profile.definition_json).unwrap()
}

/// Import `games` as the upstream of the server with `settings` does.
pub(crate) async fn import_as_upstream(
    db: &Db,
    settings: Option<&Settings>,
    games: &[Value],
) -> ImportReport {
    let raw = RawBundle::parse(bundle(games).to_string().as_bytes(), 1 << 20).unwrap();
    Importer::from_settings(db.clone(), settings, false)
        .upstream()
        .import(raw, false)
        .await
        .unwrap()
}

async fn import_with(db: &Db, keep_extra_args: bool, games: &[Value]) {
    let raw = RawBundle::parse(bundle(games).to_string().as_bytes(), 1 << 20).unwrap();
    Importer::from_settings(db.clone(), None, keep_extra_args)
        .import(raw, false)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn extra_args_stay_out_unless_the_importer_may_manage_settings() {
    with_each_backend(|db, _| async move {
        let args = with_extra_args(&["-rawflag"]);
        import_with(&db, false, &[manual("stripped", "Stripped", Some(&args))]).await;
        assert!(
            stored_definition(&db, "stripped").await["launch"][0]
                .get("extra_args")
                .is_none()
        );

        import_with(&db, true, &[manual("kept", "Kept", Some(&args))]).await;
        assert_eq!(
            stored_definition(&db, "kept").await["launch"][0]["extra_args"],
            json!(["-rawflag"])
        );

        // An importer without the right never wipes what an admin set locally.
        import_with(&db, false, &[manual("kept", "Kept", Some(&definition()))]).await;
        assert_eq!(
            stored_definition(&db, "kept").await["launch"][0]["extra_args"],
            json!(["-rawflag"])
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn routes_allow_deny_and_enforce_the_public_switch() {
    with_each_backend(|db, _| async move {
        let (world, settings) = rig(db).await;
        let (ok, unauth, forbidden, invalid) = (
            StatusCode::OK,
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
            StatusCode::BAD_REQUEST,
        );
        let empty: fn(&Ctx) -> Value = |_| bundle(&[]);
        let row = |m: Method, p: &'static str, who: Who, expect: StatusCode| -> Case {
            case(m, p, who, Relation::Own, expect)
        };
        let (changes, export, bad_export, import, dry) = (
            "/api/v1/catalog/changes",
            "/api/v1/catalog/export",
            "/api/v1/catalog/export?games=Not%20A%20Slug",
            "/api/v1/catalog/import",
            "/api/v1/catalog/import?dry_run=true",
        );
        let mut cases: Vec<Case> = Vec::new();
        for path in [changes, export] {
            for (who, expect) in [
                (Who::Admin, ok),
                (Who::Operator, ok),
                (Who::Owner, ok),
                (Who::Unrelated, ok),
                (Who::ServiceAccount, ok),
                (Who::Anonymous, unauth),
                (Who::Disabled, unauth),
            ] {
                cases.push(row(Method::GET, path, who, expect));
            }
        }
        cases.push(row(Method::GET, bad_export, Who::Admin, invalid));
        cases.push(row(Method::GET, bad_export, Who::Anonymous, unauth));
        for path in [import, dry] {
            cases.push(row(Method::POST, path, Who::Admin, ok).with_body(empty));
            for (who, expect) in [
                (Who::Operator, forbidden),
                (Who::Owner, forbidden),
                (Who::Unrelated, forbidden),
                (Who::ServiceAccount, forbidden),
                (Who::Anonymous, unauth),
                (Who::Disabled, unauth),
            ] {
                cases.push(row(Method::POST, path, who, expect).with_body(empty));
            }
        }
        authz_cases(&world, &cases).await;

        set_public(&settings, true).await;
        let anonymous = |path: &'static str| Call::get(path).ip(92).build();
        for path in [changes, export] {
            assert_eq!(
                world.app.send(anonymous(path)).await.status,
                StatusCode::OK,
                "{path}"
            );
        }
        let body = world
            .app
            .send(Call::post(import).ip(92).json(bundle(&[])).build())
            .await;
        assert_eq!(body.status, unauth, "import never opens up");
        set_public(&settings, false).await;
        assert_eq!(world.app.send(anonymous(changes)).await.status, unauth);
    })
    .await;
}

async fn set_public(settings: &Settings, on: bool) {
    let change = BTreeMap::from([("catalog.public_export".to_owned(), json!(on))]);
    let prepared = settings.prepare(&change).map_err(|_| ()).unwrap();
    settings.apply(prepared, None).await.unwrap();
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64(bytes: &[u8]) -> String {
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |acc, (i, b)| acc | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(B64[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Signs like minisign with a throwaway key.
pub(crate) struct Signer {
    pair: Ed25519KeyPair,
    id: [u8; 8],
}

impl Signer {
    pub(crate) fn new(id: u8) -> Self {
        let rng = SystemRandom::new();
        let pair = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        Self {
            pair: Ed25519KeyPair::from_pkcs8(pair.as_ref()).unwrap(),
            id: [id; 8],
        }
    }

    pub(crate) fn public_key(&self) -> String {
        let mut raw = b"Ed".to_vec();
        raw.extend_from_slice(&self.id);
        raw.extend_from_slice(self.pair.public_key().as_ref());
        format!("untrusted comment: test key\n{}\n", base64(&raw))
    }

    /// A minisign signature file in the legacy format, which signs the message itself.
    pub(crate) fn sign(&self, body: &[u8]) -> String {
        let sig = self.pair.sign(body);
        let mut raw = b"Ed".to_vec();
        raw.extend_from_slice(&self.id);
        raw.extend_from_slice(sig.as_ref());
        let comment = "timestamp:1";
        let mut signed = sig.as_ref().to_vec();
        signed.extend_from_slice(comment.as_bytes());
        let global = self.pair.sign(&signed);
        format!(
            "untrusted comment: signature\n{}\ntrusted comment: {comment}\n{}\n",
            base64(&raw),
            base64(global.as_ref())
        )
    }
}

#[derive(Clone)]
struct Mock(Arc<Mutex<(Vec<u8>, String)>>);

async fn serve(mock: &Mock) -> String {
    async fn changes(State(mock): State<Mock>) -> Vec<u8> {
        mock.0.lock().unwrap().0.clone()
    }
    async fn signature(State(mock): State<Mock>) -> String {
        mock.0.lock().unwrap().1.clone()
    }
    let app = Router::new()
        .route("/gw/changes", get(changes))
        .route("/gw/changes.minisig", get(signature))
        .with_state(mock.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/gw", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

fn upstream(world: &World) -> UpstreamSync {
    let (list, _) = HostAllowlist::parse(&["127.0.0.0/8"]);
    let allow = SharedAllowlist::new(list);
    UpstreamSync::with_builder(
        world.db().clone(),
        None,
        Arc::clone(&world.app.state.events),
        NetClientBuilder::new(allow.clone()),
        allow,
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn the_upstream_imports_signed_bundles_and_refuses_bad_signatures() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        let signer = Signer::new(7);
        let key = MinisignKey::parse(&signer.public_key()).unwrap();
        let body = bundle(&[manual(
            "from-upstream",
            "From Upstream",
            Some(&definition()),
        )])
        .to_string()
        .into_bytes();
        let mock = Mock(Arc::new(Mutex::new((body.clone(), signer.sign(&body)))));
        let base = serve(&mock).await;
        let sync = upstream(&world);

        // A signature over other data, and one from another key, import nothing.
        for forged in [signer.sign(b"something else"), Signer::new(7).sign(&body)] {
            mock.0.lock().unwrap().1 = forged;
            let result = sync.fetch_and_import(&base, Some(&key), OLD).await;
            assert!(
                matches!(result, Err(UpstreamError::BadSignature(_))),
                "{result:?}"
            );
            assert_eq!(games(&db).await.len(), 0);
        }
        let notes = Notifier::new(db.clone(), Arc::clone(&world.app.state.events))
            .list(&world.admin.0.id, false, None, None)
            .await
            .unwrap();
        assert_eq!(notes.items.len(), 2, "one notification per refusal");
        assert_eq!(notes.items[0].title, "Catalog upstream refused");

        mock.0.lock().unwrap().1 = signer.sign(&body);
        let report = sync.fetch_and_import(&base, Some(&key), OLD).await.unwrap();
        assert_eq!(report.new.len(), 1, "{report:?}");
        assert!(games(&db).await.iter().any(|g| g.slug == "from-upstream"));

        // Without a configured key the bundle is imported unsigned.
        mock.0.lock().unwrap().0 = bundle(&[manual("unsigned", "Unsigned", None)])
            .to_string()
            .into_bytes();
        let report = sync.fetch_and_import(&base, None, OLD).await.unwrap();
        assert_eq!(report.new[0].slug, "unsigned");
    })
    .await;
}

/// Test vector of the minisign-verify crate: an SLH-DSA key and its signature of `test`.
const SLH_DSA_KEY: &str = "U0wBI0VniavN7yAhIiMkJSYnKCkqKywtLi+ZDOYph5KxKIRqjko6aJVM";
const SLH_DSA_SIGNATURE: &str = include_str!("../support/slh-dsa-sha2-128s.minisig");

#[tokio::test(flavor = "multi_thread")]
async fn the_upstream_accepts_slh_dsa_signatures() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        let key = MinisignKey::parse(SLH_DSA_KEY).unwrap();
        // The signed body is not a bundle, so a verified signature ends in a refusal of the
        // content; a rejected signature would end in `BadSignature` instead.
        let mock = Mock(Arc::new(Mutex::new((
            b"test".to_vec(),
            SLH_DSA_SIGNATURE.to_owned(),
        ))));
        let base = serve(&mock).await;
        let sync = upstream(&world);
        let result = sync.fetch_and_import(&base, Some(&key), OLD).await;
        assert!(
            matches!(result, Err(UpstreamError::Refused(_))),
            "{result:?}"
        );

        mock.0.lock().unwrap().0 = b"Test".to_vec();
        let result = sync.fetch_and_import(&base, Some(&key), OLD).await;
        assert!(
            matches!(result, Err(UpstreamError::BadSignature(_))),
            "{result:?}"
        );
        assert_eq!(games(&db).await.len(), 0);
    })
    .await;
}

/// A valid bundle padded with trailing whitespace to `size` bytes.
fn padded_bundle(size: usize) -> Vec<u8> {
    let mut body = bundle(&[manual("padded", "Padded", None)])
        .to_string()
        .into_bytes();
    body.resize(size, b' ');
    body
}

async fn post_raw(world: &World, path: &str, body: Vec<u8>) -> StatusCode {
    let cookie = world.session_for(Who::Admin).await.unwrap();
    let mut request = Call::post(path).ip(92).cookie(&cookie).build();
    request.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/json"),
    );
    *request.body_mut() = axum::body::Body::from(body);
    world.app.send(request).await.status
}

#[tokio::test(flavor = "multi_thread")]
async fn imports_accept_bodies_up_to_the_import_limit_only() {
    const MIB: usize = 1024 * 1024;
    with_each_backend(|db, _| async move {
        let (world, settings) = rig(db).await;
        let dry = format!("{BASE}/import?dry_run=true");

        // Over the 2 MiB global body limit, under the 16 MiB import limit.
        assert_eq!(
            post_raw(&world, &dry, padded_bundle(3 * MIB)).await,
            StatusCode::OK
        );

        let change = BTreeMap::from([("catalog.max_import_bytes".to_owned(), json!(4 * MIB))]);
        let prepared = settings.prepare(&change).map_err(|_| ()).unwrap();
        settings.apply(prepared, None).await.unwrap();
        assert_eq!(
            post_raw(&world, &dry, padded_bundle(3 * MIB)).await,
            StatusCode::OK
        );
        assert_eq!(
            post_raw(&world, &dry, padded_bundle(5 * MIB)).await,
            StatusCode::PAYLOAD_TOO_LARGE
        );

        // Every other route keeps the global limit.
        assert_eq!(
            post_raw(&world, "/api/v1/games", padded_bundle(3 * MIB)).await,
            StatusCode::PAYLOAD_TOO_LARGE
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn two_servers_of_one_game_stay_two_games() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        let import = format!("{BASE}/import");
        let send = |games: Vec<Value>| {
            let (world, import) = (&world, &import);
            async move {
                let (status, report) = call(
                    world,
                    Who::Admin,
                    Method::POST,
                    import,
                    Some(bundle(&games)),
                )
                .await;
                assert_eq!(status, StatusCode::OK, "{report}");
                report
            }
        };
        let pair = vec![
            sibling(
                "killing-floor-linux",
                "Killing Floor (Linux)",
                215_360,
                "linux",
            ),
            sibling(
                "killing-floor-windows",
                "Killing Floor (Windows)",
                215_350,
                "windows",
            ),
        ];
        let report = send(pair.clone()).await;
        assert_eq!(report["new"].as_array().unwrap().len(), 2, "{report}");

        // What is exported comes back unchanged.
        let (_, exported) = call(
            &world,
            Who::Admin,
            Method::GET,
            &format!("{BASE}/export"),
            None,
        )
        .await;
        let exported = exported["games"].as_array().unwrap().clone();
        assert_eq!(exported.len(), 2);
        let report = send(exported).await;
        assert_eq!(report["unchanged"].as_array().unwrap().len(), 2, "{report}");

        // The server app decides, even when the slug is the one of the other entry.
        let report = send(vec![sibling(
            "killing-floor-linux",
            "KF Windows",
            215_350,
            "windows",
        )])
        .await;
        assert_eq!(
            report["updated"][0]["slug"], "killing-floor-windows",
            "{report}"
        );
        assert_eq!(report["updated"][0]["changed"], json!(["name"]));

        // An unknown server app never takes over the entry that has its slug.
        let other = || vec![sibling("killing-floor-linux", "KF Other", 999, "windows")];
        let report = send(other()).await;
        assert_eq!(
            report["new"][0]["slug"], "killing-floor-linux-999",
            "{report}"
        );
        assert!(
            report["new"][0]["warnings"][0]
                .as_str()
                .unwrap()
                .contains("another server app")
        );
        let report = send(other()).await;
        assert_eq!(report["unchanged"].as_array().unwrap().len(), 1, "{report}");
        let stored = games(&db).await;
        let linux = stored
            .iter()
            .find(|g| g.slug == "killing-floor-linux")
            .unwrap();
        assert_eq!(linux.steam_server_app_id, Some(215_360));
        assert!(linux.supports_linux && !linux.supports_windows);

        // A game that no host could run is turned down and changes nothing.
        let mut nowhere = sibling("killing-floor-linux", "KF", 215_360, "linux");
        nowhere["metadata"] = json!({});
        let report = send(vec![nowhere]).await;
        assert!(
            report["rejected"][0]["reasons"][0]
                .as_str()
                .unwrap()
                .contains("at least one"),
            "{report}"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shared_game_keeps_its_license_question() {
    with_each_backend(|db, _| async move {
        const URL: &str = "https://example.com/license";
        let import = async |url: Option<&str>| {
            let mut game = manual("licensed", "Licensed", None);
            if let Some(url) = url {
                game["eula_url"] = json!(url);
            }
            let raw = RawBundle::parse(bundle(&[game]).to_string().as_bytes(), 1 << 20).unwrap();
            let importer = Importer::from_settings(db.clone(), None, false);
            serde_json::to_value(importer.import(raw, false).await.unwrap()).unwrap()
        };
        let exported = async || {
            let bundle = Exporter::new(db.clone()).export(None).await.unwrap();
            serde_json::to_value(bundle).unwrap()["games"][0].clone()
        };
        import(None).await;
        assert!(exported().await.get("eula_url").is_none());
        let report = import(Some(URL)).await;
        assert_eq!(report["updated"][0]["changed"], json!(["eula_url"]));
        assert_eq!(exported().await["eula_url"], URL);
        // A document of an earlier release does not know, and that takes nothing away.
        let report = import(None).await;
        assert_eq!(report["unchanged"].as_array().unwrap().len(), 1);
        assert_eq!(exported().await["eula_url"], URL);
        for bad in ["", "http://example.com/license"] {
            let report = import(Some(bad)).await;
            let reasons = report["rejected"][0]["reasons"].to_string();
            assert!(reasons.contains("eula_url"), "{report}");
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn files_of_servers_move_only_when_somebody_looks_at_the_import() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        let creates = |world: Option<&str>| {
            let mut definition = definition();
            if let Some(world) = world {
                definition["launch"].as_array_mut().unwrap().push(json!({
                    "key": "create", "executable": "bin/game", "args": ["--create", world],
                    "first_start": { "creates": world }
                }));
            }
            definition
        };
        let game = |name: &str, world: Option<&str>| manual("world", name, Some(&creates(world)));
        let made = async || {
            stored_definition(&db, "world").await["launch"][1]["first_start"]["creates"].clone()
        };

        let signed = |game: Value| bundle(&[game]).to_string().into_bytes();
        let mock = Mock(Arc::new(Mutex::new((
            signed(game("World", None)),
            String::new(),
        ))));
        let base = serve(&mock).await;
        let sync = upstream(&world);
        let run = async |game: Value| {
            mock.0.lock().unwrap().0 = signed(game);
            sync.fetch_and_import(&base, None, OLD).await.unwrap()
        };
        run(game("World", None)).await;
        // Without servers there is nothing to lose.
        run(game("World", Some("saves/one.zip"))).await;
        assert_eq!(made().await, "saves/one.zip");

        let id = games(&db)
            .await
            .into_iter()
            .find(|g| g.slug == "world")
            .unwrap()
            .id;
        insert_server(&db, &id, &world.entities.host_own, &world.owner.0.id).await;
        for _ in 0..2 {
            let report = run(game("Renamed", Some("saves/two.zip"))).await;
            let entry = report.held().next().unwrap();
            assert_eq!(entry.name, "Renamed");
            assert!(entry.held[0].contains("saves/two.zip"), "{entry:?}");
            assert!(report.summary().contains("1 held"));
            assert_eq!(made().await, "saves/one.zip");
        }
        // The rest of the game is up to date.
        assert!(games(&db).await.iter().any(|g| g.name == "Renamed"));

        // A person who imports a file sees it, before anything is written too.
        import_with(&db, false, &[manual("own", "Own", Some(&creates(None)))]).await;
        let own = games(&db)
            .await
            .into_iter()
            .find(|g| g.slug == "own")
            .unwrap()
            .id;
        insert_server(&db, &own, &world.entities.host_own, &world.owner.0.id).await;
        let file = bundle(&[manual("own", "Own", Some(&creates(Some("saves/two.zip"))))]);
        for dry_run in [true, false] {
            let raw = RawBundle::parse(file.to_string().as_bytes(), 1 << 20).unwrap();
            let report = Importer::from_settings(db.clone(), None, false)
                .import(raw, dry_run)
                .await
                .unwrap();
            let entry = &report.updated[0];
            assert_eq!(entry.changed, ["default_profile"]);
            assert_eq!(entry.held, Vec::<String>::new());
            assert!(entry.warnings[0].contains("saves/two.zip"), "{entry:?}");
        }
    })
    .await;
}

async fn unlink(db: &Db, slug: &str, new_slug: &str) {
    let repo = SqlGameRepo::new(db.clone());
    let mut row = games(db)
        .await
        .into_iter()
        .find(|g| g.slug == slug)
        .unwrap();
    new_slug.clone_into(&mut row.slug);
    db.tx(move |tx| {
        Box::pin(async move {
            repo.set_manager_in(tx, &row.id, &GameManager::local(), &row.updated_at)
                .await?;
            repo.update_in(tx, &row).await
        })
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_game_unlinked_from_the_upstream_gets_no_second_copy() {
    with_each_backend(|db, _| async move {
        let games_of = || [manual("shared", "Shared", Some(&definition()))];
        import_as_upstream(&db, None, &games_of()).await;
        unlink(&db, "shared", "mine").await;
        let before = games(&db).await;
        let report = import_as_upstream(&db, None, &games_of()).await;
        assert!(report.new.is_empty(), "{report:?}");
        assert!(
            report.rejected[0].reasons.concat().contains("unlinked"),
            "{report:?}"
        );
        assert_eq!(games(&db).await, before);

        // Another game of the upstream with its slug is not mistaken for it.
        let report = import_as_upstream(&db, None, &[manual("mine-too", "Mine Too", None)]).await;
        assert_eq!(report.new.len(), 1, "{report:?}");
    })
    .await;
}

/// Let somebody else change games while an import runs: adding `first` gives the default profile
/// of `second` another version and unlinks `third`.
async fn meddle(db: &Db) {
    let change = "UPDATE profiles SET version = version + 1 WHERE game_id = \
            (SELECT id FROM games WHERE slug = 'second'); \
        UPDATE games SET managed_by = 'local', catalog_entry_id = NULL, unlinked = TRUE \
            WHERE slug = 'third';";
    match db {
        Db::Sqlite(p) => {
            let sql = format!(
                "CREATE TRIGGER meddle AFTER INSERT ON games WHEN NEW.slug = 'first' \
                 BEGIN {change} END"
            );
            sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
                .execute(&p.writer)
                .await
                .unwrap();
        }
        Db::Postgres(p) => {
            let sql = format!(
                "CREATE FUNCTION meddle() RETURNS trigger LANGUAGE plpgsql AS \
                 $$ BEGIN {change} RETURN NEW; END $$; \
                 CREATE TRIGGER meddle AFTER INSERT ON games FOR EACH ROW \
                 WHEN (NEW.slug = 'first') EXECUTE FUNCTION meddle()"
            );
            sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
                .execute(&p.pool)
                .await
                .unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_game_that_changed_during_an_upstream_import_is_left_out_alone() {
    with_each_backend(|db, _| async move {
        let profile = |args: &[&str]| {
            let mut document = definition();
            document["launch"][0]["args"] = json!(args);
            document
        };
        let (old, new) = (profile(&["-old"]), profile(&["-new"]));
        let held = |name: &str, profile: &Value| {
            ["second", "third", "fourth"].map(|slug| {
                let mut game = manual(slug, &format!("{name} {slug}"), Some(profile));
                // Other texts too, which must not be half written.
                game["metadata"]["description"] = json!(name);
                game
            })
        };
        import_as_upstream(&db, None, &held("Old", &old)).await;
        meddle(&db).await;
        let mut all = vec![manual("first", "First", Some(&new))];
        all.extend(held("New", &new));
        let report = import_as_upstream(&db, None, &all).await;
        assert_eq!(report.skipped, ["New second", "New third"], "{report:?}");
        let slugs_of = |list: &[gw_server::catalog::export::ImportEntry]| {
            list.iter()
                .map(|entry| entry.slug.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(slugs_of(&report.new), ["first"]);
        assert_eq!(slugs_of(&report.updated), ["fourth"]);
        assert!(report.rejected.is_empty(), "{report:?}");
        assert!(
            report.summary().contains("2 skipped"),
            "{}",
            report.summary()
        );
        for (slug, args, text) in [
            ("first", "-new", "Shared"),
            ("second", "-old", "Old"),
            ("third", "-old", "Old"),
            ("fourth", "-new", "New"),
        ] {
            let stored = stored_definition(&db, slug).await;
            assert_eq!(stored["launch"][0]["args"], json!([args]), "{slug}");
            let all = games(&db).await;
            let game = all.iter().find(|game| game.slug == slug).unwrap();
            assert_eq!(game.description, text, "{slug}");
        }

        // The next run takes the game that only changed meanwhile.
        let report = import_as_upstream(&db, None, &all).await;
        assert_eq!(slugs_of(&report.updated), ["second"], "{report:?}");
        assert_eq!(report.skipped, [""; 0]);
    })
    .await;
}
