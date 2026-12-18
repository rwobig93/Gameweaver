//! Serves the web UI: the build embedded at compile time, or a directory on disk.
//!
//! Hashed files under `assets/` are immutable; every other file revalidates with an `ETag`.
//! Unknown non-API paths return `index.html` so client-side routes survive a reload.

use std::borrow::Cow;
use std::fs;
use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use rust_embed::RustEmbed;
use sha2::{Digest, Sha256};

use crate::app::AppState;
use crate::error::ApiError;

/// File in the web build root holding the build id the bundle was stamped with.
const BUILD_ID_FILE: &str = "build-id.txt";
const INDEX: &str = "index.html";
const IMMUTABLE_PREFIX: &str = "assets/";
const MAX_BUILD_ID_LEN: usize = 64;

/// The web build embedded in release binaries; debug builds read the folder from disk, and a
/// missing folder is an empty asset set so Rust-only builds do not need the web build.
#[derive(RustEmbed)]
#[folder = "../../web/dist"]
#[allow_missing = true]
struct EmbeddedAssets;

type Content = Cow<'static, [u8]>;

/// The web UI files and the opaque id of the build they belong to.
#[derive(Debug)]
pub struct SpaAssets {
    dir: Option<PathBuf>,
    build_id: String,
}

impl SpaAssets {
    /// Serve from `web_dir` when given, otherwise from the embedded build.
    pub fn new(web_dir: Option<&Path>) -> Self {
        let mut assets = Self {
            dir: web_dir.map(Path::to_path_buf),
            build_id: String::new(),
        };
        assets.build_id = assets.compute_build_id();
        assets
    }

    /// Opaque build id sent in `x-gw-build`.
    ///
    /// It is the trimmed content of `build-id.txt` in the web build root when that file holds a
    /// short token (the web build writes the same value into the bundle); otherwise a SHA-256
    /// over every asset path and content.
    pub fn build_id(&self) -> &str {
        &self.build_id
    }

    fn compute_build_id(&self) -> String {
        if let Some(raw) = self.read_blocking(BUILD_ID_FILE) {
            let text = String::from_utf8_lossy(&raw).trim().to_owned();
            let valid = !text.is_empty()
                && text.len() <= MAX_BUILD_ID_LEN
                && text
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
            if valid {
                return text;
            }
        }
        let mut names = self.list();
        names.sort();
        let mut hasher = Sha256::new();
        for name in names {
            if let Some(content) = self.read_blocking(&name) {
                hasher.update(name.as_bytes());
                hasher.update([0]);
                hasher.update(Sha256::digest(&content));
            }
        }
        hex(&hasher.finalize())[..32].to_owned()
    }

    fn list(&self) -> Vec<String> {
        match &self.dir {
            None => EmbeddedAssets::iter().map(Cow::into_owned).collect(),
            Some(dir) => {
                let mut out = Vec::new();
                collect_files(dir, "", &mut out);
                out
            }
        }
    }

    fn read_blocking(&self, rel: &str) -> Option<Content> {
        match &self.dir {
            None => EmbeddedAssets::get(rel).map(|f| f.data),
            Some(dir) => fs::read(dir.join(rel)).ok().map(Cow::Owned),
        }
    }

    async fn read(&self, rel: &str) -> Option<Content> {
        match &self.dir {
            None => EmbeddedAssets::get(rel).map(|f| f.data),
            Some(dir) => tokio::fs::read(dir.join(rel)).await.ok().map(Cow::Owned),
        }
    }
}

fn collect_files(dir: &Path, prefix: &str, out: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        if kind.is_dir() {
            collect_files(&entry.path(), &rel, out);
        } else if kind.is_file() {
            out.push(rel);
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// Request path as a relative asset name, or `None` when it could leave the web root.
fn asset_name(path: &str) -> Option<String> {
    let rel = path.trim_start_matches('/');
    if rel.is_empty() {
        return Some(String::new());
    }
    let safe = rel.split('/').all(|segment| {
        !segment.is_empty()
            && segment != "."
            && segment != ".."
            && !segment.contains(['\\', ':', '\0'])
    });
    safe.then(|| rel.to_owned())
}

fn is_api_path(path: &str) -> bool {
    path == "/api" || path.starts_with("/api/")
}

/// Whether `Accept-Encoding` lists `coding` with a non-zero quality.
fn accepts(headers: &HeaderMap, coding: &str) -> bool {
    headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|item| {
            let mut parts = item.split(';');
            let name = parts.next().unwrap_or("").trim();
            let zero = parts.any(|p| {
                p.trim()
                    .strip_prefix("q=")
                    .and_then(|q| q.trim().parse::<f32>().ok())
                    .is_some_and(|q| q <= 0.0)
            });
            name.eq_ignore_ascii_case(coding) && !zero
        })
}

fn content_type(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
    match ext.to_ascii_lowercase().as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "webmanifest" => "application/manifest+json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "wasm" => "application/wasm",
        "txt" => "text/plain; charset=utf-8",
        "xml" => "application/xml",
        _ => "application/octet-stream",
    }
}

struct Found {
    name: String,
    content: Content,
    encoding: Option<&'static str>,
}

impl SpaAssets {
    /// Find `name`, preferring a precompressed variant the client accepts.
    async fn find(&self, name: &str, headers: &HeaderMap) -> Option<Found> {
        for (coding, suffix) in [("br", ".br"), ("gzip", ".gz")] {
            if accepts(headers, coding)
                && let Some(content) = self.read(&format!("{name}{suffix}")).await
            {
                return Some(Found {
                    name: name.to_owned(),
                    content,
                    encoding: Some(if coding == "br" { "br" } else { "gzip" }),
                });
            }
        }
        let content = self.read(name).await?;
        Some(Found {
            name: name.to_owned(),
            content,
            encoding: None,
        })
    }
}

/// Fallback handler: a web asset, `index.html` for client-side routes, or a JSON 404 for API paths.
pub async fn handler(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let path = uri.path();
    if is_api_path(path) || !(method == Method::GET || method == Method::HEAD) {
        return ApiError::not_found("not found").into_response();
    }
    let assets = &state.spa;
    let requested = asset_name(path).filter(|n| !n.is_empty());
    let found = match requested {
        Some(name) => match assets.find(&name, &headers).await {
            Some(found) => Some(found),
            None if name.starts_with(IMMUTABLE_PREFIX) => {
                return StatusCode::NOT_FOUND.into_response();
            }
            None => assets.find(INDEX, &headers).await,
        },
        None => assets.find(INDEX, &headers).await,
    };
    let Some(found) = found else {
        return ApiError::not_found("web UI is not installed").into_response();
    };
    respond(found, &headers)
}

fn respond(found: Found, request_headers: &HeaderMap) -> Response {
    let immutable = found.name.starts_with(IMMUTABLE_PREFIX);
    let mut builder = Response::builder()
        .header(header::CONTENT_TYPE, content_type(&found.name))
        .header(header::VARY, "Accept-Encoding");
    if let Some(coding) = found.encoding {
        builder = builder.header(header::CONTENT_ENCODING, coding);
    }
    if immutable {
        builder = builder.header(header::CACHE_CONTROL, "public, max-age=31536000, immutable");
    } else {
        let etag = format!("\"{}\"", &hex(&Sha256::digest(&found.content))[..32]);
        let matches = request_headers
            .get_all(header::IF_NONE_MATCH)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .any(|v| {
                v.split(',')
                    .any(|t| t.trim().trim_start_matches("W/") == etag)
            });
        builder = builder
            .header(header::CACHE_CONTROL, "no-cache")
            .header(header::ETAG, &etag);
        if matches {
            return builder
                .status(StatusCode::NOT_MODIFIED)
                .body(Body::empty())
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
        }
    }
    let body = match found.content {
        Cow::Borrowed(bytes) => Body::from(bytes),
        Cow::Owned(bytes) => Body::from(bytes),
    };
    builder
        .body(body)
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// `HeaderValue` for a build id, falling back to a placeholder when it is not header-safe.
pub fn build_id_header(assets: &SpaAssets) -> HeaderValue {
    HeaderValue::from_str(assets.build_id()).unwrap_or_else(|_| HeaderValue::from_static("unknown"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asset_names_are_confined() {
        assert_eq!(asset_name("/").as_deref(), Some(""));
        assert_eq!(asset_name("/assets/a.js").as_deref(), Some("assets/a.js"));
        assert!(asset_name("/../secret").is_none());
        assert!(asset_name("/assets/../../x").is_none());
        assert!(asset_name("/a//b").is_none());
        assert!(asset_name("/a\\b").is_none());
        assert!(asset_name("/c:/x").is_none());
    }

    #[test]
    fn accept_encoding_honours_quality() {
        let mut h = HeaderMap::new();
        h.insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("gzip;q=0, br;q=0.5"),
        );
        assert!(accepts(&h, "br"));
        assert!(!accepts(&h, "gzip"));
    }
}
