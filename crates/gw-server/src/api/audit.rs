//! The audit trail under `/api/v1/audit`, readable with `audit.read`.

use axum::Json;
use axum::extract::{Query, State};
use gw_db::repo::audit::{AuditQuery, AuditRepo, AuditRow, SqlAuditRepo};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::{IntoParams, OpenApi, ToSchema};

use super::openapi::{BadRequest, Forbidden, Unauthorized};
use crate::app::AppState;
use crate::error::ApiError;
use crate::rbac::catalog::Verb;
use crate::rbac::{Policy, Routes};

const DEFAULT_LIMIT: u32 = 50;
const MAX_LIMIT: u32 = 200;
const MAX_FILTER_CHARS: usize = 128;

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(list))]
pub(super) struct Doc;

/// Routes of the audit trail.
pub fn routes() -> Routes {
    Routes::new().get("/v1/audit", list, Policy::Global(Verb::AuditRead))
}

/// Query string of `GET /api/v1/audit`.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
struct Params {
    /// Actor id or display name.
    actor: Option<String>,
    action: Option<String>,
    target_type: Option<String>,
    target_id: Option<String>,
    /// Request id from an error message or the `x-request-id` header.
    request_id: Option<String>,
    /// `success`, `denied` or `error`.
    outcome: Option<String>,
    /// Inclusive start, RFC 3339 UTC (`2026-12-18T10:00:00Z`).
    from: Option<String>,
    /// Exclusive end, RFC 3339 UTC.
    to: Option<String>,
    /// `next_cursor` of the previous page.
    cursor: Option<String>,
    limit: Option<u32>,
}

/// One audit event as returned to clients.
#[derive(Debug, Serialize, ToSchema)]
struct EventView {
    id: String,
    at: String,
    actor_type: String,
    #[schema(required = true)]
    actor_id: Option<String>,
    actor_display: String,
    action: String,
    #[schema(required = true)]
    target_type: Option<String>,
    #[schema(required = true)]
    target_id: Option<String>,
    outcome: String,
    #[schema(required = true)]
    ip: Option<String>,
    #[schema(required = true)]
    request_id: Option<String>,
    summary: String,
    #[schema(required = true, value_type = Option<Object>)]
    changes: Option<Value>,
}

impl From<AuditRow> for EventView {
    fn from(row: AuditRow) -> Self {
        Self {
            changes: row
                .changes
                .as_deref()
                .and_then(|text| serde_json::from_str(text).ok()),
            id: row.id,
            at: row.at,
            actor_type: row.actor_type,
            actor_id: row.actor_id,
            actor_display: row.actor_display,
            action: row.action,
            target_type: row.target_type,
            target_id: row.target_id,
            outcome: row.outcome,
            ip: row.ip,
            request_id: row.request_id,
            summary: row.summary,
        }
    }
}

/// A page of audit events, newest first.
#[derive(Debug, Serialize, ToSchema)]
struct Page {
    items: Vec<EventView>,
    /// Pass as `cursor` to get the next, older page; null on the last page.
    #[schema(required = true)]
    next_cursor: Option<String>,
}

/// Audit events, newest first, with optional filters.
#[utoipa::path(
    get,
    path = "/api/v1/audit",
    operation_id = "audit_list",
    tag = "audit",
    security(("session_cookie" = [])),
    params(Params),
    responses((status = 200, description = "A page of events", body = Page), BadRequest, Unauthorized, Forbidden),
)]
async fn list(
    State(state): State<AppState>,
    query: Result<Query<Params>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Page>, ApiError> {
    let Query(params) = query.map_err(|e| ApiError::Validation(e.body_text()))?;
    let limit = params.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let filter = |name: &str, value: Option<String>| -> Result<Option<String>, ApiError> {
        match value {
            Some(v) if v.is_empty() || v.chars().count() > MAX_FILTER_CHARS => {
                Err(ApiError::Validation(format!(
                    "{name}: must be 1 to {MAX_FILTER_CHARS} characters"
                )))
            }
            other => Ok(other),
        }
    };
    let timestamp = |name: &str, value: Option<String>| -> Result<Option<String>, ApiError> {
        value
            .map(|v| {
                normalize_timestamp(&v).ok_or_else(|| {
                    ApiError::Validation(format!("{name}: must be an RFC 3339 UTC time"))
                })
            })
            .transpose()
    };
    let before_id = match params.cursor {
        Some(cursor) => {
            uuid::Uuid::parse_str(&cursor)
                .map_err(|_| ApiError::Validation("cursor: invalid".to_owned()))?;
            Some(cursor)
        }
        None => None,
    };
    let query = AuditQuery {
        actor: filter("actor", params.actor)?,
        action: filter("action", params.action)?,
        target_type: filter("target_type", params.target_type)?,
        target_id: filter("target_id", params.target_id)?,
        request_id: filter("request_id", params.request_id)?,
        outcome: filter("outcome", params.outcome)?,
        from: timestamp("from", params.from)?,
        to: timestamp("to", params.to)?,
        before_id,
        // One extra row tells whether another page exists.
        limit: limit + 1,
    };
    let mut rows = SqlAuditRepo::new(state.db()?.clone())
        .query(&query)
        .await
        .map_err(|e| ApiError::internal(anyhow::anyhow!(e)))?;
    let more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let next_cursor = if more {
        rows.last().map(|row| row.id.clone())
    } else {
        None
    };
    Ok(Json(Page {
        items: rows.into_iter().map(EventView::from).collect(),
        next_cursor,
    }))
}

/// `YYYY-MM-DDTHH:MM:SS[.fff]Z` as the fixed-width millisecond form stored in the trail.
fn normalize_timestamp(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let body = text.strip_suffix('Z')?;
    let (whole, fraction) = match body.split_once('.') {
        Some((whole, fraction)) => (whole, fraction),
        None => (body, ""),
    };
    if whole.len() != 19 || fraction.len() > 9 || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let digits_at = |range: std::ops::Range<usize>| {
        bytes
            .get(range)
            .filter(|s| s.iter().all(u8::is_ascii_digit))
    };
    let number = |range: std::ops::Range<usize>| -> Option<u32> {
        std::str::from_utf8(digits_at(range)?).ok()?.parse().ok()
    };
    let separators = [(4, b'-'), (7, b'-'), (10, b'T'), (13, b':'), (16, b':')];
    let valid = separators.iter().all(|&(i, c)| bytes.get(i) == Some(&c))
        && number(0..4).is_some()
        && (1..=12).contains(&number(5..7)?)
        && (1..=31).contains(&number(8..10)?)
        && number(11..13)? <= 23
        && number(14..16)? <= 59
        && number(17..19)? <= 60;
    if !valid {
        return None;
    }
    let millis: String = format!("{fraction:0<3}").chars().take(3).collect();
    Some(format!("{whole}.{millis}Z"))
}

#[cfg(test)]
mod tests {
    use super::normalize_timestamp;

    #[test]
    fn timestamps_are_normalised_to_milliseconds() {
        assert_eq!(
            normalize_timestamp("2026-12-18T10:00:00Z").as_deref(),
            Some("2026-12-18T10:00:00.000Z")
        );
        assert_eq!(
            normalize_timestamp("2026-12-18T10:00:00.5Z").as_deref(),
            Some("2026-12-18T10:00:00.500Z")
        );
        assert_eq!(
            normalize_timestamp("2026-12-18T10:00:00.123456Z").as_deref(),
            Some("2026-12-18T10:00:00.123Z")
        );
        for bad in [
            "",
            "2026-12-18",
            "2026-12-18T10:00:00+01:00",
            "2026-13-18T10:00:00Z",
            "2026-12-18 10:00:00Z",
            "2026-12-18T10:00:00.xZ",
            "2026-12-18T25:00:00Z",
        ] {
            assert_eq!(normalize_timestamp(bad), None, "{bad}");
        }
    }
}
