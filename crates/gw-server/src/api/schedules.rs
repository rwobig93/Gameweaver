//! Scheduled tasks of a server: `/api/v1/servers/{id}/schedules`, their run history and a
//! next-run preview.
//!
//! Reading needs `server.view`. Creating, changing, deleting and running a schedule needs the
//! verbs of its action on the server (`server.start` and `server.stop` for a restart,
//! `server.console.write` for a command, `server.backup`, `server.edit` for an update and
//! `server.files.write` for a cleanup); the parameters of a schedule are shown only to callers
//! who hold them. The account that last saved a schedule is the one whose permissions it needs
//! to run; it is disabled when that account loses them.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use gw_db::repo::server_schedules::{ServerScheduleRow, ServerScheduleRunRow};
use serde::{Deserialize, Serialize};
use utoipa::{OpenApi, ToSchema};

use super::auth::JsonBody;
use super::openapi::{BadRequest, Conflict, Forbidden, NotFound, Unauthorized};
use crate::app::AppState;
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::{Authz, Policy, Routes, Verb};
use crate::servers::schedules::{HISTORY_KEEP, MAX_PER_SERVER, ScheduleInput, ScheduleService};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(list, create, detail, replace, remove, run, runs, preview))]
pub(super) struct Doc;

const VIEW: &[Verb] = &[Verb::ServerView];

/// Routes of scheduled tasks.
pub fn routes() -> Routes {
    Routes::new()
        .get("/v1/servers/{id}/schedules", list, Policy::Scoped(VIEW))
        .post("/v1/servers/{id}/schedules", create, Policy::Scoped(VIEW))
        .post(
            "/v1/servers/{id}/schedule-preview",
            preview,
            Policy::Scoped(VIEW),
        )
        .get(
            "/v1/servers/{id}/schedules/{schedule_id}",
            detail,
            Policy::Scoped(VIEW),
        )
        .put(
            "/v1/servers/{id}/schedules/{schedule_id}",
            replace,
            Policy::Scoped(VIEW),
        )
        .delete(
            "/v1/servers/{id}/schedules/{schedule_id}",
            remove,
            Policy::Scoped(VIEW),
        )
        .post(
            "/v1/servers/{id}/schedules/{schedule_id}/run",
            run,
            Policy::Scoped(VIEW),
        )
        .get(
            "/v1/servers/{id}/schedules/{schedule_id}/runs",
            runs,
            Policy::Scoped(VIEW),
        )
}

fn service(state: &AppState) -> Result<&std::sync::Arc<ScheduleService>, ApiError> {
    state
        .servers()?
        .schedules
        .get()
        .ok_or_else(|| ApiError::internal(anyhow::anyhow!("schedules are not attached")))
}

/// A scheduled task.
#[derive(Debug, Serialize, ToSchema)]
pub struct ScheduleView {
    /// Id.
    id: String,
    /// The server it acts on.
    server_id: String,
    /// Name shown to users.
    name: String,
    /// `cron` or `daily_at`.
    kind: String,
    /// Five cron fields, or `HH:MM` for `daily_at`.
    schedule: String,
    /// IANA time zone the schedule is evaluated in.
    tz: String,
    /// `restart`, `command`, `rcon`, `backup`, `update` or `cleanup`.
    action: String,
    /// The action's parameters; null for callers who may not run the action.
    #[schema(required = true)]
    params: Option<serde_json::Value>,
    /// Seconds ahead of a run to send the warning; 0 for none.
    warn_before_secs: i64,
    /// Warning text; `{seconds}`, `{minutes}` and `{action}` are replaced. Null for callers
    /// who may not run the action.
    #[schema(required = true)]
    warn_command_template: Option<String>,
    /// `console` or `rcon`.
    warn_via: String,
    /// `skip` or `run_once`: what a run does that came due while the server was down.
    missed_policy: String,
    /// Whether the schedule runs.
    enabled: bool,
    /// Why the server disabled the schedule.
    #[schema(required = true)]
    disabled_reason: Option<String>,
    /// The account that created it.
    #[schema(required = true)]
    created_by: Option<String>,
    /// The account whose permissions it needs to run.
    #[schema(required = true)]
    run_as: Option<String>,
    /// The next run.
    #[schema(required = true)]
    next_run_at: Option<String>,
    /// The last run that started.
    #[schema(required = true)]
    last_run_at: Option<String>,
    /// Outcome of the last run: `running`, `succeeded`, `failed`, `skipped` or `missed`.
    #[schema(required = true)]
    last_outcome: Option<String>,
    /// Creation time.
    created_at: String,
    /// Last change.
    updated_at: String,
}

impl ScheduleView {
    fn of(row: ServerScheduleRow, show: bool) -> Self {
        Self {
            params: show
                .then(|| serde_json::from_str(&row.params_json).ok())
                .flatten(),
            warn_command_template: show.then(|| row.warn_command_template.clone()),
            id: row.id,
            server_id: row.server_id,
            name: row.name,
            kind: row.schedule_kind,
            schedule: row.schedule,
            tz: row.tz,
            action: row.action,
            warn_before_secs: row.warn_before_secs,
            warn_via: row.warn_via,
            missed_policy: row.missed_policy,
            enabled: row.enabled,
            disabled_reason: row.disabled_reason,
            created_by: row.created_by,
            run_as: row.run_as,
            next_run_at: row.next_run_at,
            last_run_at: row.last_run_at,
            last_outcome: row.last_outcome,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

/// One run of a schedule.
#[derive(Debug, Serialize, ToSchema)]
pub struct ScheduleRunView {
    /// Id.
    id: String,
    /// The schedule.
    schedule_id: String,
    /// The time the run was due.
    scheduled_for: String,
    /// When it started.
    started_at: String,
    /// When it ended; null while it runs.
    #[schema(required = true)]
    finished_at: Option<String>,
    /// `running`, `succeeded`, `failed`, `skipped` or `missed`.
    outcome: String,
    /// Short summary or failure reason.
    message: String,
    /// The activity the run queued, when it queued one.
    #[schema(required = true)]
    activity_id: Option<String>,
}

impl From<ServerScheduleRunRow> for ScheduleRunView {
    fn from(row: ServerScheduleRunRow) -> Self {
        Self {
            id: row.id,
            schedule_id: row.schedule_id,
            scheduled_for: row.scheduled_for,
            started_at: row.started_at,
            finished_at: row.finished_at,
            outcome: row.outcome,
            message: row.message,
            activity_id: row.command_id,
        }
    }
}

/// Schedules of a server.
#[derive(Debug, Serialize, ToSchema)]
struct ScheduleList {
    /// The schedules, oldest first.
    items: Vec<ScheduleView>,
    /// Most schedules a server may have.
    limit: usize,
    /// The zone used when a schedule names none.
    default_tz: String,
}

/// Runs of a schedule.
#[derive(Debug, Serialize, ToSchema)]
struct RunList {
    /// The newest runs first.
    items: Vec<ScheduleRunView>,
    /// Runs kept per schedule.
    keep: i64,
}

/// List the scheduled tasks of a server. Needs `server.view`.
#[utoipa::path(
    get,
    path = "/api/v1/servers/{id}/schedules",
    operation_id = "schedules_list",
    tag = "schedules",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    responses(
        (status = 200, description = "The schedules", body = ScheduleList),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn list(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Json<ScheduleList>, ApiError> {
    let server = state.servers()?.authorized(&authz, &id, VIEW).await?;
    let schedules = service(&state)?;
    let items = schedules
        .list(&server)
        .await?
        .into_iter()
        .map(|row| {
            let show = ScheduleService::may_see_params(&authz, &server, &row.action);
            ScheduleView::of(row, show)
        })
        .collect();
    Ok(Json(ScheduleList {
        items,
        limit: MAX_PER_SERVER,
        default_tz: schedules.default_tz().to_owned(),
    }))
}

/// A schedule to store.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct ScheduleBody {
    /// Name, 1 to 64 characters.
    name: String,
    /// `cron` or `daily_at`.
    kind: String,
    /// Five cron fields (`0 4 * * *`) or `HH:MM`. Restarts, backups, updates and cleanups
    /// need at least 15 minutes between runs, commands at least one.
    schedule: String,
    /// IANA time zone such as `Europe/Berlin`; the server's job time zone when absent.
    #[serde(default)]
    tz: Option<String>,
    /// `restart`, `command`, `rcon`, `backup`, `update` or `cleanup`.
    action: String,
    /// `command`: `{"line": "save-all"}`. `rcon`: `{"command": "list"}`. `update`:
    /// `{"validate": false}`. `cleanup`: `{"root": "<log directory key>", "globs": ["*.log"],
    /// "older_than_days": 14}`. Nothing for `restart` and `backup`. Do not put passwords here.
    #[serde(default)]
    params: serde_json::Value,
    /// Seconds ahead of a run to send the warning, 0 to 3600; default 0.
    #[serde(default)]
    warn_before_secs: i64,
    /// Warning text with `{seconds}`, `{minutes}` and `{action}`, one line; required when
    /// `warn_before_secs` is set.
    #[serde(default)]
    warn_command_template: String,
    /// `console` (default) or `rcon`.
    #[serde(default = "default_via")]
    warn_via: String,
    /// `skip` (default) or `run_once`: what to do with a run that came due while the server
    /// was down.
    #[serde(default = "default_missed")]
    missed_policy: String,
    /// Whether the schedule runs; default true.
    #[serde(default = "default_true")]
    enabled: bool,
}

fn default_via() -> String {
    "console".to_owned()
}

fn default_missed() -> String {
    "skip".to_owned()
}

const fn default_true() -> bool {
    true
}

impl From<ScheduleBody> for ScheduleInput {
    fn from(body: ScheduleBody) -> Self {
        Self {
            name: body.name,
            kind: body.kind,
            schedule: body.schedule,
            tz: body.tz,
            action: body.action,
            params: body.params,
            warn_before_secs: body.warn_before_secs,
            warn_command_template: body.warn_command_template,
            warn_via: body.warn_via,
            missed_policy: body.missed_policy,
            enabled: body.enabled,
        }
    }
}

/// Create a scheduled task. Needs the verbs of its action on the server; the caller is the
/// account the schedule runs as.
#[utoipa::path(
    post,
    path = "/api/v1/servers/{id}/schedules",
    operation_id = "schedules_create",
    tag = "schedules",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    request_body = ScheduleBody,
    responses(
        (status = 201, description = "The schedule", body = ScheduleView),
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
    JsonBody(body): JsonBody<ScheduleBody>,
) -> Result<Response, ApiError> {
    let server = state.servers()?.authorized(&authz, &id, VIEW).await?;
    let row = service(&state)?
        .create(&authz, &server, &body.into(), ip.addr)
        .await?;
    Ok((StatusCode::CREATED, Json(ScheduleView::of(row, true))).into_response())
}

/// Read a scheduled task. Needs `server.view`.
#[utoipa::path(
    get,
    path = "/api/v1/servers/{id}/schedules/{schedule_id}",
    operation_id = "schedules_get",
    tag = "schedules",
    security(("session_cookie" = [])),
    params(
        ("id" = String, Path, description = "Server id"),
        ("schedule_id" = String, Path, description = "Schedule id"),
    ),
    responses(
        (status = 200, description = "The schedule", body = ScheduleView),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn detail(
    State(state): State<AppState>,
    authz: Authz,
    Path((id, schedule_id)): Path<(String, String)>,
) -> Result<Json<ScheduleView>, ApiError> {
    let server = state.servers()?.authorized(&authz, &id, VIEW).await?;
    let row = service(&state)?.get(&server, &schedule_id).await?;
    let show = ScheduleService::may_see_params(&authz, &server, &row.action);
    Ok(Json(ScheduleView::of(row, show)))
}

/// Replace a scheduled task. Needs the verbs of its old and new action; the caller becomes
/// the account the schedule runs as, and a schedule the server disabled is enabled again by
/// `enabled: true`.
#[utoipa::path(
    put,
    path = "/api/v1/servers/{id}/schedules/{schedule_id}",
    operation_id = "schedules_replace",
    tag = "schedules",
    security(("session_cookie" = [])),
    params(
        ("id" = String, Path, description = "Server id"),
        ("schedule_id" = String, Path, description = "Schedule id"),
    ),
    request_body = ScheduleBody,
    responses(
        (status = 200, description = "The schedule", body = ScheduleView),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn replace(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path((id, schedule_id)): Path<(String, String)>,
    JsonBody(body): JsonBody<ScheduleBody>,
) -> Result<Json<ScheduleView>, ApiError> {
    let server = state.servers()?.authorized(&authz, &id, VIEW).await?;
    let row = service(&state)?
        .update(&authz, &server, &schedule_id, &body.into(), ip.addr)
        .await?;
    Ok(Json(ScheduleView::of(row, true)))
}

/// Delete a scheduled task and its history. Needs the verbs of its action.
#[utoipa::path(
    delete,
    path = "/api/v1/servers/{id}/schedules/{schedule_id}",
    operation_id = "schedules_delete",
    tag = "schedules",
    security(("session_cookie" = [])),
    params(
        ("id" = String, Path, description = "Server id"),
        ("schedule_id" = String, Path, description = "Schedule id"),
    ),
    responses(
        (status = 204, description = "Deleted"),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn remove(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path((id, schedule_id)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let server = state.servers()?.authorized(&authz, &id, VIEW).await?;
    service(&state)?
        .delete(&authz, &server, &schedule_id, ip.addr)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Run a scheduled task now. Needs the verbs of its action. Refused with 409 `schedule_busy`
/// while an earlier scheduled run of the server is active. The next regular run stays.
#[utoipa::path(
    post,
    path = "/api/v1/servers/{id}/schedules/{schedule_id}/run",
    operation_id = "schedules_run",
    tag = "schedules",
    security(("session_cookie" = [])),
    params(
        ("id" = String, Path, description = "Server id"),
        ("schedule_id" = String, Path, description = "Schedule id"),
    ),
    responses(
        (status = 202, description = "The run", body = ScheduleRunView),
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn run(
    State(state): State<AppState>,
    authz: Authz,
    Path((id, schedule_id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let servers = state.servers()?;
    let server = servers.authorized(&authz, &id, VIEW).await?;
    let run = service(&state)?
        .run_now(servers, &authz, &server, &schedule_id)
        .await?;
    Ok((StatusCode::ACCEPTED, Json(ScheduleRunView::from(run))).into_response())
}

/// The run history of a scheduled task, newest first. Needs `server.view`.
#[utoipa::path(
    get,
    path = "/api/v1/servers/{id}/schedules/{schedule_id}/runs",
    operation_id = "schedules_runs",
    tag = "schedules",
    security(("session_cookie" = [])),
    params(
        ("id" = String, Path, description = "Server id"),
        ("schedule_id" = String, Path, description = "Schedule id"),
    ),
    responses(
        (status = 200, description = "The runs", body = RunList),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn runs(
    State(state): State<AppState>,
    authz: Authz,
    Path((id, schedule_id)): Path<(String, String)>,
) -> Result<Json<RunList>, ApiError> {
    let server = state.servers()?.authorized(&authz, &id, VIEW).await?;
    let rows = service(&state)?
        .runs(&server, &schedule_id, HISTORY_KEEP)
        .await?;
    Ok(Json(RunList {
        items: rows.into_iter().map(ScheduleRunView::from).collect(),
        keep: HISTORY_KEEP,
    }))
}

/// A cadence to preview.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct PreviewBody {
    /// `cron` or `daily_at`.
    kind: String,
    /// Five cron fields or `HH:MM`.
    schedule: String,
    /// IANA time zone; the server's job time zone when absent.
    #[serde(default)]
    tz: Option<String>,
}

/// The next runs of a cadence.
#[derive(Debug, Serialize, ToSchema)]
struct Preview {
    /// The zone the times were computed in.
    tz: String,
    /// The next five runs, as UTC timestamps.
    next_runs: Vec<String>,
}

/// Show the next five runs of a cron or daily-time schedule without saving it. Needs
/// `server.view`.
#[utoipa::path(
    post,
    path = "/api/v1/servers/{id}/schedule-preview",
    operation_id = "schedules_preview",
    tag = "schedules",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    request_body = PreviewBody,
    responses(
        (status = 200, description = "The next runs", body = Preview),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn preview(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
    JsonBody(body): JsonBody<PreviewBody>,
) -> Result<Json<Preview>, ApiError> {
    state.servers()?.authorized(&authz, &id, VIEW).await?;
    let (tz, next_runs) =
        service(&state)?.preview(&body.kind, &body.schedule, body.tz.as_deref(), 5)?;
    Ok(Json(Preview { tz, next_runs }))
}
