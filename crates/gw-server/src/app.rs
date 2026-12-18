//! Application state, router assembly and the serve loop.

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::http::{StatusCode, header};
use axum::middleware;
use tokio_util::sync::CancellationToken;
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::sensitive_headers::SetSensitiveRequestHeadersLayer;
use tower_http::timeout::TimeoutLayer;

use crate::api;
use crate::client_ip::ClientIpResolver;
use crate::config::ServerConfig;
use crate::error::ApiError;
use crate::telemetry;

/// Boxed future returned by a [`ReadinessProbe`].
pub type ProbeFuture = Pin<Box<dyn Future<Output = Result<(), String>> + Send>>;

/// A dependency whose availability gates `/readyz`, such as the database.
pub trait ReadinessProbe: Send + Sync {
    /// Short name used in logs.
    fn name(&self) -> &'static str;
    /// Check the dependency; the error text is logged, never returned to callers.
    fn check(&self) -> ProbeFuture;
}

/// State shared by every handler.
#[derive(Clone)]
pub struct AppState {
    /// The loaded configuration.
    pub config: Arc<ServerConfig>,
    /// Cancelled on SIGTERM or Ctrl+C; background tasks stop when it fires.
    pub shutdown: CancellationToken,
    /// Resolver for the client address of a request.
    pub client_ip: Arc<ClientIpResolver>,
    /// Probes that must pass for `/readyz` to succeed.
    pub probes: Arc<Vec<Arc<dyn ReadinessProbe>>>,
}

impl AppState {
    /// Build the state for `config` with no readiness probes.
    pub fn new(config: ServerConfig) -> Self {
        let client_ip = ClientIpResolver::new(config.http.trusted_proxies.clone());
        Self {
            config: Arc::new(config),
            shutdown: CancellationToken::new(),
            client_ip: Arc::new(client_ip),
            probes: Arc::new(Vec::new()),
        }
    }

    /// Add a readiness probe.
    #[must_use]
    pub fn with_probe(mut self, probe: Arc<dyn ReadinessProbe>) -> Self {
        Arc::make_mut(&mut self.probes).push(probe);
        self
    }
}

impl std::fmt::Debug for AppState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppState").finish_non_exhaustive()
    }
}

/// Assemble the router with the request-context, tracing, timeout and body-limit layers.
///
/// Layers are listed inner to outer: the request-context layer runs first so every inner layer
/// and handler sees the request id.
pub fn build_router(state: AppState) -> Router {
    let http = &state.config.http;
    let timeout = Duration::from_secs(http.request_timeout_secs);
    let body_limit = http.body_limit_bytes;
    api::router()
        .fallback(|| async { ApiError::not_found("not found") })
        .method_not_allowed_fallback(|| async {
            let mut response =
                axum::response::IntoResponse::into_response(StatusCode::METHOD_NOT_ALLOWED);
            response.headers_mut().remove(header::CONTENT_TYPE);
            response
        })
        .layer(RequestBodyLimitLayer::new(body_limit))
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            timeout,
        ))
        .layer(telemetry::trace_layer())
        .layer(SetSensitiveRequestHeadersLayer::new([
            header::AUTHORIZATION,
            header::COOKIE,
            header::SET_COOKIE,
        ]))
        .layer(middleware::from_fn(telemetry::request_context))
        .with_state(state)
}

/// Serve `state` until the shutdown token fires, then drain in-flight requests.
pub async fn serve(state: AppState) -> anyhow::Result<()> {
    let bind = state.config.http.bind;
    let shutdown = state.shutdown.clone();
    let listener = tokio::net::TcpListener::bind(bind).await?;
    tracing::info!(%bind, "http listener started");
    let app = build_router(state).into_make_service_with_connect_info::<SocketAddr>();
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown.cancelled_owned())
        .await?;
    tracing::info!("http listener stopped");
    Ok(())
}

/// Cancel `token` when the process receives SIGTERM or Ctrl+C.
pub fn cancel_on_signal(token: CancellationToken) {
    tokio::spawn(async move {
        wait_for_signal().await;
        tracing::info!("shutdown signal received");
        token.cancel();
    });
}

#[cfg(unix)]
async fn wait_for_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let Ok(mut term) = signal(SignalKind::terminate()) else {
        let _ = tokio::signal::ctrl_c().await;
        return;
    };
    tokio::select! {
        _ = term.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
}

#[cfg(not(unix))]
async fn wait_for_signal() {
    let _ = tokio::signal::ctrl_c().await;
}
