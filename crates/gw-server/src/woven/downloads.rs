//! Game file downloads for Woven: `GET /woven/v1/files/{file_id}` on the Woven listener.
//!
//! The request must come over a connection whose client certificate belongs to an enabled
//! host. The host may fetch a file only while it runs an install or update for a server of
//! the file's game: a [`DownloadGate`] decides. The built-in gate covers `server_install`
//! commands that Woven holds; the servers feature registers a gate for updates. Files are
//! streamed from disk with `Range` support; the `ETag` is the SHA-256 of the content.

use std::fmt;
use std::future::Future;
use std::io::SeekFrom;
use std::pin::Pin;
use std::sync::{Arc, PoisonError, RwLock};

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::header::{
    ACCEPT_RANGES, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE,
    ETAG, IF_NONE_MATCH, IF_RANGE, RANGE,
};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::get;
use axum::{Extension, Router};
use gw_db::DbError;
use gw_db::repo::commands::{ACTIVE, CommandRepo};
use gw_db::repo::game_files::{GameFileRepo, GameFileRow, SqlGameFileRepo};
use gw_protocol::command::CommandKind;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;

use super::commands::stored_kind;
use super::hosts::WovenPeer;
use crate::app::AppState;
use crate::audit::{AuditActor, AuditEvent, AuditOutcome};
use crate::catalog::manual::files::FileStore;
use crate::error::ApiError;

/// Path of the download route.
pub const FILES_PATH: &str = "/woven/v1/files/{file_id}";

/// Boxed future of a [`DownloadGate`].
pub type GateFuture<'a> = Pin<Box<dyn Future<Output = Result<bool, DbError>> + Send + 'a>>;

/// Decides whether a host may download files of a game right now.
pub trait DownloadGate: Send + Sync + fmt::Debug {
    /// Whether `host_id` runs an install or update of a server of `game_id`.
    fn allows<'a>(&'a self, host_id: &'a str, game_id: &'a str) -> GateFuture<'a>;
}

static GATES: RwLock<Vec<Arc<dyn DownloadGate>>> = RwLock::new(Vec::new());

/// The registered [`DownloadGate`]s, next to the built-in one.
#[derive(Debug, Clone, Copy)]
pub struct DownloadGates;

impl DownloadGates {
    /// Add a gate. The servers feature registers one for updates at startup.
    pub fn register(gate: Arc<dyn DownloadGate>) {
        GATES
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .push(gate);
    }

    /// Whether the built-in gate or a registered one admits `host_id` for `game_id`.
    pub async fn allows(
        installs: &InstallGate,
        host_id: &str,
        game_id: &str,
    ) -> Result<bool, DbError> {
        if installs.allows(host_id, game_id).await? {
            return Ok(true);
        }
        let gates: Vec<Arc<dyn DownloadGate>> =
            GATES.read().unwrap_or_else(PoisonError::into_inner).clone();
        for gate in gates {
            if gate.allows(host_id, game_id).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// Admits a host that Woven holds a `server_install` command of the game for.
#[derive(Debug, Clone)]
pub struct InstallGate {
    commands: gw_db::repo::commands::SqlCommandRepo,
}

impl InstallGate {
    /// The gate over the command queue of `db`.
    pub fn new(db: gw_db::Db) -> Self {
        Self {
            commands: gw_db::repo::commands::SqlCommandRepo::new(db),
        }
    }

    async fn allows(&self, host_id: &str, game_id: &str) -> Result<bool, DbError> {
        let rows = self
            .commands
            .open_of_kind(host_id, "server_install")
            .await?;
        Ok(rows.iter().any(|row| {
            ACTIVE.contains(&row.state.as_str())
                && matches!(
                    stored_kind(row),
                    Some(CommandKind::ServerInstall { game_id: id, .. }) if id == game_id
                )
        }))
    }
}

/// The download route, for the Woven listener.
pub fn routes() -> Router<AppState> {
    Router::new().route(FILES_PATH, get(download))
}

/// A single byte range of a file, or why the request cannot be served as a range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RangeRequest {
    /// No usable `Range` header: serve everything.
    Full,
    /// Serve `start..=end`.
    Part { start: u64, end: u64 },
    /// The range lies outside the file.
    Unsatisfiable,
}

/// Parse a `Range` header for a file of `size` bytes. Only one `bytes=` range is honored;
/// anything else is served whole, which the standard allows.
fn parse_range(value: Option<&str>, size: u64) -> RangeRequest {
    let Some(spec) = value.and_then(|v| v.trim().strip_prefix("bytes=")) else {
        return RangeRequest::Full;
    };
    if spec.contains(',') {
        return RangeRequest::Full;
    }
    let Some((first, last)) = spec.trim().split_once('-') else {
        return RangeRequest::Full;
    };
    let (first, last) = (first.trim(), last.trim());
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    if first.is_empty() {
        // Suffix range: the last `n` bytes.
        let Some(n) = digits(last).then(|| last.parse::<u64>().ok()).flatten() else {
            return RangeRequest::Full;
        };
        if n == 0 || size == 0 {
            return RangeRequest::Unsatisfiable;
        }
        return RangeRequest::Part {
            start: size.saturating_sub(n),
            end: size - 1,
        };
    }
    let Some(start) = digits(first).then(|| first.parse::<u64>().ok()).flatten() else {
        return RangeRequest::Full;
    };
    let end = if last.is_empty() {
        u64::MAX
    } else {
        match digits(last).then(|| last.parse::<u64>().ok()).flatten() {
            Some(end) => end,
            None => return RangeRequest::Full,
        }
    };
    if end < start {
        return RangeRequest::Full;
    }
    if start >= size {
        return RangeRequest::Unsatisfiable;
    }
    RangeRequest::Part {
        start,
        end: end.min(size - 1),
    }
}

/// A file name safe inside a quoted `Content-Disposition` parameter.
fn disposition_name(name: &str) -> String {
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if safe.is_empty() || safe.chars().all(|c| c == '.') {
        "file".to_owned()
    } else {
        safe
    }
}

fn etag_of(row: &GameFileRow) -> String {
    format!("\"{}\"", row.sha256)
}

fn matches_etag(header: Option<&str>, etag: &str) -> bool {
    header.is_some_and(|value| {
        value
            .split(',')
            .map(|t| t.trim().trim_start_matches("W/"))
            .any(|t| t == etag || t == "*")
    })
}

fn text(headers: &HeaderMap, name: axum::http::HeaderName) -> Option<&str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

async fn download(
    State(state): State<AppState>,
    peer: Option<Extension<WovenPeer>>,
    Path(file_id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let Some(Extension(peer)) = peer else {
        return Err(ApiError::Unauthorized(
            "a Woven client certificate is required".into(),
        ));
    };
    // File ids are generated UUIDs; anything else cannot exist and must not reach the database
    // (PostgreSQL rejects a NUL in a text parameter).
    if uuid::Uuid::parse_str(&file_id).is_err() {
        return Err(ApiError::not_found("no such file"));
    }
    let db = state.db()?.clone();
    let row = match SqlGameFileRepo::new(db.clone()).get_any(&file_id).await {
        Ok(row) => row,
        Err(DbError::NotFound) => return Err(ApiError::not_found("no such file")),
        Err(e) => return Err(ApiError::internal(e)),
    };
    let installs = InstallGate::new(db);
    if !DownloadGates::allows(&installs, &peer.host_id, &row.game_id)
        .await
        .map_err(ApiError::internal)?
    {
        state.auth.audit(
            AuditEvent::new(
                "game.file.download",
                AuditActor::Woven {
                    id: peer.host_id.clone(),
                },
            )
            .target("game_file", &row.id)
            .outcome(AuditOutcome::Denied)
            .summary("no install or update of this game is running on the host"),
        );
        return Err(ApiError::Forbidden(
            "this host has no install or update of the game running".into(),
        ));
    }
    let path = FileStore::new(&state.config.paths.data_dir)
        .path(&row.game_id, &row.id)
        .map_err(ApiError::internal)?;
    let size = u64::try_from(row.size).unwrap_or(0);
    let etag = etag_of(&row);
    let mut response = Response::builder()
        .header(ETAG, &etag)
        .header(ACCEPT_RANGES, "bytes")
        .header(CONTENT_TYPE, "application/octet-stream")
        .header(
            CONTENT_DISPOSITION,
            format!(
                "attachment; filename=\"{}\"",
                disposition_name(&row.filename)
            ),
        )
        .header("x-content-type-options", "nosniff")
        .header(CACHE_CONTROL, "private, no-store");
    if matches_etag(text(&headers, IF_NONE_MATCH), &etag) {
        return response
            .status(StatusCode::NOT_MODIFIED)
            .body(Body::empty())
            .map_err(ApiError::internal);
    }
    // A conditional range for a changed file is served whole.
    let range = match text(&headers, IF_RANGE) {
        Some(condition) if condition.trim() != etag => RangeRequest::Full,
        _ => parse_range(text(&headers, RANGE), size),
    };
    let (status, start, length) = match range {
        RangeRequest::Full => (StatusCode::OK, 0, size),
        RangeRequest::Part { start, end } => {
            response = response.header(CONTENT_RANGE, format!("bytes {start}-{end}/{size}"));
            (StatusCode::PARTIAL_CONTENT, start, end - start + 1)
        }
        RangeRequest::Unsatisfiable => {
            return response
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(CONTENT_RANGE, format!("bytes */{size}"))
                .header(CONTENT_LENGTH, 0)
                .body(Body::empty())
                .map_err(ApiError::internal);
        }
    };
    let mut file = tokio::fs::File::open(&path).await.map_err(|error| {
        tracing::error!(%error, file = %row.id, "a stored game file cannot be opened");
        ApiError::internal(error)
    })?;
    if start > 0 {
        file.seek(SeekFrom::Start(start))
            .await
            .map_err(ApiError::internal)?;
    }
    if start == 0 {
        state.auth.audit(
            AuditEvent::new(
                "game.file.download",
                AuditActor::Woven {
                    id: peer.host_id.clone(),
                },
            )
            .target("game_file", &row.id)
            .summary(format!(
                "downloaded {} version {}",
                crate::audit::summary::label(&row.filename),
                crate::audit::summary::label(&row.version)
            )),
        );
    }
    let body = Body::from_stream(ReaderStream::with_capacity(file.take(length), 64 * 1024));
    response
        .status(status)
        .header(CONTENT_LENGTH, length)
        .body(body)
        .map_err(ApiError::internal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_are_parsed_against_the_file_size() {
        use RangeRequest::{Full, Part, Unsatisfiable};
        let r = |text: &str| parse_range(Some(text), 1000);
        assert_eq!(parse_range(None, 1000), Full);
        assert_eq!(r("bytes=0-99"), Part { start: 0, end: 99 });
        assert_eq!(
            r("bytes=100-"),
            Part {
                start: 100,
                end: 999
            }
        );
        assert_eq!(
            r("bytes=900-5000"),
            Part {
                start: 900,
                end: 999
            }
        );
        assert_eq!(
            r("bytes=-100"),
            Part {
                start: 900,
                end: 999
            }
        );
        assert_eq!(r("bytes=-5000"), Part { start: 0, end: 999 });
        assert_eq!(r("bytes=1000-"), Unsatisfiable);
        assert_eq!(r("bytes=-0"), Unsatisfiable);
        for odd in [
            "bytes=0-1,5-9",
            "items=0-1",
            "bytes=a-b",
            "bytes=5-2",
            "bytes=",
            "0-5",
        ] {
            assert_eq!(r(odd), Full, "{odd}");
        }
        assert_eq!(parse_range(Some("bytes=0-0"), 0), Unsatisfiable);
    }

    #[test]
    fn the_attachment_name_cannot_break_out_of_the_header() {
        assert_eq!(disposition_name("a\"b\r\nX: y.zip"), "a_b__X__y.zip");
        assert_eq!(disposition_name(".."), "file");
        assert_eq!(disposition_name(""), "file");
    }

    #[test]
    fn etags_match_strong_weak_and_lists() {
        assert!(matches_etag(Some("\"abc\""), "\"abc\""));
        assert!(matches_etag(Some("W/\"abc\", \"x\""), "\"abc\""));
        assert!(matches_etag(Some("*"), "\"abc\""));
        assert!(!matches_etag(Some("\"abd\""), "\"abc\""));
        assert!(!matches_etag(None, "\"abc\""));
    }
}
