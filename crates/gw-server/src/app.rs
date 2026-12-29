//! Application state, router assembly and the serve loop.

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, HttpBody};
use axum::extract::{Request, State};
use axum::handler::Handler;
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::serve::ListenerExt;
use gw_db::Db;
use tokio_util::sync::CancellationToken;
use tower_http::compression::CompressionLayer;
use tower_http::sensitive_headers::SetSensitiveRequestHeadersLayer;

use crate::api;
use crate::audit::AuditSink;
use crate::auth::{self, AuthState};
use crate::catalog::collection::Catalog;
use crate::catalog::repo_sync::store::{CatalogStore, Selection};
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
    /// Canceled on SIGTERM or Ctrl+C; background tasks stop when it fires.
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
    /// Game servers; attached at startup, absent in router-only tests.
    pub servers: Option<Arc<crate::servers::ServerService>>,
    /// IP allow and deny rules of this listener, with automatic blocks.
    pub ip_filter: Arc<crate::http::ipfilter::IpFilter>,
    /// Server self-update and maintenance mode; attached at startup, absent in router-only
    /// tests and on installs without it.
    pub updates: Option<Arc<crate::updates::UpdateService>>,
    /// The server's own copies of game images.
    pub game_images: Arc<crate::catalog::images::GameImages>,
    /// The copies of the game catalog.
    pub catalog: Arc<CatalogStore>,
}

impl AppState {
    /// Build the state for `config` with no readiness probes.
    pub fn new(config: ServerConfig) -> Self {
        let client_ip = ClientIpResolver::new(config.http.trusted_proxies.clone());
        let spa = SpaAssets::new(config.http.web_dir.as_deref());
        let auth = AuthState::new(&config);
        let catalog = CatalogStore::new(&config.paths.data_dir);
        let game_images = crate::catalog::images::GameImages::new(&config.paths.data_dir);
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
            servers: None,
            ip_filter: Arc::default(),
            updates: None,
            game_images: Arc::new(game_images),
            catalog: Arc::new(catalog),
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

    /// Attach the game server service.
    #[must_use]
    pub fn with_servers(mut self, servers: Arc<crate::servers::ServerService>) -> Self {
        self.servers = Some(servers);
        self
    }

    /// The game server service, or an internal error when the state was built without it.
    pub fn servers(&self) -> Result<&Arc<crate::servers::ServerService>, ApiError> {
        self.servers.as_ref().ok_or_else(|| {
            ApiError::internal(anyhow::anyhow!("no game server service is attached"))
        })
    }

    /// Attach the self-update service.
    #[must_use]
    pub fn with_updates(mut self, updates: Arc<crate::updates::UpdateService>) -> Self {
        self.updates = Some(updates);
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

    /// Use `store` for the copies of the game catalog.
    #[must_use]
    pub fn with_catalog(mut self, store: Arc<CatalogStore>) -> Self {
        self.catalog = store;
        self
    }

    /// The game catalog in use. Needs no network.
    pub async fn current_catalog(&self) -> Result<Arc<Catalog>, ApiError> {
        self.catalog
            .current(&Selection::of(self.settings.as_deref()))
            .await
            .map_err(ApiError::internal)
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

/// Body limit and timeout of ordinary requests, and the settings that raise the body limit of
/// the routes in [`ROUTE_BODY_LIMITS`].
#[derive(Debug, Clone)]
struct RequestLimits {
    body: usize,
    timeout: Duration,
    settings: Option<Arc<Settings>>,
}

/// A route with a body limit of its own instead of `http.body_limit_bytes`.
struct RouteBodyLimit {
    method: axum::http::Method,
    /// Path segments; `{}` matches any non-empty segment.
    path: &'static [&'static str],
    /// The runtime setting that holds the limit; `None` when it is always `default`.
    setting: Option<&'static str>,
    default: i64,
}

/// Routes with a larger body limit. The handler reads the body with the default axum limit
/// disabled, so the limit here is the only one; it never drops below the global limit.
const ROUTE_BODY_LIMITS: [RouteBodyLimit; 7] = [
    RouteBodyLimit {
        method: axum::http::Method::POST,
        path: &["", "api", "v1", "profiles"],
        setting: Some(crate::catalog::profiles::MAX_FILE_BYTES_SETTING),
        default: crate::catalog::profiles::DEFAULT_MAX_FILE_BYTES,
    },
    RouteBodyLimit {
        method: axum::http::Method::POST,
        path: &["", "api", "v1", "profiles", "preview"],
        setting: Some(crate::catalog::profiles::MAX_FILE_BYTES_SETTING),
        default: crate::catalog::profiles::DEFAULT_MAX_FILE_BYTES,
    },
    RouteBodyLimit {
        method: axum::http::Method::PATCH,
        path: &["", "api", "v1", "profiles", "{}"],
        setting: Some(crate::catalog::profiles::MAX_FILE_BYTES_SETTING),
        default: crate::catalog::profiles::DEFAULT_MAX_FILE_BYTES,
    },
    RouteBodyLimit {
        method: axum::http::Method::POST,
        path: &["", "api", "v1", "catalog", "import"],
        setting: Some(crate::catalog::export::MAX_IMPORT_SETTING),
        default: crate::catalog::export::DEFAULT_MAX_IMPORT_BYTES,
    },
    RouteBodyLimit {
        method: axum::http::Method::POST,
        path: &["", "api", "v1", "portable", "import"],
        setting: Some(crate::catalog::export::MAX_IMPORT_SETTING),
        default: crate::catalog::export::DEFAULT_MAX_IMPORT_BYTES,
    },
    RouteBodyLimit {
        method: axum::http::Method::PUT,
        path: &["", "api", "v1", "me", "avatar"],
        setting: Some(crate::users::avatar::MAX_BYTES_SETTING),
        default: crate::users::avatar::DEFAULT_MAX_BYTES,
    },
    RouteBodyLimit {
        method: axum::http::Method::PUT,
        path: &["", "api", "v1", "games", "{}", "images", "{}"],
        setting: None,
        default: crate::api::game_images::MAX_BODY_BYTES,
    },
];

impl RequestLimits {
    /// The body limit of `request`: that of its [`ROUTE_BODY_LIMITS`] entry, but at least
    /// the global limit.
    fn body_for(&self, request: &Request) -> usize {
        let path: Vec<&str> = request.uri().path().split('/').collect();
        let matches = |entry: &&RouteBodyLimit| {
            entry.method == request.method()
                && entry.path.len() == path.len()
                && entry.path.iter().zip(&path).all(|(want, got)| {
                    if *want == "{}" {
                        !got.is_empty()
                    } else {
                        want == got
                    }
                })
        };
        let Some(entry) = ROUTE_BODY_LIMITS.iter().find(matches) else {
            return self.body;
        };
        let bytes = self
            .settings
            .as_ref()
            .zip(entry.setting)
            .and_then(|(settings, name)| settings.get::<i64>(name).ok())
            .unwrap_or(entry.default);
        usize::try_from(bytes).unwrap_or(usize::MAX).max(self.body)
    }
}

/// Whether the request uploads a game file or moves file manager content. Its handler enforces
/// its own size limit (`files.max_upload_bytes` or the editor limit) and stall timeouts instead
/// of the limits of ordinary requests, which would stop any real file.
fn is_file_upload(request: &Request) -> bool {
    let path = request.uri().path().split('/').collect::<Vec<_>>();
    let method = request.method();
    (method == axum::http::Method::POST
        && matches!(path.as_slice(), ["", "api", "v1", "games", id, "files"] if !id.is_empty()))
        || crate::api::files::is_transfer(method, &path)
}

/// Refuse bodies over the limit with 413 and requests that take too long with 408.
async fn request_limits(
    State(limits): State<RequestLimits>,
    request: Request,
    next: Next,
) -> Response {
    if is_file_upload(&request) {
        return next.run(request).await;
    }
    let limit = limits.body_for(&request);
    let (parts, body) = request.into_parts();
    if body
        .size_hint()
        .upper()
        .is_some_and(|size| size > limit as u64)
    {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let body = Body::new(http_body_util::Limited::new(body, limit));
    match tokio::time::timeout(limits.timeout, next.run(Request::from_parts(parts, body))).await {
        Ok(response) => response,
        Err(_) => StatusCode::REQUEST_TIMEOUT.into_response(),
    }
}

/// Assemble the router with the request-context, tracing, timeout, body-limit and security
/// header layers; unmatched paths fall through to the web UI.
///
/// Layers are listed inner to outer: the request-context layer runs after the security headers
/// so every inner layer and handler sees the request id, and every response, including
/// timeouts and body-limit rejections, carries the security headers. IP rules run first, before
/// the body limit, CSRF checks and routing, so a refused address reaches no handler. CSRF
/// checks run before routing; the authorization guard runs after routing and before any handler.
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
            crate::updates::maintenance::enforce,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::csrf::enforce,
        ))
        .layer(middleware::from_fn_with_state(
            RequestLimits {
                body: body_limit,
                timeout,
                settings: state.settings.clone(),
            },
            request_limits,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            crate::http::ipfilter::enforce,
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
