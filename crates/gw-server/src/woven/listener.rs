//! The Woven listener on `woven.bind`: TLS 1.3 only, with client certificates of the internal
//! CA, serving the enrollment and renewal routes and the Woven WebSocket.
//!
//! TLS offers client authentication but does not require it, so a host without a certificate
//! can reach `POST /woven/v1/enroll` and the install routes (`woven::install`), which take a
//! token or, for the two install scripts, nothing. Every other route enforces the certificate:
//! after the handshake each request's leaf certificate goes through
//! [`authenticate_peer`], and an admitted host is attached as a [`WovenPeer`] extension.
//! `GET /woven/v1/ws` answers 401 without one.
//!
//! The listener's certificate is the CA-signed identity from [`WovenState::server_identity`],
//! resolved per handshake so a reissued certificate is used without a restart. There is no
//! plain HTTP and no TLS 1.2 on this port.

use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use anyhow::{Context as _, Result};
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::serve::{IncomingStream, Listener};
use axum::{Extension, Router};
use gw_protocol::files::MAX_TRANSFER_CHUNK_BYTES;
use rustls::client::danger::HandshakeSignatureValid;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::server::{ClientHello, ResolvesServerCert, WebPkiClientVerifier};
use rustls::sign::CertifiedKey;
use rustls::{
    CertificateError, DigitallySignedStruct, DistinguishedName, RootCertStore, SignatureScheme,
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tokio::task::JoinHandle;
use tokio::time::{Instant, Sleep};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::timeout::TimeoutLayer;

use super::WovenState;
use super::ca::{ClientCertId, ServerIdentity};
use super::enroll::{self, PeerAddr};
use super::hosts::{PeerRejection, WovenPeer, authenticate_peer};
use super::hub::{ErrorStage, WovenHub};
use super::session::{self, Admission};
use crate::app::AppState;
use crate::auth::now;
use crate::error::ApiError;

pub use gw_protocol::listener::WS_PATH;

/// Error code of a WebSocket upgrade refused because the host check could not run.
pub const CHECK_UNAVAILABLE: &str = "woven_check_unavailable";
/// Time a client has to complete the TLS handshake.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// TLS handshakes in progress at once; further connections are dropped.
pub const MAX_PENDING_HANDSHAKES: usize = 256;
/// Established connections at once; further connections are dropped after the handshake.
pub const MAX_CONNECTIONS: usize = 4096;
/// How many connections the listener holds at once.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// TLS handshakes in progress at once; further connections are dropped.
    pub pending_handshakes: usize,
    /// Established connections at once; further connections are dropped after the handshake.
    pub connections: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            pending_handshakes: MAX_PENDING_HANDSHAKES,
            connections: MAX_CONNECTIONS,
        }
    }
}
/// A connection that neither sends nor receives anything for this long is closed. Woven sends
/// a heartbeat every 15 seconds and a download in progress keeps moving, so only dead or
/// stalled clients reach it.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(120);
/// Time an HTTP request may take; the WebSocket only needs it until the upgrade.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Largest request body on any route of this listener.
const BODY_LIMIT: usize = enroll::BODY_LIMIT;
/// How often the listener certificate is checked for renewal.
const IDENTITY_REFRESH: Duration = Duration::from_hours(1);
/// Time sessions get to close at shutdown.
const SESSION_DRAIN: Duration = Duration::from_secs(5);
const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_secs(1);
/// Largest outbound WebSocket write buffer: room for two full frames.
const MAX_WRITE_BUFFER: usize = 2 * gw_protocol::limits::MAX_FRAME_BYTES + 128 * 1024;

/// The running listener.
#[derive(Debug)]
pub struct ListenerHandle {
    local: SocketAddr,
    task: JoinHandle<()>,
}

impl ListenerHandle {
    /// The bound address.
    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }

    /// Wait until the listener stopped, after the shutdown token fired.
    pub async fn join(self) {
        if let Err(error) = self.task.await {
            tracing::error!(%error, "woven listener task failed");
        }
    }
}

/// Bind `woven.bind` and start serving.
pub async fn bind(state: AppState) -> Result<ListenerHandle> {
    let bind = state.config.woven.bind;
    let tcp = TcpListener::bind(bind)
        .await
        .with_context(|| format!("cannot bind the Woven listener to {bind}"))?;
    start(state, tcp)
}

/// Serve the Woven listener on `tcp` until the shutdown token fires: the routes, the session
/// hub's revocation watch, the command dispatcher and the renewal of the listener
/// certificate.
pub fn start(state: AppState, tcp: TcpListener) -> Result<ListenerHandle> {
    start_with_limits(state, tcp, Limits::default())
}

/// [`start`] with other connection limits.
pub fn start_with_limits(
    state: AppState,
    tcp: TcpListener,
    limits: Limits,
) -> Result<ListenerHandle> {
    let woven = Arc::clone(state.woven.as_ref().context("no Woven state is attached")?);
    let hub = Arc::clone(woven.hub());
    let config = tls_config(&woven)?;
    let local = tcp.local_addr()?;
    let listener = WovenListener::new(tcp, config, Arc::clone(&hub), limits);
    let shutdown = state.shutdown.clone();
    let app = router(state).into_make_service_with_connect_info::<WovenConnection>();
    // Subscribed before the first session can start, so no answer from Woven is missed.
    let dispatcher = super::dispatcher::start(Arc::clone(woven.commands()));
    let task = tokio::spawn(async move {
        let watch =
            tokio::spawn(Arc::clone(&hub).watch(woven.subscribe_revocations(), shutdown.clone()));
        let refresh = tokio::spawn(refresh_identity(Arc::clone(&woven), shutdown.clone()));
        tracing::info!(bind = %local, "woven listener started");
        if let Err(error) = axum::serve(listener, app)
            .with_graceful_shutdown(shutdown.clone().cancelled_owned())
            .await
        {
            tracing::error!(%error, "woven listener failed");
            shutdown.cancel();
        }
        hub.drain(SESSION_DRAIN).await;
        let _ = watch.await;
        let _ = refresh.await;
        dispatcher.join().await;
        tracing::info!("woven listener stopped");
    });
    Ok(ListenerHandle { local, task })
}

async fn refresh_identity(woven: Arc<WovenState>, shutdown: tokio_util::sync::CancellationToken) {
    let mut tick = tokio::time::interval(IDENTITY_REFRESH);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tick.tick().await;
    loop {
        tokio::select! {
            () = shutdown.cancelled() => break,
            _ = tick.tick() => {
                if let Err(error) = woven.server_identity().await {
                    tracing::error!(%error, "cannot renew the Woven listener certificate");
                }
            }
        }
    }
}

/// The routes of the Woven listener with the certificate check in front.
pub fn router(state: AppState) -> Router {
    Router::new()
        .route(WS_PATH, get(upgrade))
        .merge(enroll::routes())
        .merge(super::downloads::routes())
        .merge(super::install::routes())
        .merge(super::updates::routes())
        .merge(crate::servers::steam_accounts::woven_routes())
        .layer(RequestBodyLimitLayer::new(BODY_LIMIT))
        .merge(
            crate::servers::files::woven_routes()
                .layer(RequestBodyLimitLayer::new(MAX_TRANSFER_CHUNK_BYTES)),
        )
        .layer(middleware::from_fn_with_state(state.clone(), identify))
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            REQUEST_TIMEOUT,
        ))
        .with_state(state)
}

/// The rustls configuration: TLS 1.3 only, HTTP/1.1, client certificates of the CA bundle
/// offered and verified but optional, the listener identity resolved per handshake.
pub fn tls_config(woven: &Arc<WovenState>) -> Result<Arc<rustls::ServerConfig>> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut roots = RootCertStore::empty();
    for root in woven.ca().roots() {
        roots
            .add(root)
            .context("a Woven CA certificate is not a usable trust anchor")?;
    }
    let inner = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), Arc::clone(&provider))
        .allow_unauthenticated()
        .build()
        .context("cannot build the Woven client certificate verifier")?;
    let verifier = Arc::new(AttributingVerifier {
        inner,
        hub: Arc::clone(woven.hub()),
    });
    let resolver = Arc::new(IdentityResolver {
        woven: Arc::clone(woven),
        provider: Arc::clone(&provider),
        current: Mutex::new(None),
    });
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .context("selecting TLS 1.3")?
        .with_client_cert_verifier(verifier)
        .with_cert_resolver(resolver);
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

/// Serves the listener identity last issued by [`WovenState::server_identity`], converting it
/// once per issue.
struct IdentityResolver {
    woven: Arc<WovenState>,
    provider: Arc<CryptoProvider>,
    current: Mutex<Option<(Arc<ServerIdentity>, Arc<CertifiedKey>)>>,
}

impl std::fmt::Debug for IdentityResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IdentityResolver").finish_non_exhaustive()
    }
}

impl ResolvesServerCert for IdentityResolver {
    fn resolve(&self, _hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let identity = self.woven.cached_server_identity()?;
        let mut current = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((issued, key)) = current.as_ref()
            && Arc::ptr_eq(issued, &identity)
        {
            return Some(Arc::clone(key));
        }
        match CertifiedKey::from_der(
            identity.chain.clone(),
            identity.key.clone_key(),
            &self.provider,
        ) {
            Ok(key) => {
                let key = Arc::new(key);
                *current = Some((identity, Arc::clone(&key)));
                Some(key)
            }
            Err(error) => {
                tracing::error!(%error, "the Woven listener certificate is unusable");
                None
            }
        }
    }
}

/// The `WebPKI` client verifier, which also records an expired or not yet valid certificate of
/// this CA as the last connection error of its host. Other failures cannot be tied to a host:
/// the certificate's name is only trusted once its chain verifies.
#[derive(Debug)]
struct AttributingVerifier {
    inner: Arc<dyn ClientCertVerifier>,
    hub: Arc<WovenHub>,
}

impl AttributingVerifier {
    fn attribute(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        error: &rustls::Error,
    ) {
        let rustls::Error::InvalidCertificate(error) = error else {
            return;
        };
        let expired = match error {
            CertificateError::Expired | CertificateError::ExpiredContext { .. } => true,
            CertificateError::NotValidYet | CertificateError::NotValidYetContext { .. } => false,
            _ => return,
        };
        let Ok((_, cert)) = x509_parser::parse_x509_certificate(end_entity.as_ref()) else {
            return;
        };
        let validity = cert.validity();
        let inside = if expired {
            validity.not_after.timestamp() - 1
        } else {
            validity.not_before.timestamp() + 1
        };
        let Ok(inside) = u64::try_from(inside) else {
            return;
        };
        let at = UnixTime::since_unix_epoch(Duration::from_secs(inside));
        if self
            .inner
            .verify_client_cert(end_entity, intermediates, at)
            .is_ok()
            && let Some(id) = ClientCertId::parse(end_entity.as_ref())
        {
            let reason = if expired {
                "certificate expired"
            } else {
                "certificate not yet valid; check the host clock"
            };
            self.hub.record_error(&id.host_id, ErrorStage::Tls, reason);
        }
    }
}

impl ClientCertVerifier for AttributingVerifier {
    fn offer_client_auth(&self) -> bool {
        self.inner.offer_client_auth()
    }

    fn client_auth_mandatory(&self) -> bool {
        self.inner.client_auth_mandatory()
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        self.inner.root_hint_subjects()
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        self.inner
            .verify_client_cert(end_entity, intermediates, now)
            .inspect_err(|error| self.attribute(end_entity, intermediates, error))
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// One established Woven connection: the TLS stream, its idle deadline and its connection
/// slot.
pub type WovenIo = IdleIo<TlsStream<TcpStream>>;

/// A stream that fails with `TimedOut` once it has made no progress for its idle timeout.
/// Bytes read reset the deadline, so do bytes written: a long download to a slow reader, or a
/// response body that produces data slowly, keeps the connection while it moves.
#[derive(Debug)]
pub struct IdleIo<S> {
    inner: S,
    timeout: Duration,
    idle: Pin<Box<Sleep>>,
    _slot: OwnedSemaphorePermit,
}

impl<S> IdleIo<S> {
    /// `inner` holding `slot`, closed after `timeout` without progress.
    pub fn new(inner: S, slot: OwnedSemaphorePermit, timeout: Duration) -> Self {
        Self {
            inner,
            timeout,
            idle: Box::pin(tokio::time::sleep(timeout)),
            _slot: slot,
        }
    }

    fn progressed(&mut self) {
        let deadline = Instant::now() + self.timeout;
        self.idle.as_mut().reset(deadline);
    }

    /// Written bytes count as progress; a write that cannot proceed (the peer stopped
    /// reading) ends at the idle deadline like a read.
    fn after_write(
        &mut self,
        cx: &mut Context<'_>,
        polled: Poll<io::Result<usize>>,
    ) -> Poll<io::Result<usize>> {
        match polled {
            Poll::Ready(Ok(n)) => {
                if n > 0 {
                    self.progressed();
                }
                Poll::Ready(Ok(n))
            }
            Poll::Ready(Err(e)) => Poll::Ready(Err(e)),
            Poll::Pending => self.poll_idle(cx).map(Err),
        }
    }

    fn poll_idle(&mut self, cx: &mut Context<'_>) -> Poll<io::Error> {
        self.idle
            .as_mut()
            .poll(cx)
            .map(|()| io::Error::new(io::ErrorKind::TimedOut, "woven connection idle"))
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for IdleIo<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        match Pin::new(&mut self.inner).poll_read(cx, buf) {
            Poll::Ready(result) => {
                if buf.filled().len() > before {
                    self.progressed();
                }
                Poll::Ready(result)
            }
            Poll::Pending => self.poll_idle(cx).map(Err),
        }
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for IdleIo<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let polled = Pin::new(&mut self.inner).poll_write(cx, buf);
        self.after_write(cx, polled)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let polled = Pin::new(&mut self.inner).poll_write_vectored(cx, bufs);
        self.after_write(cx, polled)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }
}

/// Accepts TCP connections, completes TLS handshakes off the serve loop and yields
/// established connections within the connection limit. Failed handshakes are kept as
/// unattributed connection errors.
#[derive(Debug)]
pub struct WovenListener {
    accepted: mpsc::Receiver<(WovenIo, SocketAddr)>,
    local: SocketAddr,
    task: JoinHandle<()>,
}

impl WovenListener {
    fn new(
        tcp: TcpListener,
        config: Arc<rustls::ServerConfig>,
        hub: Arc<WovenHub>,
        limits: Limits,
    ) -> Self {
        let local = tcp
            .local_addr()
            .unwrap_or_else(|_| SocketAddr::from(([0, 0, 0, 0], 0)));
        let (tx, accepted) = mpsc::channel(64);
        let task = tokio::spawn(accept_loop(tcp, TlsAcceptor::from(config), hub, tx, limits));
        Self {
            accepted,
            local,
            task,
        }
    }
}

impl Drop for WovenListener {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Listener for WovenListener {
    type Io = WovenIo;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.accepted.recv().await {
            Some(connection) => connection,
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        Ok(self.local)
    }
}

async fn accept_loop(
    tcp: TcpListener,
    acceptor: TlsAcceptor,
    hub: Arc<WovenHub>,
    tx: mpsc::Sender<(WovenIo, SocketAddr)>,
    limits: Limits,
) {
    let pending = Arc::new(Semaphore::new(limits.pending_handshakes));
    let established = Arc::new(Semaphore::new(limits.connections));
    loop {
        let (stream, peer) = match tcp.accept().await {
            Ok(accepted) => accepted,
            Err(error) => {
                tracing::warn!(%error, "woven tcp accept failed");
                tokio::time::sleep(ACCEPT_ERROR_BACKOFF).await;
                continue;
            }
        };
        let Ok(handshake) = Arc::clone(&pending).try_acquire_owned() else {
            tracing::debug!(%peer, "dropping a Woven connection: too many pending TLS handshakes");
            continue;
        };
        let (acceptor, hub, tx, established) = (
            acceptor.clone(),
            Arc::clone(&hub),
            tx.clone(),
            Arc::clone(&established),
        );
        tokio::spawn(async move {
            let ip = peer.ip().to_canonical();
            let tls = match tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
                Ok(Ok(tls)) => tls,
                Ok(Err(error)) => {
                    tracing::debug!(%peer, %error, "woven TLS handshake failed");
                    hub.record_unattributed(ip, &format!("TLS handshake failed: {error}"));
                    return;
                }
                Err(_) => {
                    hub.record_unattributed(ip, "TLS handshake timed out");
                    return;
                }
            };
            drop(handshake);
            let Ok(slot) = established.try_acquire_owned() else {
                tracing::warn!(%peer, "dropping a Woven connection: connection limit reached");
                return;
            };
            let _ = tx.send((WovenIo::new(tls, slot, IDLE_TIMEOUT), peer)).await;
        });
    }
}

/// What a request on the Woven listener knows about its connection.
#[derive(Debug, Clone)]
pub struct WovenConnection {
    /// The TCP peer.
    pub remote: SocketAddr,
    /// The verified client certificate, when one was presented.
    pub certificate: Option<CertificateDer<'static>>,
}

impl axum::extract::connect_info::Connected<IncomingStream<'_, WovenListener>> for WovenConnection {
    fn connect_info(stream: IncomingStream<'_, WovenListener>) -> Self {
        let certificate = stream
            .io()
            .inner
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|chain| chain.first())
            .cloned();
        Self {
            remote: *stream.remote_addr(),
            certificate,
        }
    }
}

/// A client certificate of this CA that [`authenticate_peer`] refused.
#[derive(Debug, Clone)]
pub struct RefusedPeer {
    /// The host the certificate names.
    pub host_id: String,
    /// Why it was refused.
    pub rejection: PeerRejection,
}

/// The connection's leaf certificate of an admitted peer.
#[derive(Debug, Clone)]
struct PeerCertificate(CertificateDer<'static>);

/// Attach the TCP peer as `ConnectInfo<SocketAddr>` and check the client certificate: an
/// admitted host becomes a [`WovenPeer`] extension, a refused one a [`RefusedPeer`].
async fn identify(State(state): State<AppState>, mut request: Request, next: Next) -> Response {
    let Some(ConnectInfo(connection)) = request
        .extensions()
        .get::<ConnectInfo<WovenConnection>>()
        .cloned()
    else {
        return next.run(request).await;
    };
    request
        .extensions_mut()
        .insert(ConnectInfo(connection.remote));
    let (Some(certificate), Ok(db)) = (connection.certificate, state.db()) else {
        return next.run(request).await;
    };
    match authenticate_peer(db, certificate.as_ref(), now()).await {
        Ok(peer) => {
            request.extensions_mut().insert(peer);
            request
                .extensions_mut()
                .insert(PeerCertificate(certificate));
        }
        Err(rejection) => {
            // The chain verified during the handshake, so the name in it can be trusted.
            if let Some(id) = ClientCertId::parse(certificate.as_ref()) {
                if let Ok(woven) = state.woven() {
                    woven.hub().record_error(
                        &id.host_id,
                        ErrorStage::Certificate,
                        &rejection.to_string(),
                    );
                }
                request.extensions_mut().insert(RefusedPeer {
                    host_id: id.host_id,
                    rejection,
                });
            }
        }
    }
    next.run(request).await
}

async fn upgrade(
    State(state): State<AppState>,
    PeerAddr(ip): PeerAddr,
    peer: Option<Extension<WovenPeer>>,
    certificate: Option<Extension<PeerCertificate>>,
    refused: Option<Extension<RefusedPeer>>,
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    let admission = match (peer, certificate, refused) {
        (Some(Extension(peer)), Some(Extension(PeerCertificate(certificate))), _) => {
            Admission::Peer { peer, certificate }
        }
        (_, _, Some(Extension(refused))) if refused.rejection.is_revocation() => {
            Admission::Revoked {
                host_id: refused.host_id,
            }
        }
        (_, _, Some(Extension(refused))) if refused.rejection == PeerRejection::Unavailable => {
            return ApiError::Coded {
                status: StatusCode::SERVICE_UNAVAILABLE,
                code: CHECK_UNAVAILABLE,
                message: "the host check is unavailable; try again later".into(),
            }
            .into_response();
        }
        _ => {
            return ApiError::Unauthorized("a valid client certificate is required".into())
                .into_response();
        }
    };
    let ws = match ws {
        Ok(ws) => ws,
        Err(rejection) => return rejection.into_response(),
    };
    ws.max_message_size(gw_protocol::limits::MAX_FRAME_BYTES)
        .max_frame_size(gw_protocol::limits::MAX_FRAME_BYTES)
        .max_write_buffer_size(MAX_WRITE_BUFFER)
        .on_upgrade(move |socket| session::run(state, socket, admission, ip))
}
