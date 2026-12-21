//! In allowlist mode a forwarded request from loopback (an untrusted same-host proxy) is not a
//! local client: it is refused, raises `proxy_misconfigured` and logs the warning. It needs a
//! process of its own, as nextest gives each test, because the global callsite interest cache makes
//! a thread-local subscriber unreliable when other tests run in the same process.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, harness};

use std::io::Write;
use std::sync::{Arc, Mutex};

use auth_support::{Call, TestApp};
use axum::http::{HeaderValue, StatusCode};
use gw_db::repo::ip_rules::{IpRuleRepo, IpRuleRow, SqlIpRuleRepo};
use harness::with_each_backend;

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

/// Current-thread runtime, so every log line lands on the subscriber of this thread.
#[tokio::test]
async fn a_forwarded_request_from_loopback_is_refused_and_flagged() {
    crate::process::require_own_process();
    let capture = Capture::default();
    let sink = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || sink.clone())
        .with_max_level(tracing::Level::WARN)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    with_each_backend(|db, _| async move {
        let app = TestApp::new(db.clone());
        let row = IpRuleRow {
            id: gw_db::new_id(),
            cidr: "192.0.2.0/24".into(),
            action: "allow".into(),
            source: "manual".into(),
            reason: String::new(),
            expires_at: None,
            created_by: None,
            created_at: "2026-01-01T00:00:00.000Z".into(),
            hits: 0,
        };
        let repo = SqlIpRuleRepo::new(db.clone());
        db.tx(move |tx| Box::pin(async move { repo.insert_in(tx, &row).await }))
            .await
            .unwrap();
        app.state.ip_filter.reload(&db).await.unwrap();

        let loopback = "127.0.0.1".parse().unwrap();
        let mut forwarded = Call::get("/healthz").ip_addr(loopback).build();
        forwarded
            .headers_mut()
            .insert("x-forwarded-for", HeaderValue::from_static("192.0.2.7"));
        assert_eq!(app.send(forwarded).await.status, StatusCode::FORBIDDEN);
        assert!(app.state.client_ip.proxy_misconfigured());

        let direct = Call::get("/healthz").ip_addr(loopback).build();
        assert_eq!(app.send(direct).await.status, StatusCode::OK);
    })
    .await;

    let logs = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    assert!(
        logs.contains("outside http.trusted_proxies"),
        "the misconfiguration warning was not logged: {logs}"
    );
}
