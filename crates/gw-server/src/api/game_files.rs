//! Files and version checks of manual games under `/api/v1/games/{id}/...`.
//!
//! Listing files needs `game.view`; everything else needs `game.manage`. Only manual games
//! have files and checks. An upload is streamed to a temporary file while its SHA-256 is
//! computed, limited by `files.max_upload_bytes`, and renamed into place. The upload's file
//! name is metadata; the stored path is built from generated ids only.

use std::time::Duration;

use axum::Json;
use axum::extract::{FromRequest, Multipart, Path, Request, State};
use axum::http::{StatusCode, header};
use gw_db::repo::game_files::{GameFileRepo, GameFileRow, SqlGameFileRepo, VersionCheckRow};
use gw_db::repo::games::{GameRepo, GameRow, GameVersionRow, MANAGED_CATALOG, SqlGameRepo};
use gw_db::{Db, DbError};
use serde::{Deserialize, Serialize};
use utoipa::{OpenApi, ToSchema};

use super::auth::JsonBody;
use super::openapi::{BadRequest, Conflict, Forbidden, NotFound, Unauthorized};
use crate::app::AppState;
use crate::audit::AuditEvent;
use crate::auth::{now, timestamp};
use crate::catalog::follow::same_check;
use crate::catalog::games::GameUsages;
use crate::catalog::manual::MAX_UPLOAD_SETTING;
use crate::catalog::manual::files::{
    DEFAULT_MAX_UPLOAD_BYTES, FileFormat, FileStore, StoreError, clean_filename, clean_notes,
    clean_version,
};
use crate::catalog::manual::version_check::{CheckReport, CheckSetup, Fetcher};
use crate::catalog::profiles::entry_decides;
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::catalog::Verb;
use crate::rbac::manage::audit_actor;
use crate::rbac::{Authorized, Policy, Routes, verb};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(
    list_files,
    upload_file,
    patch_file,
    delete_file,
    get_check,
    put_check,
    test_check
))]
pub(super) struct Doc;

/// Most files one game keeps.
const MAX_FILES_PER_GAME: usize = 100;
/// Longest text field of an upload.
const MAX_TEXT_FIELD: usize = 4096;
/// Most fields of an upload.
const MAX_FIELDS: usize = 16;
/// How long an upload may stall between two chunks.
const CHUNK_TIMEOUT: Duration = Duration::from_secs(60);
/// Bytes of request overhead (field headers, boundaries) allowed on top of the file cap.
const MULTIPART_OVERHEAD: u64 = 64 * 1024;

/// Routes of the manual game files and version checks.
pub fn routes() -> Routes {
    Routes::new()
        .get(
            "/v1/games/{id}/files",
            list_files,
            Policy::Global(Verb::GameView),
        )
        .post(
            "/v1/games/{id}/files",
            axum::handler::Handler::layer(upload_file, axum::extract::DefaultBodyLimit::disable()),
            Policy::Global(Verb::GameManage),
        )
        .patch(
            "/v1/games/{id}/files/{file_id}",
            patch_file,
            Policy::Global(Verb::GameManage),
        )
        .delete(
            "/v1/games/{id}/files/{file_id}",
            delete_file,
            Policy::Global(Verb::GameManage),
        )
        .get(
            "/v1/games/{id}/version-check",
            get_check,
            Policy::Global(Verb::GameManage),
        )
        .put(
            "/v1/games/{id}/version-check",
            put_check,
            Policy::Global(Verb::GameManage),
        )
        .post(
            "/v1/games/{id}/version-check/test",
            test_check,
            Policy::Global(Verb::GameManage),
        )
}

fn invalid(reason: impl Into<String>) -> ApiError {
    ApiError::Validation(reason.into())
}

async fn find_game(repo: &SqlGameRepo, id: &str) -> Result<GameRow, ApiError> {
    match repo.get(id).await {
        Ok(row) => Ok(row),
        Err(DbError::NotFound) => Err(ApiError::not_found("no such game")),
        Err(e) => Err(ApiError::internal(e)),
    }
}

async fn find_manual(state: &AppState, id: &str) -> Result<GameRow, ApiError> {
    let game = find_game(&SqlGameRepo::new(state.db()?.clone()), id).await?;
    if game.source_kind != "manual" {
        return Err(invalid("only manual games have files and version checks"));
    }
    Ok(game)
}

async fn find_file(
    repo: &SqlGameFileRepo,
    game_id: &str,
    id: &str,
) -> Result<GameFileRow, ApiError> {
    match repo.get(game_id, id).await {
        Ok(row) => Ok(row),
        Err(DbError::NotFound) => Err(ApiError::not_found("no such file")),
        Err(e) => Err(ApiError::internal(e)),
    }
}

fn max_upload(state: &AppState) -> u64 {
    state
        .settings
        .as_deref()
        .and_then(|s| s.get::<i64>(MAX_UPLOAD_SETTING).ok())
        .and_then(|v| u64::try_from(v).ok())
        .unwrap_or(DEFAULT_MAX_UPLOAD_BYTES.unsigned_abs())
}

/// A file of a manual game.
#[derive(Debug, Serialize, ToSchema)]
pub struct FileView {
    /// File id.
    id: String,
    /// The game.
    game_id: String,
    /// Version the file carries.
    version: String,
    /// The hosts it is for: `windows` or `linux`; empty for all.
    os: String,
    /// Name the upload had; never used as a path.
    filename: String,
    /// `binary`, `zip`, `tar_gz` or `tar_xz`.
    format: String,
    /// Size in bytes.
    size: i64,
    /// SHA-256 of the content, lowercase hex.
    sha256: String,
    /// The account that uploaded it; null when the server fetched it.
    #[schema(required = true)]
    uploaded_by: Option<String>,
    /// Upload time.
    created_at: String,
    /// Servers install this file, on the hosts it is for.
    is_current: bool,
    /// Free text.
    notes: String,
}

impl From<GameFileRow> for FileView {
    fn from(row: GameFileRow) -> Self {
        Self {
            id: row.id,
            game_id: row.game_id,
            version: row.version,
            os: row.os,
            filename: row.filename,
            format: row.format,
            size: row.size,
            sha256: row.sha256,
            uploaded_by: row.uploaded_by,
            created_at: row.created_at,
            is_current: row.is_current,
            notes: row.notes,
        }
    }
}

/// Files of a manual game, newest first.
#[utoipa::path(
    get,
    path = "/api/v1/games/{id}/files",
    operation_id = "game_files_list",
    tag = "games",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Game id")),
    responses(
        (status = 200, description = "The files", body = Vec<FileView>),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn list_files(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Vec<FileView>>, ApiError> {
    let game = find_game(&SqlGameRepo::new(state.db()?.clone()), &id).await?;
    let rows = SqlGameFileRepo::new(state.db()?.clone())
        .list(&game.id)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(rows.into_iter().map(FileView::from).collect()))
}

/// Body of an upload, for the API document.
#[derive(ToSchema)]
#[allow(dead_code)]
struct UploadBody {
    /// Version of the file; send before `file`.
    version: String,
    /// Notes; send before `file`.
    notes: Option<String>,
    /// `binary`, `zip`, `tar_gz` or `tar_xz`; chosen from the file name when absent. Send before `file`.
    format: Option<String>,
    /// `windows` or `linux` for a file that is only for such hosts; empty or absent for all.
    /// Send before `file`.
    os: Option<String>,
    /// `true` to make the file current. Send before `file`.
    make_current: Option<bool>,
    /// The file content, last.
    #[schema(value_type = String, format = Binary)]
    file: Vec<u8>,
}

#[derive(Default)]
struct UploadMeta {
    version: Option<String>,
    notes: String,
    os: String,
    format: Option<FileFormat>,
    make_current: bool,
}

async fn text_field(field: &mut axum::extract::multipart::Field<'_>) -> Result<String, ApiError> {
    let mut bytes = Vec::new();
    while let Some(chunk) = field
        .chunk()
        .await
        .map_err(|_| invalid("invalid multipart body"))?
    {
        if bytes.len() + chunk.len() > MAX_TEXT_FIELD {
            return Err(invalid("a text field is too long"));
        }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes).map_err(|_| invalid("a text field is not UTF-8"))
}

fn store_error(error: StoreError, cap: u64) -> ApiError {
    match error {
        StoreError::TooLarge(_) => ApiError::Coded {
            status: StatusCode::PAYLOAD_TOO_LARGE,
            code: "file_too_large",
            message: format!("the file is larger than {cap} bytes (files.max_upload_bytes)"),
        },
        other => ApiError::internal(other),
    }
}

/// Record `version` as the game's current version unless it is already the latest.
async fn record_version(
    games: &SqlGameRepo,
    tx: &mut gw_db::Tx,
    game: &GameRow,
    version: &str,
    at: &str,
) -> Result<(), DbError> {
    if game.latest_version == version {
        return Ok(());
    }
    games
        .record_version_in(
            tx,
            &GameVersionRow {
                id: gw_db::new_id(),
                game_id: game.id.clone(),
                version: version.to_owned(),
                build_id: String::new(),
                detected_at: at.to_owned(),
                source: "manual_upload".into(),
                notes: String::new(),
                is_current: true,
            },
        )
        .await
}

/// Upload a file of a manual game as `multipart/form-data`.
///
/// Fields: `version` (required), `notes`, `format`, `os`, `make_current`, then `file`. The
/// text fields must come before `file`. Needs `game.manage`.
#[utoipa::path(
    post,
    path = "/api/v1/games/{id}/files",
    operation_id = "game_files_upload",
    tag = "games",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Game id")),
    request_body(content = UploadBody, content_type = "multipart/form-data"),
    responses(
        (status = 201, description = "The stored file", body = FileView),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
        (status = 413, description = "The file exceeds files.max_upload_bytes"),
    ),
)]
async fn upload_file(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::GameManage>,
    Path(id): Path<String>,
    request: Request,
) -> Result<(StatusCode, Json<FileView>), ApiError> {
    let game = find_manual(&state, &id).await?;
    let db = state.db()?.clone();
    let files = SqlGameFileRepo::new(db.clone());
    if files
        .list(&game.id)
        .await
        .map_err(ApiError::internal)?
        .len()
        >= MAX_FILES_PER_GAME
    {
        return Err(ApiError::Conflict(format!(
            "a game keeps at most {MAX_FILES_PER_GAME} files; delete old ones first"
        )));
    }
    let cap = max_upload(&state);
    let declared = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|len| len > cap.saturating_add(MULTIPART_OVERHEAD)) {
        return Err(store_error(StoreError::TooLarge(cap), cap));
    }
    let mut multipart = Multipart::from_request(request, &state)
        .await
        .map_err(|_| invalid("the body must be multipart/form-data"))?;
    let store = FileStore::new(&state.config.paths.data_dir);
    let file_id = gw_db::new_id();
    let mut meta = UploadMeta::default();
    let mut stored = None;
    let mut fields = 0;
    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|_| invalid("invalid multipart body"))?
    {
        fields += 1;
        if fields > MAX_FIELDS {
            return Err(invalid("too many fields"));
        }
        match field.name().unwrap_or_default() {
            "version" => {
                let text = text_field(&mut field).await?;
                meta.version = Some(clean_version(&text).map_err(invalid)?);
            }
            "notes" => meta.notes = clean_notes(&text_field(&mut field).await?).map_err(invalid)?,
            "format" => {
                let text = text_field(&mut field).await?;
                meta.format = Some(
                    FileFormat::parse(text.trim())
                        .ok_or_else(|| invalid("format: must be binary, zip, tar_gz or tar_xz"))?,
                );
            }
            "os" => {
                meta.os = match text_field(&mut field).await?.trim() {
                    os @ ("" | "windows" | "linux") => os.to_owned(),
                    _ => return Err(invalid("os: must be windows, linux or empty")),
                };
            }
            "make_current" => {
                meta.make_current = match text_field(&mut field).await?.trim() {
                    "true" => true,
                    "false" => false,
                    _ => return Err(invalid("make_current: must be true or false")),
                };
            }
            "file" => {
                if stored.is_some() {
                    return Err(invalid("send one file"));
                }
                if meta.version.is_none() {
                    return Err(invalid("version: send it before the file"));
                }
                let filename = clean_filename(field.file_name().unwrap_or_default());
                let mut incoming = store.begin(cap).await.map_err(ApiError::internal)?;
                loop {
                    let chunk = tokio::time::timeout(CHUNK_TIMEOUT, field.chunk())
                        .await
                        .map_err(|_| invalid("the upload stalled"))?
                        .map_err(|_| invalid("the upload was interrupted"))?;
                    let Some(chunk) = chunk else { break };
                    incoming
                        .write(&chunk)
                        .await
                        .map_err(|e| store_error(e, cap))?;
                }
                let done = incoming
                    .finish(&game.id, &file_id)
                    .await
                    .map_err(|e| store_error(e, cap))?;
                stored = Some((filename, done));
            }
            _ => return Err(invalid("unknown field")),
        }
    }
    let (Some((filename, done)), Some(version)) = (stored, meta.version) else {
        return Err(invalid("send the version and the file"));
    };
    let at = timestamp(now());
    let row = GameFileRow {
        id: file_id.clone(),
        game_id: game.id.clone(),
        version,
        os: meta.os,
        format: meta
            .format
            .unwrap_or_else(|| FileFormat::from_filename(&filename))
            .as_str()
            .to_owned(),
        filename,
        size: i64::try_from(done.size).unwrap_or(i64::MAX),
        sha256: done.sha256,
        storage_path: done.storage_path,
        uploaded_by: authz.account_id().map(str::to_owned),
        created_at: at.clone(),
        is_current: false,
        notes: meta.notes,
    };
    let (write, insert, games, current, owner) = (
        files,
        row.clone(),
        SqlGameRepo::new(db.clone()),
        meta.make_current,
        game.clone(),
    );
    let result = db
        .tx(move |tx| {
            Box::pin(async move {
                write.create_in(tx, &insert).await?;
                if current {
                    write
                        .set_current_in(tx, &insert.game_id, &insert.id)
                        .await?;
                    record_version(&games, tx, &owner, &insert.version, &at).await?;
                }
                Ok(())
            })
        })
        .await;
    if let Err(error) = result {
        let _ = store.remove(&game.id, &file_id).await;
        return Err(match error {
            DbError::NotFound => ApiError::not_found("no such game"),
            other => ApiError::internal(other),
        });
    }
    state.auth.audit(
        AuditEvent::new("game.file.upload", audit_actor(&authz))
            .target("game", &game.id)
            .ip(ip.addr)
            .summary(format!(
                "uploaded {} version {} ({} bytes)",
                crate::audit::summary::label(&row.filename),
                crate::audit::summary::label(&row.version),
                row.size
            )),
    );
    let mut view = FileView::from(row);
    view.is_current = meta.make_current;
    Ok((StatusCode::CREATED, Json(view)))
}

/// Fields to change; at least one.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct PatchFile {
    /// New version.
    #[serde(default)]
    version: Option<String>,
    /// New notes.
    #[serde(default)]
    notes: Option<String>,
    /// `true` makes this the file servers install; another file can only be replaced, never
    /// unset. A file for one operating system replaces only the current file for that system,
    /// a file for all replaces every current one.
    #[serde(default)]
    current: Option<bool>,
}

/// Change a file's version or notes, or make it the current file. Needs `game.manage`.
#[utoipa::path(
    patch,
    path = "/api/v1/games/{id}/files/{file_id}",
    operation_id = "game_files_patch",
    tag = "games",
    security(("session_cookie" = [])),
    params(
        ("id" = String, Path, description = "Game id"),
        ("file_id" = String, Path, description = "File id"),
    ),
    request_body = PatchFile,
    responses(
        (status = 200, description = "The file after the change", body = FileView),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn patch_file(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::GameManage>,
    Path((id, file_id)): Path<(String, String)>,
    JsonBody(body): JsonBody<PatchFile>,
) -> Result<Json<FileView>, ApiError> {
    let game = find_game(&SqlGameRepo::new(state.db()?.clone()), &id).await?;
    let db = state.db()?.clone();
    let files = SqlGameFileRepo::new(db.clone());
    let row = find_file(&files, &game.id, &file_id).await?;
    if body.version.is_none() && body.notes.is_none() && body.current.is_none() {
        return Err(invalid("send at least one field to change"));
    }
    if body.current == Some(false) {
        return Err(invalid("current: make another file current instead"));
    }
    let version = match &body.version {
        Some(text) => clean_version(text).map_err(invalid)?,
        None => row.version.clone(),
    };
    let notes = match &body.notes {
        Some(text) => clean_notes(text).map_err(invalid)?,
        None => row.notes.clone(),
    };
    let (write, games, owner, at) = (
        files.clone(),
        SqlGameRepo::new(db.clone()),
        game.clone(),
        timestamp(now()),
    );
    let (game_id, file, make_current) =
        (game.id.clone(), row.id.clone(), body.current == Some(true));
    let wanted = version.clone();
    db.tx(move |tx| {
        Box::pin(async move {
            write
                .update_in(tx, &game_id, &file, &wanted, &notes)
                .await?;
            if make_current {
                write.set_current_in(tx, &game_id, &file).await?;
                record_version(&games, tx, &owner, &wanted, &at).await?;
            }
            Ok(())
        })
    })
    .await
    .map_err(|e| match e {
        DbError::NotFound => ApiError::not_found("no such file"),
        DbError::Conflict => {
            ApiError::Conflict("another file was made current at the same time".into())
        }
        other => ApiError::internal(other),
    })?;
    state.auth.audit(
        AuditEvent::new("game.file.update", audit_actor(&authz))
            .target("game", &game.id)
            .ip(ip.addr)
            .summary(format!(
                "changed file {}{}",
                crate::audit::summary::label(&row.filename),
                if body.current == Some(true) {
                    " and made it current"
                } else {
                    ""
                }
            )),
    );
    Ok(Json(find_file(&files, &game.id, &file_id).await?.into()))
}

/// Delete a file. Refused with 409 when it is the current file and servers use the game.
/// Needs `game.manage`.
#[utoipa::path(
    delete,
    path = "/api/v1/games/{id}/files/{file_id}",
    operation_id = "game_files_delete",
    tag = "games",
    security(("session_cookie" = [])),
    params(
        ("id" = String, Path, description = "Game id"),
        ("file_id" = String, Path, description = "File id"),
    ),
    responses(
        (status = 204, description = "The file is removed"),
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn delete_file(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::GameManage>,
    Path((id, file_id)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let game = find_game(&SqlGameRepo::new(state.db()?.clone()), &id).await?;
    let db = state.db()?.clone();
    let files = SqlGameFileRepo::new(db.clone());
    let row = find_file(&files, &game.id, &file_id).await?;
    if row.is_current
        && GameUsages::with_servers()
            .await
            .map_err(ApiError::internal)?
            .contains(&game.id)
    {
        return Err(ApiError::Coded {
            status: StatusCode::CONFLICT,
            code: "file_in_use",
            message: "servers use this game; make another file current first".into(),
        });
    }
    let (write, game_id, file) = (files, game.id.clone(), row.id.clone());
    db.tx(move |tx| Box::pin(async move { write.delete_in(tx, &game_id, &file).await }))
        .await
        .map_err(|e| match e {
            DbError::NotFound => ApiError::not_found("no such file"),
            other => ApiError::internal(other),
        })?;
    if let Err(error) = FileStore::new(&state.config.paths.data_dir)
        .remove(&game.id, &row.id)
        .await
    {
        tracing::warn!(%error, file = %row.id, "cannot delete a stored game file");
    }
    state.auth.audit(
        AuditEvent::new("game.file.delete", audit_actor(&authz))
            .target("game", &game.id)
            .ip(ip.addr)
            .summary(format!(
                "deleted file {} version {}",
                crate::audit::summary::label(&row.filename),
                crate::audit::summary::label(&row.version)
            )),
    );
    Ok(StatusCode::NO_CONTENT)
}

/// The version check of a game and how its last run went.
#[derive(Debug, Serialize, ToSchema)]
pub struct CheckView {
    /// The hourly job runs the check while the game has a server.
    enabled: bool,
    /// The game has a server; without one nothing is checked or downloaded.
    has_server: bool,
    /// New versions are downloaded.
    auto_fetch: bool,
    /// Hosts every request must stay within.
    allowed_download_hosts: Vec<String>,
    /// What to fetch and select.
    config: crate::catalog::manual::version_check::VersionCheckConfig,
    /// When the last check ran.
    #[schema(required = true)]
    last_checked_at: Option<String>,
    /// Why the last check failed; empty when it did not.
    last_error: String,
    /// Last change of the setup.
    updated_at: String,
}

async fn check_view(db: &Db, row: &VersionCheckRow) -> Result<CheckView, ApiError> {
    let setup = CheckSetup::from_row(row).map_err(|e| ApiError::internal(anyhow::anyhow!(e)))?;
    let has_server = SqlGameFileRepo::new(db.clone())
        .has_server(&row.game_id)
        .await
        .map_err(ApiError::internal)?;
    Ok(CheckView {
        enabled: setup.enabled,
        has_server,
        auto_fetch: setup.auto_fetch,
        allowed_download_hosts: setup.allowed_download_hosts,
        config: setup.config,
        last_checked_at: row.last_checked_at.clone(),
        last_error: row.last_error.clone(),
        updated_at: row.updated_at.clone(),
    })
}

/// The version check setup of a manual game. Needs `game.manage`.
#[utoipa::path(
    get,
    path = "/api/v1/games/{id}/version-check",
    operation_id = "game_version_check_get",
    tag = "games",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Game id")),
    responses(
        (status = 200, description = "The setup", body = CheckView),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn get_check(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<CheckView>, ApiError> {
    let game = find_manual(&state, &id).await?;
    let db = state.db()?;
    let row = SqlGameFileRepo::new(db.clone())
        .check(&game.id)
        .await
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("this game has no version check"))?;
    Ok(Json(check_view(db, &row).await?))
}

/// Set up or replace the version check of a manual game. The URL, selectors and hosts are
/// validated; nothing is fetched. For a game that follows the catalog only `enabled` and
/// `auto_fetch` can change; anything else is refused with 409 `game_linked`. Needs
/// `game.manage`.
#[utoipa::path(
    put,
    path = "/api/v1/games/{id}/version-check",
    operation_id = "game_version_check_put",
    tag = "games",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Game id")),
    request_body = CheckSetup,
    responses(
        (status = 200, description = "The setup", body = CheckView),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn put_check(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::GameManage>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody<CheckSetup>,
) -> Result<Json<CheckView>, ApiError> {
    let game = find_manual(&state, &id).await?;
    let setup = body.validated().map_err(invalid)?;
    let db = state.db()?.clone();
    let linked = SqlGameRepo::new(db.clone())
        .manager(&game.id)
        .await
        .map_err(ApiError::internal)?;
    if linked.managed_by == MANAGED_CATALOG {
        let own = SqlGameFileRepo::new(db.clone())
            .check(&game.id)
            .await
            .map_err(ApiError::internal)?;
        let same = own
            .as_ref()
            .is_some_and(|row| same_check(row, &setup.allowed_download_hosts, &setup.config));
        if !same {
            return Err(entry_decides("what its version check fetches"));
        }
    }
    let row = setup.to_row(&game.id, authz.account_id(), &timestamp(now()));
    let (write, put) = (SqlGameFileRepo::new(db.clone()), row.clone());
    db.tx(move |tx| Box::pin(async move { write.put_check_in(tx, &put).await }))
        .await
        .map_err(ApiError::internal)?;
    state.auth.audit(
        AuditEvent::new("game.version_check.update", audit_actor(&authz))
            .target("game", &game.id)
            .ip(ip.addr)
            .summary(format!(
                "{} the version check of {}",
                if setup.enabled { "enabled" } else { "saved" },
                crate::audit::summary::label(&game.name)
            )),
    );
    let stored = SqlGameFileRepo::new(db.clone())
        .check(&game.id)
        .await
        .map_err(ApiError::internal)?
        .unwrap_or(row);
    Ok(Json(check_view(&db, &stored).await?))
}

/// Run a version check without saving anything and report what each selector found and
/// which errors occurred. Needs `game.manage`.
#[utoipa::path(
    post,
    path = "/api/v1/games/{id}/version-check/test",
    operation_id = "game_version_check_test",
    tag = "games",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Game id")),
    request_body = CheckSetup,
    responses(
        (status = 200, description = "What the selectors found", body = CheckReport),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn test_check(
    State(state): State<AppState>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody<CheckSetup>,
) -> Result<Json<CheckReport>, ApiError> {
    find_manual(&state, &id).await?;
    let setup = body.validated().map_err(invalid)?;
    let fetcher = Fetcher::new();
    fetcher.sync(state.settings.as_deref());
    Ok(Json(fetcher.evaluate(&setup).await))
}
