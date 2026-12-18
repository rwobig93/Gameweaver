//! Background job administration under `/api/v1/jobs`, for holders of `jobs.manage`.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::{Deserialize, Deserializer, Serialize};

use super::auth::JsonBody;
use crate::app::AppState;
use crate::audit::AuditEvent;
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::jobs::{JobError, JobPatch, JobView, ScheduleChange};
use crate::rbac::catalog::Verb;
use crate::rbac::manage::audit_actor;
use crate::rbac::{Authorized, Policy, Routes, verb};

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

async fn list(State(state): State<AppState>) -> Result<Json<Vec<JobView>>, ApiError> {
    Ok(Json(state.jobs()?.list().await?))
}

#[derive(Debug, Serialize)]
struct Started {
    run_id: String,
}

async fn run(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::JobsManage>,
    Path(name): Path<String>,
) -> Result<(StatusCode, Json<Started>), ApiError> {
    let result = state.jobs()?.trigger(&name).await;
    let event = AuditEvent::new("job.run", audit_actor(&authz))
        .target("job", name)
        .ip(ip.addr);
    match &result {
        Ok(run_id) => state
            .auth
            .audit(event.summary(format!("run {run_id} started"))),
        Err(error) => state.auth.audit(
            event
                .outcome(crate::audit::AuditOutcome::Error)
                .summary(error.to_string()),
        ),
    }
    Ok((StatusCode::ACCEPTED, Json(Started { run_id: result? })))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateRequest {
    enabled: Option<bool>,
    /// Absent leaves the schedule alone, `null` restores the default, text replaces it.
    #[serde(default)]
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
    let summary = format!("enabled={:?} schedule={:?}", patch.enabled, patch.schedule);
    let view = state.jobs()?.patch(&name, patch).await?;
    state.auth.audit(
        AuditEvent::new("job.update", audit_actor(&authz))
            .target("job", name)
            .ip(ip.addr)
            .summary(summary),
    );
    Ok(Json(view))
}
