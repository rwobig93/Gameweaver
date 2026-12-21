//! Log redaction test. It needs a process of its own, as nextest gives each test, because the
//! global callsite interest cache makes a thread-local subscriber unreliable when other tests run
//! in the same process.

#![allow(clippy::unwrap_used)]

use std::io::Write;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::Request;
use gw_server::app::{AppState, build_router};
use gw_server::config::ServerConfig;
use tower::ServiceExt;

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
async fn logs_do_not_contain_credentials_or_query_strings() {
    crate::process::require_own_process();
    let capture = Capture::default();
    let sink = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || sink.clone())
        .with_max_level(tracing::Level::TRACE)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let request = Request::builder()
        .uri("/api/auth/login?token=queryvalue123")
        .header("authorization", "Bearer canaryvalue456")
        .header("cookie", "session=canaryvalue789")
        .body(Body::empty())
        .unwrap();
    let _ = build_router(AppState::new(ServerConfig::default()))
        .oneshot(request)
        .await
        .unwrap();

    let logs = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    assert!(
        logs.contains("/api/auth/login"),
        "request was not logged: {logs}"
    );
    for secret in ["canaryvalue456", "canaryvalue789", "queryvalue123"] {
        assert!(!logs.contains(secret), "log leaked {secret}");
    }
}
