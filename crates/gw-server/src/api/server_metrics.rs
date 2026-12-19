//! `GET /api/v1/servers/{id}/metrics`: resource history of one game server.
//!
//! Needs `server.view` on the server; callers who cannot see it get 404. Points are the
//! one-minute rollups grouped into steps, with the live minute included. Players and network
//! rates are `null` for steps where the game or the host did not report them, and
//! `network_available` says whether any step has network figures at all.

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::{Path, Query, State};
use gw_db::repo::server_metrics::{ServerMetricsRepo, ServerMetricsRow, SqlServerMetricsRepo};
use serde::{Deserialize, Serialize};
use time::{Duration, OffsetDateTime};
use utoipa::{IntoParams, OpenApi, ToSchema};

use super::openapi::{BadRequest, NotFound, Unauthorized};
use crate::app::AppState;
use crate::auth::{now, parse_timestamp, timestamp};
use crate::error::ApiError;
use crate::rbac::{Authz, Policy, Routes, Verb};
use crate::woven::telemetry::minute_of;

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(metrics))]
pub(super) struct Doc;

const VIEW: &[Verb] = &[Verb::ServerView];

/// Routes of the server metrics.
pub fn routes() -> Routes {
    Routes::new().get("/v1/servers/{id}/metrics", metrics, Policy::Scoped(VIEW))
}

/// A span of metric history.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct MetricsQuery {
    /// `5m`, `1h` (default), `24h` or `7d`.
    range: Option<String>,
}

/// One point of metric history, averaged over its step.
#[derive(Debug, Serialize, ToSchema)]
struct ServerMetricPoint {
    /// Start of the step, RFC 3339 UTC.
    at: String,
    /// Average CPU use as a percentage of one core; above 100 when the server uses several.
    cpu_percent: f64,
    /// Average resident memory in bytes.
    memory_bytes: i64,
    /// Average players online; `null` when the game does not report them.
    #[serde(skip_serializing_if = "Option::is_none")]
    players: Option<f64>,
    /// Average receive rate in bytes per second; `null` when the host does not account it.
    #[serde(skip_serializing_if = "Option::is_none")]
    net_rx_bytes_per_sec: Option<i64>,
    /// Average send rate in bytes per second; `null` when the host does not account it.
    #[serde(skip_serializing_if = "Option::is_none")]
    net_tx_bytes_per_sec: Option<i64>,
}

/// Metric history of a game server.
#[derive(Debug, Serialize, ToSchema)]
struct ServerMetricsHistory {
    /// The requested range.
    range: String,
    /// Seconds each point spans.
    step_secs: u32,
    /// Whether any point has network figures. Per-server network use is only accounted on
    /// Linux hosts (systemd IP accounting); elsewhere this is `false`.
    network_available: bool,
    /// Points, oldest first.
    points: Vec<ServerMetricPoint>,
}

/// Window and point size of a history range, in minutes.
fn range_spec(range: &str) -> Option<(Duration, u32)> {
    Some(match range {
        "5m" => (Duration::minutes(5), 1),
        "1h" => (Duration::hours(1), 1),
        "24h" => (Duration::hours(24), 5),
        "7d" => (Duration::days(7), 30),
        _ => return None,
    })
}

#[allow(clippy::cast_precision_loss)]
fn mean_f64(values: impl Iterator<Item = f64>) -> Option<f64> {
    let (sum, n) = values.fold((0.0, 0_u32), |(sum, n), v| (sum + v, n + 1));
    (n > 0).then(|| sum / f64::from(n))
}

fn mean_i64(values: impl Iterator<Item = i64>) -> Option<i64> {
    let (sum, n) = values.fold((0_i128, 0_i128), |(sum, n), v| (sum + i128::from(v), n + 1));
    sum.checked_div(n).and_then(|v| i64::try_from(v).ok())
}

/// Average `rows` into steps of `step_minutes`.
fn bucket(rows: &[ServerMetricsRow], step_minutes: u32) -> Vec<ServerMetricPoint> {
    let step = i64::from(step_minutes) * 60;
    let mut groups: BTreeMap<i64, Vec<&ServerMetricsRow>> = BTreeMap::new();
    for row in rows {
        if let Some(at) = parse_timestamp(&row.minute) {
            groups
                .entry(at.unix_timestamp().div_euclid(step) * step)
                .or_default()
                .push(row);
        }
    }
    groups
        .into_iter()
        .filter_map(|(start, group)| {
            Some(ServerMetricPoint {
                at: timestamp(OffsetDateTime::from_unix_timestamp(start).ok()?),
                cpu_percent: mean_f64(group.iter().map(|r| r.cpu_avg))?,
                memory_bytes: mean_i64(group.iter().map(|r| r.ram_avg))?,
                players: mean_f64(group.iter().filter_map(|r| r.players_avg)),
                net_rx_bytes_per_sec: mean_i64(group.iter().filter_map(|r| r.rx_avg)),
                net_tx_bytes_per_sec: mean_i64(group.iter().filter_map(|r| r.tx_avg)),
            })
        })
        .collect()
}

/// Metric history of a game server, one-minute averages grouped into steps (1 minute up to 1
/// hour, 5 minutes for 24 hours, 30 minutes for 7 days). The minute in progress is included.
#[utoipa::path(
    get,
    path = "/api/v1/servers/{id}/metrics",
    operation_id = "servers_metrics",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id"), MetricsQuery),
    responses(
        (status = 200, description = "The history", body = ServerMetricsHistory),
        BadRequest,
        Unauthorized,
        NotFound,
    ),
)]
async fn metrics(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
    Query(query): Query<MetricsQuery>,
) -> Result<Json<ServerMetricsHistory>, ApiError> {
    let range = query.range.unwrap_or_else(|| "1h".to_owned());
    let (window, step) = range_spec(&range)
        .ok_or_else(|| ApiError::Validation("range: must be 5m, 1h, 24h or 7d".into()))?;
    let servers = state.servers()?;
    let server = servers.authorized(&authz, &id, VIEW).await?;
    let at = now();
    let mut rows = SqlServerMetricsRepo::new(state.db()?.clone())
        .range(
            &server.id,
            &minute_of(at - window),
            &minute_of(at + Duration::minutes(1)),
        )
        .await
        .map_err(ApiError::internal)?;
    if let Some(open) = servers.metrics.pending(&server.id)
        && rows.last().is_none_or(|last| last.minute < open.minute)
    {
        rows.push(open);
    }
    let points = bucket(&rows, step);
    let network_available = points
        .iter()
        .any(|p| p.net_rx_bytes_per_sec.is_some() || p.net_tx_bytes_per_sec.is_some());
    Ok(Json(ServerMetricsHistory {
        range,
        step_secs: step * 60,
        network_available,
        points,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(minute: &str, cpu: f64, players: Option<f64>, rx: Option<i64>) -> ServerMetricsRow {
        ServerMetricsRow {
            server_id: "s".into(),
            minute: minute.into(),
            cpu_avg: cpu,
            ram_avg: 100,
            players_avg: players,
            rx_avg: rx,
            tx_avg: rx,
        }
    }

    #[test]
    fn only_known_ranges_are_accepted() {
        for ok in ["5m", "1h", "24h", "7d"] {
            assert!(range_spec(ok).is_some(), "{ok}");
        }
        assert!(range_spec("1y").is_none());
    }

    #[test]
    fn steps_average_only_what_was_reported() {
        let rows = [
            row("2026-01-01T00:00:00.000Z", 10.0, Some(2.0), Some(100)),
            row("2026-01-01T00:01:00.000Z", 30.0, None, None),
            row("2026-01-01T00:05:00.000Z", 50.0, None, None),
        ];
        let points = bucket(&rows, 5);
        assert_eq!(points.len(), 2);
        assert!((points[0].cpu_percent - 20.0).abs() < 1e-9);
        assert_eq!(points[0].players, Some(2.0));
        assert_eq!(points[0].net_rx_bytes_per_sec, Some(100));
        assert_eq!(points[1].players, None);
        assert_eq!(points[1].net_rx_bytes_per_sec, None);
    }
}
