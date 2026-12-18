//! Router-level tests for request ids, error bodies, health endpoints and log redaction.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use gw_server::app::{AppState, ProbeFuture, ReadinessProbe, build_router};
use gw_server::config::ServerConfig;
use tower::ServiceExt;

fn router() -> Router {
    build_router(AppState::new(ServerConfig::default()))
}

async fn send(app: Router, request: Request<Body>) -> axum::response::Response {
    app.oneshot(request).await.unwrap()
}

async fn json_body(response: axum::response::Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn get(uri: &str) -> Request<Body> {
    Request::builder().uri(uri).body(Body::empty()).unwrap()
}

#[tokio::test]
async fn healthz_is_ok() {
    let response = send(router(), get("/healthz")).await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn unknown_api_route_is_json_404_with_request_id() {
    let response = send(router(), get("/api/nope")).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let header = response.headers()["x-request-id"]
        .to_str()
        .unwrap()
        .to_owned();
    let body = json_body(response).await;
    assert_eq!(body["code"], "not_found");
    assert_eq!(body["request_id"], header);
    assert!(body["message"].is_string());
}

#[tokio::test]
async fn valid_client_request_id_is_echoed() {
    let id = "3f2b9c1e-0a4d-4c55-9a53-0a1b2c3d4e5f";
    let request = Request::builder()
        .uri("/api/nope")
        .header("x-request-id", id)
        .body(Body::empty())
        .unwrap();
    let response = send(router(), request).await;
    assert_eq!(response.headers()["x-request-id"], id);
    assert_eq!(json_body(response).await["request_id"], id);
}

#[tokio::test]
async fn invalid_client_request_id_is_replaced() {
    for bad in ["has space", &"a".repeat(65), "semi;colon"] {
        let request = Request::builder()
            .uri("/healthz")
            .header("x-request-id", bad)
            .body(Body::empty())
            .unwrap();
        let response = send(router(), request).await;
        let got = response.headers()["x-request-id"].to_str().unwrap();
        assert_ne!(got, bad);
        assert!(gw_server::telemetry::is_valid_request_id(got));
    }
}

struct Failing;

impl ReadinessProbe for Failing {
    fn name(&self) -> &'static str {
        "failing"
    }
    fn check(&self) -> ProbeFuture {
        Box::pin(async { Err("down".to_owned()) })
    }
}

#[tokio::test]
async fn readyz_reflects_probes_without_leaking_details() {
    let ok = send(router(), get("/readyz")).await;
    assert_eq!(ok.status(), StatusCode::OK);

    let state = AppState::new(ServerConfig::default()).with_probe(Arc::new(Failing));
    let response = send(build_router(state), get("/readyz")).await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let text = json_body(response).await.to_string();
    assert!(!text.contains("down") && !text.contains("failing"));
}
