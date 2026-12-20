//! First-install downloads log neither the token nor its hash. It lives in its own test binary
//! because the global callsite interest cache makes a thread-local subscriber unreliable when
//! other tests run in the same process.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/auth.rs"]
mod auth_support;
#[path = "support/authz.rs"]
mod authz;
#[path = "../../gw-db/tests/harness.rs"]
mod harness;
#[path = "support/woven.rs"]
mod woven_support;

use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use gw_server::auth::OpaqueToken;
use gw_update::Scope;
use gw_update::manifest::{Artifact, ArtifactKey};
use harness::TestDb;
use tower::ServiceExt;
use woven_support::{admin_token, rig};

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn downloads_log_neither_the_token_nor_its_hash() {
    let capture = Capture::default();
    let sink = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || sink.clone())
        .with_max_level(tracing::Level::TRACE)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let test = TestDb::sqlite_unmigrated().await;
    test.db.migrate().await.unwrap();
    let (world, _) = rig(test.db.clone()).await;
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("woven-bundle");
    std::fs::create_dir(&dir).unwrap();
    let script = b"#!/bin/sh\n";
    std::fs::write(dir.join("install.sh"), script).unwrap();
    let sha = gw_common::hash::digest_reader(&script[..], gw_common::hash::HashAlgorithm::Sha256)
        .unwrap()
        .to_hex();
    let bundle = world.app.state.woven().unwrap().bundle();
    bundle
        .load_unsigned_for_tests(
            dir,
            vec![(
                ArtifactKey::parse("install-sh").unwrap(),
                Artifact::new(Scope::WovenBundle, "install-sh", "install.sh", &sha, 10).unwrap(),
            )],
        )
        .await;

    let (token, _) = admin_token(&world).await;
    let wrong = "cd".repeat(32);
    for (presented, expect) in [
        (token.as_str(), StatusCode::OK),
        (wrong.as_str(), StatusCode::UNAUTHORIZED),
        ("not-a-token", StatusCode::UNAUTHORIZED),
    ] {
        let mut request = Request::builder()
            .uri("/woven/v1/install/files/install-sh")
            .header(header::AUTHORIZATION, format!("Bearer {presented}"))
            .body(Body::empty())
            .unwrap();
        request.extensions_mut().insert(ConnectInfo(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(198, 51, 100, 7)),
            50000,
        )));
        let response = gw_server::woven::install::routes()
            .with_state(world.app.state.clone())
            .oneshot(request)
            .await
            .unwrap();
        assert_eq!(response.status(), expect);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert!(!String::from_utf8_lossy(&body).contains(&token));
    }

    let logs = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    assert!(
        logs.contains("created the Woven certificate authority"),
        "nothing was captured: {logs}"
    );
    let hash = gw_server::auth::hex(&OpaqueToken::parse(&token).unwrap().hash());
    for secret in [&token, &wrong, &hash] {
        assert!(
            !logs.contains(secret.as_str()),
            "a token or its hash was logged"
        );
    }
    for event in world.app.audit.events() {
        let rendered = format!("{event:?}");
        assert!(
            !rendered.contains(&token) && !rendered.contains(&hash),
            "{rendered}"
        );
    }
    test.cleanup().await;
}
