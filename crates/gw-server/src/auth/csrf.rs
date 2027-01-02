//! CSRF protection for state-changing API requests.
//!
//! Every `POST`, `PUT`, `PATCH` and `DELETE` under `/api/` must carry `X-GW-CSRF: 1`. A
//! cross-site page cannot add that header without a CORS preflight, which the server never
//! answers. Defense in depth on top of `SameSite=Lax`: a request body must be JSON (multipart
//! only on upload routes), an `Origin` header must match the server, and browsers' `Sec-Fetch-Site:
//! cross-site` is refused. Requests that authenticate with an API token (`Authorization:
//! Bearer`) and carry no session cookie skip only the header; sending both is refused.

use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use super::tokens;
use crate::app::AppState;
use crate::error::ApiError;

/// Header the web client sends on every state-changing request.
pub const CSRF_HEADER: &str = "x-gw-csrf";
/// Required value of [`CSRF_HEADER`].
pub const CSRF_VALUE: &str = "1";

/// Path patterns (below `/api`) that accept `multipart/form-data` uploads. Upload routes add
/// their pattern here; a `{name}` segment matches any one non-empty segment.
const MULTIPART_PATHS: &[&str] = &[
    "/v1/games/{id}/files",
    "/v1/servers/{id}/files/upload",
    "/v1/me/avatar",
    "/v1/games/{id}/images/{kind}",
];

/// Whether `path` has the segments of `pattern`, `{...}` segments matching anything.
fn matches_pattern(pattern: &str, path: &str) -> bool {
    let mut want = pattern.split('/');
    let mut have = path.split('/');
    loop {
        match (want.next(), have.next()) {
            (None, None) => return true,
            (Some(w), Some(h)) if (w.starts_with('{') && !h.is_empty()) || w == h => {}
            _ => return false,
        }
    }
}

/// Origin rules derived from `http.public_url`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsrfPolicy {
    expected_origin: Option<String>,
}

impl CsrfPolicy {
    /// Policy for `public_url`; without one, `Origin` must match the request's `Host`.
    pub fn new(public_url: Option<&str>) -> Self {
        Self {
            expected_origin: public_url.and_then(origin_of),
        }
    }

    /// Check a request; `Err` holds the reason for the 403.
    pub fn check(
        &self,
        method: &Method,
        path: &str,
        headers: &HeaderMap,
    ) -> Result<(), &'static str> {
        self.check_with(method, path, headers, true)
    }

    /// Check a request that authenticates with a bearer token and carries no session
    /// cookie: like [`Self::check`] without the CSRF header. `Authorization` is not a
    /// CORS-safelisted header either, so a cross-site page cannot send it without the
    /// preflight the server never answers, and no ambient credential rides along.
    pub fn check_bearer(
        &self,
        method: &Method,
        path: &str,
        headers: &HeaderMap,
    ) -> Result<(), &'static str> {
        self.check_with(method, path, headers, false)
    }

    fn check_with(
        &self,
        method: &Method,
        path: &str,
        headers: &HeaderMap,
        require_header: bool,
    ) -> Result<(), &'static str> {
        if !is_state_changing(method) || !is_api(path) {
            return Ok(());
        }
        if require_header
            && headers.get(CSRF_HEADER).and_then(|v| v.to_str().ok()) != Some(CSRF_VALUE)
        {
            return Err("missing or invalid X-GW-CSRF header");
        }
        if headers
            .get("sec-fetch-site")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.eq_ignore_ascii_case("cross-site"))
        {
            return Err("cross-site request refused");
        }
        if let Some(origin) = headers.get(header::ORIGIN)
            && !self.origin_allowed(origin, headers)
        {
            return Err("origin not allowed");
        }
        if has_body(headers) && !content_type_allowed(path, headers) {
            return Err("request body must be application/json");
        }
        Ok(())
    }

    /// Check a WebSocket upgrade. Browsers cannot add the CSRF header to an upgrade and
    /// send the session cookie with it, so the `Origin` header is the protection: it must be
    /// present and equal the server's origin. A missing header is refused because every
    /// browser sends one on WebSocket handshakes.
    pub fn check_websocket(&self, headers: &HeaderMap) -> Result<(), &'static str> {
        if headers
            .get("sec-fetch-site")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.eq_ignore_ascii_case("cross-site"))
        {
            return Err("cross-site request refused");
        }
        match headers.get(header::ORIGIN) {
            Some(origin) if self.origin_allowed(origin, headers) => Ok(()),
            _ => Err("origin not allowed"),
        }
    }

    /// Whether changes and live updates from a page at `origin` are accepted; the `Host` in
    /// `headers` stands in when there is no `public_url`.
    pub fn accepts_origin(&self, origin: &str, headers: &HeaderMap) -> bool {
        match (&self.expected_origin, origin_of(origin)) {
            (Some(expected), Some(origin)) => *expected == origin,
            (None, Some(origin)) => host_matches(&origin, headers),
            (_, None) => false,
        }
    }

    fn origin_allowed(&self, origin: &header::HeaderValue, headers: &HeaderMap) -> bool {
        origin
            .to_str()
            .is_ok_and(|origin| self.accepts_origin(origin, headers))
    }
}

/// Middleware applying [`CsrfPolicy`] from the application state.
///
/// A request with a bearer token and no session cookie skips only the CSRF header. A request
/// under `/api/` with both is refused with 400 `ambiguous_credentials`, whatever its method,
/// so a cookie never accompanies a request that skipped the header.
pub async fn enforce(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let (method, path, headers) = (request.method(), request.uri().path(), request.headers());
    let bearer = tokens::has_bearer(headers);
    let cookie = state.auth.sessions.cookie.read(headers).is_some();
    if bearer && cookie && is_api(path) {
        return tokens::ambiguous_credentials_error().into_response();
    }
    let checked = if bearer && !cookie {
        state.auth.csrf.check_bearer(method, path, headers)
    } else {
        state.auth.csrf.check(method, path, headers)
    };
    match checked {
        Ok(()) => next.run(request).await,
        Err(reason) => ApiError::Forbidden(reason.to_owned()).into_response(),
    }
}

fn is_api(path: &str) -> bool {
    path == "/api" || path.starts_with("/api/")
}

fn is_state_changing(method: &Method) -> bool {
    !matches!(
        *method,
        Method::GET | Method::HEAD | Method::OPTIONS | Method::TRACE
    )
}

/// A declared content type, chunked encoding or a non-zero length means a body.
fn has_body(headers: &HeaderMap) -> bool {
    if headers.contains_key(header::TRANSFER_ENCODING) || headers.contains_key(header::CONTENT_TYPE)
    {
        return true;
    }
    headers
        .get(header::CONTENT_LENGTH)
        .is_some_and(|v| v.to_str().map_or(true, |v| v.trim() != "0"))
}

fn content_type_allowed(path: &str, headers: &HeaderMap) -> bool {
    let Some(value) = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let essence = value.split(';').next().unwrap_or("").trim();
    if essence.eq_ignore_ascii_case("application/json") {
        return true;
    }
    essence.eq_ignore_ascii_case("multipart/form-data")
        && path
            .strip_prefix("/api")
            .is_some_and(|rest| MULTIPART_PATHS.iter().any(|p| matches_pattern(p, rest)))
}

/// `scheme://host[:port]` in lowercase with the default port removed, or `None` when `url`
/// is not an absolute HTTP(S) URL. The opaque origin `null` yields `None`.
fn origin_of(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let default_port = match scheme.as_str() {
        "https" => ":443",
        "http" => ":80",
        _ => return None,
    };
    let authority = rest.split(['/', '?', '#']).next()?.to_ascii_lowercase();
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let authority = authority
        .strip_suffix(default_port)
        .map_or(authority.clone(), str::to_owned);
    Some(format!("{scheme}://{authority}"))
}

fn host_matches(origin: &str, headers: &HeaderMap) -> bool {
    let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let authority = origin.split_once("://").map_or("", |(_, a)| a);
    let host = host.trim().to_ascii_lowercase();
    let host = host
        .strip_suffix(":443")
        .or_else(|| host.strip_suffix(":80"))
        .unwrap_or(&host);
    authority == host
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.append(*k, HeaderValue::from_static(v));
        }
        h
    }

    const JSON: (&str, &str) = ("content-type", "application/json");
    const CSRF: (&str, &str) = ("x-gw-csrf", "1");

    #[test]
    fn safe_methods_and_non_api_paths_pass() {
        let p = CsrfPolicy::new(None);
        assert!(
            p.check(&Method::GET, "/api/v1/session", &HeaderMap::new())
                .is_ok()
        );
        assert!(
            p.check(&Method::POST, "/healthz", &HeaderMap::new())
                .is_ok()
        );
    }

    #[test]
    fn post_needs_the_header_and_json() {
        let p = CsrfPolicy::new(None);
        assert!(
            p.check(&Method::POST, "/api/v1/auth/login", &headers(&[JSON]))
                .is_err()
        );
        assert!(
            p.check(
                &Method::POST,
                "/api/v1/auth/login",
                &headers(&[("x-gw-csrf", "0"), JSON])
            )
            .is_err()
        );
        assert!(
            p.check(&Method::POST, "/api/v1/auth/login", &headers(&[CSRF, JSON]))
                .is_ok()
        );
        assert!(
            p.check(
                &Method::POST,
                "/api/v1/auth/login",
                &headers(&[CSRF, ("content-type", "text/plain")])
            )
            .is_err()
        );
        assert!(
            p.check(
                &Method::POST,
                "/api/v1/auth/login",
                &headers(&[CSRF, ("content-type", "multipart/form-data; boundary=x")])
            )
            .is_err()
        );
        // Only the upload route takes multipart, and only below its own id segment.
        let multipart = headers(&[CSRF, ("content-type", "multipart/form-data; boundary=x")]);
        assert!(
            p.check(&Method::POST, "/api/v1/games/abc/files", &multipart)
                .is_ok()
        );
        for path in [
            "/api/v1/games/files",
            "/api/v1/games//files",
            "/api/v1/games/abc/files/x",
            "/api/v1/games/abc/versions",
            "/api/v1/games",
        ] {
            assert!(p.check(&Method::POST, path, &multipart).is_err(), "{path}");
        }
        // A bodiless request needs no content type.
        assert!(
            p.check(
                &Method::DELETE,
                "/api/v1/sessions",
                &headers(&[CSRF, ("content-length", "0")])
            )
            .is_ok()
        );
        assert!(
            p.check(&Method::DELETE, "/api/v1/sessions", &headers(&[CSRF]))
                .is_ok()
        );
        assert!(
            p.check(
                &Method::POST,
                "/api/v1/auth/login",
                &headers(&[CSRF, ("content-length", "12")])
            )
            .is_err()
        );
    }

    #[test]
    fn bearer_requests_skip_only_the_header() {
        let p = CsrfPolicy::new(Some("https://gw.example.com"));
        assert!(
            p.check_bearer(&Method::POST, "/api/v1/me/tokens", &headers(&[JSON]))
                .is_ok()
        );
        assert!(
            p.check(&Method::POST, "/api/v1/me/tokens", &headers(&[JSON]))
                .is_err()
        );
        for bad in [
            headers(&[JSON, ("origin", "https://evil.example")]),
            headers(&[JSON, ("sec-fetch-site", "cross-site")]),
            headers(&[("content-type", "text/plain")]),
        ] {
            assert!(p.check_bearer(&Method::POST, "/api/x", &bad).is_err());
        }
    }

    #[test]
    fn origin_must_match_public_url() {
        let p = CsrfPolicy::new(Some("https://GW.example.com:443/base"));
        let ok = headers(&[CSRF, JSON, ("origin", "https://gw.example.com")]);
        assert!(p.check(&Method::POST, "/api/x", &ok).is_ok());
        for bad in ["https://evil.example", "http://gw.example.com", "null"] {
            let mut h = headers(&[CSRF, JSON]);
            h.insert("origin", HeaderValue::from_static(bad));
            assert!(p.check(&Method::POST, "/api/x", &h).is_err(), "{bad}");
        }
        let cross = headers(&[CSRF, JSON, ("sec-fetch-site", "cross-site")]);
        assert!(p.check(&Method::POST, "/api/x", &cross).is_err());
    }

    #[test]
    fn websocket_upgrade_needs_a_matching_origin() {
        let p = CsrfPolicy::new(Some("https://gw.example.com"));
        let ok = headers(&[("origin", "https://gw.example.com")]);
        assert!(p.check_websocket(&ok).is_ok());
        for bad in ["https://evil.example", "http://gw.example.com", "null", ""] {
            let mut h = HeaderMap::new();
            h.insert("origin", HeaderValue::from_str(bad).unwrap());
            assert!(p.check_websocket(&h).is_err(), "{bad:?}");
        }
        assert!(p.check_websocket(&HeaderMap::new()).is_err());
        let cross = headers(&[
            ("origin", "https://gw.example.com"),
            ("sec-fetch-site", "cross-site"),
        ]);
        assert!(p.check_websocket(&cross).is_err());
        let by_host = CsrfPolicy::new(None);
        let same = headers(&[("origin", "http://127.0.0.1:9"), ("host", "127.0.0.1:9")]);
        assert!(by_host.check_websocket(&same).is_ok());
        let other = headers(&[("origin", "http://evil.example"), ("host", "127.0.0.1:9")]);
        assert!(by_host.check_websocket(&other).is_err());
    }

    #[test]
    fn origin_matches_host_without_public_url() {
        let p = CsrfPolicy::new(None);
        let ok = headers(&[
            CSRF,
            JSON,
            ("origin", "http://127.0.0.1:8080"),
            ("host", "127.0.0.1:8080"),
        ]);
        assert!(p.check(&Method::POST, "/api/x", &ok).is_ok());
        let bad = headers(&[
            CSRF,
            JSON,
            ("origin", "http://evil.example"),
            ("host", "127.0.0.1:8080"),
        ]);
        assert!(p.check(&Method::POST, "/api/x", &bad).is_err());
    }
}
