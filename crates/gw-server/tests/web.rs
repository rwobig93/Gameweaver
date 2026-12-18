//! Web UI serving and security header tests against a generated web build.
#![allow(clippy::unwrap_used)]

use std::net::SocketAddr;
use std::path::Path;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Request, StatusCode, header};
use gw_server::app::{AppState, build_router};
use gw_server::config::ServerConfig;
use tower::ServiceExt;

const INDEX_HTML: &str =
    "<!doctype html><html><body><div id=\"root\"></div>spa-marker</body></html>";
const BUILD_ID: &str = "b1d2c3e4";

fn write_web_build(dir: &Path, build_id: Option<&str>) {
    std::fs::create_dir_all(dir.join("assets")).unwrap();
    std::fs::write(dir.join("index.html"), INDEX_HTML).unwrap();
    std::fs::write(dir.join("assets").join("x.js"), "console.log(1)").unwrap();
    std::fs::write(dir.join("assets").join("x.js.br"), "fake-brotli").unwrap();
    if let Some(id) = build_id {
        std::fs::write(dir.join("build-id.txt"), format!("{id}\n")).unwrap();
    }
}

fn config_for(dir: &Path) -> ServerConfig {
    let mut config = ServerConfig::default();
    config.http.web_dir = Some(dir.to_path_buf());
    config
}

fn router(config: ServerConfig) -> Router {
    build_router(AppState::new(config))
}

fn get(uri: &str) -> Request<Body> {
    Request::builder().uri(uri).body(Body::empty()).unwrap()
}

async fn send(app: Router, request: Request<Body>) -> axum::response::Response {
    app.oneshot(request).await.unwrap()
}

async fn text(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers.get(name).unwrap().to_str().unwrap()
}

#[tokio::test]
async fn root_and_client_routes_return_index() {
    let dir = tempfile::tempdir().unwrap();
    write_web_build(dir.path(), Some(BUILD_ID));
    for uri in ["/", "/servers/123", "/index.html"] {
        let response = send(router(config_for(dir.path())), get(uri)).await;
        assert_eq!(response.status(), StatusCode::OK, "{uri}");
        assert_eq!(header_str(response.headers(), "cache-control"), "no-cache");
        assert!(
            header_str(response.headers(), "content-type").starts_with("text/html"),
            "{uri}"
        );
        assert_eq!(text(response).await, INDEX_HTML, "{uri}");
    }
}

#[tokio::test]
async fn hashed_assets_are_immutable_and_missing_ones_404() {
    let dir = tempfile::tempdir().unwrap();
    write_web_build(dir.path(), Some(BUILD_ID));
    let response = send(router(config_for(dir.path())), get("/assets/x.js")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header_str(response.headers(), "cache-control"),
        "public, max-age=31536000, immutable"
    );
    assert!(header_str(response.headers(), "content-type").starts_with("text/javascript"));

    let missing = send(router(config_for(dir.path())), get("/assets/none.js")).await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    assert!(!text(missing).await.contains("spa-marker"));
}

#[tokio::test]
async fn unknown_api_path_is_json_not_index() {
    let dir = tempfile::tempdir().unwrap();
    write_web_build(dir.path(), Some(BUILD_ID));
    let response = send(router(config_for(dir.path())), get("/api/x")).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(header_str(response.headers(), "content-type").starts_with("application/json"));
    assert_eq!(header_str(response.headers(), "cache-control"), "no-store");
    let body: serde_json::Value = serde_json::from_str(&text(response).await).unwrap();
    assert_eq!(body["code"], "not_found");
}

#[tokio::test]
async fn path_traversal_never_leaves_the_web_root() {
    let dir = tempfile::tempdir().unwrap();
    let web = dir.path().join("web");
    write_web_build(&web, Some(BUILD_ID));
    std::fs::write(dir.path().join("secret.txt"), "top-secret").unwrap();
    let response = send(router(config_for(&web)), get("/../secret.txt")).await;
    assert!(!text(response).await.contains("top-secret"));
}

#[tokio::test]
async fn every_response_carries_security_headers_and_build_id() {
    let dir = tempfile::tempdir().unwrap();
    write_web_build(dir.path(), Some(BUILD_ID));
    for uri in ["/", "/assets/x.js", "/assets/none.js", "/api/x", "/healthz"] {
        let response = send(router(config_for(dir.path())), get(uri)).await;
        let headers = response.headers();
        let csp = header_str(headers, "content-security-policy");
        assert!(csp.contains("default-src 'none'"), "{uri}");
        assert!(csp.contains("frame-ancestors 'none'"), "{uri}");
        assert!(!csp.contains("upgrade-insecure-requests"), "{uri}");
        assert_eq!(header_str(headers, "x-content-type-options"), "nosniff");
        assert_eq!(header_str(headers, "x-gw-build"), BUILD_ID, "{uri}");
        assert_eq!(header_str(headers, "x-frame-options"), "DENY");
        assert_eq!(header_str(headers, "referrer-policy"), "no-referrer");
        assert_eq!(
            header_str(headers, "cross-origin-opener-policy"),
            "same-origin"
        );
        assert_eq!(
            header_str(headers, "cross-origin-resource-policy"),
            "same-origin"
        );
        assert!(headers.contains_key("permissions-policy"));
        assert!(!headers.contains_key("server"));
        assert!(!headers.contains_key("access-control-allow-origin"));
        assert!(!headers.contains_key("strict-transport-security"), "{uri}");
    }
}

#[tokio::test]
async fn build_id_falls_back_to_a_content_hash() {
    let dir = tempfile::tempdir().unwrap();
    write_web_build(dir.path(), None);
    let first = send(router(config_for(dir.path())), get("/")).await;
    let id = header_str(first.headers(), "x-gw-build").to_owned();
    assert_eq!(id.len(), 32);
    let again = send(router(config_for(dir.path())), get("/")).await;
    assert_eq!(header_str(again.headers(), "x-gw-build"), id);
    std::fs::write(dir.path().join("assets").join("x.js"), "changed").unwrap();
    let changed = send(router(config_for(dir.path())), get("/")).await;
    assert_ne!(header_str(changed.headers(), "x-gw-build"), id);
}

fn with_peer(mut request: Request<Body>, peer: &str) -> Request<Body> {
    let addr: SocketAddr = peer.parse().unwrap();
    request.extensions_mut().insert(ConnectInfo(addr));
    request
}

fn forwarded_https(uri: &str) -> Request<Body> {
    Request::builder()
        .uri(uri)
        .header("x-forwarded-proto", "https")
        .body(Body::empty())
        .unwrap()
}

#[tokio::test]
async fn hsts_is_sent_behind_a_trusted_proxy_only() {
    let dir = tempfile::tempdir().unwrap();
    write_web_build(dir.path(), Some(BUILD_ID));
    let mut config = config_for(dir.path());
    config.http.trusted_proxies = vec!["10.0.0.0/8".parse().unwrap()];

    let trusted = send(
        router(config.clone()),
        with_peer(forwarded_https("/"), "10.1.2.3:5000"),
    )
    .await;
    assert_eq!(
        header_str(trusted.headers(), "strict-transport-security"),
        "max-age=63072000; includeSubDomains"
    );
    assert!(
        header_str(trusted.headers(), "content-security-policy")
            .ends_with("upgrade-insecure-requests")
    );

    let untrusted = send(
        router(config.clone()),
        with_peer(forwarded_https("/"), "203.0.113.9:5000"),
    )
    .await;
    assert!(
        !untrusted
            .headers()
            .contains_key("strict-transport-security")
    );

    let plain = send(router(config), with_peer(get("/"), "10.1.2.3:5000")).await;
    assert!(!plain.headers().contains_key("strict-transport-security"));
}

#[tokio::test]
async fn csp_connect_src_follows_public_url_and_report_only_switches_header() {
    let dir = tempfile::tempdir().unwrap();
    write_web_build(dir.path(), Some(BUILD_ID));
    let mut config = config_for(dir.path());
    config.http.public_url = Some("https://gw.example.com".into());
    let enforced = send(router(config.clone()), get("/")).await;
    assert!(
        header_str(enforced.headers(), "content-security-policy")
            .contains("connect-src 'self' wss://gw.example.com;")
    );

    config.http.csp_report_only = true;
    let report = send(router(config), get("/")).await;
    assert!(!report.headers().contains_key("content-security-policy"));
    assert!(
        header_str(report.headers(), "content-security-policy-report-only")
            .contains("default-src 'none'")
    );
}

#[tokio::test]
async fn precompressed_variant_is_served_when_accepted() {
    let dir = tempfile::tempdir().unwrap();
    write_web_build(dir.path(), Some(BUILD_ID));
    let request = Request::builder()
        .uri("/assets/x.js")
        .header("accept-encoding", "br, gzip")
        .body(Body::empty())
        .unwrap();
    let response = send(router(config_for(dir.path())), request).await;
    assert_eq!(header_str(response.headers(), "content-encoding"), "br");
    assert!(header_str(response.headers(), "content-type").starts_with("text/javascript"));
    assert_eq!(text(response).await, "fake-brotli");
}

#[tokio::test]
async fn uncompressed_assets_are_compressed_on_the_fly() {
    let dir = tempfile::tempdir().unwrap();
    write_web_build(dir.path(), Some(BUILD_ID));
    std::fs::write(dir.path().join("index.html"), INDEX_HTML.repeat(50)).unwrap();
    let request = Request::builder()
        .uri("/")
        .header("accept-encoding", "gzip")
        .body(Body::empty())
        .unwrap();
    let response = send(router(config_for(dir.path())), request).await;
    assert_eq!(header_str(response.headers(), "content-encoding"), "gzip");
}

#[tokio::test]
async fn etag_revalidation_returns_304() {
    let dir = tempfile::tempdir().unwrap();
    write_web_build(dir.path(), Some(BUILD_ID));
    let first = send(router(config_for(dir.path())), get("/")).await;
    let etag = header_str(first.headers(), "etag").to_owned();
    let request = Request::builder()
        .uri("/")
        .header("if-none-match", &etag)
        .body(Body::empty())
        .unwrap();
    let second = send(router(config_for(dir.path())), request).await;
    assert_eq!(second.status(), StatusCode::NOT_MODIFIED);
    assert!(second.headers().contains_key(header::CACHE_CONTROL));
}
