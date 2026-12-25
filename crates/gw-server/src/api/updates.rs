//! Server self-update under `/api/v1/updates`, for holders of `system.update`. Apply and
//! rollback need a fresh MFA step-up (operation group `updates`).

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::Deserialize;
use utoipa::{OpenApi, ToSchema};

use super::auth::JsonBody;
use super::openapi::{Conflict, Forbidden, NotFound, Unauthorized};
use crate::app::AppState;
use crate::auth::stepup::{self, OperationGroup};
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::catalog::Verb;
use crate::rbac::manage::audit_actor;
use crate::rbac::{Authorized, Policy, Routes, verb};
use crate::updates::UpdateService;
use crate::updates::self_update::{ApplyOptions, UpdateStatusView};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(status, check, apply, rollback, dismiss_restore))]
pub(super) struct Doc;

/// Routes of the self-update.
pub fn routes() -> Routes {
    Routes::new()
        .get(
            "/v1/updates/status",
            status,
            Policy::Global(Verb::SystemUpdate),
        )
        .post(
            "/v1/updates/check",
            check,
            Policy::Global(Verb::SystemUpdate),
        )
        .post(
            "/v1/updates/apply",
            apply,
            Policy::Global(Verb::SystemUpdate),
        )
        .post(
            "/v1/updates/rollback",
            rollback,
            Policy::Global(Verb::SystemUpdate),
        )
        .post(
            "/v1/updates/restores/{id}/dismiss",
            dismiss_restore,
            Policy::Global(Verb::SystemUpdate),
        )
}

fn service(state: &AppState) -> Result<&Arc<UpdateService>, ApiError> {
    state
        .updates
        .as_ref()
        .ok_or_else(|| ApiError::not_found("self-update is not running on this server"))
}

/// Version, install kind, the last check, the pre-check, the current or last attempt with
/// its log, the rollback on offer and open database-restore notices.
#[utoipa::path(
    get,
    path = "/api/v1/updates/status",
    operation_id = "updates_status",
    tag = "updates",
    security(("session_cookie" = [])),
    responses((status = 200, description = "The update status", body = UpdateStatusView), Unauthorized, Forbidden, NotFound),
)]
async fn status(State(state): State<AppState>) -> Result<Json<UpdateStatusView>, ApiError> {
    Ok(Json(service(&state)?.status().await))
}

/// Run the update check now (fetches the signed manifest when the check is on). A check that
/// outlasts the request finishes in the background and shows in the status.
#[utoipa::path(
    post,
    path = "/api/v1/updates/check",
    operation_id = "updates_check",
    tag = "updates",
    security(("session_cookie" = [])),
    responses((status = 200, description = "The update status after the check", body = UpdateStatusView), Unauthorized, Forbidden, NotFound),
)]
async fn check(State(state): State<AppState>) -> Result<Json<UpdateStatusView>, ApiError> {
    let updates = service(&state)?;
    let running = Arc::clone(updates);
    // Its own task, so the request timeout cannot end the check before the fallback was asked.
    tokio::spawn(async move { running.run_check().await })
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(updates.status().await))
}

/// Body of `POST /api/v1/updates/apply`.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct UpdateApplyBody {
    /// The version the last check offered.
    version: String,
    /// Accept that a rollback of this update will not restore the database (PostgreSQL
    /// without usable client tools or privileges).
    #[serde(default)]
    ack_no_db_rollback: bool,
    /// Try a version that failed on this server before.
    #[serde(default)]
    confirm_failed_version: bool,
}

/// Start an update. Every refusal (`docker_install`, `self_update_unavailable`,
/// `no_update_available`, `version_previously_failed`, `pg_tools_missing`,
/// `pg_restore_not_permitted`, `insufficient_disk_space`, `update_in_progress`) comes before
/// anything is downloaded or stopped; follow the progress on `GET /api/v1/updates/status`.
#[utoipa::path(
    post,
    path = "/api/v1/updates/apply",
    operation_id = "updates_apply",
    tag = "updates",
    security(("session_cookie" = [])),
    request_body = UpdateApplyBody,
    responses((status = 202, description = "The update started"), Unauthorized, Forbidden, NotFound, Conflict),
)]
async fn apply(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::SystemUpdate>,
    JsonBody(body): JsonBody<UpdateApplyBody>,
) -> Result<StatusCode, ApiError> {
    stepup::require_fresh_mfa(&state, &authz, OperationGroup::Updates).await?;
    let updates = Arc::clone(service(&state)?);
    if body.version.len() > 64 {
        return Err(ApiError::Validation("version: too long".into()));
    }
    updates
        .apply(
            audit_actor(&authz),
            Some(ip.addr),
            ApplyOptions {
                version: body.version,
                ack_no_db_rollback: body.ack_no_db_rollback,
                confirm_failed_version: body.confirm_failed_version,
            },
        )
        .await?;
    Ok(StatusCode::ACCEPTED)
}

/// Body of `POST /api/v1/updates/rollback`.
#[derive(Debug, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct UpdateRollbackBody {
    /// Accept that the database is not restored (binary-only rollback).
    #[serde(default)]
    ack_no_db_rollback: bool,
}

/// Roll back the last confirmed update to the previous version: with the database snapshot
/// within 7 days of the update, binary only afterwards when the update ran no migrations.
#[utoipa::path(
    post,
    path = "/api/v1/updates/rollback",
    operation_id = "updates_rollback",
    tag = "updates",
    security(("session_cookie" = [])),
    request_body = UpdateRollbackBody,
    responses((status = 202, description = "The rollback started"), Unauthorized, Forbidden, NotFound, Conflict),
)]
async fn rollback(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::SystemUpdate>,
    JsonBody(body): JsonBody<UpdateRollbackBody>,
) -> Result<StatusCode, ApiError> {
    stepup::require_fresh_mfa(&state, &authz, OperationGroup::Updates).await?;
    let updates = Arc::clone(service(&state)?);
    updates
        .rollback(audit_actor(&authz), Some(ip.addr), body.ack_no_db_rollback)
        .await?;
    Ok(StatusCode::ACCEPTED)
}

/// Hide a database-restore notice.
#[utoipa::path(
    post,
    path = "/api/v1/updates/restores/{id}/dismiss",
    operation_id = "updates_dismiss_restore",
    tag = "updates",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Restore id")),
    responses((status = 204, description = "Dismissed"), Unauthorized, Forbidden, NotFound),
)]
async fn dismiss_restore(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    if service(&state)?.dismiss_restore(&id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found("no such restore notice"))
    }
}
