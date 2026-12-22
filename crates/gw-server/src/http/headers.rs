//! Security headers applied to every response.
//!
//! No CORS headers are emitted: the UI and API share one origin.

use std::net::SocketAddr;
use std::sync::{Arc, PoisonError, RwLock};

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, header};
use axum::middleware::Next;
use axum::response::Response;

use crate::catalogue::games::check_image_host;
use crate::catalogue::{DEFAULT_IMAGE_HOSTS, IMAGE_HOSTS_SETTING};
use crate::client_ip::ClientIpResolver;
use crate::config::HttpConfig;
use crate::settings::Settings;

const CSP_ENFORCED: HeaderName = header::CONTENT_SECURITY_POLICY;
const CSP_REPORT_ONLY: HeaderName = header::CONTENT_SECURITY_POLICY_REPORT_ONLY;
const BUILD_HEADER: HeaderName = HeaderName::from_static("x-gw-build");
const X_FORWARDED_PROTO: &str = "x-forwarded-proto";
const HSTS: &str = "max-age=63072000; includeSubDomains";
const PERMISSIONS_POLICY: &str = "accelerometer=(), autoplay=(), camera=(), display-capture=(), \
    fullscreen=(), geolocation=(), gyroscope=(), magnetometer=(), microphone=(), midi=(), \
    payment=(), publickey-credentials-get=(), usb=(), xr-spatial-tracking=()";

/// Content-Security-Policy for the UI; `public_url` adds the matching WebSocket origin because
/// not every browser lets `'self'` cover `ws:` and `wss:`, and every entry of `image_hosts`
/// that is a plain lowercase host name becomes an `https://` image source.
pub fn content_security_policy(
    public_url: Option<&str>,
    image_hosts: &[String],
    https: bool,
) -> String {
    let mut img = String::from("'self' data:");
    for host in image_hosts {
        // The setting validator already enforces this; a stored value that slipped past it
        // must still not inject policy syntax.
        if check_image_host(host).is_ok() {
            img.push_str(" https://");
            img.push_str(host);
        }
    }
    let connect = match public_url.and_then(websocket_origin) {
        Some(origin) => format!("'self' {origin}"),
        None => "'self'".to_owned(),
    };
    let mut csp = format!(
        "default-src 'none'; script-src 'self'; style-src 'self'; \
         style-src-elem 'self' 'unsafe-inline'; style-src-attr 'none'; img-src {img}; \
         font-src 'self'; manifest-src 'self'; connect-src {connect}; frame-ancestors 'none'; \
         base-uri 'none'; form-action 'self'; object-src 'none'"
    );
    if https {
        csp.push_str("; upgrade-insecure-requests");
    }
    csp
}

/// `wss://host[:port]` (or `ws://` for an `http://` URL), or `None` for an unusable URL.
fn websocket_origin(public_url: &str) -> Option<String> {
    let (scheme, rest) = public_url.split_once("://")?;
    let ws = match scheme {
        "https" => "wss",
        "http" => "ws",
        _ => return None,
    };
    let authority = rest.split(['/', '?', '#']).next()?;
    let valid = !authority.is_empty()
        && authority.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b':' | b'[' | b']')
        });
    valid.then(|| format!("{ws}://{authority}"))
}

/// The policy values for one list of image hosts.
#[derive(Debug)]
struct CspValues {
    hosts: Vec<String>,
    http: HeaderValue,
    https: HeaderValue,
}

impl CspValues {
    fn new(public_url: Option<&str>, hosts: Vec<String>) -> Self {
        let value = |https| {
            HeaderValue::from_str(&content_security_policy(public_url, &hosts, https))
                .unwrap_or_else(|_| {
                    HeaderValue::from_static("default-src 'none'; frame-ancestors 'none'")
                })
        };
        Self {
            http: value(false),
            https: value(true),
            hosts,
        }
    }
}

/// Precomputed header values and the rules for deciding whether a request arrived over HTTPS.
#[derive(Debug)]
pub struct SecurityHeaders {
    csp_name: HeaderName,
    public_url: Option<String>,
    settings: Option<Arc<Settings>>,
    csp: RwLock<Arc<CspValues>>,
    build_id: HeaderValue,
    direct_tls: bool,
    resolver: Arc<ClientIpResolver>,
}

impl SecurityHeaders {
    /// Build the header set for `http`, stamping responses with `build_id`. The image hosts
    /// follow `ui.allowed_image_hosts` in `settings` and the defaults without settings.
    pub fn new(
        http: &HttpConfig,
        build_id: HeaderValue,
        resolver: Arc<ClientIpResolver>,
        settings: Option<Arc<Settings>>,
    ) -> Self {
        let public_url = http.public_url.clone();
        let hosts = Self::image_hosts(settings.as_deref());
        Self {
            csp_name: if http.csp_report_only {
                CSP_REPORT_ONLY
            } else {
                CSP_ENFORCED
            },
            csp: RwLock::new(Arc::new(CspValues::new(public_url.as_deref(), hosts))),
            public_url,
            settings,
            build_id,
            direct_tls: http.tls.is_some(),
            resolver,
        }
    }

    fn image_hosts(settings: Option<&Settings>) -> Vec<String> {
        settings
            .and_then(|s| s.get::<Vec<String>>(IMAGE_HOSTS_SETTING).ok())
            .unwrap_or_else(|| {
                DEFAULT_IMAGE_HOSTS
                    .iter()
                    .map(|h| (*h).to_owned())
                    .collect()
            })
    }

    /// The policy for the current image hosts; rebuilt only when the setting changed.
    fn current_csp(&self) -> Arc<CspValues> {
        let hosts = Self::image_hosts(self.settings.as_deref());
        let cached = Arc::clone(&self.csp.read().unwrap_or_else(PoisonError::into_inner));
        if cached.hosts == hosts {
            return cached;
        }
        let fresh = Arc::new(CspValues::new(self.public_url.as_deref(), hosts));
        *self.csp.write().unwrap_or_else(PoisonError::into_inner) = Arc::clone(&fresh);
        fresh
    }

    /// HTTPS is direct TLS, or `X-Forwarded-Proto: https` from a trusted proxy.
    fn is_https(&self, request: &Request) -> bool {
        if self.direct_tls {
            return true;
        }
        let Some(ConnectInfo(peer)) = request.extensions().get::<ConnectInfo<SocketAddr>>() else {
            return false;
        };
        self.resolver.is_trusted(peer.ip()) && forwarded_proto_is_https(request.headers())
    }

    fn apply(&self, headers: &mut HeaderMap, https: bool, api: bool) {
        let values = self.current_csp();
        let csp = if https { &values.https } else { &values.http };
        headers.insert(self.csp_name.clone(), csp.clone());
        headers.insert(BUILD_HEADER, self.build_id.clone());
        headers.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        headers.insert(
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        );
        headers.insert(
            HeaderName::from_static("permissions-policy"),
            HeaderValue::from_static(PERMISSIONS_POLICY),
        );
        headers.insert(
            HeaderName::from_static("cross-origin-opener-policy"),
            HeaderValue::from_static("same-origin"),
        );
        headers.insert(
            HeaderName::from_static("cross-origin-resource-policy"),
            HeaderValue::from_static("same-origin"),
        );
        headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
        // A handler may allow the caller's own browser to keep a response (avatars); every other API
        // response is never stored.
        let keeps_private = headers
            .get(header::CACHE_CONTROL)
            .is_some_and(|value| value.as_bytes().starts_with(b"private"));
        if api && !keeps_private {
            headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        }
        if https {
            headers.insert(
                header::STRICT_TRANSPORT_SECURITY,
                HeaderValue::from_static(HSTS),
            );
        }
        headers.remove(header::SERVER);
    }
}

/// The last `X-Forwarded-Proto` entry (the one the trusted proxy appended) is `https`.
fn forwarded_proto_is_https(headers: &HeaderMap) -> bool {
    headers
        .get_all(X_FORWARDED_PROTO)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .next_back()
        .is_some_and(|proto| proto.trim().eq_ignore_ascii_case("https"))
}

/// Middleware that adds [`SecurityHeaders`] to every response, including errors.
pub async fn apply(
    State(security): State<Arc<SecurityHeaders>>,
    request: Request,
    next: Next,
) -> Response {
    let https = security.is_https(&request);
    let path = request.uri().path();
    let api = path == "/api" || path.starts_with("/api/");
    let mut response = next.run(request).await;
    security.apply(response.headers_mut(), https, api);
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csp_includes_websocket_origin() {
        let csp = content_security_policy(Some("https://gw.example.com:8443/base"), &[], false);
        assert!(csp.contains("connect-src 'self' wss://gw.example.com:8443;"));
        assert!(!csp.contains("upgrade-insecure-requests"));
        assert!(content_security_policy(None, &[], true).ends_with("upgrade-insecure-requests"));
    }

    #[test]
    fn csp_allows_inline_style_elements_but_not_attributes() {
        let csp = content_security_policy(None, &[], false);
        assert!(csp.contains("style-src 'self';"));
        assert!(csp.contains("style-src-elem 'self' 'unsafe-inline';"));
        assert!(csp.contains("style-src-attr 'none';"));
        assert!(!csp.contains("script-src 'self' 'unsafe-inline'"));
    }

    #[test]
    fn csp_ignores_hostile_public_url() {
        let csp = content_security_policy(Some("https://a.com; script-src *"), &[], false);
        assert!(csp.contains("connect-src 'self';"));
        let csp = content_security_policy(Some("https://user@a.com"), &[], false);
        assert!(csp.contains("connect-src 'self';"));
    }

    fn hosts(list: &[&str]) -> Vec<String> {
        list.iter().map(|h| (*h).to_owned()).collect()
    }

    #[test]
    fn csp_lists_image_hosts() {
        let csp =
            content_security_policy(None, &hosts(&["cdn.example.com", "img.example.org"]), false);
        assert!(
            csp.contains("img-src 'self' data: https://cdn.example.com https://img.example.org;")
        );
        let csp = content_security_policy(None, &[], false);
        assert!(csp.contains("img-src 'self' data:;"));
    }

    #[test]
    fn csp_drops_image_hosts_that_could_inject_policy() {
        let bad = hosts(&[
            "a.com; script-src *",
            "a.com b.com",
            "*.example.com",
            "'self'.example.com",
            "ex\"ample.com",
            "https://a.com",
            "a.com:8080",
            "A.COM",
            "localhost",
            "",
        ]);
        let clean = content_security_policy(None, &[], false);
        assert_eq!(content_security_policy(None, &bad, false), clean);
    }

    #[test]
    fn default_hosts_pass_the_csp_filter() {
        let all: Vec<String> = DEFAULT_IMAGE_HOSTS
            .iter()
            .map(|h| (*h).to_owned())
            .collect();
        let csp = content_security_policy(None, &all, false);
        for host in DEFAULT_IMAGE_HOSTS {
            assert!(csp.contains(&format!(" https://{host}")), "{host}");
        }
    }
}
