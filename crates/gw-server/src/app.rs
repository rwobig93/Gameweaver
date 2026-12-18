//! Application state, router assembly and the serve loop.

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::handler::Handler;
use axum::http::{StatusCode, header};
use axum::middleware;
use axum::serve::ListenerExt;
use gw_db::Db;
use tokio_util::sync::CancellationToken;
use tower_http::compression::CompressionLayer;
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::sensitive_headers::SetSensitiveRequestHeadersLayer;
use tower_http::timeout::TimeoutLayer;

use crate::api;
use crate::audit::AuditSink;
use crate::auth::{self, AuthState};
use crate::client_ip::ClientIpResolver;
use crate::config::ServerConfig;
use crate::crypto::SecretStore;
use crate::database::DbProbe;
use crate::email::EmailService;
use crate::error::ApiError;
use crate::events::EventBus;
use crate::http::headers::{self, SecurityHeaders};
use crate::http::spa::{self, SpaAssets};
use crate::http::tls::{self, TlsListener};
use crate::jobs::JobScheduler;
use crate::rbac::{RbacState, routes};
use crate::settings::Settings;
use crate::telemetry;
use crate::ws::SocketHub;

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
    /// The web UI files.
    pub spa: Arc<SpaAssets>,
    /// Probes that must pass for `/readyz` to succeed.
    pub probes: Arc<Vec<Arc<dyn ReadinessProbe>>>,
    /// The database; attached at startup, absent in router-only tests.
    pub db: Option<Db>,
    /// Sealing and opening of secrets at rest; attached at startup with the database.
    pub secrets: Option<Arc<SecretStore>>,
    /// Password hashing, sessions, CSRF, throttling and setup.
    pub auth: Arc<AuthState>,
    /// Grant cache and entity lookups for authorization.
    pub rbac: Arc<RbacState>,
    /// The background job scheduler; attached at startup, absent in router-only tests.
    pub jobs: Option<Arc<JobScheduler>>,
    /// Runtime settings; attached at startup, absent in router-only tests.
    pub settings: Option<Arc<Settings>>,
    /// Outbound email; attached at startup, absent in router-only tests.
    pub email: Option<Arc<EmailService>>,
    /// The in-process event bus behind live updates.
    pub events: Arc<EventBus>,
    /// Admission control and limits of the browser sockets.
    pub sockets: Arc<SocketHub>,
    /// Identity-provider sign-in: outbound client and metadata caches.
    pub oidc: Arc<crate::auth::oidc::OidcState>,
    /// Woven certificate authority, enrollment throttle and revocations; attached at startup,
    /// absent in router-only tests.
    pub woven: Option<Arc<crate::woven::WovenState>>,
}

impl AppState {
    /// Build the state for `config` with no readiness probes.
    pub fn new(config: ServerConfig) -> Self {
        let client_ip = ClientIpResolver::new(config.http.trusted_proxies.clone());
        let spa = SpaAssets::new(config.http.web_dir.as_deref());
        let auth = AuthState::new(&config);
        Self {
            auth: Arc::new(auth),
            config: Arc::new(config),
            shutdown: CancellationToken::new(),
            client_ip: Arc::new(client_ip),
            spa: Arc::new(spa),
            probes: Arc::new(Vec::new()),
            db: None,
            secrets: None,
            rbac: Arc::new(RbacState::default()),
            jobs: None,
            settings: None,
            email: None,
            events: Arc::new(EventBus::default()),
            sockets: Arc::new(SocketHub::default()),
            oidc: Arc::default(),
            woven: None,
        }
    }

    /// Attach the database and gate `/readyz` on it.
    #[must_use]
    pub fn with_db(mut self, db: Db) -> Self {
        self = self.with_probe(Arc::new(DbProbe(db.clone())));
        self.db = Some(db);
        self
    }

    /// Attach the secret store.
    #[must_use]
    pub fn with_secrets(mut self, store: SecretStore) -> Self {
        self.secrets = Some(Arc::new(store));
        self
    }

    /// Send audit events to `sink` instead of the server log.
    #[must_use]
    pub fn with_audit(mut self, sink: Arc<dyn AuditSink>) -> Self {
        self.auth = Arc::new(AuthState::with_audit(&self.config, sink));
        self
    }

    /// Attach the background job scheduler.
    #[must_use]
    pub fn with_jobs(mut self, scheduler: Arc<JobScheduler>) -> Self {
        self.jobs = Some(scheduler);
        self
    }

    /// Attach the runtime settings.
    #[must_use]
    pub fn with_settings(mut self, settings: Arc<Settings>) -> Self {
        self.settings = Some(settings);
        self
    }

    /// Attach the email service.
    #[must_use]
    pub fn with_email(mut self, email: Arc<EmailService>) -> Self {
        self.email = Some(email);
        self
    }

    /// Attach the Woven state.
    #[must_use]
    pub fn with_woven(mut self, woven: Arc<crate::woven::WovenState>) -> Self {
        self.woven = Some(woven);
        self
    }

    /// Use `bus` and `sockets` instead of the defaults.
    #[must_use]
    pub fn with_realtime(mut self, bus: EventBus, sockets: SocketHub) -> Self {
        self.events = Arc::new(bus);
        self.sockets = Arc::new(sockets);
        self
    }

    /// The job scheduler, or an internal error when the state was built without one.
    pub fn jobs(&self) -> Result<&JobScheduler, ApiError> {
        self.jobs
            .as_deref()
            .ok_or_else(|| ApiError::internal(anyhow::anyhow!("no job scheduler is attached")))
    }

    /// The runtime settings, or an internal error when the state was built without them.
    pub fn settings(&self) -> Result<&Settings, ApiError> {
        self.settings
            .as_deref()
            .ok_or_else(|| ApiError::internal(anyhow::anyhow!("no runtime settings are attached")))
    }

    /// The email service, or an internal error when the state was built without one.
    pub fn email(&self) -> Result<&EmailService, ApiError> {
        self.email
            .as_deref()
            .ok_or_else(|| ApiError::internal(anyhow::anyhow!("no email service is attached")))
    }

    /// The Woven state, or an internal error when the state was built without it.
    pub fn woven(&self) -> Result<&crate::woven::WovenState, ApiError> {
        self.woven
            .as_deref()
            .ok_or_else(|| ApiError::internal(anyhow::anyhow!("no Woven state is attached")))
    }

    /// The database, or an internal error when the state was built without one.
    pub fn db(&self) -> Result<&Db, ApiError> {
        self.db
            .as_ref()
            .ok_or_else(|| ApiError::internal(anyhow::anyhow!("no database is attached")))
    }

    /// The secret store, or an internal error when the state was built without one.
    pub fn secrets(&self) -> Result<&SecretStore, ApiError> {
        self.secrets
            .as_deref()
            .ok_or_else(|| ApiError::internal(anyhow::anyhow!("no secret store is attached")))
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

/// Assemble the router with the request-context, tracing, timeout, body-limit and security
/// header layers; unmatched paths fall through to the web UI.
///
/// Layers are listed inner to outer: the request-context layer runs after the security headers
/// so every inner layer and handler sees the request id, and every response, including
/// timeouts and body-limit rejections, carries the security headers. CSRF checks run before
/// routing; the authorization guard runs after routing and before any handler.
pub fn build_router(state: AppState) -> Router {
    let http = &state.config.http;
    let timeout = Duration::from_secs(http.request_timeout_secs);
    let body_limit = http.body_limit_bytes;
    let security = Arc::new(SecurityHeaders::new(
        http,
        spa::build_id_header(&state.spa),
        Arc::clone(&state.client_ip),
    ));
    let (router, table) = api::router().into_parts();
    routes::guarded(router, state.clone(), table)
        .fallback(spa::handler.layer(CompressionLayer::new()))
        .method_not_allowed_fallback(|| async {
            let mut response =
                axum::response::IntoResponse::into_response(StatusCode::METHOD_NOT_ALLOWED);
            response.headers_mut().remove(header::CONTENT_TYPE);
            response
        })
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::csrf::enforce,
        ))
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
        .layer(middleware::from_fn_with_state(security, headers::apply))
        .with_state(state)
}

/// Serve `state` on the configured bind address until the shutdown token fires, then drain
/// in-flight requests.
pub async fn serve(state: AppState) -> anyhow::Result<()> {
    let bind = state.config.http.bind;
    let tcp = tokio::net::TcpListener::bind(bind).await?;
    serve_listener(state, tcp).await
}

/// Like [`serve`] on an already bound listener; terminates TLS when `http.tls` is configured.
pub async fn serve_listener(state: AppState, tcp: tokio::net::TcpListener) -> anyhow::Result<()> {
    let bind = tcp.local_addr()?;
    let shutdown = state.shutdown.clone();
    let tls_config = match &state.config.http.tls {
        Some(tls_settings) => {
            tls::install_provider();
            let names = tls::names_from_public_url(state.config.http.public_url.as_deref());
            Some(tls::server_config(
                tls_settings,
                &state.config.paths.data_dir,
                &names,
            )?)
        }
        None => None,
    };
    let app = build_router(state).into_make_service_with_connect_info::<SocketAddr>();
    if let Some(config) = tls_config {
        tracing::info!(%bind, "https listener started");
        let listener = TlsListener::new(tcp, config)?.tap_io(|_| {});
        axum::serve(listener, app)
            .with_graceful_shutdown(shutdown.cancelled_owned())
            .await?;
    } else {
        tracing::info!(%bind, "http listener started");
        axum::serve(tcp, app)
            .with_graceful_shutdown(shutdown.cancelled_owned())
            .await?;
    }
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
