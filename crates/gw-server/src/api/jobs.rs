//! Background job administration under `/api/v1/jobs`, for holders of `jobs.manage`.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::{Deserialize, Deserializer, Serialize};
use utoipa::{OpenApi, ToSchema};

use super::auth::JsonBody;
use super::openapi::{BadRequest, Conflict, Forbidden, NotFound, Unauthorized};
use crate::app::AppState;
use crate::audit::AuditEvent;
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::jobs::{JobError, JobPatch, JobView, ScheduleChange};
use crate::rbac::catalog::Verb;
use crate::rbac::manage::audit_actor;
use crate::rbac::{Authorized, Policy, Routes, verb};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(list, run, update))]
pub(super) struct Doc;

/// Routes for listing, running and configuring jobs.
pub fn routes() -> Routes {
    Routes::new()
        .get("/v1/jobs", list, Policy::Global(Verb::JobsManage))
        .post("/v1/jobs/{name}/run", run, Policy::Global(Verb::JobsManage))
        .patch("/v1/jobs/{name}", update, Policy::Global(Verb::JobsManage))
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
    let result = state.jobs()?.trigger(&name).await;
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
