//! Streaming an artifact into staging, with resume and a size cap.
//!
//! A [`ByteSource`] answers "give me the file from byte N". [`Downloader::fetch`] writes the
//! answer through a `Confined` staging directory, asks for the rest with a `Range` request
//! when the connection drops, and gives up after three attempts. The file is created only
//! once a source has answered, so a refused URL leaves nothing behind. Nothing here checks the
//! hash: the caller verifies the staged file before it uses it.

use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use gw_common::net::{
    CallerHosts, HostAllowlist, NetClient, NetClientBuilder, NetError, SharedAllowlist, Url,
};
use gw_common::paths::Confined;
use reqwest::header::{CONTENT_LENGTH, CONTENT_RANGE, HeaderMap, HeaderName, HeaderValue, RANGE};
use rustls::ClientConfig;
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use uuid::Uuid;

use super::{ArtifactSource, InstallError, ProgressSink};
use crate::conn::ServerUrl;

/// Attempts a download gets, the first included.
pub const ATTEMPTS: u32 = 3;

/// Pause before a retry.
const RETRY_DELAY: Duration = Duration::from_secs(2);

/// Time one request may take, a whole artifact transfer included.
const TRANSFER_TIMEOUT: Duration = Duration::from_hours(6);

/// Why a source could not deliver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchError {
    /// The destination or a redirect is not allowed; never retried.
    Blocked(String),
    /// The server refused for good (not found, forbidden, a redirect we do not follow).
    Refused(u16),
    /// The range asked for is past the end of the file.
    RangeNotSatisfiable,
    /// A network failure or a busy server; worth another attempt.
    Transient(String),
}

impl FetchError {
    fn from_net(error: NetError) -> Self {
        match error {
            NetError::Blocked(blocked) => Self::Blocked(blocked.to_string()),
            NetError::InvalidUrl => Self::Blocked("the URL is not valid".to_owned()),
            NetError::Setup(message) => Self::Blocked(message),
            NetError::TooLarge(_) => Self::Refused(0),
            NetError::Timeout => Self::Transient("the request timed out".to_owned()),
            NetError::Transport(message) => Self::Transient(message),
        }
    }
}

/// The body of an answer, read in pieces.
pub trait Body: Send {
    /// The next piece, or `None` at the end.
    fn next(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, FetchError>>;
}

/// An answer to a request for the file from some byte on.
pub struct Opened {
    /// The byte the body starts at: the requested start for a partial answer, zero when the
    /// source sent the whole file.
    pub offset: u64,
    /// Size of the whole file, when the source said.
    pub total: Option<u64>,
    /// The bytes.
    pub body: Box<dyn Body>,
}

/// Somewhere an artifact can be read from.
pub trait ByteSource: Send + Sync {
    /// Ask for the file starting at byte `from`.
    fn open(&self, from: u64) -> BoxFuture<'_, Result<Opened, FetchError>>;
}

/// Turns the status and headers of an HTTP answer into where the body starts.
fn interpret(
    status: u16,
    headers: &HeaderMap,
    from: u64,
) -> Result<(u64, Option<u64>), FetchError> {
    match status {
        200 => {
            let total = headers
                .get(CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse().ok());
            Ok((0, total))
        }
        206 => {
            let range = headers
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_content_range);
            match range {
                Some((start, total)) if start == from => Ok((start, total)),
                _ => Err(FetchError::Transient(
                    "the partial answer does not start where it was asked to".to_owned(),
                )),
            }
        }
        416 => Err(FetchError::RangeNotSatisfiable),
        408 | 425 | 429 | 500..=599 => {
            Err(FetchError::Transient(format!("the host answered {status}")))
        }
        other => Err(FetchError::Refused(other)),
    }
}

/// `bytes START-END/TOTAL` as (start, total); the total is `None` for `*`.
fn parse_content_range(value: &str) -> Option<(u64, Option<u64>)> {
    let rest = value.trim().strip_prefix("bytes ")?;
    let (span, total) = rest.split_once('/')?;
    let (start, _end) = span.split_once('-')?;
    let total = match total.trim() {
        "*" => None,
        text => Some(text.parse().ok()?),
    };
    Some((start.trim().parse().ok()?, total))
}

fn range_header(from: u64) -> Option<(HeaderName, HeaderValue)> {
    (from > 0).then(|| {
        (
            RANGE,
            HeaderValue::from_str(&format!("bytes={from}-"))
                .unwrap_or_else(|_| HeaderValue::from_static("bytes=0-")),
        )
    })
}

/// A file of the server's store, fetched over the mTLS connection Woven uses for its session.
pub struct ServerSource {
    client: reqwest::Client,
    url: String,
}

impl std::fmt::Debug for ServerSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerSource").finish_non_exhaustive()
    }
}

impl ServerSource {
    /// The file `file_id` of `server`, presenting the client identity in `tls`. Redirects are
    /// never followed and no proxy is used, like the session connection.
    pub fn new(server: &ServerUrl, tls: ClientConfig, file_id: Uuid) -> Result<Self, InstallError> {
        Self::at(
            server,
            tls,
            &format!("/woven/v1/files/{}", file_id.hyphenated()),
        )
    }

    /// The route `path` of `server` (built by the caller from trusted parts, never from a
    /// command), with the same client as [`ServerSource::new`].
    pub fn at(server: &ServerUrl, tls: ClientConfig, path: &str) -> Result<Self, InstallError> {
        let client = reqwest::Client::builder()
            .tls_backend_preconfigured(tls)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .http1_only()
            .timeout(TRANSFER_TIMEOUT)
            .connect_timeout(Duration::from_secs(15))
            .user_agent(concat!("gw-woven/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| InstallError::Download(format!("cannot build the HTTP client: {e}")))?;
        let url = server.https(path);
        Ok(Self { client, url })
    }

    #[cfg(test)]
    #[allow(clippy::expect_used)]
    pub(crate) fn plain(url: String) -> Self {
        let tls = ClientConfig::builder_with_provider(crate::conn::tls::provider())
            .with_safe_default_protocol_versions()
            .expect("protocol versions")
            .with_root_certificates(rustls::RootCertStore::empty())
            .with_no_client_auth();
        Self {
            client: reqwest::Client::builder()
                .tls_backend_preconfigured(tls)
                .no_proxy()
                .build()
                .expect("test client"),
            url,
        }
    }
}

struct ReqwestBody(reqwest::Response);

impl Body for ReqwestBody {
    fn next(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, FetchError>> {
        Box::pin(async move {
            self.0
                .chunk()
                .await
                .map(|chunk| chunk.map(|bytes| bytes.to_vec()))
                .map_err(|e| FetchError::Transient(e.without_url().to_string()))
        })
    }
}

impl ByteSource for ServerSource {
    fn open(&self, from: u64) -> BoxFuture<'_, Result<Opened, FetchError>> {
        Box::pin(async move {
            let mut request = self.client.get(&self.url);
            if let Some((name, value)) = range_header(from) {
                request = request.header(name, value);
            }
            let response = request
                .send()
                .await
                .map_err(|e| FetchError::Transient(e.without_url().to_string()))?;
            let (offset, total) = interpret(response.status().as_u16(), response.headers(), from)?;
            Ok(Opened {
                offset,
                total,
                body: Box::new(ReqwestBody(response)),
            })
        })
    }
}

/// A direct vendor download through the SSRF-guarded client.
///
/// The URL must be `https` and its host must be in the plan's hosts; the client re-checks every
/// redirect hop against the same hosts and refuses private, link-local and metadata addresses
/// when it connects.
pub struct VendorSource {
    client: NetClient,
    url: String,
}

impl std::fmt::Debug for VendorSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VendorSource").finish_non_exhaustive()
    }
}

impl VendorSource {
    /// A source for `url`, limited to `hosts`, over `client` (built with the same hosts, see
    /// [`NetSources`]).
    pub fn new(client: NetClient, url: &str, hosts: &[String]) -> Result<Self, InstallError> {
        let parsed = Url::parse(url)
            .map_err(|_| InstallError::HostNotAllowed("the URL is not valid".to_owned()))?;
        if parsed.scheme() != "https" {
            return Err(InstallError::HostNotAllowed(
                "vendor downloads must use https".to_owned(),
            ));
        }
        Self::checked(client, parsed, hosts)
    }

    fn checked(client: NetClient, parsed: Url, hosts: &[String]) -> Result<Self, InstallError> {
        let listed = parsed
            .host_str()
            .is_some_and(|host| CallerHosts::new(hosts).contains(host));
        if !listed {
            return Err(InstallError::HostNotAllowed(
                "the host is not in the game's allowed download hosts".to_owned(),
            ));
        }
        Ok(Self {
            client,
            url: parsed.into(),
        })
    }

    #[cfg(test)]
    pub(crate) fn plain_http(
        client: NetClient,
        url: &str,
        hosts: &[String],
    ) -> Result<Self, InstallError> {
        let parsed = Url::parse(url)
            .map_err(|_| InstallError::HostNotAllowed("the URL is not valid".to_owned()))?;
        Self::checked(client, parsed, hosts)
    }
}

struct NetBody(gw_common::net::NetStream);

impl Body for NetBody {
    fn next(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, FetchError>> {
        Box::pin(async move { self.0.chunk().await.map_err(FetchError::from_net) })
    }
}

impl ByteSource for VendorSource {
    fn open(&self, from: u64) -> BoxFuture<'_, Result<Opened, FetchError>> {
        Box::pin(async move {
            let mut request = self.client.get(&self.url).map_err(FetchError::from_net)?;
            if let Some((name, value)) = range_header(from) {
                request = request.header(name, value);
            }
            let stream = request.stream().await.map_err(FetchError::from_net)?;
            let (offset, total) = interpret(stream.status.as_u16(), &stream.headers, from)?;
            Ok(Opened {
                offset,
                total,
                body: Box::new(NetBody(stream)),
            })
        })
    }
}

/// Builds the [`ByteSource`] of an [`ArtifactSource`].
pub trait SourceFactory: Send + Sync + 'static {
    /// The source for `source`, or why it is not allowed.
    fn open(&self, source: &ArtifactSource) -> Result<Box<dyn ByteSource>, InstallError>;
}

/// The real sources: the server's file store and allowlisted vendor hosts.
pub struct NetSources {
    server: ServerUrl,
    tls: Arc<dyn Fn() -> Result<ClientConfig, InstallError> + Send + Sync>,
    ssrf_allow: SharedAllowlist,
}

impl std::fmt::Debug for NetSources {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetSources").finish_non_exhaustive()
    }
}

impl NetSources {
    /// Sources for `server`; `tls` yields the client identity for each file request (the
    /// certificate can be renewed between installs). The SSRF allowlist is empty: a vendor
    /// host that resolves to a private address is always refused.
    pub fn new(
        server: ServerUrl,
        tls: impl Fn() -> Result<ClientConfig, InstallError> + Send + Sync + 'static,
    ) -> Self {
        let (list, _) = HostAllowlist::parse::<&str>(&[]);
        Self {
            server,
            tls: Arc::new(tls),
            ssrf_allow: SharedAllowlist::new(list),
        }
    }
}

impl SourceFactory for NetSources {
    fn open(&self, source: &ArtifactSource) -> Result<Box<dyn ByteSource>, InstallError> {
        match source {
            ArtifactSource::ServerFile { file_id } => Ok(Box::new(ServerSource::new(
                &self.server,
                (self.tls)()?,
                *file_id,
            )?)),
            ArtifactSource::Vendor { url, allowed_hosts } => {
                let client = NetClientBuilder::new(self.ssrf_allow.clone())
                    .caller_hosts(CallerHosts::new(allowed_hosts))
                    .timeout(TRANSFER_TIMEOUT)
                    .build()
                    .map_err(|e| InstallError::Download(e.to_string()))?;
                Ok(Box::new(VendorSource::new(client, url, allowed_hosts)?))
            }
        }
    }
}

/// Downloads into staging with resume.
#[derive(Debug, Clone, Copy)]
pub struct Downloader {
    attempts: u32,
    retry_delay: Duration,
}

impl Default for Downloader {
    fn default() -> Self {
        Self {
            attempts: ATTEMPTS,
            retry_delay: RETRY_DELAY,
        }
    }
}

impl Downloader {
    /// A downloader with the default attempts and pause.
    pub fn new() -> Self {
        Self::default()
    }

    /// Pause `delay` before each retry.
    #[must_use]
    pub const fn retry_delay(mut self, delay: Duration) -> Self {
        self.retry_delay = delay;
        self
    }

    /// Download `source` into the new file `rel` of `staging`; returns its size. A dropped
    /// connection resumes with a `Range` request; a source that ignores the range restarts
    /// the file. The size is capped at `max_bytes` both by what the source announces and by
    /// the bytes actually written.
    pub async fn fetch(
        &self,
        source: &dyn ByteSource,
        staging: &Confined,
        rel: &str,
        max_bytes: u64,
        sink: &dyn ProgressSink,
    ) -> Result<u64, InstallError> {
        let mut file: Option<tokio::fs::File> = None;
        let mut written: u64 = 0;
        let mut last_error = String::from("no attempt was made");
        let mut reported_percent = 0u8;
        for attempt in 1..=self.attempts {
            if sink.is_cancelled() {
                return Err(InstallError::Cancelled);
            }
            if attempt > 1 {
                tokio::time::sleep(self.retry_delay).await;
            }
            let opened = match source.open(written).await {
                Ok(opened) => opened,
                Err(FetchError::Blocked(why)) => return Err(InstallError::HostNotAllowed(why)),
                Err(FetchError::Refused(status)) => {
                    return Err(InstallError::Download(format!(
                        "the host answered {status}"
                    )));
                }
                Err(FetchError::RangeNotSatisfiable) => {
                    // The partial file is not a prefix of what the source has now.
                    if let Some(file) = file.as_mut() {
                        restart(file).await?;
                        written = 0;
                    }
                    "the saved part does not match the file".clone_into(&mut last_error);
                    continue;
                }
                Err(FetchError::Transient(why)) => {
                    last_error = why;
                    continue;
                }
            };
            if opened.total.is_some_and(|total| total > max_bytes) {
                return Err(InstallError::TooLarge(max_bytes));
            }
            if file.is_none() {
                file = Some(tokio::fs::File::from_std(staging.create_new(rel)?));
            }
            let Some(file) = file.as_mut() else {
                return Err(InstallError::Task);
            };
            if opened.offset != written {
                if opened.offset != 0 {
                    return Err(InstallError::Download(
                        "the source answered from the wrong offset".to_owned(),
                    ));
                }
                restart(file).await?;
                written = 0;
            }
            let mut body = opened.body;
            let outcome = loop {
                if sink.is_cancelled() {
                    return Err(InstallError::Cancelled);
                }
                match body.next().await {
                    Ok(Some(chunk)) => {
                        let len = chunk.len() as u64;
                        if written.saturating_add(len) > max_bytes {
                            return Err(InstallError::TooLarge(max_bytes));
                        }
                        file.write_all(&chunk).await?;
                        written += len;
                        if let Some(total) = opened.total.filter(|total| *total > 0) {
                            let percent =
                                u8::try_from((written.saturating_mul(100) / total).min(100))
                                    .unwrap_or(100);
                            if percent >= reported_percent.saturating_add(5) {
                                reported_percent = percent;
                                sink.report("downloading", Some(percent), "downloading the file")
                                    .await;
                            }
                        }
                    }
                    Ok(None) => break Ok(()),
                    Err(error) => break Err(error),
                }
            };
            match outcome {
                Ok(()) => {
                    if opened.total.is_some_and(|total| total != written) {
                        "the connection ended before the whole file arrived"
                            .clone_into(&mut last_error);
                        continue;
                    }
                    file.flush().await?;
                    file.sync_all().await?;
                    return Ok(written);
                }
                Err(FetchError::Blocked(why)) => return Err(InstallError::HostNotAllowed(why)),
                Err(FetchError::Refused(status)) => {
                    return Err(InstallError::Download(format!(
                        "the host answered {status}"
                    )));
                }
                Err(FetchError::RangeNotSatisfiable) => {
                    "unexpected range answer".clone_into(&mut last_error);
                }
                Err(FetchError::Transient(why)) => last_error = why,
            }
        }
        Err(InstallError::Download(format!(
            "gave up after {} attempts: {last_error}",
            self.attempts
        )))
    }
}

async fn restart(file: &mut tokio::fs::File) -> Result<(), InstallError> {
    file.set_len(0).await?;
    file.seek(std::io::SeekFrom::Start(0)).await?;
    Ok(())
}
