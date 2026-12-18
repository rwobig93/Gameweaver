//! Enrollment logs neither the token nor the CSR. It lives in its own test binary because the
//! global callsite interest cache makes a thread-local subscriber unreliable when other tests
//! run in the same process.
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
use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use gw_server::woven::enroll::ENROLL_PATH;
use harness::TestDb;
use rcgen::PKCS_ECDSA_P384_SHA384;
use woven_support::{admin_token, csr, csr_with, enroll_body, rig, woven, woven_raw};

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
async fn enrollment_logs_neither_the_token_nor_the_csr() {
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
    let (token, _) = admin_token(&world).await;
    let request_csr = csr();
    let wrong = "cd".repeat(32);
    let cases = [
        (
            enroll_body(&token, &csr_with(&PKCS_ECDSA_P384_SHA384)),
            StatusCode::BAD_REQUEST,
        ),
        (enroll_body(&wrong, &request_csr), StatusCode::UNAUTHORIZED),
        (enroll_body(&token, &request_csr), StatusCode::OK),
        (enroll_body(&token, &request_csr), StatusCode::UNAUTHORIZED),
    ];
    for (body, expect) in &cases {
        let reply = woven(&world, ENROLL_PATH, body, 1, None).await;
        assert_eq!(reply.status, *expect, "{reply:?}");
    }
    let mut broken = enroll_body(&token, &request_csr).to_string();
    broken.truncate(broken.len() - 2);
    let reply = woven_raw(&world, ENROLL_PATH, broken.into_bytes(), 1, None).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert!(!reply.body.to_string().contains(&token));

    let logs = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    assert!(
        logs.contains("created the Woven certificate authority"),
        "nothing was captured: {logs}"
    );
    assert!(!logs.contains(&token), "the token was logged");
    assert!(!logs.contains(&wrong), "a presented token was logged");
    for line in request_csr.lines().filter(|l| !l.starts_with("-----")) {
        assert!(!logs.contains(line.trim()), "the CSR was logged");
    }
    for event in world.app.audit.events() {
        assert!(!event.summary.contains(&token), "{event:?}");
    }
    test.cleanup().await;
}
