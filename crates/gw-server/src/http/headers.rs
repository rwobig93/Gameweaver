//! Security headers applied to every response.
//!
//! No CORS headers are emitted: the UI and API share one origin.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, header};
use axum::middleware::Next;
use axum::response::Response;

use crate::client_ip::ClientIpResolver;
use crate::config::HttpConfig;

const CSP_ENFORCED: HeaderName = header::CONTENT_SECURITY_POLICY;
const CSP_REPORT_ONLY: HeaderName = header::CONTENT_SECURITY_POLICY_REPORT_ONLY;
const BUILD_HEADER: HeaderName = HeaderName::from_static("x-gw-build");
const X_FORWARDED_PROTO: &str = "x-forwarded-proto";
const HSTS: &str = "max-age=63072000; includeSubDomains";
const PERMISSIONS_POLICY: &str = "accelerometer=(), autoplay=(), camera=(), display-capture=(), \
    fullscreen=(), geolocation=(), gyroscope=(), magnetometer=(), microphone=(), midi=(), \
    payment=(), publickey-credentials-get=(), usb=(), xr-spatial-tracking=()";

/// Content-Security-Policy for the UI; `public_url` adds the matching WebSocket origin because
/// not every browser lets `'self'` cover `ws:` and `wss:`. No other host is ever listed: images
/// from elsewhere are fetched by the server, which serves its own copy.
pub fn content_security_policy(public_url: Option<&str>, https: bool) -> String {
    let connect = match public_url.and_then(websocket_origin) {
        Some(origin) => format!("'self' {origin}"),
        None => "'self'".to_owned(),
    };
    let mut csp = format!(
        "default-src 'none'; script-src 'self'; style-src 'self'; \
         style-src-elem 'self' 'unsafe-inline'; style-src-attr 'none'; img-src 'self' data:; \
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

/// Precomputed header values and the rules for deciding whether a request arrived over HTTPS.
#[derive(Debug)]
pub struct SecurityHeaders {
    csp_name: HeaderName,
    csp_http: HeaderValue,
    csp_https: HeaderValue,
    build_id: HeaderValue,
    direct_tls: bool,
    resolver: Arc<ClientIpResolver>,
}

impl SecurityHeaders {
    /// Build the header set for `http`, stamping responses with `build_id`.
    pub fn new(http: &HttpConfig, build_id: HeaderValue, resolver: Arc<ClientIpResolver>) -> Self {
        let csp = |https| {
            HeaderValue::from_str(&content_security_policy(http.public_url.as_deref(), https))
                .unwrap_or_else(|_| {
                    HeaderValue::from_static("default-src 'none'; frame-ancestors 'none'")
                })
        };
        Self {
            csp_name: if http.csp_report_only {
                CSP_REPORT_ONLY
            } else {
                CSP_ENFORCED
            },
            csp_http: csp(false),
            csp_https: csp(true),
            build_id,
            direct_tls: http.tls.is_some(),
            resolver,
        }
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
        let csp = if https {
            &self.csp_https
        } else {
            &self.csp_http
        };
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
        // A handler may allow the caller's own browser to keep a response (pictures); every other API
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
        let csp = content_security_policy(Some("https://gw.example.com:8443/base"), false);
        assert!(csp.contains("connect-src 'self' wss://gw.example.com:8443;"));
        assert!(!csp.contains("upgrade-insecure-requests"));
        assert!(content_security_policy(None, true).ends_with("upgrade-insecure-requests"));
    }

    #[test]
    fn csp_allows_inline_style_elements_but_not_attributes() {
        let csp = content_security_policy(None, false);
        assert!(csp.contains("style-src 'self';"));
        assert!(csp.contains("style-src-elem 'self' 'unsafe-inline';"));
        assert!(csp.contains("style-src-attr 'none';"));
        assert!(!csp.contains("script-src 'self' 'unsafe-inline'"));
    }

    #[test]
    fn csp_ignores_hostile_public_url() {
        let csp = content_security_policy(Some("https://a.com; script-src *"), false);
        assert!(csp.contains("connect-src 'self';"));
        let csp = content_security_policy(Some("https://user@a.com"), false);
        assert!(csp.contains("connect-src 'self';"));
    }

    #[test]
    fn csp_allows_images_of_this_server_only() {
        for csp in [
            content_security_policy(None, false),
            content_security_policy(Some("https://gw.example.com"), true),
        ] {
            assert!(csp.contains("img-src 'self' data:;"));
            assert!(!csp.contains("steamstatic"));
        }
    }
}
