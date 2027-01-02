//! Backups: `/api/v1/servers/{id}/backups`, `/api/v1/servers/{id}/backup-settings` and
//! `/api/v1/backups/{id}` (restore, download, delete).
//!
//! Every route needs `server.backup` on the server the backup was taken of. A backup whose
//! server was deleted is reachable only by its recorded owner and by Admins; everyone else
//! gets 404, as for backups of servers they cannot see. A restore also needs `server.backup`
//! on the target server. Restores, downloads and deletions are audited.

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE};
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use gw_db::repo::backups::{BackupRow, BackupScheduleRow};
use serde::{Deserialize, Serialize};
use utoipa::{OpenApi, ToSchema};

use super::auth::JsonBody;
use super::openapi::{BadRequest, Conflict, Forbidden, NotFound, Unauthorized};
use crate::app::AppState;
use crate::audit::AuditEvent;
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::manage::audit_actor;
use crate::rbac::{Authz, Policy, Routes, Verb};
use crate::servers::backups::{BackupKind, BackupService, ScheduleChange};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(
    list_server,
    create,
    get_settings,
    put_settings,
    list,
    detail,
    restore,
    download,
    delete
))]
pub(super) struct Doc;

const BACKUP: &[Verb] = &[Verb::ServerBackup];

/// Routes of backups.
pub fn routes() -> Routes {
    Routes::new()
        .get(
            "/v1/servers/{id}/backups",
            list_server,
            Policy::Scoped(BACKUP),
        )
        .post("/v1/servers/{id}/backups", create, Policy::Scoped(BACKUP))
        .get(
            "/v1/servers/{id}/backup-settings",
            get_settings,
            Policy::Scoped(BACKUP),
        )
        .put(
            "/v1/servers/{id}/backup-settings",
            put_settings,
            Policy::Scoped(BACKUP),
        )
        .get("/v1/backups", list, Policy::Scoped(BACKUP))
        .get("/v1/backups/{id}", detail, Policy::Scoped(BACKUP))
        .delete("/v1/backups/{id}", delete, Policy::Scoped(BACKUP))
        .post("/v1/backups/{id}/restore", restore, Policy::Scoped(BACKUP))
        .get(
            "/v1/backups/{id}/download",
            download,
            Policy::Scoped(BACKUP),
        )
}

/// An entry a backup left out.
#[derive(Debug, Serialize, ToSchema)]
struct SkippedView {
    /// Path relative to the server directory.
    path: String,
    /// `link`, `deduplicated`, `hard_linked`, `foreign_owner`, `not_regular`, `invalid_name`,
    /// `too_deep`, `missing` or `changed_while_read`.
    reason: String,
}

/// A save command that did not reach the running game before the backup.
#[derive(Debug, Serialize, ToSchema)]
struct UnsentView {
    /// Launch step it was for; empty when the host does not know the name.
    step: String,
    /// The command.
    command: String,
    /// Why, such as `not_running`, `rcon_failed`, `console_unavailable` or `rcon_unavailable`.
    reason: String,
}

/// A backup.
#[derive(Debug, Serialize, ToSchema)]
pub struct BackupView {
    /// Id.
    id: String,
    /// The server, while it exists; null once it was deleted.
    #[schema(required = true)]
    server_id: Option<String>,
    /// The server the backup was taken of.
    source_server_id: String,
    /// The server's name when the backup was taken.
    server_name: String,
    /// The server's owner when the backup was taken.
    #[schema(required = true)]
    owner_id: Option<String>,
    /// The host holding the archive.
    host_id: String,
    /// The server's game.
    game_id: String,
    /// `scheduled`, `manual` or `pre_update`.
    kind: String,
    /// `pending`, `ready`, `failed` or `deleting`.
    status: String,
    /// Archive size in bytes.
    size: i64,
    /// SHA-256 of the archive, lowercase hex; empty until ready.
    sha256: String,
    /// Paths the archive holds, relative to the server directory.
    include: Vec<String>,
    /// Regular files archived.
    files: i64,
    /// Entries left out (at most 1,024 are listed).
    skipped: Vec<SkippedView>,
    /// Every entry left out.
    skipped_total: i64,
    /// Save commands that did not reach the running game: the backup may lack its latest changes.
    unsent: Vec<UnsentView>,
    /// Note.
    note: String,
    /// Why it failed.
    #[schema(required = true)]
    error: Option<String>,
    /// Creation time.
    created_at: String,
}

impl BackupView {
    fn of(row: &BackupRow) -> Self {
        Self {
            id: row.id.clone(),
            server_id: row.server_id.clone(),
            source_server_id: row.source_server_id.clone(),
            server_name: row.server_name_snapshot.clone(),
            owner_id: row.owner_id.clone(),
            host_id: row.host_id.clone(),
            game_id: row.game_id.clone(),
            kind: row.kind.clone(),
            status: row.status.clone(),
            size: row.size,
            sha256: row.sha256.clone(),
            include: BackupService::include(row),
            files: row.files,
            skipped: BackupService::skipped(row)
                .into_iter()
                .map(|s| SkippedView {
                    path: s.path,
                    reason: s.reason,
                })
                .collect(),
            skipped_total: row.skipped_total,
            unsent: BackupService::unsent(row)
                .into_iter()
                .map(|u| UnsentView {
                    step: u.step,
                    command: u.command,
                    reason: u.reason,
                })
                .collect(),
            note: row.note.clone(),
            error: row.error.clone(),
            created_at: row.created_at.clone(),
        }
    }
}

/// A list of backups, newest first.
#[derive(Debug, Serialize, ToSchema)]
struct BackupList {
    /// The backups.
    items: Vec<BackupView>,
}

fn backups(state: &AppState) -> Result<&std::sync::Arc<BackupService>, ApiError> {
    state
        .servers()?
        .backups
        .get()
        .ok_or_else(|| ApiError::internal(anyhow::anyhow!("backups are not attached")))
}

/// List the backups of a server, newest first. Needs `server.backup`.
#[utoipa::path(
    get,
    path = "/api/v1/servers/{id}/backups",
    operation_id = "backups_list_server",
    tag = "backups",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    responses(
        (status = 200, description = "The backups", body = BackupList),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn list_server(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Json<BackupList>, ApiError> {
    let row = state.servers()?.authorized(&authz, &id, BACKUP).await?;
    let rows = backups(&state)?.for_server(&row).await?;
    Ok(Json(BackupList {
        items: rows.iter().map(BackupView::of).collect(),
    }))
}

/// A backup to take now.
#[derive(Debug, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct CreateBackup {
    /// Note shown with the backup, up to 512 characters.
    #[serde(default)]
    note: String,
}

/// Take a backup of a server now. The host archives the save, config and backup paths of the
/// game definition (or the paths its backup spec names), pausing the game's saves with its
/// quiesce commands while it runs. Manual backups are never deleted by retention. Needs
/// `server.backup`.
#[utoipa::path(
    post,
    path = "/api/v1/servers/{id}/backups",
    operation_id = "backups_create",
    tag = "backups",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    request_body = CreateBackup,
    responses(
        (status = 202, description = "The backup, pending until the host wrote it", body = BackupView),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn create(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
    JsonBody(body): JsonBody<CreateBackup>,
) -> Result<Response, ApiError> {
    let servers = state.servers()?;
    let row = servers.authorized(&authz, &id, BACKUP).await?;
    let backup = backups(&state)?
        .create(
            servers,
            Some(&authz),
            &row,
            BackupKind::Manual,
            &body.note,
            Some(ip.addr),
        )
        .await?;
    Ok((StatusCode::ACCEPTED, Json(BackupView::of(&backup))).into_response())
}

/// Backup settings of a server.
#[derive(Debug, Serialize, ToSchema)]
struct SettingsView {
    /// Five-field cron expression in the server's job time zone; null for no scheduled
    /// backups.
    #[schema(required = true)]
    cron: Option<String>,
    /// Scheduled backups kept; older ones are deleted. Manual and pre-update backups are kept.
    keep_last: i64,
    /// Take a backup before every update.
    pre_update: bool,
    /// Next scheduled backup.
    #[schema(required = true)]
    next_run_at: Option<String>,
    /// Last scheduled backup.
    #[schema(required = true)]
    last_run_at: Option<String>,
}

impl SettingsView {
    fn of(row: BackupScheduleRow) -> Self {
        Self {
            cron: row.cron,
            keep_last: row.keep_last,
            pre_update: row.pre_update,
            next_run_at: row.next_run_at,
            last_run_at: row.last_run_at,
        }
    }
}

/// Read a server's backup settings. Needs `server.backup`.
#[utoipa::path(
    get,
    path = "/api/v1/servers/{id}/backup-settings",
    operation_id = "backups_get_settings",
    tag = "backups",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    responses(
        (status = 200, description = "The settings", body = SettingsView),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn get_settings(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Json<SettingsView>, ApiError> {
    let row = state.servers()?.authorized(&authz, &id, BACKUP).await?;
    Ok(Json(SettingsView::of(
        backups(&state)?.schedule(&row.id).await?,
    )))
}

/// New backup settings.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct PutSettings {
    /// Five-field cron expression (`0 4 * * *`); null or empty turns scheduled backups off.
    #[serde(default)]
    cron: Option<String>,
    /// Scheduled backups to keep, 1 to 1000; default 7.
    #[serde(default = "default_keep")]
    keep_last: i64,
    /// Take a backup before every update.
    #[serde(default)]
    pre_update: bool,
}

const fn default_keep() -> i64 {
    crate::servers::backups::DEFAULT_KEEP_LAST
}

/// Replace a server's backup settings. Needs `server.backup`.
#[utoipa::path(
    put,
    path = "/api/v1/servers/{id}/backup-settings",
    operation_id = "backups_put_settings",
    tag = "backups",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    request_body = PutSettings,
    responses(
        (status = 200, description = "The stored settings", body = SettingsView),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn put_settings(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
    JsonBody(body): JsonBody<PutSettings>,
) -> Result<Json<SettingsView>, ApiError> {
    let row = state.servers()?.authorized(&authz, &id, BACKUP).await?;
    let stored = backups(&state)?
        .set_schedule(
            &authz,
            &row,
            ScheduleChange {
                cron: body.cron,
                keep_last: body.keep_last,
                pre_update: body.pre_update,
            },
            ip.addr,
        )
        .await?;
    Ok(Json(SettingsView::of(stored)))
}

/// List the newest backups the caller may access (up to 500), including backups of deleted
/// servers the caller owned. Admins see every backup.
#[utoipa::path(
    get,
    path = "/api/v1/backups",
    operation_id = "backups_list",
    tag = "backups",
    security(("session_cookie" = [])),
    responses(
        (status = 200, description = "The backups", body = BackupList),
        Unauthorized,
    ),
)]
async fn list(State(state): State<AppState>, authz: Authz) -> Result<Json<BackupList>, ApiError> {
    let rows = backups(&state)?.visible(&authz).await?;
    Ok(Json(BackupList {
        items: rows.iter().map(BackupView::of).collect(),
    }))
}

/// Read a backup.
#[utoipa::path(
    get,
    path = "/api/v1/backups/{id}",
    operation_id = "backups_get",
    tag = "backups",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Backup id")),
    responses(
        (status = 200, description = "The backup", body = BackupView),
        Unauthorized,
        NotFound,
    ),
)]
async fn detail(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Json<BackupView>, ApiError> {
    let row = backups(&state)?.access(&authz, &id).await?;
    Ok(Json(BackupView::of(&row)))
}

/// Where to restore a backup.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct RestoreBackup {
    /// The server restored into: the backup's own server or another server of the same game
    /// on the same host.
    target_server_id: String,
}

/// The queued restore.
#[derive(Debug, Serialize, ToSchema)]
struct RestoreAccepted {
    /// The activity that carries it out.
    activity_id: String,
}

/// Restore a backup into a server. The host checks the archive's SHA-256 and unpacks it
/// before anything changes, then stops the server, replaces the backed-up paths and starts the
/// server again when it should run. Needs `server.backup` on the backup's server and on the
/// target server.
#[utoipa::path(
    post,
    path = "/api/v1/backups/{id}/restore",
    operation_id = "backups_restore",
    tag = "backups",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Backup id")),
    request_body = RestoreBackup,
    responses(
        (status = 202, description = "The restore was queued", body = RestoreAccepted),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn restore(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
    JsonBody(body): JsonBody<RestoreBackup>,
) -> Result<Response, ApiError> {
    let service = backups(&state)?;
    let backup = service.access(&authz, &id).await?;
    let target = state.servers()?.find(&body.target_server_id).await?;
    let activity_id = service.restore(&authz, &backup, &target, ip.addr).await?;
    Ok((StatusCode::ACCEPTED, Json(RestoreAccepted { activity_id })).into_response())
}

/// The file name of a download: the server name reduced to safe characters and the time.
fn file_name(row: &BackupRow) -> String {
    let name: String = row
        .server_name_snapshot
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    let at: String = row
        .created_at
        .chars()
        .filter(char::is_ascii_digit)
        .take(14)
        .collect();
    format!("{name}-{at}.tar.zst")
}

/// Download a backup archive (tar compressed with zstd). It may hold secrets from the game's
/// configuration. Needs `server.backup`; audited.
#[utoipa::path(
    get,
    path = "/api/v1/backups/{id}/download",
    operation_id = "backups_download",
    tag = "backups",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Backup id")),
    responses(
        (status = 200, description = "The archive", content_type = "application/octet-stream", body = Vec<u8>),
        Unauthorized,
        NotFound,
        Conflict,
    ),
)]
async fn download(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let service = backups(&state)?;
    let row = service.access(&authz, &id).await?;
    let body = service.download(&authz, &row)?;
    state.auth.audit(
        AuditEvent::new("backup.download", audit_actor(&authz))
            .target("backup", &row.id)
            .ip(ip.addr)
            .summary(format!(
                "download of a backup of {}",
                crate::audit::summary::label(&row.server_name_snapshot)
            )),
    );
    let disposition =
        HeaderValue::from_str(&format!("attachment; filename=\"{}\"", file_name(&row)))
            .map_err(ApiError::internal)?;
    let mut response = Response::new(Body::from_stream(body));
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
    if let Ok(len) = HeaderValue::from_str(&row.size.to_string()) {
        headers.insert(CONTENT_LENGTH, len);
    }
    Ok(response)
}

/// Delete a backup: the host removes the archive, then the backup is gone. Needs
/// `server.backup`; audited.
#[utoipa::path(
    delete,
    path = "/api/v1/backups/{id}",
    operation_id = "backups_delete",
    tag = "backups",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Backup id")),
    responses(
        (status = 202, description = "The deletion was queued"),
        Unauthorized,
        NotFound,
        Conflict,
    ),
)]
async fn delete(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let service = backups(&state)?;
    let row = service.access(&authz, &id).await?;
    service.delete(Some(&authz), &row, Some(ip.addr)).await?;
    Ok(StatusCode::ACCEPTED)
}
