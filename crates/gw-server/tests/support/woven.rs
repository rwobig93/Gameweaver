//! Shared set-up for Woven enrollment tests: a seeded world with secrets, settings, a public
//! Woven host and the Woven state attached, plus helpers that call the Woven listener routes
//! directly and build CSRs.
//!
//! Declared once in `tests/it/main.rs` as `woven_support`, next to the auth, authz and harness
//! support modules it uses.
#![allow(dead_code, unreachable_pub, clippy::unwrap_used, clippy::expect_used)]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use gw_db::Db;
use gw_db::repo::game_files::{GameFileRepo, GameFileRow, SqlGameFileRepo};
use gw_db::repo::hosts::{HostRepo, HostRow, SqlHostRepo};
use gw_db::repo::secrets::SqlSecretRepo;
use gw_server::auth::{now, timestamp};
use gw_server::crypto::{self, KekLocator, SecretStore};
use gw_server::settings::{Settings, SettingsRegistry};
use gw_server::woven::enroll::ENROLL_PATH;
use gw_server::woven::hosts::{PeerRejection, WovenPeer, authenticate_peer};
use rcgen::{CertificateParams, KeyPair, PKCS_ECDSA_P256_SHA256};
use rustls::RootCertStore;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::auth_support::{Call, Reply, TestApp};
use crate::authz::{Who, World};

pub const ENROLLMENTS: &str = "/api/v1/hosts/enrollments";
pub const PUBLIC_HOST: &str = "woven.test";

pub async fn store_for(db: &Db, dir: &std::path::Path) -> SecretStore {
    let repo = SqlSecretRepo::new(db.clone());
    let locator = KekLocator {
        configured: None,
        credentials_dir: None,
        docker_secret: None,
        default_path: KekLocator::default_path_in(dir),
    };
    let loaded = crypto::load_or_create_with(&locator, dir, &repo)
        .await
        .unwrap();
    SecretStore::new(repo, loaded.kek)
}

/// A seeded world with secrets, settings, a public Woven host and the Woven state attached.
/// The world's own and other hosts exist in the database, owned as the world says.
pub async fn rig(db: Db) -> (World, Arc<Settings>) {
    let mut world = World::new(db.clone()).await;
    let store = store_for(&db, world.app.dir.path()).await;
    let settings = Settings::load(
        db.clone(),
        Arc::new(store.clone()),
        Arc::clone(&world.app.state.events),
        SettingsRegistry::production().build().unwrap(),
        Vec::new(),
    )
    .await
    .unwrap();
    let mut state = world
        .app
        .state
        .clone()
        .with_secrets(store)
        .with_settings(Arc::clone(&settings));
    let mut config = (*state.config).clone();
    config.woven.public_host = Some(PUBLIC_HOST.into());
    state.config = Arc::new(config);
    world.app.state = gw_server::woven::start(state).await.unwrap();
    for (id, owner) in [
        (world.entities.host_own.clone(), world.owner.0.id.clone()),
        (
            world.entities.host_other.clone(),
            world.other_owner.0.id.clone(),
        ),
    ] {
        insert_host(&db, &id, &owner).await;
    }
    (world, settings)
}

pub async fn insert_host(db: &Db, id: &str, owner: &str) {
    let row = HostRow {
        id: id.to_owned(),
        name: format!("host-{}", &id[..8]),
        owner_id: Some(owner.to_owned()),
        enabled: true,
        os: "linux".into(),
        arch: "x86_64".into(),
        woven_version: "0.1.0".into(),
        last_seen_at: None,
        created_at: timestamp(now()),
    };
    let repo = SqlHostRepo::new(db.clone());
    db.tx(move |tx| Box::pin(async move { repo.create_in(tx, &row).await }))
        .await
        .unwrap();
}

pub fn woven_router(world: &World) -> Router {
    gw_server::woven::enroll::routes().with_state(world.app.state.clone())
}

/// Send a raw body to a Woven route from `ip`, optionally as an authenticated peer.
pub async fn woven_raw(
    world: &World,
    path: &str,
    body: Vec<u8>,
    ip: u8,
    peer: Option<WovenPeer>,
) -> Reply {
    let mut request = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap();
    request.extensions_mut().insert(ConnectInfo(SocketAddr::new(
        IpAddr::V4(Ipv4Addr::new(198, 51, 100, ip)),
        50000,
    )));
    if let Some(peer) = peer {
        request.extensions_mut().insert(peer);
    }
    let response = woven_router(world).oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    Reply {
        status,
        headers,
        body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    }
}

pub async fn woven(
    world: &World,
    path: &str,
    body: &Value,
    ip: u8,
    peer: Option<WovenPeer>,
) -> Reply {
    woven_raw(world, path, body.to_string().into_bytes(), ip, peer).await
}

pub fn csr_with(alg: &'static rcgen::SignatureAlgorithm) -> String {
    let key = KeyPair::generate_for(alg).unwrap();
    CertificateParams::default()
        .serialize_request(&key)
        .unwrap()
        .pem()
        .unwrap()
}

pub fn csr() -> String {
    csr_with(&PKCS_ECDSA_P256_SHA256)
}

pub fn enroll_body(token: &str, csr_pem: &str) -> Value {
    json!({
        "token": token,
        "csr_pem": csr_pem,
        "hostname": "game-box-1",
        "os": "linux",
        "arch": "x86_64",
        "woven_version": "0.1.0",
    })
}

/// Create an enrollment token through the API as `cookie`; returns the reply.
pub async fn create_token(app: &TestApp, cookie: &str, body: Value) -> Reply {
    app.send(Call::post(ENROLLMENTS).cookie(cookie).json(body).build())
        .await
}

pub async fn admin_token(world: &World) -> (String, Value) {
    let cookie = world.session_for(Who::Admin).await.unwrap();
    let reply = create_token(&world.app, &cookie, json!({ "label": "rack 3" })).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{reply:?}");
    (reply.body["token"].as_str().unwrap().to_owned(), reply.body)
}

/// Enroll a host with a fresh admin token; returns the response body.
pub async fn enroll_host(world: &World, ip: u8) -> Value {
    let (token, _) = admin_token(world).await;
    let reply = woven(world, ENROLL_PATH, &enroll_body(&token, &csr()), ip, None).await;
    assert_eq!(reply.status, StatusCode::OK, "{reply:?}");
    reply.body
}

pub fn leaf(pem: &str) -> CertificateDer<'static> {
    CertificateDer::from_pem_slice(pem.as_bytes()).unwrap()
}

pub fn roots(bundle_pem: &str) -> Arc<RootCertStore> {
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(bundle_pem.as_bytes()) {
        roots.add(cert.unwrap()).unwrap();
    }
    Arc::new(roots)
}

pub fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

pub async fn peer_of(world: &World, cert_pem: &str) -> Result<WovenPeer, PeerRejection> {
    authenticate_peer(world.db(), leaf(cert_pem).as_ref(), now()).await
}

pub async fn exec(db: &Db, sqlite: &str, pg: &str, a: &str, b: &str) {
    match db {
        Db::Sqlite(p) => {
            sqlx::query(sqlx::AssertSqlSafe(sqlite.to_owned()))
                .bind(a)
                .bind(b)
                .execute(&p.writer)
                .await
                .unwrap();
        }
        Db::Postgres(p) => {
            sqlx::query(sqlx::AssertSqlSafe(pg.to_owned()))
                .bind(a)
                .bind(b)
                .execute(&p.pool)
                .await
                .unwrap();
        }
    }
}

/// Make certificate `serial` look issued `days` ago, keeping its 90-day lifetime.
pub async fn age_cert(db: &Db, serial: &str, days: i64) {
    let issued = now() - time::Duration::days(days);
    for (sqlite, pg, value) in [
        (
            "UPDATE woven_certs SET issued_at = ? WHERE serial = ?",
            "UPDATE woven_certs SET issued_at = $1 WHERE serial = $2",
            timestamp(issued),
        ),
        (
            "UPDATE woven_certs SET not_after = ? WHERE serial = ?",
            "UPDATE woven_certs SET not_after = $1 WHERE serial = $2",
            timestamp(issued + time::Duration::days(90)),
        ),
    ] {
        exec(db, sqlite, pg, &value, serial).await;
    }
}

/// Record a current `binary` file of `game_id` so installs of the manual game can be planned.
/// Only the row exists; tests that download the file write it themselves.
pub async fn add_game_file(db: &Db, game_id: &str) -> GameFileRow {
    add_file(db, game_id, |_| {}).await
}

/// The same with a `change` to the file.
pub async fn add_file(
    db: &Db,
    game_id: &str,
    change: impl FnOnce(&mut GameFileRow),
) -> GameFileRow {
    let id = gw_db::new_id();
    let mut row = GameFileRow {
        id: id.clone(),
        game_id: game_id.to_owned(),
        version: "1.0.0".into(),
        os: String::new(),
        filename: "server.bin".into(),
        format: "binary".into(),
        size: 1024,
        sha256: "ab".repeat(32),
        storage_path: format!("files/{game_id}/{id}"),
        uploaded_by: None,
        created_at: timestamp(now()),
        is_current: true,
        notes: String::new(),
    };
    change(&mut row);
    let (repo, insert) = (SqlGameFileRepo::new(db.clone()), row.clone());
    db.tx(move |tx| Box::pin(async move { repo.create_in(tx, &insert).await }))
        .await
        .unwrap();
    row
}
