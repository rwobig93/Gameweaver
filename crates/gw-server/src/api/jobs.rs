//! Background job administration under `/api/v1/jobs`, for holders of `jobs.manage`.
//!
//! Holders of `game.manage` read the runs of the jobs that keep the game catalog, because they
//! can start them from there. Any other job answers them with 403, a run of one with 404.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use gw_db::repo::job_runs::{JobRunQuery, outcome};
use serde::{Deserialize, Deserializer, Serialize};
use utoipa::{IntoParams, OpenApi, ToSchema};

use super::auth::JsonBody;
use super::list::{ListDoc, ListPage, ListQuery, ListSpec, SortDir};
use super::openapi::{ApiErrorBody, BadRequest, Conflict, Forbidden, NotFound, Unauthorized};
use crate::app::AppState;
use crate::audit::AuditEvent;
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::jobs::{JobError, JobPatch, JobScheduler, JobView, RunLog, RunView, ScheduleChange};
use crate::rbac::catalog::Verb;
use crate::rbac::manage::audit_actor;
use crate::rbac::{Authorized, Authz, Policy, Routes, verb};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(list, run, update, runs, get_run, run_log, cancel))]
pub(super) struct Doc;

const RUN_READERS: &[Verb] = &[Verb::JobsManage, Verb::GameManage];
const OUTCOMES: &[&str] = &[
    outcome::RUNNING,
    outcome::SUCCESS,
    outcome::FAILED,
    outcome::TIMEOUT,
    outcome::CANCELED,
    outcome::INTERRUPTED,
];
/// Lines in one answer when the request names no number, and the most it can ask for. A whole
/// log fits.
const LOG_LIMIT: u32 = 1000;

/// Routes for listing, running and configuring jobs.
pub fn routes() -> Routes {
    Routes::new()
        .get("/v1/jobs", list, Policy::Global(Verb::JobsManage))
        .post("/v1/jobs/{name}/run", run, Policy::Global(Verb::JobsManage))
        .patch("/v1/jobs/{name}", update, Policy::Global(Verb::JobsManage))
        .get("/v1/jobs/{name}/runs", runs, Policy::AnyGlobal(RUN_READERS))
        .get(
            "/v1/jobs/runs/{id}",
            get_run,
            Policy::AnyGlobal(RUN_READERS),
        )
        .get(
            "/v1/jobs/runs/{id}/log",
            run_log,
            Policy::AnyGlobal(RUN_READERS),
        )
        .post(
            "/v1/jobs/runs/{id}/cancel",
            cancel,
            Policy::Global(Verb::JobsManage),
        )
}

impl From<JobError> for ApiError {
    fn from(error: JobError) -> Self {
        match error {
            JobError::NotFound => Self::not_found("no such job"),
            JobError::AlreadyRunning => Self::Coded {
                status: StatusCode::CONFLICT,
                code: "job_running",
                message: "the job is already running".into(),
            },
            JobError::NotRunning => Self::Coded {
                status: StatusCode::CONFLICT,
                code: "job_not_running",
                message: error.to_string(),
            },
            JobError::Elsewhere => Self::Coded {
                status: StatusCode::CONFLICT,
                code: "job_elsewhere",
                message: error.to_string(),
            },
            JobError::Invalid(message) => Self::Validation(message),
            JobError::Registry(_) | JobError::Store(_) => Self::internal(error),
        }
    }
}

/// Every job with its schedule and last run.
#[utoipa::path(
    get,
    path = "/api/v1/jobs",
    operation_id = "jobs_list",
    tag = "jobs",
    security(("session_cookie" = [])),
    responses((status = 200, description = "The jobs", body = Vec<JobView>), Unauthorized, Forbidden),
)]
async fn list(State(state): State<AppState>) -> Result<Json<Vec<JobView>>, ApiError> {
    Ok(Json(state.jobs()?.list().await?))
}

/// A started run.
#[derive(Debug, Serialize, ToSchema)]
struct Started {
    /// Id of the run that was started.
    run_id: String,
}

/// Start a job now.
#[utoipa::path(
    post,
    path = "/api/v1/jobs/{name}/run",
    operation_id = "jobs_run",
    tag = "jobs",
    security(("session_cookie" = [])),
    params(("name" = String, Path, description = "Job name")),
    responses(
        (status = 202, description = "The run started", body = Started),
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn run(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::JobsManage>,
    Path(name): Path<String>,
) -> Result<(StatusCode, Json<Started>), ApiError> {
    let result = state.jobs()?.trigger_by(&name, authz.account_id()).await;
    let job = crate::audit::summary::label(&name);
    let event = AuditEvent::new("job.run", audit_actor(&authz))
        .target("job", name)
        .ip(ip.addr)
        .summary(format!("asked to start job {job}"));
    match &result {
        Ok(run_id) => state
            .auth
            .audit(event.summary(format!("started job {job}, run {run_id}"))),
        Err(error) => state.auth.audit(
            event
                .outcome(crate::audit::AuditOutcome::Error)
                .summary(format!("could not start job {job}: {error}")),
        ),
    }
    Ok((StatusCode::ACCEPTED, Json(Started { run_id: result? })))
}

/// List parameters of the runs of a job.
struct RunList;

impl ListSpec for RunList {
    const SORT_FIELDS: &'static [&'static str] = &["started_at"];
    const DEFAULT_SORT: &'static str = "started_at";
    const DEFAULT_DIR: SortDir = SortDir::Desc;
    const FILTER_KEYS: &'static [&'static str] = &["outcome"];
}

/// The runs of a job, newest first.
///
/// Filter: `filter[outcome]`. `q`, `sort` and `dir` have no effect. Needs `jobs.manage`, or
/// `game.manage` for the jobs that keep the game catalog.
#[utoipa::path(
    get,
    path = "/api/v1/jobs/{name}/runs",
    operation_id = "jobs_runs",
    tag = "jobs",
    security(("session_cookie" = [])),
    params(("name" = String, Path, description = "Job name"), ListDoc),
    responses(
        (status = 200, description = "A page of runs", body = ListPage<RunView>),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn runs(
    State(state): State<AppState>,
    authz: Authz,
    Path(name): Path<String>,
    query: ListQuery<RunList>,
) -> Result<Json<ListPage<RunView>>, ApiError> {
    let jobs = state.jobs()?;
    if !jobs.audience(&name)?.includes(&authz) {
        return Err(ApiError::Forbidden(format!(
            "this action requires the `{}` permission",
            Verb::JobsManage
        )));
    }
    let params = query.into_params();
    let outcome = params.filters.get("outcome").cloned();
    if let Some(wanted) = &outcome
        && !OUTCOMES.contains(&wanted.as_str())
    {
        return Err(ApiError::Validation(format!(
            "filter[outcome]: must be one of {}",
            OUTCOMES.join(", ")
        )));
    }
    let query = JobRunQuery {
        job: name,
        outcome,
        offset: params.offset(),
        limit: params.limit(),
    };
    let (runs, total) = jobs.runs(&query).await?;
    Ok(Json(params.page_of(runs, total)))
}

/// The run `id` if `authz` may read it, otherwise the answer for a run that does not exist.
async fn readable(jobs: &JobScheduler, authz: &Authz, id: &str) -> Result<RunView, ApiError> {
    let hidden = || ApiError::not_found("no such run");
    match jobs.audience_of(id).await? {
        Some(audience) if audience.includes(authz) => match jobs.run(id).await {
            Err(JobError::NotFound) => Err(hidden()),
            run => Ok(run?),
        },
        _ => Err(hidden()),
    }
}

/// A run of a job.
///
/// Needs `jobs.manage`, or `game.manage` for the jobs that keep the game catalog.
#[utoipa::path(
    get,
    path = "/api/v1/jobs/runs/{id}",
    operation_id = "jobs_run_get",
    tag = "jobs",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Run id")),
    responses(
        (status = 200, description = "The run", body = RunView),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn get_run(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Json<RunView>, ApiError> {
    Ok(Json(readable(state.jobs()?, &authz, &id).await?))
}

/// Query of `GET /api/v1/jobs/runs/{id}/log`.
#[derive(Debug, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
struct LogQuery {
    /// Only lines after this number; absent for the whole log.
    #[serde(default)]
    after: u32,
    /// Most lines in the answer, default and maximum 1000.
    limit: Option<u32>,
}

/// The log of a run.
///
/// Needs `jobs.manage`, or `game.manage` for the jobs that keep the game catalog.
#[utoipa::path(
    get,
    path = "/api/v1/jobs/runs/{id}/log",
    operation_id = "jobs_run_log",
    tag = "jobs",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Run id"), LogQuery),
    responses(
        (status = 200, description = "The lines", body = RunLog),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn run_log(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
    Query(query): Query<LogQuery>,
) -> Result<Json<RunLog>, ApiError> {
    let jobs = state.jobs()?;
    readable(jobs, &authz, &id).await?;
    let limit = query.limit.unwrap_or(LOG_LIMIT).clamp(1, LOG_LIMIT);
    let log = jobs.log(&id, query.after.into(), limit.into()).await?;
    Ok(Json(log))
}

/// Cancel a run.
///
/// The job is asked to end and is stopped when it has not ended after 10 seconds. Asking again
/// changes nothing.
#[utoipa::path(
    post,
    path = "/api/v1/jobs/runs/{id}/cancel",
    operation_id = "jobs_run_cancel",
    tag = "jobs",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Run id")),
    responses(
        (status = 202, description = "The run, asked to end", body = RunView),
        Unauthorized,
        Forbidden,
        NotFound,
        (status = 409, description = "The run has ended (`job_not_running`) or belongs to another server process (`job_elsewhere`)", body = ApiErrorBody),
    ),
)]
async fn cancel(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::JobsManage>,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<RunView>), ApiError> {
    let run = match state.jobs()?.cancel(&id).await {
        Err(JobError::NotFound) => return Err(ApiError::not_found("no such run")),
        run => run?,
    };
    state.auth.audit(
        AuditEvent::new("job.cancel", audit_actor(&authz))
            .target("job", run.job.clone())
            .ip(ip.addr)
            .summary(format!("canceled job {}, run {id}", run.job)),
    );
    Ok((StatusCode::ACCEPTED, Json(run)))
}

/// Body of `PATCH /api/v1/jobs/{name}`.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct UpdateRequest {
    /// Turn the schedule on or off.
    enabled: Option<bool>,
    /// Absent leaves the schedule alone, `null` restores the default, text replaces it.
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    schedule: ScheduleField,
}

/// Wire form of [`ScheduleChange`]: a missing key keeps the override, `null` removes it.
#[derive(Debug, Default)]
struct ScheduleField(ScheduleChange);

impl<'de> Deserialize<'de> for ScheduleField {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self(match Option::<String>::deserialize(deserializer)? {
            Some(text) => ScheduleChange::Replace(text),
            None => ScheduleChange::Restore,
        }))
    }
}

/// Enable or disable a job, or change its schedule.
#[utoipa::path(
    patch,
    path = "/api/v1/jobs/{name}",
    operation_id = "jobs_update",
    tag = "jobs",
    security(("session_cookie" = [])),
    params(("name" = String, Path, description = "Job name")),
    request_body = UpdateRequest,
    responses(
        (status = 200, description = "The job after the change", body = JobView),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn update(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::JobsManage>,
    Path(name): Path<String>,
    JsonBody(request): JsonBody<UpdateRequest>,
) -> Result<Json<JobView>, ApiError> {
    let patch = JobPatch {
        enabled: request.enabled,
        schedule: request.schedule.0,
    };
    let summary = format!(
        "changed job {}: enabled={:?} schedule={:?}",
        crate::audit::summary::label(&name),
        patch.enabled,
        patch.schedule
    );
    let view = state.jobs()?.patch(&name, patch).await?;
    state.auth.audit(
        AuditEvent::new("job.update", audit_actor(&authz))
            .target("job", name)
            .ip(ip.addr)
            .summary(summary),
    );
    Ok(Json(view))
}
