//! Host status and telemetry under `/api/v1/hosts`: the list, one host's detail, its metric
//! history and edits to its name, port ranges and owner.
//!
//! Every route needs a verb on the host itself: `host.view` to see it, `host.manage` to change
//! it. The list holds only the hosts the caller can see. Creating enrollment tokens and
//! disabling or removing hosts are in [`super::hosts_enroll`].

use std::cmp::Ordering;
use std::collections::BTreeMap;

use axum::Json;
use axum::extract::{Path, Query, State};
use gw_db::repo::host_allotment::{HostAllotmentRepo, SqlHostAllotmentRepo};
use gw_db::repo::host_metrics::{HostMetricsRepo, HostMetricsRow, SqlHostMetricsRepo};
use gw_db::repo::hosts::{HostRepo, HostRow, HostTelemetryRepo, HostTelemetryRow, SqlHostRepo};
use gw_db::repo::woven_certs::{SqlWovenCertRepo, WovenCertRepo};
use gw_protocol::inventory::{InstallKind, Inventory};
use gw_protocol::metrics::DiskUsage;
use serde::{Deserialize, Serialize};
use time::{Duration, OffsetDateTime};
use utoipa::{IntoParams, OpenApi, ToSchema};

use super::auth::JsonBody;
use super::list::{ListDoc, ListPage, ListParams, ListQuery, ListSpec, SortDir};
use super::openapi::{BadRequest, Conflict, Forbidden, NotFound, Unauthorized};
use super::permission_summary::PermissionSummary;
use crate::app::AppState;
use crate::audit::AuditEvent;
use crate::auth::{now, parse_timestamp, timestamp};
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::manage::{Rbac, audit_actor, transfer_error};
use crate::rbac::{Authz, Policy, Routes, Scope, Verb};
use crate::servers::ports::MIN_PORT;
use crate::woven::hosts::Hosts;
use crate::woven::hub::{ConnectionError, ErrorStage};
use crate::woven::telemetry::{LiveSample, minute_of};
use crate::woven::update_target::{UpdateQuery, UpdateStatus};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(list, get_one, metrics, patch, permissions))]
pub(super) struct Doc;

const VIEW: &[Verb] = &[Verb::HostView];
const MANAGE: &[Verb] = &[Verb::HostManage];

/// Longest host name.
const MAX_NAME: usize = 128;
/// Longest stored port range text.
const MAX_PORT_RANGES: usize = 256;
/// Most comma-separated parts of the port ranges.
const MAX_RANGE_PARTS: usize = 16;

/// Routes for host status and settings.
pub fn routes() -> Routes {
    Routes::new()
        .get("/v1/hosts", list, Policy::Scoped(VIEW))
        .get("/v1/hosts/{id}", get_one, Policy::Scoped(VIEW))
        .get("/v1/hosts/{id}/metrics", metrics, Policy::Scoped(VIEW))
        .patch("/v1/hosts/{id}", patch, Policy::Scoped(MANAGE))
        .get(
            "/v1/hosts/{id}/permissions",
            permissions,
            Policy::Scoped(VIEW),
        )
}

struct HostList;

impl ListSpec for HostList {
    const SORT_FIELDS: &'static [&'static str] = &[
        "name",
        "status",
        "last_seen_at",
        "created_at",
        "woven_version",
    ];
    const DEFAULT_SORT: &'static str = "name";
    const FILTER_KEYS: &'static [&'static str] = &["status", "version", "owner"];
}

/// How a host connects right now.
fn status_of(enabled: bool, online: bool) -> &'static str {
    if !enabled {
        "disabled"
    } else if online {
        "online"
    } else {
        "offline"
    }
}

/// A host in the list.
#[derive(Debug, Serialize, ToSchema)]
pub struct HostSummary {
    /// Host id.
    pub(super) id: String,
    /// Name shown in the UI.
    pub(super) name: String,
    /// The account that enrolled it; null once that account is gone.
    #[schema(required = true)]
    owner_id: Option<String>,
    /// Disabled hosts cannot connect.
    enabled: bool,
    /// `public` (every signed-in account may create servers here) or `private` (only accounts
    /// with a grant on the host).
    visibility: String,
    /// `online`, `offline` or `disabled`.
    pub(super) status: &'static str,
    /// Operating system family.
    os: String,
    /// CPU architecture.
    arch: String,
    /// Woven version last reported.
    woven_version: String,
    /// How Woven is installed (`tarball`, `deb`, `rpm`, `zip`, `nsis` or `unmanaged`); empty
    /// until the host has reported an inventory.
    install_kind: String,
    /// Rust target triple of the Woven binary; empty until the host has reported an
    /// inventory.
    target: String,
    /// Last time the host was connected.
    #[schema(required = true)]
    pub(super) last_seen_at: Option<String>,
    /// Enrollment time.
    created_at: String,
    /// Where the host stands against its Woven update target.
    update: UpdateStatus,
    /// Whether a Woven update is available; the same as `update.state` being `available`.
    pub(super) update_available: bool,
}

/// Capacity of one disk.
#[derive(Debug, Serialize, ToSchema)]
struct DiskView {
    mount: String,
    #[schema(required = true)]
    fs: Option<String>,
    total_bytes: u64,
    free_bytes: u64,
}

impl From<&DiskUsage> for DiskView {
    fn from(disk: &DiskUsage) -> Self {
        Self {
            mount: disk.mount.clone(),
            fs: disk.fs.clone(),
            total_bytes: disk.total_bytes,
            free_bytes: disk.free_bytes,
        }
    }
}

/// The latest live sample of an online host.
#[derive(Debug, Serialize, ToSchema)]
struct LiveMetricsView {
    /// When the server received the sample, RFC 3339 UTC.
    at: String,
    /// CPU use across all cores, 0 to 100.
    cpu_percent: f32,
    /// Memory in use, in bytes.
    memory_used_bytes: u64,
    /// Total memory, in bytes.
    memory_total_bytes: u64,
    /// Network receive rate, in bytes per second.
    net_rx_bytes_per_sec: u64,
    /// Network send rate, in bytes per second.
    net_tx_bytes_per_sec: u64,
    /// Seconds since the host booted.
    uptime_secs: u64,
    /// Load average of the last 1, 5 and 15 minutes, on hosts that have one.
    #[schema(required = true)]
    load_average: Option<[f32; 3]>,
    /// Capacity per disk.
    disks: Vec<DiskView>,
}

impl From<LiveSample> for LiveMetricsView {
    fn from(sample: LiveSample) -> Self {
        let m = sample.metrics;
        Self {
            at: sample.at,
            cpu_percent: m.cpu_percent,
            memory_used_bytes: m.memory_used_bytes,
            memory_total_bytes: m.memory_total_bytes,
            net_rx_bytes_per_sec: m.net_rx_bytes_per_sec,
            net_tx_bytes_per_sec: m.net_tx_bytes_per_sec,
            uptime_secs: m.uptime_secs,
            load_average: m.load_average,
            disks: m.disks.iter().map(DiskView::from).collect(),
        }
    }
}

/// Why the host's last connection attempt or session failed.
#[derive(Debug, Serialize, ToSchema)]
struct ConnectionErrorView {
    /// When, RFC 3339 UTC.
    at: String,
    /// Where it failed: `tls`, `certificate`, `handshake` or `session`.
    stage: &'static str,
    /// Why, in a sentence.
    reason: String,
}

impl From<ConnectionError> for ConnectionErrorView {
    fn from(error: ConnectionError) -> Self {
        Self {
            at: error.at,
            stage: match error.stage {
                ErrorStage::Tls => "tls",
                ErrorStage::Certificate => "certificate",
                ErrorStage::Handshake => "handshake",
                ErrorStage::Session => "session",
            },
            reason: error.reason,
        }
    }
}

/// One host in full.
#[derive(Debug, Serialize, ToSchema)]
pub struct HostDetail {
    #[serde(flatten)]
    summary: HostSummary,
    /// Protocol version of the live session; null while offline.
    #[schema(required = true)]
    protocol: Option<u16>,
    /// When the live session started; null while offline.
    #[schema(required = true)]
    connected_at: Option<String>,
    /// Port ranges the server may allocate from, such as `27015-27050,7777-7800`.
    port_ranges: String,
    /// Versions the host's updater rolled back or failed to apply.
    failed_versions: Vec<String>,
    /// The latest inventory in the shape of the protocol's `Inventory`; null before the host
    /// has reported one. It never holds serial numbers or MAC addresses.
    #[schema(value_type = Option<Object>, required = true)]
    inventory: Option<serde_json::Value>,
    /// When the inventory arrived.
    #[schema(required = true)]
    inventory_at: Option<String>,
    /// The latest live sample; null while the host is offline or has not reported one.
    #[schema(required = true)]
    metrics: Option<LiveMetricsView>,
    /// The last connection failure, kept in memory since the server started.
    #[schema(required = true)]
    last_connection_error: Option<ConnectionErrorView>,
    /// Standing warnings the host reported with its inventory, such as weakened game
    /// isolation or ownership drift in the game folders.
    warnings: Vec<HostWarningView>,
    /// End of validity of the host's current client certificate; null when it has none.
    /// Woven renews it well before then while it is connected.
    #[schema(required = true)]
    certificate_expires_at: Option<String>,
}

/// A standing warning about a host.
#[derive(Debug, Serialize, ToSchema)]
struct HostWarningView {
    /// `isolation_none`, `ownership_drift` or a kind a newer Woven added.
    kind: String,
    /// The warning as text.
    message: String,
}

fn failed_versions(text: &str) -> Vec<String> {
    serde_json::from_str(text).unwrap_or_default()
}

pub(super) fn summarize(
    state: &AppState,
    row: HostRow,
    extra: &HostTelemetryRow,
) -> Result<HostSummary, ApiError> {
    let woven = state.woven()?;
    let online = woven.hub().is_online(&row.id);
    let failed = failed_versions(&extra.failed_versions);
    let update = woven.update_targets().status(&UpdateQuery {
        woven_version: &row.woven_version,
        install_kind: InstallKind::parse(&extra.install_kind),
        target: &extra.target,
        failed_versions: &failed,
    });
    Ok(HostSummary {
        status: status_of(row.enabled, online),
        update_available: update.update_available(),
        update,
        id: row.id,
        name: row.name,
        owner_id: row.owner_id,
        enabled: row.enabled,
        visibility: extra.visibility.clone(),
        os: row.os,
        arch: row.arch,
        woven_version: row.woven_version,
        install_kind: extra.install_kind.clone(),
        target: extra.target.clone(),
        last_seen_at: row.last_seen_at,
        created_at: row.created_at,
    })
}

async fn detail(state: &AppState, row: HostRow) -> Result<HostDetail, ApiError> {
    let woven = state.woven()?;
    let extra = SqlHostRepo::new(state.db()?.clone())
        .telemetry(&row.id)
        .await
        .map_err(ApiError::internal)?;
    let presence = woven.hub().presence(&row.id);
    let live = presence
        .as_ref()
        .and_then(|_| woven.telemetry().and_then(|t| t.live(&row.id)));
    let id = row.id.clone();
    let certificate_expires_at = SqlWovenCertRepo::new(state.db()?.clone())
        .certs_for_host(&id)
        .await
        .map_err(ApiError::internal)?
        .into_iter()
        .find(|cert| cert.revoked_at.is_none())
        .map(|cert| cert.not_after);
    let inventory = extra
        .inventory_json
        .as_deref()
        .and_then(|json| serde_json::from_str::<Inventory>(json).ok());
    let warnings = inventory
        .as_ref()
        .into_iter()
        .flat_map(|inventory| &inventory.warnings)
        .map(|warning| HostWarningView {
            kind: warning.kind.clone(),
            message: warning.message.clone(),
        })
        .collect();
    let summary = summarize(state, row, &extra)?;
    Ok(HostDetail {
        summary,
        protocol: presence.as_ref().map(|p| p.protocol),
        connected_at: presence.map(|p| p.connected_at),
        port_ranges: extra.port_ranges,
        failed_versions: failed_versions(&extra.failed_versions),
        inventory: inventory.and_then(|inventory| serde_json::to_value(inventory).ok()),
        inventory_at: extra.inventory_at,
        metrics: live.map(Into::into),
        last_connection_error: woven.hub().last_error(&id).map(Into::into),
        warnings,
        certificate_expires_at,
    })
}

fn compare(sort: &str, a: &HostSummary, b: &HostSummary) -> Ordering {
    let key = |h: &HostSummary| h.name.to_lowercase();
    match sort {
        "status" => a.status.cmp(b.status),
        "last_seen_at" => a.last_seen_at.cmp(&b.last_seen_at),
        "created_at" => a.created_at.cmp(&b.created_at),
        "woven_version" => crate::woven::hub::semver_cmp(&a.woven_version, &b.woven_version)
            .unwrap_or_else(|| a.woven_version.cmp(&b.woven_version)),
        _ => key(a).cmp(&key(b)),
    }
    .then_with(|| key(a).cmp(&key(b)))
    .then_with(|| a.id.cmp(&b.id))
}

fn matches(params: &ListParams, host: &HostSummary) -> bool {
    if let Some(term) = &params.q
        && !host.name.to_lowercase().contains(&term.to_lowercase())
    {
        return false;
    }
    if params
        .filters
        .get("status")
        .is_some_and(|s| s != host.status)
    {
        return false;
    }
    if params
        .filters
        .get("version")
        .is_some_and(|v| *v != host.woven_version)
    {
        return false;
    }
    if params
        .filters
        .get("owner")
        .is_some_and(|o| host.owner_id.as_deref() != Some(o.as_str()))
    {
        return false;
    }
    true
}

/// The hosts the caller can see.
///
/// Filters: `filter[status]` (`online`, `offline` or `disabled`), `filter[version]` (the
/// exact Woven version) and `filter[owner]` (an account id). `q` matches the name. Sort by
/// `name` (default), `status`, `last_seen_at`, `created_at` or `woven_version`.
#[utoipa::path(
    get,
    path = "/api/v1/hosts",
    operation_id = "hosts_list",
    tag = "hosts",
    security(("session_cookie" = [])),
    params(ListDoc),
    responses(
        (status = 200, description = "A page of hosts", body = ListPage<HostSummary>),
        BadRequest,
        Unauthorized,
    ),
)]
async fn list(
    State(state): State<AppState>,
    authz: Authz,
    query: ListQuery<HostList>,
) -> Result<Json<ListPage<HostSummary>>, ApiError> {
    let params = query.into_params();
    if let Some(status) = params.filters.get("status")
        && !["online", "offline", "disabled"].contains(&status.as_str())
    {
        return Err(ApiError::Validation(
            "filter[status]: must be online, offline or disabled".into(),
        ));
    }
    let db = state.db()?.clone();
    let repo = SqlHostRepo::new(db);
    let rows = repo.list().await.map_err(ApiError::internal)?;
    let extras: BTreeMap<String, HostTelemetryRow> = repo
        .list_telemetry()
        .await
        .map_err(ApiError::internal)?
        .into_iter()
        .map(|e| (e.id.clone(), e))
        .collect();
    let mut hosts = Vec::new();
    for row in rows {
        if !authz.can_view(&Scope::host(row.id.clone())) {
            continue;
        }
        let Some(extra) = extras.get(&row.id) else {
            continue;
        };
        let summary = summarize(&state, row, extra)?;
        if matches(&params, &summary) {
            hosts.push(summary);
        }
    }
    hosts.sort_by(|a, b| compare(params.sort, a, b));
    if params.dir == SortDir::Desc {
        hosts.reverse();
    }
    let total = hosts.len() as u64;
    let page = hosts
        .into_iter()
        .skip(usize::try_from(params.offset()).unwrap_or(usize::MAX))
        .take(usize::try_from(params.limit()).unwrap_or(usize::MAX))
        .collect();
    Ok(Json(params.page_of(page, total)))
}

/// One host with its inventory, live metrics, Woven version, protocol and last connection
/// error. Needs `host.view` on the host.
#[utoipa::path(
    get,
    path = "/api/v1/hosts/{id}",
    operation_id = "hosts_get",
    tag = "hosts",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Host id")),
    responses(
        (status = 200, description = "The host", body = HostDetail),
        Unauthorized,
        NotFound,
    ),
)]
async fn get_one(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Json<HostDetail>, ApiError> {
    let row = Hosts::new(&state)?
        .authorized(&authz, &id, Verb::HostView)
        .await?;
    Ok(Json(detail(&state, row).await?))
}

/// The verbs the caller holds on one host, so the UI offers only what will work. Needs
/// `host.view`.
#[utoipa::path(
    get,
    path = "/api/v1/hosts/{id}/permissions",
    operation_id = "hosts_permissions",
    tag = "hosts",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Host id")),
    responses(
        (status = 200, description = "The caller's permissions on the host", body = PermissionSummary),
        Unauthorized,
        NotFound,
    ),
)]
async fn permissions(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Json<PermissionSummary>, ApiError> {
    let row = Hosts::new(&state)?
        .authorized(&authz, &id, Verb::HostView)
        .await?;
    Ok(Json(PermissionSummary::of(&authz, &Scope::host(row.id))))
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
struct MetricPoint {
    /// Start of the step, RFC 3339 UTC.
    at: String,
    /// Average CPU use, 0 to 100.
    cpu_percent: f64,
    /// Average memory in use, in bytes.
    memory_used_bytes: i64,
    /// Average receive rate, in bytes per second.
    net_rx_bytes_per_sec: i64,
    /// Average send rate, in bytes per second.
    net_tx_bytes_per_sec: i64,
}

/// Metric history of a host.
#[derive(Debug, Serialize, ToSchema)]
struct MetricsHistory {
    /// The requested range.
    range: String,
    /// Seconds each point spans.
    step_secs: u32,
    /// Points, oldest first.
    points: Vec<MetricPoint>,
}

/// Window and point size of a history range.
fn range_spec(range: &str) -> Option<(Duration, u32)> {
    Some(match range {
        "5m" => (Duration::minutes(5), 1),
        "1h" => (Duration::hours(1), 1),
        "24h" => (Duration::hours(24), 5),
        "7d" => (Duration::days(7), 30),
        _ => return None,
    })
}

/// Average `rows` into steps of `step_minutes`.
fn bucket(rows: &[HostMetricsRow], step_minutes: u32) -> Vec<MetricPoint> {
    let step = i64::from(step_minutes) * 60;
    let mut groups: BTreeMap<i64, Vec<&HostMetricsRow>> = BTreeMap::new();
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
            let n = i64::try_from(group.len()).ok()?;
            #[allow(clippy::cast_precision_loss)]
            let cpu = group.iter().map(|r| r.cpu_avg).sum::<f64>() / n as f64;
            let mean = |pick: fn(&HostMetricsRow) -> i64| {
                group
                    .iter()
                    .map(|r| i128::from(pick(r)))
                    .sum::<i128>()
                    .checked_div(i128::from(n))
                    .and_then(|v| i64::try_from(v).ok())
                    .unwrap_or(0)
            };
            Some(MetricPoint {
                at: timestamp(OffsetDateTime::from_unix_timestamp(start).ok()?),
                cpu_percent: cpu,
                memory_used_bytes: mean(|r| r.ram_avg),
                net_rx_bytes_per_sec: mean(|r| r.rx_avg),
                net_tx_bytes_per_sec: mean(|r| r.tx_avg),
            })
        })
        .collect()
}

/// Metric history of a host, one-minute averages grouped into steps (1 minute up to 1 hour,
/// 5 minutes for 24 hours, 30 minutes for 7 days). The minute in progress is included.
#[utoipa::path(
    get,
    path = "/api/v1/hosts/{id}/metrics",
    operation_id = "hosts_metrics",
    tag = "hosts",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Host id"), MetricsQuery),
    responses(
        (status = 200, description = "The history", body = MetricsHistory),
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
) -> Result<Json<MetricsHistory>, ApiError> {
    let range = query.range.unwrap_or_else(|| "1h".to_owned());
    let (window, step) = range_spec(&range)
        .ok_or_else(|| ApiError::Validation("range: must be 5m, 1h, 24h or 7d".into()))?;
    let host = Hosts::new(&state)?
        .authorized(&authz, &id, Verb::HostView)
        .await?;
    let at = now();
    let mut rows = SqlHostMetricsRepo::new(state.db()?.clone())
        .range(
            &host.id,
            &minute_of(at - window),
            &minute_of(at + Duration::minutes(1)),
        )
        .await
        .map_err(ApiError::internal)?;
    if let Some(open) = state.woven()?.telemetry().and_then(|t| t.pending(&host.id))
        && rows.last().is_none_or(|last| last.minute < open.minute)
    {
        rows.push(open);
    }
    Ok(Json(MetricsHistory {
        range,
        step_secs: step * 60,
        points: bucket(&rows, step),
    }))
}

/// Fields to change; at least one.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct PatchHost {
    /// The new name, 1 to 128 characters without control characters.
    #[serde(default)]
    name: Option<String>,
    /// Port ranges the server may allocate from, such as `27015-27050,7777-7800`; empty clears
    /// them.
    #[serde(default)]
    port_ranges: Option<String>,
    /// Transfer ownership to this account. Only the owner or an Admin may.
    #[serde(default)]
    owner_id: Option<String>,
}

/// A name that fits the column and shows safely.
fn clean_name(raw: &str) -> Result<String, ApiError> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME || name.chars().any(char::is_control) {
        return Err(ApiError::Validation(format!(
            "name: 1 to {MAX_NAME} characters without control characters"
        )));
    }
    Ok(name.to_owned())
}

/// Port ranges as `N` or `N-M` parts separated by commas, normalized without spaces.
fn clean_port_ranges(raw: &str) -> Result<String, ApiError> {
    let bad = || {
        ApiError::Validation(
            "port_ranges: comma-separated ports or ranges between 1024 and 65535, such as 27015-27050,7777".into(),
        )
    };
    let text: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    if text.is_empty() {
        return Ok(text);
    }
    let parts: Vec<&str> = text.split(',').collect();
    if parts.len() > MAX_RANGE_PARTS || text.len() > MAX_PORT_RANGES {
        return Err(bad());
    }
    for part in &parts {
        let (low, high) = part.split_once('-').unwrap_or((part, part));
        let port = |s: &str| {
            s.bytes()
                .all(|b| b.is_ascii_digit())
                .then(|| s.parse::<u16>().ok())
                .flatten()
        };
        match (port(low), port(high)) {
            (Some(low), Some(high)) if low >= MIN_PORT && low <= high => {}
            _ => return Err(bad()),
        }
    }
    Ok(text)
}

/// Rename a host, set its port ranges or transfer its ownership. Needs `host.manage` on the
/// host; transferring ownership also needs to be its owner or an Admin. All of it applies or
/// none of it, and naming the current owner changes nothing.
#[utoipa::path(
    patch,
    path = "/api/v1/hosts/{id}",
    operation_id = "hosts_patch",
    tag = "hosts",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Host id")),
    request_body = PatchHost,
    responses(
        (status = 200, description = "The host after the change", body = HostDetail),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn patch(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
    JsonBody(body): JsonBody<PatchHost>,
) -> Result<Json<HostDetail>, ApiError> {
    let host = Hosts::new(&state)?
        .authorized(&authz, &id, Verb::HostManage)
        .await?;
    if body.name.is_none() && body.port_ranges.is_none() && body.owner_id.is_none() {
        return Err(ApiError::Validation(
            "send at least one of name, port_ranges and owner_id".into(),
        ));
    }
    let name = body.name.as_deref().map(clean_name).transpose()?;
    let ranges = body
        .port_ranges
        .as_deref()
        .map(clean_port_ranges)
        .transpose()?;
    let rbac = Rbac::new(&state)?;
    let transfer = match &body.owner_id {
        Some(owner) => Some(
            rbac.check_transfer(&authz, &Scope::host(host.id.clone()), owner, ip.addr)
                .await?,
        ),
        None => None,
    };
    let db = state.db()?.clone();
    let (repo, allotments, host_id, new_owner, edit_name, edit_ranges) = (
        SqlHostRepo::new(db.clone()),
        SqlHostAllotmentRepo::new(db.clone()),
        host.id.clone(),
        transfer.clone(),
        name.clone(),
        ranges.clone(),
    );
    let transferred = db
        .tx(move |tx| {
            Box::pin(async move {
                let mut transferred = false;
                if let Some(transfer) = &new_owner {
                    allotments.lock_in(tx, &host_id).await?;
                    let granted = transfer.apply_in(tx).await?;
                    // Also when the grant names the account already: the column can lag behind.
                    let recorded = repo
                        .set_owner_in(tx, &host_id, transfer.new_owner())
                        .await?;
                    transferred = granted || recorded;
                }
                if let Some(name) = &edit_name {
                    repo.set_name_in(tx, &host_id, name).await?;
                }
                if let Some(ranges) = &edit_ranges {
                    repo.set_port_ranges_in(tx, &host_id, ranges).await?;
                }
                Ok(transferred)
            })
        })
        .await
        .map_err(transfer_error)?;
    if let Some(transfer) = transfer.as_ref().filter(|_| transferred) {
        rbac.owner_transferred(&authz, transfer, ip.addr);
    }
    let renamed = name.as_ref().filter(|new| **new != host.name);
    let object = match renamed {
        Some(new) => format!(
            "host {} (was {})",
            crate::audit::summary::label(new),
            crate::audit::summary::label(&host.name)
        ),
        None => format!("host {}", crate::audit::summary::label(&host.name)),
    };
    let summary = crate::audit::summary::changed(
        &object,
        &[
            ("name", renamed.is_some()),
            ("port ranges", ranges.is_some()),
            ("owner", transferred),
        ],
    );
    if name.is_some() || ranges.is_some() || transferred {
        state.auth.audit(
            AuditEvent::new("host.update", audit_actor(&authz))
                .target("host", &host.id)
                .ip(ip.addr)
                .summary(summary),
        );
    }
    let row = SqlHostRepo::new(state.db()?.clone())
        .get(&host.id)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(detail(&state, row).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(minute: &str, cpu: f64, ram: i64) -> HostMetricsRow {
        HostMetricsRow {
            host_id: "h".into(),
            minute: minute.into(),
            cpu_avg: cpu,
            ram_avg: ram,
            rx_avg: 0,
            tx_avg: 0,
        }
    }

    #[test]
    fn port_ranges_are_validated_and_normalized() {
        assert_eq!(
            clean_port_ranges(" 27015 - 27050 , 7777 ").unwrap_or_default(),
            "27015-27050,7777"
        );
        assert_eq!(clean_port_ranges("").unwrap_or_default(), "");
        for bad in [
            "0", "80", "1-2000", "70000", "5-1", "a-b", "1,,2", "1-", "-5", "1-2-3", "+5",
        ] {
            assert!(clean_port_ranges(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn history_is_averaged_into_steps() {
        let rows = [
            row("2026-01-01T00:00:00.000Z", 10.0, 100),
            row("2026-01-01T00:01:00.000Z", 30.0, 300),
            row("2026-01-01T00:07:00.000Z", 50.0, 500),
        ];
        let points = bucket(&rows, 5);
        assert_eq!(points.len(), 2);
        assert!((points[0].cpu_percent - 20.0).abs() < f64::EPSILON);
        assert_eq!(points[0].memory_used_bytes, 200);
        assert_eq!(points[1].at, "2026-01-01T00:05:00.000Z");
        assert_eq!(bucket(&rows, 1).len(), 3);
    }

    #[test]
    fn only_known_ranges_are_accepted() {
        assert!(range_spec("1h").is_some());
        assert!(range_spec("1y").is_none());
    }
}
