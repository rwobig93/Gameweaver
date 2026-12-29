//! The log files of a game server under `/api/v1/servers/{id}/logs`: the list and a
//! download or tail of one log.
//!
//! Needs `server.files.read` or `server.console.read` on the server; a caller who holds
//! neither gets 404, as does one who cannot see the server. A log is named by the `key` the
//! list returns; the path behind it comes from the server's game definition and is checked
//! again by the host, so a request cannot reach any other file. Log text is untrusted game
//! output: it is served as an attachment with `nosniff`, and tails are cleaned of control
//! characters.

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE, HeaderName, HeaderValue,
};
use axum::response::{IntoResponse, Response};
use gw_db::repo::game_servers::GameServerRow;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, OpenApi, ToSchema};

use super::openapi::{ApiErrorBody, BadRequest, Conflict, NotFound, Unauthorized};
use crate::app::AppState;
use crate::audit::AuditEvent;
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::manage::audit_actor;
use crate::rbac::{Authz, Policy, Routes, Verb};
use crate::servers::logs::{LogEntry, Logs};
use crate::servers::service::ServerService;
use crate::woven::commands::CommandActor;

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(list, download))]
pub(super) struct Doc;

const READ: &[Verb] = &[Verb::ServerFilesRead, Verb::ServerConsoleRead];

/// Routes of the server logs.
pub fn routes() -> Routes {
    Routes::new()
        .get("/v1/servers/{id}/logs", list, Policy::Scoped(READ))
        .get(
            "/v1/servers/{id}/logs/download",
            download,
            Policy::Scoped(READ),
        )
}

/// The server when the caller holds either read verb on it; 404 when the caller holds
/// neither or cannot see the server.
async fn authorize(
    service: &ServerService,
    authz: &Authz,
    id: &str,
) -> Result<GameServerRow, ApiError> {
    let mut last = ApiError::not_found("not found");
    for verb in READ {
        match service.authorized(authz, id, &[*verb]).await {
            Ok(row) => return Ok(row),
            Err(ApiError::Forbidden(_) | ApiError::NotFound(_)) => {}
            Err(other) => last = other,
        }
    }
    Err(last)
}

/// One log of a server.
#[derive(Debug, Serialize, ToSchema)]
struct LogView {
    /// Key to download or tail it by.
    key: String,
    /// File name.
    name: String,
    /// `console` for the captured console output, `file` for a log file of the game.
    kind: &'static str,
    /// Size in bytes, when the host reported it.
    #[serde(skip_serializing_if = "Option::is_none")]
    size_bytes: Option<u64>,
    /// Modification time in milliseconds since the Unix epoch, when the host reported it.
    #[serde(skip_serializing_if = "Option::is_none")]
    modified_at: Option<i64>,
    /// Key of the launch step whose console this is, for a step other than the primary.
    #[serde(skip_serializing_if = "Option::is_none")]
    step: Option<String>,
}

impl From<LogEntry> for LogView {
    fn from(entry: LogEntry) -> Self {
        Self {
            key: entry.key,
            name: entry.name,
            kind: entry.kind.as_str(),
            size_bytes: entry.size_bytes,
            modified_at: entry.modified_at,
            step: entry.step,
        }
    }
}

/// The logs of a server.
#[derive(Debug, Serialize, ToSchema)]
struct LogList {
    /// The server's host is connected; sizes and the files of log directories are only known
    /// then.
    host_online: bool,
    /// The logs, console first.
    logs: Vec<LogView>,
}

/// The logs of the server: its captured console output, the log files its game definition
/// names and the files inside its log directories. Needs `server.files.read` or
/// `server.console.read`.
#[utoipa::path(
    get,
    path = "/api/v1/servers/{id}/logs",
    operation_id = "servers_logs_list",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    responses(
        (status = 200, description = "The logs", body = LogList),
        Unauthorized,
        NotFound,
        Conflict,
        (status = 502, description = "The host could not answer", body = ApiErrorBody),
        (status = 504, description = "No answer in time", body = ApiErrorBody),
    ),
)]
async fn list(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Json<LogList>, ApiError> {
    let servers = state.servers()?;
    let row = authorize(servers, &authz, &id).await?;
    let listing = Logs::new(servers, CommandActor::of(&authz))
        .list(&row)
        .await?;
    Ok(Json(LogList {
        host_online: listing.host_online,
        logs: listing.entries.into_iter().map(LogView::from).collect(),
    }))
}

/// Which log, and whether to return its last lines instead of the file.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct DownloadQuery {
    /// The `key` of a log from the list.
    key: String,
    /// Return this many of the last lines (1 to 256) as JSON instead of the file.
    tail: Option<u32>,
}

/// One line of a log tail. The text is untrusted game output with control characters
/// removed except color sequences; render it as text.
#[derive(Debug, Serialize, ToSchema)]
struct TailLine {
    /// Time of the line in milliseconds since the Unix epoch; the file's modification time
    /// for logs without line times.
    at: i64,
    /// `stdout`, `stderr` or `input`.
    stream: String,
    /// The text.
    text: String,
}

/// The last lines of a log.
#[derive(Debug, Serialize, ToSchema)]
struct TailView {
    /// The log.
    key: String,
    /// Lines, oldest first; at most the requested number.
    lines: Vec<TailLine>,
}

/// Download one log of the server as an attachment, or with `tail=N` get its last N lines
/// (at most 256) as JSON. The file is read through the host a chunk at a time, at most
/// 64 MiB. Needs `server.files.read` or `server.console.read`; the host must be connected.
#[utoipa::path(
    get,
    path = "/api/v1/servers/{id}/logs/download",
    operation_id = "servers_logs_download",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id"), DownloadQuery),
    responses(
        (status = 200, description = "The file (an attachment), or the tail as JSON", content(
            (Vec<u8> = "application/octet-stream"),
            (TailView = "application/json"),
        )),
        BadRequest,
        Unauthorized,
        NotFound,
        Conflict,
        (status = 502, description = "The host could not read the log", body = ApiErrorBody),
        (status = 504, description = "No answer in time", body = ApiErrorBody),
    ),
)]
async fn download(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
    Query(query): Query<DownloadQuery>,
) -> Result<Response, ApiError> {
    let servers = state.servers()?;
    let row = authorize(servers, &authz, &id).await?;
    let logs = Logs::new(servers, CommandActor::of(&authz));
    if let Some(lines) = query.tail {
        let got = logs.tail(&row, &query.key, lines).await?;
        return Ok(Json(TailView {
            key: query.key,
            lines: got
                .into_iter()
                .map(|l| TailLine {
                    at: l.at,
                    stream: serde_json::to_value(l.stream)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_owned))
                        .unwrap_or_default(),
                    text: l.text,
                })
                .collect(),
        })
        .into_response());
    }
    let download = logs.download(&row, &query.key).await?;
    state.auth.audit(
        AuditEvent::new("server.log_download", audit_actor(&authz))
            .target("server", &row.id)
            .ip(ip.addr)
            .summary(format!(
                "log download on server {}",
                crate::audit::summary::label(&row.name)
            ))
            .changes(serde_json::json!({ "log": download.name })),
    );
    let disposition = HeaderValue::from_str(&format!("attachment; filename=\"{}\"", download.name))
        .map_err(ApiError::internal)?;
    let mut response = Response::new(Body::from_stream(download.body));
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert(CONTENT_DISPOSITION, disposition);
    headers.insert(
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}
