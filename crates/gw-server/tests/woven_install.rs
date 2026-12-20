//! First installs from the server: token-gated downloads on the Woven listener that do not use
//! up the enrollment token. The happy path and the refusals run against the real listener over
//! TLS 1.3 without a client certificate; the cap, the per-address window and the download
//! slots use the same routes in process, because those need many client addresses.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/auth.rs"]
mod auth_support;
#[path = "support/authz.rs"]
mod authz;
#[path = "../../gw-db/tests/harness.rs"]
mod harness;
#[path = "support/woven_session.rs"]
mod woven_session;
#[path = "support/woven.rs"]
mod woven_support;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use gw_db::repo::enroll_token_downloads::{EnrollTokenDownloadRepo, SqlEnrollTokenDownloadRepo};
use gw_db::repo::enroll_tokens::{EnrollTokenRepo, EnrollTokenRow, SqlEnrollTokenRepo};
use gw_server::auth::{OpaqueToken, now, timestamp};
use gw_server::woven::bundle::{BundledWoven, MANIFEST_FILE, SIGNATURE_FILE};
use gw_server::woven::enroll::ENROLL_PATH;
use gw_server::woven::install::{DOWNLOAD_CAP, INSTALL_LIMIT};
use gw_testkit::fake_woven::{Credentials, open_tls};
use gw_update::Scope;
use gw_update::manifest::{Artifact, ArtifactKey};
use harness::with_each_backend;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower::ServiceExt;
use woven_support::{admin_token, csr, enroll_body, exec, rig, woven};

use crate::authz::World;

const LINUX: &str = "x86_64-unknown-linux-musl";

fn sha(bytes: &[u8]) -> String {
    gw_common::hash::digest_reader(bytes, gw_common::hash::HashAlgorithm::Sha256)
        .unwrap()
        .to_hex()
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../gw-update/tests/fixtures/manifests")
            .join(name),
    )
    .unwrap()
}

/// The files of the test bundle: (key, file name, bytes).
fn files() -> Vec<(String, &'static str, Vec<u8>)> {
    vec![
        (
            format!("woven-tarball-{LINUX}"),
            "gameweaver-woven.tar.gz",
            b"woven tarball bytes".to_vec(),
        ),
        (
            "install-sh".to_owned(),
            "install.sh",
            b"#!/bin/sh\necho install\n".to_vec(),
        ),
        (
            format!("verifier-{LINUX}"),
            "gw-verify-linux",
            b"\x7fELF checker".to_vec(),
        ),
    ]
}

/// Load the world's bundle from a fresh dir holding the test files and the signed fixture
/// manifest bytes as its manifest and signature files.
async fn load_bundle(world: &World, corrupt: bool) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("woven-bundle");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join(MANIFEST_FILE), fixture("woven-bundle-1.3.0.json")).unwrap();
    std::fs::write(
        dir.join(SIGNATURE_FILE),
        fixture("woven-bundle-1.3.0.json.minisig2"),
    )
    .unwrap();
    let mut entries = Vec::new();
    for (key, name, bytes) in files() {
        std::fs::write(dir.join(name), &bytes).unwrap();
        let hash = if corrupt { sha(b"other") } else { sha(&bytes) };
        entries.push((
            ArtifactKey::parse(&key).unwrap(),
            Artifact::new(Scope::WovenBundle, &key, name, &hash, bytes.len() as u64).unwrap(),
        ));
    }
    bundle(world).load_unsigned_for_tests(dir, entries).await;
    root
}

fn bundle(world: &World) -> Arc<BundledWoven> {
    Arc::clone(world.app.state.woven().unwrap().bundle())
}

// ----- raw HTTPS against the listener --------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
struct Raw {
    status: u16,
    /// Lower-case headers without `date`, in order.
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

async fn https(world: &World, port: u16, request: String) -> Raw {
    let credentials =
        Credentials::from_bundle_pem(&world.app.state.woven().unwrap().ca().bundle_pem());
    let mut stream = open_tls(port, &credentials).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut bytes = Vec::new();
    let _ = stream.read_to_end(&mut bytes).await;
    let split = bytes.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8(bytes[..split].to_vec()).unwrap();
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .unwrap()
        .split(' ')
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .filter(|(k, _)| k != "date")
        .collect();
    Raw {
        status,
        headers,
        body: bytes[split + 4..].to_vec(),
    }
}

async fn fetch(world: &World, port: u16, path: &str, token: Option<&str>) -> Raw {
    let auth = token.map_or_else(String::new, |t| format!("Authorization: Bearer {t}\r\n"));
    https(
        world,
        port,
        format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n{auth}\r\n"),
    )
    .await
}

fn header<'a>(raw: &'a Raw, name: &str) -> Option<&'a str> {
    raw.headers
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

/// An enrollment refused for a wrong token, as the listener answers it.
async fn enroll_refusal(world: &World, port: u16) -> Raw {
    let body = enroll_body(&"ab".repeat(32), &csr()).to_string();
    https(
        world,
        port,
        format!(
            "POST {ENROLL_PATH} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ),
    )
    .await
}

fn path(name: &str) -> String {
    format!("/woven/v1/install/files/{name}")
}

/// A token of `user` inserted directly, for a creator who cannot use the API.
async fn token_of(world: &World, user: &str) -> String {
    let token = OpaqueToken::generate().unwrap();
    let row = EnrollTokenRow {
        id: gw_db::new_id(),
        token_hash: token.hash().to_vec(),
        created_by: user.to_owned(),
        label: String::new(),
        created_at: timestamp(now()),
        expires_at: timestamp(now() + time::Duration::hours(1)),
        used_at: None,
        used_by_host: None,
    };
    let repo = SqlEnrollTokenRepo::new(world.db().clone());
    world
        .db()
        .tx(move |tx| Box::pin(async move { repo.insert_in(tx, &row).await }))
        .await
        .unwrap();
    token.to_hex().to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_token_downloads_the_bundle_files_without_being_used_up() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        let _bundle = load_bundle(&world, false).await;
        let (port, handle) = woven_session::serve(&world).await;
        let (token, created) = admin_token(&world).await;

        for (name, expected) in [
            (MANIFEST_FILE.to_owned(), fixture("woven-bundle-1.3.0.json")),
            (SIGNATURE_FILE.to_owned(), fixture("woven-bundle-1.3.0.json.minisig2")),
        ]
        .into_iter()
        .chain(files().into_iter().map(|(key, _, bytes)| (key, bytes)))
        {
            let raw = fetch(&world, port, &path(&name), Some(&token)).await;
            assert_eq!(raw.status, 200, "{name}: {raw:?}");
            assert_eq!(raw.body, expected, "{name}");
            assert_eq!(header(&raw, "content-type"), Some("application/octet-stream"));
            assert_eq!(header(&raw, "x-content-type-options"), Some("nosniff"));
            assert_eq!(header(&raw, "cache-control"), Some("no-store"));
            assert_eq!(header(&raw, "content-length"), Some(expected.len().to_string().as_str()));
        }
        let downloads = world.app.audit.events().iter().filter(|e| e.action == "host.install_download").count();
        assert_eq!(downloads, files().len(), "only artifact downloads are audited");

        let reply = woven(&world, ENROLL_PATH, &enroll_body(&token, &csr()), 1, None).await;
        assert_eq!(reply.status, StatusCode::OK, "the downloads used up the token: {reply:?}");

        // Every refusal answers exactly like a refused enrollment.
        let refusal = enroll_refusal(&world, port).await;
        assert_eq!(refusal.status, 401);
        let expired = admin_token(&world).await;
        exec(
            world.db(),
            "UPDATE enroll_tokens SET expires_at = ? WHERE id = ?",
            "UPDATE enroll_tokens SET expires_at = $1 WHERE id = $2",
            &timestamp(now() - time::Duration::minutes(1)),
            expired.1["id"].as_str().unwrap(),
        )
        .await;
        let disabled = token_of(&world, &world.disabled.0.id).await;
        let capped = admin_token(&world).await;
        exec(
            world.db(),
            "INSERT INTO enroll_token_downloads (token_id, attempts, last_attempt_at) VALUES (?, 32, ?)",
            "INSERT INTO enroll_token_downloads (token_id, attempts, last_attempt_at) VALUES ($1, 32, $2)",
            capped.1["id"].as_str().unwrap(),
            &timestamp(now()),
        )
        .await;
        let unknown = "cd".repeat(32);
        let install_sh = path("install-sh");
        let cases = [
            ("used", fetch(&world, port, &install_sh, Some(&token)).await),
            ("unknown", fetch(&world, port, &install_sh, Some(&unknown)).await),
            ("malformed", fetch(&world, port, &install_sh, Some("not-a-token")).await),
            ("expired", fetch(&world, port, &install_sh, Some(&expired.0)).await),
            ("disabled creator", fetch(&world, port, &install_sh, Some(&disabled)).await),
            ("over the cap", fetch(&world, port, &install_sh, Some(&capped.0)).await),
            ("missing header", fetch(&world, port, &install_sh, None).await),
            (
                "query string",
                fetch(&world, port, &format!("{install_sh}?token={}", capped.0), None).await,
            ),
        ];
        for (what, raw) in &cases {
            assert_eq!(raw, &refusal, "{what}");
        }

        // Neither the token nor its hash reaches an audit row or a response.
        let raw_hash = gw_server::auth::hex(&OpaqueToken::parse(&token).unwrap().hash());
        for event in world.app.audit.events() {
            let text = format!("{event} {event:?}");
            assert!(!text.contains(&token) && !text.contains(&raw_hash), "{text}");
        }
        for (_, raw) in &cases {
            assert!(!String::from_utf8_lossy(&raw.body).contains(&token));
        }
        assert_eq!(created["token"].as_str(), Some(token.as_str()));
        woven_session::stop(&world, handle).await;
    })
    .await;
}

// ----- in process: cap, window, names, bundle state and slots ---------------------------------

async fn call(
    world: &World,
    name: &str,
    token: Option<&str>,
    ip: u8,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut request = Request::builder().uri(path(name));
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let mut request = request.body(Body::empty()).unwrap();
    request.extensions_mut().insert(ConnectInfo(SocketAddr::new(
        IpAddr::V4(Ipv4Addr::new(198, 51, 100, ip)),
        50000,
    )));
    let response = gw_server::woven::install::routes()
        .with_state(world.app.state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let (status, headers) = (response.status(), response.headers().clone());
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    (status, headers, body)
}

async fn attempts(world: &World, id: &str) -> Option<i64> {
    SqlEnrollTokenDownloadRepo::new(world.db().clone())
        .attempts(id)
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_cap_and_the_address_window_hold() {
    with_each_backend(|db, _| async move {
        let (mut world, _) = rig(db).await;
        let _bundle = load_bundle(&world, false).await;
        let (token, created) = admin_token(&world).await;
        let id = created["id"].as_str().unwrap().to_owned();
        for n in 0..DOWNLOAD_CAP {
            let ip = 10 + u8::try_from(n / 8).unwrap();
            let (status, ..) = call(&world, "install-sh", Some(&token), ip).await;
            assert_eq!(status, StatusCode::OK, "request {n}");
        }
        assert_eq!(
            call(&world, "install-sh", Some(&token), 40).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(attempts(&world, &id).await, Some(DOWNLOAD_CAP));
        assert_eq!(
            world
                .app
                .audit
                .events()
                .iter()
                .filter(|e| e.summary.contains("reached its cap"))
                .count(),
            1
        );

        // A restarted server keeps the count.
        world.app.state = gw_server::woven::start(world.app.state.clone())
            .await
            .unwrap();
        let _bundle = load_bundle(&world, false).await;
        assert_eq!(
            call(&world, "install-sh", Some(&token), 41).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(attempts(&world, &id).await, Some(DOWNLOAD_CAP));

        // The address window answers 429 before the token is looked at.
        let (fresh, created) = admin_token(&world).await;
        let fresh_id = created["id"].as_str().unwrap().to_owned();
        for _ in 0..INSTALL_LIMIT {
            assert_eq!(
                call(&world, "install-sh", Some(&fresh), 50).await.0,
                StatusCode::OK
            );
        }
        let (status, headers, _) = call(&world, "install-sh", Some(&fresh), 50).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert!(headers.contains_key(header::RETRY_AFTER));
        assert_eq!(
            attempts(&world, &fresh_id).await,
            Some(i64::try_from(INSTALL_LIMIT).unwrap())
        );
        assert_eq!(
            call(&world, "install-sh", Some(&fresh), 51).await.0,
            StatusCode::OK
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn names_bundle_state_and_slots() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let _bundle = load_bundle(&world, false).await;
        let (token, _) = admin_token(&world).await;
        for name in [
            "woven-zip-x86_64-pc-windows-msvc",
            "..%2Fwoven-bundle.json",
            "a%2Fb",
            "install.sh",
            "%5C..%5Cinstall-sh",
        ] {
            assert_eq!(
                call(&world, name, Some(&token), 1).await.0,
                StatusCode::NOT_FOUND,
                "{name}"
            );
        }

        // Every slot taken: busy with Retry-After, then the download works again.
        let held: Vec<_> = (0..gw_server::woven::bundle::MAX_INSTALL_DOWNLOADS)
            .map(|_| bundle(&world).try_download_slot().unwrap())
            .collect();
        let (status, headers, body) = call(&world, "install-sh", Some(&token), 2).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(headers.contains_key(header::RETRY_AFTER));
        assert!(String::from_utf8_lossy(&body).contains("install_busy"));
        drop(held);
        assert_eq!(
            call(&world, "install-sh", Some(&token), 2).await.0,
            StatusCode::OK
        );

        // An invalid bundle: 503 for a valid token, still 401 for an invalid one.
        let _corrupt = load_bundle(&world, true).await;
        let (status, _, body) = call(&world, "install-sh", Some(&token), 3).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(String::from_utf8_lossy(&body).contains("bundle_unavailable"));
        assert_eq!(
            call(&world, "install-sh", Some(&"ef".repeat(32)), 3)
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
    })
    .await;
}
