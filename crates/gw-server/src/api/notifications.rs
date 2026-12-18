//! The signed-in user's notifications under `/api/v1/notifications`.
//!
//! Every route acts on the caller's own notifications only; another account's notification
//! id is a 404.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use gw_protocol::browser::NotificationList;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, OpenApi, ToSchema};

use super::openapi::{BadRequest, NotFound, Unauthorized};
use crate::app::AppState;
use crate::error::ApiError;
use crate::rbac::{Authz, Policy, Routes};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(list, read_all, read_one))]
pub(super) struct Doc;

/// Routes for the caller's notifications.
pub fn routes() -> Routes {
    Routes::new()
        .get("/v1/notifications", list, Policy::Authenticated)
        .post(
            "/v1/notifications/read-all",
            read_all,
            Policy::Authenticated,
        )
        .post(
            "/v1/notifications/{id}/read",
            read_one,
            Policy::Authenticated,
        )
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct ListQuery {
    /// Only unread notifications.
    #[serde(default)]
    unread: bool,
    /// Page size.
    limit: Option<u32>,
    /// `next_before` of the previous page.
    before: Option<String>,
}

/// How many notifications were marked read.
#[derive(Debug, Serialize, ToSchema)]
struct ReadAll {
    marked: u64,
}

fn caller(authz: &Authz) -> Result<&str, ApiError> {
    authz
        .account_id()
        .ok_or_else(|| ApiError::Forbidden("forbidden".into()))
}

/// The caller's notifications, newest first.
#[utoipa::path(
    get,
    path = "/api/v1/notifications",
    operation_id = "notifications_list",
    tag = "notifications",
    security(("session_cookie" = [])),
    params(ListQuery),
    responses((status = 200, description = "A page of notifications", body = NotificationList), BadRequest, Unauthorized),
)]
async fn list(
    State(state): State<AppState>,
    authz: Authz,
    Query(query): Query<ListQuery>,
) -> Result<Json<NotificationList>, ApiError> {
    let page = state
        .notifier()?
        .list(
            caller(&authz)?,
            query.unread,
            query.before.as_deref(),
            query.limit,
        )
        .await?;
    Ok(Json(page))
}

/// Mark one notification read.
#[utoipa::path(
    post,
    path = "/api/v1/notifications/{id}/read",
    operation_id = "notifications_read",
    tag = "notifications",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Notification id")),
    responses((status = 204, description = "Marked read"), Unauthorized, NotFound),
)]
async fn read_one(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    if state.notifier()?.mark_read(caller(&authz)?, &id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found("not found"))
    }
}

/// Mark every notification of the caller read.
#[utoipa::path(
    post,
    path = "/api/v1/notifications/read-all",
    operation_id = "notifications_read_all",
    tag = "notifications",
    security(("session_cookie" = [])),
    responses((status = 200, description = "How many were marked", body = ReadAll), Unauthorized),
)]
async fn read_all(State(state): State<AppState>, authz: Authz) -> Result<Json<ReadAll>, ApiError> {
    let marked = state.notifier()?.mark_all_read(caller(&authz)?).await?;
    Ok(Json(ReadAll { marked }))
}
