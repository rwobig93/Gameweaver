//! Outbound HTTP with an SSRF guard, for every fetch the server or Woven makes toward an
//! address that users or admins can influence (identity providers, downloads, images).
//!
//! [`NetClient`] wraps `reqwest` and enforces:
//!
//! - `https` only; plain `http` only for hosts or addresses in the admin allowlist, and never
//!   with [`NetClientBuilder::https_only`]
//! - connect-time address filtering in [`resolver::GuardedResolver`], so the connection uses
//!   exactly the addresses that passed the check; IP-literal URLs are judged by the same
//!   rules before the request ([`ssrf::check_url`])
//! - at most three redirects, each hop re-checked for scheme, IP literal and the caller's
//!   host set, and resolved through the same guard
//! - no system proxy unless one is configured explicitly; through a proxy the guard only
//!   sees the proxy's address
//! - a 10-second timeout and a body cap per request
//! - rustls with the aws-lc-rs provider passed explicitly and the platform's trust store

pub mod resolver;
pub mod ssrf;

use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::redirect;
pub use reqwest::{StatusCode, Url};

pub use resolver::{GuardedResolver, Lookup, LookupFuture, SystemLookup};
pub use ssrf::{
    AddressClass, Blocked, CallerHosts, HostAllowlist, SharedAllowlist, check_url, classify,
};

/// Default request timeout, connect included.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
/// Default most redirects followed.
pub const DEFAULT_MAX_REDIRECTS: usize = 3;

/// Failure of an outbound request. Messages never contain the request URL's query, headers
/// or body.
#[derive(Debug, thiserror::Error)]
pub enum NetError {
    /// The guard refused the destination or a redirect.
    #[error("{0}")]
    Blocked(Blocked),
    /// The URL is malformed.
    #[error("invalid URL")]
    InvalidUrl,
    /// No answer in time.
    #[error("the request timed out")]
    Timeout,
    /// The body exceeded the caller's cap.
    #[error("the response is larger than {0} bytes")]
    TooLarge(usize),
    /// The client could not be built.
    #[error("cannot build the HTTP client: {0}")]
    Setup(String),
    /// Connection, TLS or protocol failure.
    #[error("the request failed: {0}")]
    Transport(String),
}

impl NetError {
    fn from_reqwest(error: reqwest::Error) -> Self {
        if let Some(blocked) = find_blocked(&error) {
            return Self::Blocked(blocked);
        }
        if error.is_timeout() {
            return Self::Timeout;
        }
        let error = error.without_url();
        let mut text = error.to_string();
        let mut source = std::error::Error::source(&error);
        while let Some(inner) = source {
            text.push_str(": ");
            text.push_str(&inner.to_string());
            source = inner.source();
        }
        Self::Transport(text)
    }

    /// Whether the guard refused the destination.
    pub fn is_blocked(&self) -> bool {
        matches!(self, Self::Blocked(_))
    }
}

/// The [`Blocked`] refusal somewhere in an error's source chain.
fn find_blocked(error: &(dyn std::error::Error + 'static)) -> Option<Blocked> {
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(e) = current {
        if let Some(blocked) = e.downcast_ref::<Blocked>() {
            return Some(blocked.clone());
        }
        current = e.source();
    }
    None
}

/// Settings of a [`NetClient`].
#[derive(Clone)]
pub struct NetClientBuilder {
    allow: SharedAllowlist,
    lookup: Arc<dyn Lookup>,
    caller: Option<CallerHosts>,
    timeout: Duration,
    max_redirects: usize,
    https_only: bool,
    proxy: Option<String>,
    user_agent: String,
    #[cfg(any(test, feature = "test-support"))]
    trusted: Vec<rustls::pki_types::CertificateDer<'static>>,
}

impl std::fmt::Debug for NetClientBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetClientBuilder")
            .field("caller", &self.caller)
            .field("timeout", &self.timeout)
            .field("max_redirects", &self.max_redirects)
            .finish_non_exhaustive()
    }
}

impl NetClientBuilder {
    /// A builder vetting against `allow` with the defaults.
    pub fn new(allow: SharedAllowlist) -> Self {
        Self {
            allow,
            lookup: Arc::new(SystemLookup),
            caller: None,
            timeout: DEFAULT_TIMEOUT,
            max_redirects: DEFAULT_MAX_REDIRECTS,
            https_only: false,
            proxy: None,
            // Some download services refuse clients that do not say where to reach them.
            user_agent: concat!(
                "gameweaver/",
                env!("CARGO_PKG_VERSION"),
                " (+https://github.com/rwobig93/Gameweaver)"
            )
            .to_owned(),
            #[cfg(any(test, feature = "test-support"))]
            trusted: Vec::new(),
        }
    }

    /// Accept certificates of the authority `root` too, for tests that serve https on this
    /// machine.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn trust(mut self, root: rustls::pki_types::CertificateDer<'static>) -> Self {
        self.trusted.push(root);
        self
    }

    /// Restrict every request and redirect hop to `hosts`.
    #[must_use]
    pub fn caller_hosts(mut self, hosts: CallerHosts) -> Self {
        self.caller = Some(hosts);
        self
    }

    /// Resolve names through `lookup` instead of the operating system.
    #[must_use]
    pub fn lookup(mut self, lookup: Arc<dyn Lookup>) -> Self {
        self.lookup = lookup;
        self
    }

    /// Total time allowed per request.
    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Most redirects followed; `0` follows none and returns the redirect response, so a
    /// request body with credentials is never sent a second time.
    #[must_use]
    pub fn max_redirects(mut self, max: usize) -> Self {
        self.max_redirects = max;
        self
    }

    /// Refuse plain `http` also for hosts on the allowlist, in redirects too.
    #[must_use]
    pub fn https_only(mut self, only: bool) -> Self {
        self.https_only = only;
        self
    }

    /// Send every request through the proxy at `url`. The guard then only sees the proxy's
    /// address; a private proxy must be on the allowlist.
    #[must_use]
    pub fn proxy(mut self, url: impl Into<String>) -> Self {
        self.proxy = Some(url.into());
        self
    }

    /// Build the client.
    pub fn build(self) -> Result<NetClient, NetError> {
        let tls = tls_config()?;
        #[cfg(any(test, feature = "test-support"))]
        let tls = trusting(tls, self.trusted.clone())?;
        let resolver = GuardedResolver::new(self.allow.clone(), Arc::clone(&self.lookup));
        let (allow, caller, max) = (self.allow.clone(), self.caller.clone(), self.max_redirects);
        let https_only = self.https_only;
        let policy = if max == 0 {
            // The 3xx answer reaches the caller; nothing is resent anywhere.
            redirect::Policy::none()
        } else {
            redirect::Policy::custom(move |attempt| {
                if attempt.previous().len() > max {
                    return attempt.error(Blocked(format!("more than {max} redirects")));
                }
                match check_scheme(attempt.url(), https_only)
                    .and_then(|()| check_url(attempt.url(), &allow.get(), caller.as_ref()))
                {
                    Ok(()) => attempt.follow(),
                    Err(blocked) => attempt.error(blocked),
                }
            })
        };
        let mut builder = reqwest::Client::builder()
            .tls_backend_preconfigured(tls)
            .dns_resolver(Arc::new(resolver))
            .redirect(policy)
            .timeout(self.timeout)
            .connect_timeout(self.timeout)
            .user_agent(self.user_agent.as_str())
            .http1_only()
            .no_proxy();
        if let Some(proxy) = &self.proxy {
            let proxy = reqwest::Proxy::all(proxy.as_str())
                .map_err(|_| NetError::Setup("the proxy URL is not valid".into()))?;
            builder = builder.proxy(proxy);
        }
        let inner = builder
            .build()
            .map_err(|e| NetError::Setup(e.without_url().to_string()))?;
        Ok(NetClient {
            inner,
            allow: self.allow,
            caller: self.caller,
            https_only,
        })
    }
}

/// With `https_only` plain `http` is refused whatever the allowlist says.
fn check_scheme(url: &Url, https_only: bool) -> Result<(), Blocked> {
    if https_only && url.scheme() != "https" {
        return Err(Blocked("only https is allowed for this address".into()));
    }
    Ok(())
}

/// rustls client config with the aws-lc-rs provider and the platform verifier.
fn tls_config() -> Result<rustls::ClientConfig, NetError> {
    use rustls_platform_verifier::BuilderVerifierExt;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| NetError::Setup(e.to_string()))?
        .with_platform_verifier()
        .map_err(|e| NetError::Setup(e.to_string()))?
        .with_no_client_auth();
    Ok(config)
}

/// `config` accepting the authorities `roots` besides those of the platform.
#[cfg(any(test, feature = "test-support"))]
fn trusting(
    mut config: rustls::ClientConfig,
    roots: Vec<rustls::pki_types::CertificateDer<'static>>,
) -> Result<rustls::ClientConfig, NetError> {
    if roots.is_empty() {
        return Ok(config);
    }
    let provider = Arc::clone(config.crypto_provider());
    let verifier = rustls_platform_verifier::Verifier::new_with_extra_roots(roots, provider)
        .map_err(|e| NetError::Setup(e.to_string()))?;
    let verifier = Arc::new(verifier);
    config.dangerous().set_certificate_verifier(verifier);
    Ok(config)
}

/// The SSRF-guarded HTTP client. Cheap to clone.
#[derive(Debug, Clone)]
pub struct NetClient {
    inner: reqwest::Client,
    allow: SharedAllowlist,
    caller: Option<CallerHosts>,
    https_only: bool,
}

impl NetClient {
    /// A client vetting against `allow` with the defaults.
    pub fn new(allow: SharedAllowlist) -> Result<Self, NetError> {
        NetClientBuilder::new(allow).build()
    }

    fn checked(&self, url: &str) -> Result<Url, NetError> {
        let url = Url::parse(url).map_err(|_| NetError::InvalidUrl)?;
        check_scheme(&url, self.https_only)
            .and_then(|()| check_url(&url, &self.allow.get(), self.caller.as_ref()))
            .map_err(NetError::Blocked)?;
        Ok(url)
    }

    /// A GET request to `url`, checked before anything is sent.
    pub fn get(&self, url: &str) -> Result<NetRequest, NetError> {
        let url = self.checked(url)?;
        Ok(NetRequest(self.inner.get(url)))
    }

    /// A POST request to `url`, checked before anything is sent.
    pub fn post(&self, url: &str) -> Result<NetRequest, NetError> {
        let url = self.checked(url)?;
        Ok(NetRequest(self.inner.post(url)))
    }
}

/// A request being built.
#[derive(Debug)]
pub struct NetRequest(reqwest::RequestBuilder);

impl NetRequest {
    /// Add a header.
    #[must_use]
    pub fn header(self, name: HeaderName, value: HeaderValue) -> Self {
        Self(self.0.header(name, value))
    }

    /// HTTP basic authentication; the header is marked sensitive.
    #[must_use]
    pub fn basic_auth(self, user: &str, password: &str) -> Self {
        Self(self.0.basic_auth(user, Some(password)))
    }

    /// Bearer authentication; the header is marked sensitive.
    #[must_use]
    pub fn bearer(self, token: &str) -> Self {
        Self(self.0.bearer_auth(token))
    }

    /// An `application/x-www-form-urlencoded` body.
    #[must_use]
    pub fn form(self, pairs: &[(&str, &str)]) -> Self {
        let body = encode_form(pairs);
        Self(
            self.0
                .header(
                    reqwest::header::CONTENT_TYPE,
                    HeaderValue::from_static("application/x-www-form-urlencoded"),
                )
                .body(body),
        )
    }

    /// A body of `content_type`.
    #[must_use]
    pub fn body(self, content_type: &'static str, body: Vec<u8>) -> Self {
        Self(
            self.0
                .header(
                    reqwest::header::CONTENT_TYPE,
                    HeaderValue::from_static(content_type),
                )
                .body(body),
        )
    }

    /// Send the request and hand back the response with its body unread. The request
    /// timeout still bounds the whole transfer.
    pub async fn stream(self) -> Result<NetStream, NetError> {
        let response = self.0.send().await.map_err(NetError::from_reqwest)?;
        Ok(NetStream {
            status: response.status(),
            headers: response.headers().clone(),
            response,
        })
    }

    /// Send the request and read at most `cap` bytes of the body.
    pub async fn send(self, cap: usize) -> Result<NetResponse, NetError> {
        let mut response = self.0.send().await.map_err(NetError::from_reqwest)?;
        if response
            .content_length()
            .is_some_and(|len| len > cap as u64)
        {
            return Err(NetError::TooLarge(cap));
        }
        let status = response.status();
        let headers = response.headers().clone();
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(NetError::from_reqwest)? {
            if body.len() + chunk.len() > cap {
                return Err(NetError::TooLarge(cap));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(NetResponse {
            status,
            headers,
            body,
        })
    }
}

/// A response whose body is read in pieces, for downloads too large to buffer. The caller
/// enforces its own size cap while reading.
#[derive(Debug)]
pub struct NetStream {
    /// Status code.
    pub status: StatusCode,
    /// Response headers.
    pub headers: HeaderMap,
    response: reqwest::Response,
}

impl NetStream {
    /// The next piece of the body, or `None` at the end.
    pub async fn chunk(&mut self) -> Result<Option<Vec<u8>>, NetError> {
        Ok(self
            .response
            .chunk()
            .await
            .map_err(NetError::from_reqwest)?
            .map(|bytes| bytes.to_vec()))
    }
}

/// A complete response.
#[derive(Debug)]
pub struct NetResponse {
    /// Status code.
    pub status: StatusCode,
    /// Response headers.
    pub headers: HeaderMap,
    /// The body, at most the cap given to [`NetRequest::send`].
    pub body: Vec<u8>,
}

/// `application/x-www-form-urlencoded` encoding of `pairs`.
pub fn encode_form(pairs: &[(&str, &str)]) -> String {
    let mut out = String::new();
    for (index, (name, value)) in pairs.iter().enumerate() {
        if index > 0 {
            out.push('&');
        }
        encode_component(&mut out, name);
        out.push('=');
        encode_component(&mut out, value);
    }
    out
}

/// Percent-encode `text` for a query string or form body, spaces as `%20`.
pub fn encode_component(out: &mut String, text: &str) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
}

#[cfg(test)]
mod tests;
