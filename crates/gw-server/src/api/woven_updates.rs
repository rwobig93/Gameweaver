//! Woven update pushes: `POST /api/v1/hosts/{id}/woven-update` for one host and
//! `POST /api/v1/hosts/woven-update` for several.
//!
//! Both need `host.manage` on every host named (404 for an unknown or invisible host, 403 when
//! one is visible without the verb, before anything is queued) and a fresh second factor
//! under `auth.stepup.updates` when the caller has one. The requested version must still be
//! the host's available target; see [`crate::woven::updates`].

use std::collections::BTreeSet;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use utoipa::{OpenApi, ToSchema};

use super::auth::JsonBody;
use super::openapi::{BadRequest, Forbidden, NotFound, Unauthorized};
use crate::app::AppState;
use crate::auth::stepup::{OperationGroup, require_fresh_mfa};
use crate::error::ApiError;
use crate::rbac::{Authz, Policy, Routes, Verb};
use crate::woven::commands::CommandActor;
use crate::woven::hosts::Hosts;
use crate::woven::updates::{PushError, PushRequest, Pusher};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(push_one, push_many))]
pub(super) struct Doc;

const MANAGE: &[Verb] = &[Verb::HostManage];
/// Most hosts in one bulk push.
pub const MAX_BULK_HOSTS: usize = 500;

/// Routes of Woven update pushes.
pub fn routes() -> Routes {
    Routes::new()
        .post("/v1/hosts/woven-update", push_many, Policy::Scoped(MANAGE))
        .post(
            "/v1/hosts/{id}/woven-update",
            push_one,
            Policy::Scoped(MANAGE),
        )
}

/// Push the host's target Woven version.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WovenUpdateBody {
    /// The target version the page showed; refused with 409 `update_target_changed` when the
    /// host's target is another one by now.
    version: String,
    /// Push even though the host already failed or rolled back this version.
    #[serde(default)]
    confirm_previously_failed: bool,
}

/// Push each host's target Woven version where it is `version`.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WovenUpdateBulkBody {
    /// Hosts to update, at most 500.
    host_ids: Vec<String>,
    /// The target version; hosts whose target is another one are skipped.
    version: String,
}

/// A queued Woven update.
#[derive(Debug, Serialize, ToSchema)]
pub struct WovenUpdateQueued {
    /// The host.
    host_id: String,
    /// The `woven_update` command, followed under `/api/v1/activity/{id}`.
    command_id: String,
    /// The target version.
    version: String,
    /// Where the server gets the artifact: `server`, `release` or `release_fallback`.
    source: String,
}

/// What happened to one host of a bulk push.
#[derive(Debug, Serialize, ToSchema)]
pub struct WovenUpdateBulkItem {
    /// The host.
    host_id: String,
    /// `queued` or `skipped`.
    outcome: String,
    /// The command, when queued.
    #[schema(required = true)]
    command_id: Option<String>,
    /// Where the artifact comes from, when queued.
    #[schema(required = true)]
    source: Option<String>,
    /// Why it was skipped: `update_target_changed`, `update_unavailable`,
    /// `update_previously_failed` or `woven_update_in_progress`.
    #[schema(required = true)]
    code: Option<String>,
    /// The update-target reason, such as `bundle_missing` or `newer_than_target`.
    #[schema(required = true)]
    reason: Option<String>,
    /// Why it was skipped, for people.
    #[schema(required = true)]
    message: Option<String>,
}

/// The outcome of a bulk push, in the order the hosts were named.
#[derive(Debug, Serialize, ToSchema)]
pub struct WovenUpdateBulkResult {
    /// One entry per distinct host.
    hosts: Vec<WovenUpdateBulkItem>,
}

fn check_version(version: &str) -> Result<(), ApiError> {
    if version.len() > 64 || !gw_protocol::version::is_semver(version) {
        return Err(ApiError::Validation(
            "version: not a semantic version".into(),
        ));
    }
    Ok(())
}

/// Push the host's target Woven version. Running game servers stay up; Woven waits for
/// running commands first. Needs `host.manage` on the host.
#[utoipa::path(
    post,
    path = "/api/v1/hosts/{id}/woven-update",
    operation_id = "hosts_woven_update",
    tag = "hosts",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Host id")),
    request_body = WovenUpdateBody,
    responses(
        (status = 202, description = "The update is queued", body = WovenUpdateQueued),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        (status = 409, description = "`update_target_changed`, `update_unavailable`, `update_previously_failed` or `woven_update_in_progress`"),
    ),
)]
async fn push_one(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
    JsonBody(body): JsonBody<WovenUpdateBody>,
) -> Result<(StatusCode, Json<WovenUpdateQueued>), ApiError> {
    let host = Hosts::new(&state)?
        .authorized(&authz, &id, Verb::HostManage)
        .await?;
    check_version(&body.version)?;
    require_fresh_mfa(&state, &authz, OperationGroup::Updates).await?;
    let pushed = Pusher::new(&state)?
        .push(
            &host,
            &PushRequest {
                version: body.version,
                actor: CommandActor::of(&authz),
                confirm_previously_failed: body.confirm_previously_failed,
                refuse_fallback: false,
                automatic: false,
            },
        )
        .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(WovenUpdateQueued {
            host_id: host.id,
            command_id: pushed.command.id,
            version: pushed.version,
            source: pushed.source.as_str().to_owned(),
        }),
    ))
}

/// Push the target Woven version to several hosts. Hosts whose target is not `version`, that
/// already failed it or that have an update running are skipped with the reason. Needs
/// `host.manage` on every host; nothing is queued otherwise.
#[utoipa::path(
    post,
    path = "/api/v1/hosts/woven-update",
    operation_id = "hosts_woven_update_bulk",
    tag = "hosts",
    security(("session_cookie" = [])),
    request_body = WovenUpdateBulkBody,
    responses(
        (status = 200, description = "What happened to each host", body = WovenUpdateBulkResult),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn push_many(
    State(state): State<AppState>,
    authz: Authz,
    JsonBody(body): JsonBody<WovenUpdateBulkBody>,
) -> Result<Json<WovenUpdateBulkResult>, ApiError> {
    if body.host_ids.is_empty() || body.host_ids.len() > MAX_BULK_HOSTS {
        return Err(ApiError::Validation(format!(
            "host_ids: name between 1 and {MAX_BULK_HOSTS} hosts"
        )));
    }
    let mut seen = BTreeSet::new();
    let ids: Vec<&String> = body
        .host_ids
        .iter()
        .filter(|id| seen.insert(id.as_str()))
        .collect();
    let hosts_api = Hosts::new(&state)?;
    let mut hosts = Vec::with_capacity(ids.len());
    for id in ids {
        hosts.push(hosts_api.authorized(&authz, id, Verb::HostManage).await?);
    }
    check_version(&body.version)?;
    require_fresh_mfa(&state, &authz, OperationGroup::Updates).await?;
    let updates = Pusher::new(&state)?;
    let mut items = Vec::with_capacity(hosts.len());
    for host in hosts {
        let request = PushRequest {
            version: body.version.clone(),
            actor: CommandActor::of(&authz),
            confirm_previously_failed: false,
            refuse_fallback: false,
            automatic: false,
        };
        let item = match updates.push(&host, &request).await {
            Ok(pushed) => WovenUpdateBulkItem {
                host_id: host.id,
                outcome: "queued".into(),
                command_id: Some(pushed.command.id),
                source: Some(pushed.source.as_str().to_owned()),
                code: None,
                reason: None,
                message: None,
            },
            Err(PushError::Refused(refusal)) => WovenUpdateBulkItem {
                host_id: host.id,
                outcome: "skipped".into(),
                command_id: None,
                source: None,
                code: Some(refusal.code.to_owned()),
                reason: refusal.reason,
                message: Some(refusal.message),
            },
            Err(PushError::Internal(error)) => {
                tracing::error!(error = %error, host = %host.id, "a Woven update push failed");
                WovenUpdateBulkItem {
                    host_id: host.id,
                    outcome: "skipped".into(),
                    command_id: None,
                    source: None,
                    code: Some("internal".into()),
                    reason: None,
                    message: Some("the update could not be queued".into()),
                }
            }
        };
        items.push(item);
    }
    Ok(Json(WovenUpdateBulkResult { hosts: items }))
}
