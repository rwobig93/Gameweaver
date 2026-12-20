//! Automatic Woven updates after a server update, for holders of `system.update`:
//! `GET /api/v1/updates/woven-auto-rollout`, and `POST .../resume` and `POST .../cancel`
//! (both with a fresh second factor under `auth.stepup.updates`). See
//! [`crate::woven::auto_rollout`].

use std::collections::HashMap;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use gw_db::repo::hosts::{HostRepo, SqlHostRepo};
use serde::Serialize;
use utoipa::{OpenApi, ToSchema};

use super::openapi::{Conflict, Forbidden, Unauthorized};
use crate::app::AppState;
use crate::auth::stepup::{OperationGroup, require_fresh_mfa};
use crate::error::ApiError;
use crate::rbac::catalog::Verb;
use crate::rbac::manage::audit_actor;
use crate::rbac::{Authorized, Policy, Routes, verb};
use crate::woven::auto_rollout::{AutoRollout, BATCH_SIZE, SETTLE_DELAY};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(get_rollout, resume, cancel))]
pub(super) struct Doc;

const PATH: &str = "/v1/updates/woven-auto-rollout";

/// Routes of the automatic Woven rollout.
pub fn routes() -> Routes {
    Routes::new()
        .get(PATH, get_rollout, Policy::Global(Verb::SystemUpdate))
        .post(
            "/v1/updates/woven-auto-rollout/resume",
            resume,
            Policy::Global(Verb::SystemUpdate),
        )
        .post(
            "/v1/updates/woven-auto-rollout/cancel",
            cancel,
            Policy::Global(Verb::SystemUpdate),
        )
}

/// One host of a rollout.
#[derive(Debug, Serialize, ToSchema)]
pub struct WovenAutoRolloutHostView {
    /// The host.
    host_id: String,
    /// Its name; empty when the host was removed.
    name: String,
    /// `queued`, `pushed`, `succeeded`, `failed` or `skipped`.
    state: String,
    /// The batch it was pushed in, 1 for the canary.
    #[schema(required = true)]
    batch: Option<i64>,
    /// Why it was skipped, failed or queued again.
    #[schema(required = true)]
    reason: Option<String>,
    /// The latest `woven_update` command.
    #[schema(required = true)]
    command_id: Option<String>,
    /// Pushes so far.
    attempts: i64,
}

/// A rollout.
#[derive(Debug, Serialize, ToSchema)]
pub struct WovenAutoRolloutRunView {
    /// Row id.
    id: String,
    /// The Woven version pushed: the server's.
    version: String,
    /// `waiting`, `running`, `paused`, `completed` or `cancelled`.
    state: String,
    /// Nothing is pushed before this time.
    settle_until: String,
    /// Why it paused or was cancelled.
    #[schema(required = true)]
    pause_reason: Option<String>,
    /// Creation time.
    created_at: String,
    /// Last change.
    updated_at: String,
    /// When it completed or was cancelled.
    #[schema(required = true)]
    ended_at: Option<String>,
    /// Its hosts in queue order.
    hosts: Vec<WovenAutoRolloutHostView>,
}

/// A host as a rollout of this server's version would treat it now.
#[derive(Debug, Serialize, ToSchema)]
pub struct WovenAutoRolloutPreviewHost {
    /// The host.
    host_id: String,
    /// Its name.
    name: String,
    /// Whether it would be pushed (an offline host once it connects).
    eligible: bool,
    /// Why not, such as `up_to_date`, `newer_than_target`, `previously_failed`, `fallback`,
    /// `release_target` or an update-target reason.
    #[schema(required = true)]
    reason: Option<String>,
    /// Whether it is connected now.
    online: bool,
}

/// The automatic Woven rollout.
#[derive(Debug, Serialize, ToSchema)]
pub struct WovenAutoRolloutView {
    /// `updates.woven_auto_update`.
    enabled: bool,
    /// `updates.woven_source`; automatic updates act only with `server`.
    source: String,
    /// The version a rollout pushes: this server's.
    version: String,
    /// Settle delay after the server's start on a new version, in seconds.
    settle_delay_secs: u64,
    /// Hosts per batch after the canary of one.
    batch_size: usize,
    /// The open rollout, else the newest; null when there was none.
    #[schema(required = true)]
    rollout: Option<WovenAutoRolloutRunView>,
    /// Every host as a rollout would treat it now.
    preview: Vec<WovenAutoRolloutPreviewHost>,
}

fn rollout(state: &AppState) -> Result<AutoRollout, ApiError> {
    AutoRollout::for_state(state)
        .ok_or_else(|| ApiError::internal(anyhow::anyhow!("Woven is not running")))
}

/// The automatic Woven rollout, its hosts and which hosts a rollout would push now.
#[utoipa::path(
    get,
    path = "/api/v1/updates/woven-auto-rollout",
    operation_id = "updates_woven_auto_rollout",
    tag = "updates",
    security(("session_cookie" = [])),
    responses((status = 200, description = "The rollout", body = WovenAutoRolloutView), Unauthorized, Forbidden),
)]
async fn get_rollout(
    State(state): State<AppState>,
    Authorized(_authz, _): Authorized<verb::SystemUpdate>,
) -> Result<Json<WovenAutoRolloutView>, ApiError> {
    let auto = rollout(&state)?;
    let names: HashMap<String, String> = SqlHostRepo::new(state.db()?.clone())
        .list()
        .await
        .map_err(ApiError::internal)?
        .into_iter()
        .map(|h| (h.id, h.name))
        .collect();
    let current = auto.current().await.map_err(ApiError::internal)?;
    let preview = auto.preview().await.map_err(ApiError::internal)?;
    Ok(Json(WovenAutoRolloutView {
        enabled: auto.is_enabled(),
        source: auto.configured_source(),
        version: auto.version().to_string(),
        settle_delay_secs: SETTLE_DELAY.as_secs(),
        batch_size: BATCH_SIZE,
        rollout: current.map(|(run, hosts)| WovenAutoRolloutRunView {
            hosts: hosts
                .into_iter()
                .map(|h| WovenAutoRolloutHostView {
                    name: names.get(&h.host_id).cloned().unwrap_or_default(),
                    host_id: h.host_id,
                    state: h.state,
                    batch: h.batch,
                    reason: h.reason,
                    command_id: h.command_id,
                    attempts: h.attempts,
                })
                .collect(),
            id: run.id,
            version: run.version,
            state: run.state,
            settle_until: run.settle_until,
            pause_reason: run.pause_reason,
            created_at: run.created_at,
            updated_at: run.updated_at,
            ended_at: run.ended_at,
        }),
        preview: preview
            .into_iter()
            .map(|p| WovenAutoRolloutPreviewHost {
                host_id: p.host_id,
                name: p.name,
                eligible: p.skip_reason.is_none(),
                reason: p.skip_reason,
                online: p.online,
            })
            .collect(),
    }))
}

/// Resume a paused rollout; 409 `not_paused` when none is paused.
#[utoipa::path(
    post,
    path = "/api/v1/updates/woven-auto-rollout/resume",
    operation_id = "updates_woven_auto_rollout_resume",
    tag = "updates",
    security(("session_cookie" = [])),
    responses((status = 204, description = "Resumed"), Unauthorized, Forbidden, Conflict),
)]
async fn resume(
    State(state): State<AppState>,
    Authorized(authz, _): Authorized<verb::SystemUpdate>,
) -> Result<StatusCode, ApiError> {
    require_fresh_mfa(&state, &authz, OperationGroup::Updates).await?;
    if rollout(&state)?
        .resume(audit_actor(&authz))
        .await
        .map_err(ApiError::internal)?
    {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::Coded {
            status: StatusCode::CONFLICT,
            code: "not_paused",
            message: "no automatic Woven rollout is paused".into(),
        })
    }
}

/// Cancel the open rollout: queued hosts are skipped, running updates finish; 409
/// `no_rollout` when none is open.
#[utoipa::path(
    post,
    path = "/api/v1/updates/woven-auto-rollout/cancel",
    operation_id = "updates_woven_auto_rollout_cancel",
    tag = "updates",
    security(("session_cookie" = [])),
    responses((status = 204, description = "Cancelled"), Unauthorized, Forbidden, Conflict),
)]
async fn cancel(
    State(state): State<AppState>,
    Authorized(authz, _): Authorized<verb::SystemUpdate>,
) -> Result<StatusCode, ApiError> {
    require_fresh_mfa(&state, &authz, OperationGroup::Updates).await?;
    if rollout(&state)?
        .cancel(audit_actor(&authz))
        .await
        .map_err(ApiError::internal)?
    {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::Coded {
            status: StatusCode::CONFLICT,
            code: "no_rollout",
            message: "no automatic Woven rollout is open".into(),
        })
    }
}
