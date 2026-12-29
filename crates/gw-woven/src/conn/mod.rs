//! The connection to the server: enrollment, the mTLS session WebSocket with heartbeats and
//! reconnects, and client certificate renewal.
//!
//! - [`enroll`] trades a one-time token for a client certificate, trusting the server only
//!   when its CA matches the pinned fingerprint, and stores the identity in the keystore.
//! - [`client`] keeps the session to `wss://<server>/woven/v1/ws` open and hands inbound
//!   commands and outbound frames between the server and the rest of Woven.
//! - [`renew`] replaces the client certificate and key once two thirds of the certificate's
//!   lifetime have passed.
//! - [`tls`] holds the trust rules: the pin at enrollment, then the stored bundle only.

pub mod backoff;
pub mod client;
#[cfg(windows)]
mod console_windows_ffi;
pub mod enroll;
pub mod renew;
pub mod tls;

use std::time::Duration;

use rustls::ClientConfig;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::config::{normalize_fingerprint, validate_server_url};
use crate::keystore::{IdentityFile, Keystore, KeystoreError};
use tls::{TlsError, Validity};

/// Time an HTTP call to the Woven listener may take.
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
/// Time to open TCP for an HTTP call.
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Largest response body read from the Woven listener.
const MAX_RESPONSE_BYTES: usize = 64 * 1024;
/// Longest server error message shown to the operator, in characters.
const MAX_SERVER_MESSAGE_CHARS: usize = 300;

/// The Woven release as reported to the server: the crate version, plus the commit as build
/// metadata when the build sets `GW_GIT_SHA`.
pub fn woven_version() -> String {
    let version = env!("CARGO_PKG_VERSION");
    let sha: String = option_env!("GW_GIT_SHA")
        .unwrap_or_default()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(40)
        .collect();
    if sha.is_empty() {
        version.to_owned()
    } else {
        format!("{version}+{sha}")
    }
}

/// What Woven reports about its host at enrollment and in `hello`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostFacts {
    /// Host name, at most 128 bytes without control characters.
    pub hostname: String,
    /// Operating system family (`linux`, `windows`).
    pub os: String,
    /// CPU architecture (`x86_64`, `aarch64`).
    pub arch: String,
}

impl HostFacts {
    /// Facts of the machine Woven runs on.
    pub fn current() -> Self {
        Self {
            hostname: clean_hostname(&raw_hostname()),
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
        }
    }
}

#[cfg(unix)]
fn raw_hostname() -> String {
    rustix::system::uname()
        .nodename()
        .to_string_lossy()
        .into_owned()
}

#[cfg(windows)]
fn raw_hostname() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_default()
}

/// Trim, drop control characters and cut to 128 bytes on a character boundary.
fn clean_hostname(raw: &str) -> String {
    let mut name = String::new();
    for c in raw.trim().chars().filter(|c| !c.is_control()) {
        if name.len() + c.len_utf8() > 128 {
            break;
        }
        name.push(c);
    }
    if name.trim().is_empty() {
        "unnamed-host".to_owned()
    } else {
        name.trim().to_owned()
    }
}

/// Failure to read or use the server URL, identity or a listener call.
#[derive(Debug, thiserror::Error)]
pub enum ConnError {
    /// The server URL is not usable.
    #[error("server URL: {0}")]
    ServerUrl(String),
    /// This host has no identity yet.
    #[error("this host is not enrolled; run `gw-woven enroll`")]
    NotEnrolled,
    /// An identity file is missing.
    #[error("identity file {0} is missing; enroll the host again")]
    Missing(&'static str),
    /// An identity file is malformed.
    #[error("identity file {file} is invalid: {reason}")]
    Invalid {
        /// The file.
        file: &'static str,
        /// What is wrong.
        reason: String,
    },
    /// A file is unreadable or unprotected.
    #[error(transparent)]
    Keystore(#[from] KeystoreError),
    /// A certificate or the TLS set-up is unusable.
    #[error(transparent)]
    Tls(#[from] TlsError),
}

/// A validated `https://host[:port]` server address; the port defaults to 443.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerUrl {
    host: String,
    port: u16,
    name: ServerName<'static>,
}

impl ServerUrl {
    /// Parse `https://host[:port]` (or `wss://`), without credentials, query or fragment.
    /// A trailing `/` is allowed; any other path is refused. IPv6 addresses go in brackets.
    pub fn parse(url: &str) -> Result<Self, ConnError> {
        let url = url.trim();
        validate_server_url(url).map_err(|e| ConnError::ServerUrl(e.to_owned()))?;
        let rest = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("wss://"))
            .unwrap_or(url);
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        if !path.is_empty() {
            return Err(ConnError::ServerUrl(
                "must not contain a path; use the URL from the enrollment command".into(),
            ));
        }
        let bad = |why: &str| ConnError::ServerUrl(why.to_owned());
        let (host, port, bracketed) = if let Some(inner) = authority.strip_prefix('[') {
            let (host, after) = inner.split_once(']').ok_or_else(|| bad("unclosed `[`"))?;
            let port = match after {
                "" => None,
                p => Some(p.strip_prefix(':').ok_or_else(|| bad("invalid port"))?),
            };
            (host, port, true)
        } else {
            match authority.split_once(':') {
                Some((host, port)) => (host, Some(port), false),
                None => (authority, None, false),
            }
        };
        let port = match port {
            Some(text) => text
                .parse::<u16>()
                .ok()
                .filter(|p| *p != 0)
                .ok_or_else(|| bad("invalid port"))?,
            None => 443,
        };
        let valid_host = !host.is_empty()
            && host.len() <= 253
            && host.bytes().all(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-') || (bracketed && b == b':')
            });
        if !valid_host {
            return Err(bad("invalid host"));
        }
        let host = host.to_ascii_lowercase();
        let name = ServerName::try_from(host.clone()).map_err(|_| bad("invalid host"))?;
        if bracketed && !matches!(name, ServerName::IpAddress(_)) {
            return Err(bad("only IPv6 addresses go in brackets"));
        }
        Ok(Self { host, port, name })
    }

    /// The host name or address, without brackets.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The port.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// `host:port`, with IPv6 addresses in brackets.
    pub fn authority(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    /// `https://host:port`, the form stored and shown.
    pub fn origin(&self) -> String {
        format!("https://{}", self.authority())
    }

    /// `https://host:port<path>`.
    pub fn https(&self, path: &str) -> String {
        format!("https://{}{path}", self.authority())
    }

    /// `wss://host:port<path>`.
    pub fn wss(&self, path: &str) -> String {
        format!("wss://{}{path}", self.authority())
    }

    /// The name the server certificate must carry.
    pub fn server_name(&self) -> ServerName<'static> {
        self.name.clone()
    }
}

/// `identity/server.toml`: the server this host enrolled with. Written by enrollment; the
/// connection reads its address from here, not from `woven.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnrolledServer {
    /// `https://host:port` of the Woven listener.
    pub server_url: String,
    /// The CA fingerprint pinned at enrollment, lowercase hex.
    pub ca_sha256: String,
    /// The host id the server issued.
    pub host_id: String,
}

impl EnrolledServer {
    /// Read and validate the file; `None` when it does not exist.
    pub fn read(keystore: &Keystore) -> Result<Option<Self>, ConnError> {
        let Some(bytes) = keystore.read(IdentityFile::Server)? else {
            return Ok(None);
        };
        let invalid = |reason: String| ConnError::Invalid {
            file: IdentityFile::Server.file_name(),
            reason,
        };
        let text = std::str::from_utf8(bytes.expose()).map_err(|_| invalid("not UTF-8".into()))?;
        let server: Self = toml::from_str(text).map_err(|e| invalid(e.message().to_owned()))?;
        ServerUrl::parse(&server.server_url).map_err(|e| invalid(e.to_string()))?;
        normalize_fingerprint(&server.ca_sha256).map_err(|e| invalid(e.to_owned()))?;
        Ok(Some(server))
    }

    /// Write the file through the keystore.
    pub fn write(&self, keystore: &Keystore) -> Result<(), ConnError> {
        let text = toml::to_string(self).map_err(|e| ConnError::Invalid {
            file: IdentityFile::Server.file_name(),
            reason: e.to_string(),
        })?;
        keystore.write(IdentityFile::Server, text.as_bytes())?;
        Ok(())
    }

    /// The parsed server URL.
    pub fn url(&self) -> Result<ServerUrl, ConnError> {
        ServerUrl::parse(&self.server_url)
    }
}

/// The client identity as the connection uses it: certificate, key, trust bundle and the
/// enrolled server. Its `Debug` output never includes the key.
pub struct Identity {
    /// The enrolled server.
    pub server: EnrolledServer,
    /// The client certificate.
    pub cert: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
    /// The trusted CA certificates.
    pub roots: Vec<CertificateDer<'static>>,
    /// Validity of the client certificate.
    pub validity: Validity,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity")
            .field("server", &self.server)
            .field("validity", &self.validity)
            .field("roots", &self.roots.len())
            .finish_non_exhaustive()
    }
}

impl Identity {
    /// Load the identity; the key must match the certificate and the certificate must chain
    /// to the bundle. [`renew::recover`] runs first at start-up.
    pub fn load(keystore: &Keystore) -> Result<Self, ConnError> {
        let _swap = renew::swap_lock();
        let server = EnrolledServer::read(keystore)?.ok_or(ConnError::NotEnrolled)?;
        let key = keystore
            .read(IdentityFile::ClientKey)?
            .ok_or(ConnError::NotEnrolled)?;
        let cert = keystore
            .read(IdentityFile::ClientCert)?
            .ok_or(ConnError::Missing(IdentityFile::ClientCert.file_name()))?;
        let bundle = keystore
            .read(IdentityFile::CaBundle)?
            .ok_or(ConnError::Missing(IdentityFile::CaBundle.file_name()))?;
        let key = tls::key_from_pem(key.expose())?;
        let cert = first_cert(cert.expose())?;
        let roots = tls::certs_from_pem(bundle.expose())?;
        tls::check_client_cert(&cert, &key, &roots)?;
        let validity = Validity::of(&cert)?;
        Ok(Self {
            server,
            cert,
            key,
            roots,
            validity,
        })
    }

    /// The TLS configuration for the session and renewal: the bundle as the only roots and
    /// this certificate as the client identity.
    pub fn client_config(&self) -> Result<ClientConfig, TlsError> {
        tls::session_config(&self.roots, self.cert.clone(), self.key.clone_key())
    }
}

fn first_cert(pem: &[u8]) -> Result<CertificateDer<'static>, TlsError> {
    tls::certs_from_pem(pem)?
        .into_iter()
        .next()
        .ok_or_else(|| TlsError::Certificate("no certificate in the PEM text".into()))
}

/// Failure of an HTTP call to the Woven listener.
#[derive(Debug, thiserror::Error)]
pub enum HttpError {
    /// The request did not complete: DNS, TCP, TLS (including a refused server certificate)
    /// or a timeout. Nothing was answered.
    #[error("cannot reach {url}: {detail}")]
    Transport {
        /// The URL called.
        url: String,
        /// What failed, with its causes.
        detail: String,
    },
    /// The server answered with an error.
    #[error("the server answered {status}: {message}")]
    Refused {
        /// HTTP status.
        status: u16,
        /// The error code, when the server sent one.
        code: String,
        /// The server's message, cleaned for display.
        message: String,
        /// Seconds the server asked to wait, for 429 answers.
        retry_after_secs: Option<u64>,
    },
    /// The answer was not the expected JSON or was too large.
    #[error("the server's answer is unreadable: {0}")]
    Malformed(String),
    /// The HTTP client could not be built.
    #[error("HTTP client set-up failed: {0}")]
    Setup(String),
}

/// HTTP calls to the Woven listener over a given TLS configuration. Redirects are never
/// followed and no proxy is used, matching the session WebSocket.
#[derive(Debug)]
pub struct ListenerHttp {
    client: reqwest::Client,
    server: ServerUrl,
}

#[derive(Deserialize)]
struct ServerErrorBody {
    #[serde(default)]
    code: String,
    #[serde(default)]
    message: String,
}

impl ListenerHttp {
    /// A client for `server` over `tls`.
    pub fn new(server: &ServerUrl, tls: ClientConfig) -> Result<Self, HttpError> {
        let client = reqwest::Client::builder()
            .tls_backend_preconfigured(tls)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .http1_only()
            .timeout(HTTP_TIMEOUT)
            .connect_timeout(HTTP_CONNECT_TIMEOUT)
            .user_agent(format!("gw-woven/{}", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| HttpError::Setup(tls::error_chain(&e)))?;
        Ok(Self {
            client,
            server: server.clone(),
        })
    }

    /// GET `path` and return only the status; for checks of whether the server accepts this
    /// TLS identity.
    pub async fn status_of(&self, path: &str) -> Result<u16, HttpError> {
        let url = self.server.https(path);
        let response = self
            .client
            .get(&url)
            .send()
            .await
            .map_err(|e| HttpError::Transport {
                url: url.clone(),
                detail: tls::error_chain(&e.without_url()),
            })?;
        Ok(response.status().as_u16())
    }

    /// POST `body` as JSON to `path` and parse a 200 answer as `R`.
    pub async fn post<B: Serialize + ?Sized, R: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<R, HttpError> {
        let url = self.server.https(path);
        let payload = zeroize::Zeroizing::new(
            serde_json::to_vec(body).map_err(|e| HttpError::Setup(e.to_string()))?,
        );
        let mut response = self
            .client
            .post(&url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(payload.to_vec())
            .send()
            .await
            .map_err(|e| HttpError::Transport {
                url: url.clone(),
                detail: tls::error_chain(&e.without_url()),
            })?;
        drop(payload);
        let status = response.status();
        let retry_after_secs = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse().ok());
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| HttpError::Transport {
            url: url.clone(),
            detail: tls::error_chain(&e.without_url()),
        })? {
            if bytes.len() + chunk.len() > MAX_RESPONSE_BYTES {
                return Err(HttpError::Malformed("the answer is too large".into()));
            }
            bytes.extend_from_slice(&chunk);
        }
        if status.is_success() {
            return serde_json::from_slice(&bytes)
                .map_err(|e| HttpError::Malformed(format!("{status}: {e}")));
        }
        let body: Option<ServerErrorBody> = serde_json::from_slice(&bytes).ok();
        let (code, message) = body.map_or_else(
            || {
                (
                    String::new(),
                    status.canonical_reason().unwrap_or("error").to_owned(),
                )
            },
            |b| {
                (
                    clean_message(&b.code, 64),
                    clean_message(&b.message, MAX_SERVER_MESSAGE_CHARS),
                )
            },
        );
        Err(HttpError::Refused {
            status: status.as_u16(),
            code,
            message,
            retry_after_secs,
        })
    }
}

/// Server text for the terminal: control characters dropped, length capped.
fn clean_message(text: &str, max_chars: usize) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect()
}

/// `YYYY-MM-DD HH:MM:SS UTC` for Unix seconds.
pub fn format_utc(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Unix seconds of `at`, zero before 1970.
pub fn unix_secs(at: std::time::SystemTime) -> i64 {
    at.duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn server_urls_parse_with_default_and_explicit_ports() {
        let url = ServerUrl::parse("https://GW.example.test:7443").unwrap();
        assert_eq!(url.host(), "gw.example.test");
        assert_eq!(url.port(), 7443);
        assert_eq!(
            url.https("/woven/v1/enroll"),
            "https://gw.example.test:7443/woven/v1/enroll"
        );
        assert_eq!(
            url.wss("/woven/v1/ws"),
            "wss://gw.example.test:7443/woven/v1/ws"
        );
        assert_eq!(
            ServerUrl::parse("https://gw.example.test/").unwrap().port(),
            443
        );
        let v6 = ServerUrl::parse("https://[2001:db8::1]:7443").unwrap();
        assert_eq!(v6.host(), "2001:db8::1");
        assert_eq!(v6.origin(), "https://[2001:db8::1]:7443");
        assert!(matches!(v6.server_name(), ServerName::IpAddress(_)));
    }

    #[test]
    fn bad_server_urls_are_refused() {
        for bad in [
            "http://gw.example.test",
            "https://gw.example.test:0",
            "https://gw.example.test:99999",
            "https://gw.example.test/woven",
            "https://user@gw.example.test",
            "https://gw example.test",
            "https://[::1",
            "https://::1",
            "https://[gw.example.test]:7443",
            "https://gw.example.test:7443?x",
        ] {
            assert!(ServerUrl::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn hostnames_are_cleaned_and_bounded() {
        assert_eq!(clean_hostname("  box-1\n"), "box-1");
        assert_eq!(clean_hostname(""), "unnamed-host");
        let long = "é".repeat(100);
        let cleaned = clean_hostname(&long);
        assert!(cleaned.len() <= 128 && cleaned.chars().all(|c| c == 'é'));
        assert_ne!(HostFacts::current().hostname, "");
    }

    #[test]
    fn versions_are_semantic() {
        assert!(gw_protocol::version::is_semver(&woven_version()));
    }

    #[test]
    fn utc_formatting_matches_known_dates() {
        assert_eq!(format_utc(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(format_utc(951_782_400), "2000-02-29 00:00:00 UTC");
        assert_eq!(format_utc(1_798_761_599), "2026-12-31 23:59:59 UTC");
    }

    #[test]
    fn server_messages_are_cleaned() {
        assert_eq!(clean_message("a\u{1b}[31mb\nc", 10), "a[31mbc");
        assert_eq!(clean_message("abcdef", 3), "abc");
    }
}
