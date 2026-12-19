//! A game server's files under `/api/v1/servers/{id}/files`: listing, the text editor,
//! downloads, uploads, delete, rename, new directories and a permission repair.
//!
//! Reading needs `server.files.read`; changing needs `server.files.write` on the server, its
//! host or globally. Callers who cannot see the server get 404. Paths are relative to the
//! server's directory and use `/`; `..`, absolute paths, drive letters, alternate data streams
//! and reserved names are refused with 400 before anything reaches the host. Woven checks
//! them again and never follows a link out of the directory.
//!
//! Downloads and uploads need a transfer token from `POST .../files/transfers`: valid for 60
//! seconds, for one use, for the account, server, path and direction it was issued for.
//! Changes are refused with 409 `server_busy` while an install, update, rollback, uninstall
//! or restore is queued or running for the server. Every change is audited with its paths,
//! never with file content.

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, FromRequest, Multipart, Path, Query, Request, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE, HeaderName,
};
use axum::http::{HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use gw_db::repo::game_servers::GameServerRow;
use gw_protocol::command::CommandKind;
use gw_protocol::event::ResultData;
use gw_protocol::files::{FileKind, MAX_TRANSFER_BYTES};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::{IntoParams, OpenApi, ToSchema};

use super::auth::JsonBody;
use super::openapi::{ApiErrorBody, BadRequest, Conflict, Forbidden, NotFound, Unauthorized};
use crate::app::AppState;
use crate::catalogue::manual::MAX_UPLOAD_SETTING;
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::{Authz, Policy, Routes, Verb};
use crate::servers::ServerService;
use crate::servers::files::{
    self as files, BINARY_SNIFF_BYTES, Direction, EDITOR_MAX_BYTES, RESULT_WAIT, Settled, Staged,
    Staging, UPLOAD_RESULT_WAIT, WriteRequest,
};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(
    list,
    read_content,
    write_content,
    issue_transfer,
    download,
    upload,
    delete,
    rename,
    mkdir,
    repair_permissions
))]
pub(super) struct Doc;

const READ: &[Verb] = &[Verb::ServerFilesRead];
const WRITE: &[Verb] = &[Verb::ServerFilesWrite];

/// How long a body upload may go without sending anything.
const CHUNK_TIMEOUT: Duration = Duration::from_secs(60);
/// How long the editor's save body may take to arrive.
const EDITOR_BODY_TIMEOUT: Duration = Duration::from_secs(60);
/// How long the editor's read may take once the host started sending.
const EDITOR_READ_TIMEOUT: Duration = Duration::from_secs(60);
/// Multipart framing allowed on top of `files.max_upload_bytes`.
const MULTIPART_OVERHEAD: u64 = 64 * 1024;
/// Default of `files.max_upload_bytes` when the setting is unavailable.
const DEFAULT_MAX_UPLOAD: u64 = 2 * 1024 * 1024 * 1024;

/// Routes of the file manager.
pub fn routes() -> Routes {
    Routes::new()
        .get("/v1/servers/{id}/files", list, Policy::Scoped(READ))
        .delete("/v1/servers/{id}/files", delete, Policy::Scoped(WRITE))
        .get(
            "/v1/servers/{id}/files/content",
            read_content,
            Policy::Scoped(READ),
        )
        .put(
            "/v1/servers/{id}/files/content",
            write_content,
            Policy::Scoped(WRITE),
        )
        .post(
            "/v1/servers/{id}/files/transfers",
            issue_transfer,
            Policy::Scoped(READ),
        )
        .get(
            "/v1/servers/{id}/files/download",
            download,
            Policy::Scoped(READ),
        )
        .post(
            "/v1/servers/{id}/files/upload",
            axum::handler::Handler::layer(upload, DefaultBodyLimit::disable()),
            Policy::Scoped(WRITE),
        )
        .post(
            "/v1/servers/{id}/files/rename",
            rename,
            Policy::Scoped(WRITE),
        )
        .post("/v1/servers/{id}/files/mkdir", mkdir, Policy::Scoped(WRITE))
        .post(
            "/v1/servers/{id}/files/repair-permissions",
            repair_permissions,
            Policy::Scoped(WRITE),
        )
}

/// Whether `method` on the split request `path` moves file content, so its handler applies
/// its own size limit and timeouts instead of the request limits.
pub fn is_transfer(method: &Method, path: &[&str]) -> bool {
    let ["", "api", "v1", "servers", id, "files", leaf] = path else {
        return false;
    };
    !id.is_empty()
        && matches!(
            (method, *leaf),
            (&Method::GET | &Method::PUT, "content")
                | (&Method::GET, "download")
                | (&Method::POST, "upload")
        )
}

fn coded(status: StatusCode, code: &'static str, message: impl Into<String>) -> ApiError {
    ApiError::Coded {
        status,
        code,
        message: message.into(),
    }
}

fn unexpected() -> ApiError {
    coded(
        StatusCode::BAD_GATEWAY,
        "host_error",
        "the host answered with an unexpected result",
    )
}

/// A path inside the server's directory.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct PathQuery {
    /// Relative path with `/` separators; empty for the server's directory where allowed.
    #[serde(default)]
    path: String,
}

/// One directory entry. Names are untrusted; render them as text.
#[derive(Debug, Serialize, ToSchema)]
struct EntryView {
    /// File name.
    name: String,
    /// `file`, `dir`, `link` (never followed) or `other`.
    kind: String,
    /// Size in bytes; 0 for anything but files.
    size_bytes: u64,
    /// Modification time in milliseconds since the Unix epoch, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    modified_at: Option<i64>,
}

/// A directory's entries.
#[derive(Debug, Serialize, ToSchema)]
struct ListingView {
    /// The directory, relative to the server's directory; empty for the directory itself.
    path: String,
    /// Directories first, then files, each by name.
    entries: Vec<EntryView>,
    /// The directory has more entries than one answer carries.
    truncated: bool,
    /// Entries left out because their names cannot be used safely.
    skipped: u32,
}

/// A command that is still running; follow it as an activity.
#[derive(Debug, Serialize, ToSchema)]
struct PendingView {
    /// The activity.
    activity_id: String,
}

fn pending(activity_id: String) -> Response {
    (StatusCode::ACCEPTED, Json(PendingView { activity_id })).into_response()
}

fn kind_name(kind: FileKind) -> &'static str {
    match kind {
        FileKind::File => "file",
        FileKind::Dir => "dir",
        FileKind::Link => "link",
        FileKind::Other => "other",
    }
}

/// List a directory of the server. Links are shown as `link` and never followed. Needs
/// `server.files.read`; the server must be installed on a connected host.
#[utoipa::path(
    get,
    path = "/api/v1/servers/{id}/files",
    operation_id = "servers_files_list",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id"), PathQuery),
    responses(
        (status = 200, description = "The entries", body = ListingView),
        (status = 202, description = "The host is still working", body = PendingView),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
        (status = 422, description = "Not a directory, or a link", body = ApiErrorBody),
        (status = 502, description = "The host failed", body = ApiErrorBody),
    ),
)]
async fn list(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
    Query(query): Query<PathQuery>,
) -> Result<Response, ApiError> {
    let servers = state.servers()?;
    let row = servers.authorized(&authz, &id, READ).await?;
    let path = files::check_path(&query.path, true)?;
    let server_id = files::check_readable(servers, &row)?;
    let kind = CommandKind::FileList {
        server_id,
        path: path.clone(),
    };
    let (activity_id, settled) = files::run(servers, &authz, &row, kind, RESULT_WAIT).await?;
    let Settled::Done(data) = settled else {
        return Ok(pending(activity_id));
    };
    let Some(ResultData::DirListing {
        entries,
        truncated,
        skipped,
    }) = data
    else {
        return Err(unexpected());
    };
    let mut entries: Vec<EntryView> = entries
        .into_iter()
        .map(|e| EntryView {
            name: e.name,
            kind: kind_name(e.kind).to_owned(),
            size_bytes: e.size_bytes,
            modified_at: e.modified_at,
        })
        .collect();
    entries.sort_by(|a, b| (a.kind != "dir", &a.name).cmp(&(b.kind != "dir", &b.name)));
    Ok(Json(ListingView {
        path,
        entries,
        truncated,
        skipped,
    })
    .into_response())
}

/// A text file opened in the editor.
#[derive(Debug, Serialize, ToSchema)]
struct ContentView {
    /// The file.
    path: String,
    /// The text, untrusted; render it as text.
    content: String,
    /// Size in bytes.
    size_bytes: u64,
    /// Modification time in milliseconds since the Unix epoch; send it back as
    /// `expected_modified_at` when saving.
    modified_at: i64,
}

/// Open a text file of at most 5 MiB in the editor. 415 `binary_file` when it has a NUL byte
/// in its first 8 KiB and `not_utf8` when it is not UTF-8; download those instead. Needs
/// `server.files.read`.
#[utoipa::path(
    get,
    path = "/api/v1/servers/{id}/files/content",
    operation_id = "servers_files_read",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id"), PathQuery),
    responses(
        (status = 200, description = "The text", body = ContentView),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
        (status = 413, description = "Larger than 5 MiB", body = ApiErrorBody),
        (status = 415, description = "Binary or not UTF-8", body = ApiErrorBody),
        (status = 422, description = "A directory, a link or an untrusted file", body = ApiErrorBody),
        (status = 502, description = "The host failed", body = ApiErrorBody),
        (status = 504, description = "The host did not answer in time", body = ApiErrorBody),
    ),
)]
async fn read_content(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
    Query(query): Query<PathQuery>,
) -> Result<Json<ContentView>, ApiError> {
    let servers = state.servers()?;
    let row = servers.authorized(&authz, &id, READ).await?;
    let path = files::check_path(&query.path, false)?;
    let server_id = files::check_readable(servers, &row)?;
    let started =
        files::start_read(servers, &authz, &row, server_id, &path, EDITOR_MAX_BYTES).await?;
    let meta = started.meta;
    let bytes = tokio::time::timeout(
        EDITOR_READ_TIMEOUT,
        started.reader.collect(EDITOR_MAX_BYTES),
    )
    .await
    .map_err(|_| {
        coded(
            StatusCode::GATEWAY_TIMEOUT,
            "host_timeout",
            "the host stopped sending",
        )
    })?
    .map_err(|_| {
        coded(
            StatusCode::BAD_GATEWAY,
            "transfer_failed",
            "the transfer broke off",
        )
    })?;
    if bytes.len() as u64 != meta.size {
        return Err(coded(
            StatusCode::BAD_GATEWAY,
            "transfer_failed",
            "the transfer broke off",
        ));
    }
    let content = editable(bytes)?;
    Ok(Json(ContentView {
        path,
        content,
        size_bytes: meta.size,
        modified_at: meta.modified_at,
    }))
}

/// The text of `bytes` when the editor may show it.
fn editable(bytes: Vec<u8>) -> Result<String, ApiError> {
    let head = &bytes[..bytes.len().min(BINARY_SNIFF_BYTES)];
    if head.contains(&0) {
        return Err(coded(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "binary_file",
            "the file looks binary; download it instead",
        ));
    }
    String::from_utf8(bytes).map_err(|_| {
        coded(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "not_utf8",
            "the file is not UTF-8 text; download it instead",
        )
    })
}

/// Where to save and how to treat an existing file.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct SaveQuery {
    /// Relative path of the file.
    path: String,
    /// The `modified_at` the editor read; the save is refused with 409 `stale_file` when the
    /// file changed since. Without it the file must not exist, unless `overwrite`.
    expected_modified_at: Option<i64>,
    /// Replace an existing file without checking its time.
    #[serde(default)]
    overwrite: bool,
}

/// The editor's new text for a file.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct SaveBody {
    /// The whole file, at most 5 MiB as UTF-8.
    content: String,
}

/// A finished write.
#[derive(Debug, Serialize, ToSchema)]
struct WrittenView {
    /// The activity that carried it.
    activity_id: String,
    /// The file.
    path: String,
    /// Size in bytes.
    size_bytes: u64,
    /// New modification time in milliseconds since the Unix epoch.
    modified_at: i64,
}

fn written(activity_id: String, path: String, settled: &Settled) -> Result<Response, ApiError> {
    match settled {
        Settled::Pending => Ok(pending(activity_id)),
        Settled::Done(Some(ResultData::FileWritten {
            size_bytes,
            modified_at,
        })) => Ok(Json(WrittenView {
            activity_id,
            path,
            size_bytes: *size_bytes,
            modified_at: *modified_at,
        })
        .into_response()),
        Settled::Done(_) => Err(unexpected()),
    }
}

/// Save text from the editor: `{"content": ...}` with the file's new text, at most 5 MiB as
/// UTF-8. The host writes it atomically as the game's account, never executable. Needs
/// `server.files.write`; audited with the path.
#[utoipa::path(
    put,
    path = "/api/v1/servers/{id}/files/content",
    operation_id = "servers_files_write",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id"), SaveQuery),
    request_body = SaveBody,
    responses(
        (status = 200, description = "Saved", body = WrittenView),
        (status = 202, description = "The host is still working", body = PendingView),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
        (status = 413, description = "Larger than 5 MiB", body = ApiErrorBody),
        (status = 422, description = "A directory, a link or an untrusted file", body = ApiErrorBody),
        (status = 502, description = "The host failed", body = ApiErrorBody),
    ),
)]
async fn write_content(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
    Query(query): Query<SaveQuery>,
    request: Request,
) -> Result<Response, ApiError> {
    let servers = state.servers()?;
    let row = servers.authorized(&authz, &id, WRITE).await?;
    let path = files::check_path(&query.path, false)?;
    let server_id = files::check_writable(servers, &row).await?;
    let limit =
        usize::try_from(EDITOR_MAX_BYTES.saturating_mul(2) + 64 * 1024).unwrap_or(usize::MAX);
    let body = tokio::time::timeout(
        EDITOR_BODY_TIMEOUT,
        axum::body::to_bytes(request.into_body(), limit),
    )
    .await
    .map_err(|_| {
        coded(
            StatusCode::REQUEST_TIMEOUT,
            "timeout",
            "the body took too long",
        )
    })?
    .map_err(|_| {
        coded(
            StatusCode::PAYLOAD_TOO_LARGE,
            "file_too_large",
            "the editor saves at most 5 MiB",
        )
    })?;
    let body: SaveBody = serde_json::from_slice(&body)
        .map_err(|_| invalid("the body must be {\"content\": <text>}"))?;
    if body.content.len() as u64 > EDITOR_MAX_BYTES {
        return Err(coded(
            StatusCode::PAYLOAD_TOO_LARGE,
            "file_too_large",
            "the editor saves at most 5 MiB",
        ));
    }
    let body = Bytes::from(body.content.into_bytes());
    let request = WriteRequest {
        path: path.clone(),
        sha256: files::sha256_hex(&body),
        content: Staged::Memory(body),
        expected_modified_at: query.expected_modified_at,
        overwrite: query.overwrite,
    };
    files::audit(
        &state,
        &authz,
        &row,
        "server.file_write",
        json!({ "path": path, "size_bytes": request.content.len() }),
        ip.addr,
    );
    let (activity_id, settled) =
        files::write(servers, &authz, &row, server_id, request, RESULT_WAIT).await?;
    written(activity_id, path, &settled)
}

/// What a transfer token is for.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct TransferBody {
    /// Relative path of the file.
    path: String,
    /// `download` (needs `server.files.read`) or `upload` (needs `server.files.write`).
    direction: Direction,
}

/// A transfer token.
#[derive(Debug, Serialize, ToSchema)]
struct TransferView {
    /// Pass as `token` to the download or upload; valid for 60 seconds and one use.
    token: String,
    /// Seconds the token stays valid.
    expires_in_secs: u64,
}

/// Issue a single-use transfer token for one download or upload of `path`. The token is
/// bound to the caller, the server, the path and the direction, and revoked when the
/// caller's grants change or the server is deleted.
#[utoipa::path(
    post,
    path = "/api/v1/servers/{id}/files/transfers",
    operation_id = "servers_files_transfer",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    request_body = TransferBody,
    responses(
        (status = 201, description = "The token", body = TransferView),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        (status = 429, description = "Too many tokens waiting", body = ApiErrorBody),
    ),
)]
async fn issue_transfer(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
    JsonBody(body): JsonBody<TransferBody>,
) -> Result<Response, ApiError> {
    let servers = state.servers()?;
    let verbs = match body.direction {
        Direction::Download => READ,
        Direction::Upload => WRITE,
    };
    let row = servers.authorized(&authz, &id, verbs).await?;
    let path = files::check_path(&body.path, false)?;
    let account = files::account_of(&authz)?;
    let token = servers
        .files
        .issue(account, &row.id, &path, body.direction)?;
    Ok((
        StatusCode::CREATED,
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(TransferView {
            token,
            expires_in_secs: files::TOKEN_TTL.as_secs(),
        }),
    )
        .into_response())
}

/// A download or upload with its token.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct TransferQuery {
    /// Relative path of the file.
    path: String,
    /// The token from `POST .../files/transfers`.
    token: String,
    /// Uploads only: replace an existing file.
    #[serde(default)]
    overwrite: bool,
}

fn redeem(
    servers: &ServerService,
    authz: &Authz,
    row: &GameServerRow,
    query: &TransferQuery,
    direction: Direction,
) -> Result<String, ApiError> {
    let path = files::check_path(&query.path, false)?;
    let account = files::account_of(authz)?;
    servers
        .files
        .redeem(&query.token, account, &row.id, &path, direction)?;
    Ok(path)
}

/// Download a file as an attachment (`application/octet-stream`, `nosniff`). Links and
/// files with more than one hard link are refused. Needs `server.files.read` and a download
/// token for the path; audited.
#[utoipa::path(
    get,
    path = "/api/v1/servers/{id}/files/download",
    operation_id = "servers_files_download",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id"), TransferQuery),
    responses(
        (status = 200, description = "The file", content_type = "application/octet-stream", body = Vec<u8>),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
        (status = 422, description = "A directory, a link or an untrusted file", body = ApiErrorBody),
        (status = 502, description = "The host failed", body = ApiErrorBody),
        (status = 504, description = "The host did not answer in time", body = ApiErrorBody),
    ),
)]
async fn download(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
    Query(query): Query<TransferQuery>,
) -> Result<Response, ApiError> {
    let servers = state.servers()?;
    let row = servers.authorized(&authz, &id, READ).await?;
    let path = redeem(servers, &authz, &row, &query, Direction::Download)?;
    let server_id = files::check_readable(servers, &row)?;
    let started =
        files::start_read(servers, &authz, &row, server_id, &path, MAX_TRANSFER_BYTES).await?;
    files::audit(
        &state,
        &authz,
        &row,
        "server.file_download",
        json!({ "path": path, "size_bytes": started.meta.size }),
        ip.addr,
    );
    let name = path.rsplit('/').next().unwrap_or("file");
    let disposition = HeaderValue::from_str(&format!(
        "attachment; filename=\"{}\"",
        disposition_name(name)
    ))
    .map_err(ApiError::internal)?;
    let size = started.meta.size;
    let mut response = Response::new(Body::from_stream(started.reader));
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
    headers.insert(CONTENT_LENGTH, HeaderValue::from(size));
    Ok(response)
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

fn max_upload(state: &AppState) -> u64 {
    state
        .settings
        .as_deref()
        .and_then(|s| s.get::<i64>(MAX_UPLOAD_SETTING).ok())
        .and_then(|v| u64::try_from(v).ok())
        .unwrap_or(DEFAULT_MAX_UPLOAD)
        .min(MAX_TRANSFER_BYTES)
}

/// An upload: one `file` field.
#[derive(Debug, ToSchema)]
#[allow(dead_code)]
struct FileUploadBody {
    /// The content.
    #[schema(value_type = String, format = Binary)]
    file: Vec<u8>,
}

fn invalid(message: &str) -> ApiError {
    ApiError::Validation(message.to_owned())
}

/// Upload a file as `multipart/form-data` with one `file` field to `path` (the field's file
/// name is ignored). Without `overwrite` an existing file is refused with 409 `exists`. The
/// host writes it atomically as the game's account, never executable. Limited by
/// `files.max_upload_bytes`. Needs `server.files.write` and an upload token for the path;
/// audited.
#[utoipa::path(
    post,
    path = "/api/v1/servers/{id}/files/upload",
    operation_id = "servers_files_upload",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id"), TransferQuery),
    request_body(content = FileUploadBody, content_type = "multipart/form-data"),
    responses(
        (status = 200, description = "Written", body = WrittenView),
        (status = 202, description = "The host is still working", body = PendingView),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
        (status = 413, description = "Larger than files.max_upload_bytes", body = ApiErrorBody),
        (status = 422, description = "A directory, a link or an untrusted file", body = ApiErrorBody),
        (status = 502, description = "The host failed", body = ApiErrorBody),
    ),
)]
async fn upload(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
    Query(query): Query<TransferQuery>,
    request: Request,
) -> Result<Response, ApiError> {
    let servers = state.servers()?;
    let row = servers.authorized(&authz, &id, WRITE).await?;
    let path = redeem(servers, &authz, &row, &query, Direction::Upload)?;
    let server_id = files::check_writable(servers, &row).await?;
    let cap = max_upload(&state);
    let declared = request
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    let too_large = || {
        coded(
            StatusCode::PAYLOAD_TOO_LARGE,
            "file_too_large",
            format!("the file is larger than {cap} bytes (files.max_upload_bytes)"),
        )
    };
    if declared.is_some_and(|len| len > cap.saturating_add(MULTIPART_OVERHEAD)) {
        return Err(too_large());
    }
    let mut multipart = Multipart::from_request(request, &state)
        .await
        .map_err(|_| invalid("the body must be multipart/form-data"))?;
    let mut staged = None;
    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|_| invalid("invalid multipart body"))?
    {
        if field.name() != Some("file") || staged.is_some() {
            return Err(invalid("send one field named `file`"));
        }
        let mut staging = Staging::begin(&state.config.paths.data_dir, cap).await?;
        loop {
            let chunk = tokio::time::timeout(CHUNK_TIMEOUT, field.chunk())
                .await
                .map_err(|_| invalid("the upload stalled"))?
                .map_err(|_| invalid("the upload was interrupted"))?;
            let Some(chunk) = chunk else { break };
            staging.write(&chunk).await?;
        }
        staged = Some(staging.finish().await?);
    }
    let staged = staged.ok_or_else(|| invalid("send the file in a field named `file`"))?;
    let (size, sha256) = (staged.size(), staged.sha256().to_owned());
    let request = WriteRequest {
        path: path.clone(),
        content: Staged::File(staged),
        sha256,
        expected_modified_at: None,
        overwrite: query.overwrite,
    };
    files::audit(
        &state,
        &authz,
        &row,
        "server.file_upload",
        json!({ "path": path, "size_bytes": size, "overwrite": query.overwrite }),
        ip.addr,
    );
    let (activity_id, settled) = files::write(
        servers,
        &authz,
        &row,
        server_id,
        request,
        UPLOAD_RESULT_WAIT,
    )
    .await?;
    written(activity_id, path, &settled)
}

/// What to delete.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct DeleteQuery {
    /// Relative path; the server's directory itself cannot be deleted.
    path: String,
    /// Delete a directory with its contents; without it a non-empty directory is refused
    /// with 409 `directory_not_empty`.
    #[serde(default)]
    recursive: bool,
}

/// Run a change and answer 204, or 202 with the activity when it is still running.
async fn change(
    servers: &Arc<ServerService>,
    authz: &Authz,
    row: &GameServerRow,
    kind: CommandKind,
) -> Result<Response, ApiError> {
    let (activity_id, settled) = files::run(servers, authz, row, kind, RESULT_WAIT).await?;
    Ok(match settled {
        Settled::Done(_) => StatusCode::NO_CONTENT.into_response(),
        Settled::Pending => pending(activity_id),
    })
}

/// Delete a file, a link (never its target) or a directory. Needs `server.files.write`;
/// audited with the path.
#[utoipa::path(
    delete,
    path = "/api/v1/servers/{id}/files",
    operation_id = "servers_files_delete",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id"), DeleteQuery),
    responses(
        (status = 204, description = "Deleted"),
        (status = 202, description = "The host is still working", body = PendingView),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
        (status = 502, description = "The host failed", body = ApiErrorBody),
    ),
)]
async fn delete(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
    Query(query): Query<DeleteQuery>,
) -> Result<Response, ApiError> {
    let servers = state.servers()?;
    let row = servers.authorized(&authz, &id, WRITE).await?;
    let path = files::check_path(&query.path, false)?;
    let server_id = files::check_writable(servers, &row).await?;
    let kind = CommandKind::FileDelete {
        server_id,
        path: path.clone(),
        recursive: query.recursive,
    };
    files::audit(
        &state,
        &authz,
        &row,
        "server.file_delete",
        json!({ "path": path, "recursive": query.recursive }),
        ip.addr,
    );
    change(servers, &authz, &row, kind).await
}

/// A move or rename.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct RenameBody {
    /// Current relative path.
    from: String,
    /// New relative path; must not exist and its parent must be a directory.
    to: String,
}

/// Rename or move a file or directory within the server's directory. Needs
/// `server.files.write`; audited with both paths.
#[utoipa::path(
    post,
    path = "/api/v1/servers/{id}/files/rename",
    operation_id = "servers_files_rename",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    request_body = RenameBody,
    responses(
        (status = 204, description = "Renamed"),
        (status = 202, description = "The host is still working", body = PendingView),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
        (status = 422, description = "A directory into itself", body = ApiErrorBody),
        (status = 502, description = "The host failed", body = ApiErrorBody),
    ),
)]
async fn rename(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
    JsonBody(body): JsonBody<RenameBody>,
) -> Result<Response, ApiError> {
    let servers = state.servers()?;
    let row = servers.authorized(&authz, &id, WRITE).await?;
    let from = files::check_path(&body.from, false)?;
    let to = files::check_path(&body.to, false)?;
    let server_id = files::check_writable(servers, &row).await?;
    let kind = CommandKind::FileRename {
        server_id,
        from: from.clone(),
        to: to.clone(),
    };
    files::audit(
        &state,
        &authz,
        &row,
        "server.file_rename",
        json!({ "from": from, "to": to }),
        ip.addr,
    );
    change(servers, &authz, &row, kind).await
}

/// A new directory.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct MkdirBody {
    /// Relative path; missing parents are created.
    path: String,
}

/// Create a directory (and missing parents) owned by the game's account. Needs
/// `server.files.write`; audited with the path.
#[utoipa::path(
    post,
    path = "/api/v1/servers/{id}/files/mkdir",
    operation_id = "servers_files_mkdir",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    request_body = MkdirBody,
    responses(
        (status = 204, description = "Created or already there"),
        (status = 202, description = "The host is still working", body = PendingView),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
        (status = 502, description = "The host failed", body = ApiErrorBody),
    ),
)]
async fn mkdir(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
    JsonBody(body): JsonBody<MkdirBody>,
) -> Result<Response, ApiError> {
    let servers = state.servers()?;
    let row = servers.authorized(&authz, &id, WRITE).await?;
    let path = files::check_path(&body.path, false)?;
    let server_id = files::check_writable(servers, &row).await?;
    let kind = CommandKind::FileMkdir {
        server_id,
        path: path.clone(),
    };
    files::audit(
        &state,
        &authz,
        &row,
        "server.file_mkdir",
        json!({ "path": path }),
        ip.addr,
    );
    change(servers, &authz, &row, kind).await
}

/// The outcome of a permission repair.
#[derive(Debug, Serialize, ToSchema)]
struct RepairView {
    /// The activity that carried it.
    activity_id: String,
    /// Entries whose owner or permissions were corrected.
    fixed: u32,
    /// Entries that could not be corrected; the host logs them.
    failed: u32,
}

/// Give the server's files back to its game account with the expected permissions, after
/// files were copied in by hand. Links are never followed. Needs `server.files.write`;
/// audited.
#[utoipa::path(
    post,
    path = "/api/v1/servers/{id}/files/repair-permissions",
    operation_id = "servers_files_repair_permissions",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    responses(
        (status = 200, description = "Repaired", body = RepairView),
        (status = 202, description = "The host is still working", body = PendingView),
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
        (status = 502, description = "The host failed", body = ApiErrorBody),
    ),
)]
async fn repair_permissions(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let servers = state.servers()?;
    let row = servers.authorized(&authz, &id, WRITE).await?;
    let server_id = files::check_writable(servers, &row).await?;
    files::audit(
        &state,
        &authz,
        &row,
        "server.permissions_repair",
        json!({}),
        ip.addr,
    );
    let kind = CommandKind::RepairPermissions { server_id };
    let (activity_id, settled) = files::run(servers, &authz, &row, kind, RESULT_WAIT).await?;
    match settled {
        Settled::Pending => Ok(pending(activity_id)),
        Settled::Done(Some(ResultData::PermissionsRepaired { fixed, failed })) => {
            Ok(Json(RepairView {
                activity_id,
                fixed,
                failed,
            })
            .into_response())
        }
        Settled::Done(_) => Err(unexpected()),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn only_content_routes_bypass_the_request_limits() {
        let split = |p: &'static str| p.split('/').collect::<Vec<_>>();
        let s = "/api/v1/servers/abc/files/";
        for (method, leaf, expected) in [
            (Method::GET, "content", true),
            (Method::PUT, "content", true),
            (Method::GET, "download", true),
            (Method::POST, "upload", true),
            (Method::POST, "content", false),
            (Method::GET, "upload", false),
            (Method::POST, "rename", false),
            (Method::POST, "transfers", false),
        ] {
            let path = format!("{s}{leaf}");
            let parts: Vec<&str> = path.split('/').collect();
            assert_eq!(is_transfer(&method, &parts), expected, "{method} {leaf}");
        }
        assert!(!is_transfer(
            &Method::GET,
            &split("/api/v1/servers//files/content")
        ));
        assert!(!is_transfer(
            &Method::GET,
            &split("/api/v1/servers/abc/files")
        ));
    }

    #[test]
    fn binary_and_non_utf8_files_are_not_editable() {
        assert_eq!(editable(b"motd=hi\n".to_vec()).unwrap(), "motd=hi\n");
        let mut late_nul = vec![b'a'; BINARY_SNIFF_BYTES];
        late_nul.push(0);
        assert!(editable(late_nul).is_ok());
        let error = |bytes: Vec<u8>| match editable(bytes) {
            Err(ApiError::Coded { code, .. }) => code,
            _ => "",
        };
        assert_eq!(error(b"ab\0cd".to_vec()), "binary_file");
        assert_eq!(error(vec![0xff, 0xfe, b'a']), "not_utf8");
    }

    #[test]
    fn download_names_are_safe_in_the_header() {
        assert_eq!(disposition_name("server.properties"), "server.properties");
        assert_eq!(disposition_name("a\"b\r\nc;d"), "a_b__c_d");
        assert_eq!(disposition_name(".."), "file");
        assert_eq!(disposition_name("wörld.dat"), "w_rld.dat");
    }
}
