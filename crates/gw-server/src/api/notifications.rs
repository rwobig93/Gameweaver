//! The signed-in user's notifications under `/api/v1/notifications`.
//!
//! Every route acts on the caller's own notifications only; another account's notification
//! id is a 404.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use gw_protocol::browser::NotificationList;
use serde::{Deserialize, Serialize};

use crate::app::AppState;
use crate::error::ApiError;
use crate::rbac::{Authz, Policy, Routes};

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

#[derive(Debug, Deserialize)]
struct ListQuery {
    #[serde(default)]
    unread: bool,
    limit: Option<u32>,
    before: Option<String>,
}

#[derive(Debug, Serialize)]
struct ReadAll {
    marked: u64,
}

fn caller(authz: &Authz) -> Result<&str, ApiError> {
    authz
        .account_id()
        .ok_or_else(|| ApiError::Forbidden("forbidden".into()))
}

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

async fn read_all(State(state): State<AppState>, authz: Authz) -> Result<Json<ReadAll>, ApiError> {
    let marked = state.notifier()?.mark_all_read(caller(&authz)?).await?;
    Ok(Json(ReadAll { marked }))
}
