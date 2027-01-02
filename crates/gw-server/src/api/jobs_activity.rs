//! Activity: the commands queued for Woven hosts, as users see them, under
//! `/api/v1/activity`.
//!
//! Server activities are visible to holders of `server.view` on the server (or its host);
//! host activities (no server) only to holders of `host.manage` on the host. Anyone else gets
//! 404 for one and does not see it in the list. Canceling needs the verb that authorizes the
//! activity's kind; relaying a Steam Guard code needs to be the activity's actor or the owner
//! of its Steam account.
//!
//! Each activity carries the names of its host and server only when the caller can see them.

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use gw_db::repo::commands::{self as states, CommandFilter, CommandRow, CommandSort};
use gw_db::repo::game_servers::{GameServerQuery, GameServerRepo, SqlGameServerRepo};
use gw_db::repo::hosts::{HostRepo, SqlHostRepo};
use serde::{Deserialize, Serialize};
use utoipa::{OpenApi, ToSchema};

use super::auth::JsonBody;
use super::list::{ListDoc, ListPage, ListQuery, ListSpec, SortDir};
use super::openapi::{ApiErrorBody, BadRequest, NotFound, Unauthorized};
use crate::app::AppState;
use crate::auth::{now, timestamp};
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::{Authz, Policy, Routes, Scope, Verb};
use crate::servers::service::{has_direct_grant, scope_of};
use crate::woven::commands::{self, CancelRule, policy, visibility};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(list, get_one, cancel, steam_guard))]
pub(super) struct Doc;

/// Kinds that only read from a host. `filter[lookups]=false` and the dashboard leave them out.
pub(super) const LOOKUP_KINDS: &[&str] = &[
    "log_fetch",
    "backup_read",
    "file_list",
    "file_read",
    "inventory_refresh",
    "desired_state_sync",
    "discovery_scan",
    "port_status",
];
/// `filter[state]` value for every state that is not final.
const OPEN_STATES: &str = "open";
/// Largest number of hours `filter[since]` accepts: one year.
const MAX_SINCE_HOURS: u32 = 8760;

const VIEW: &[Verb] = &[Verb::ServerView, Verb::HostManage];
const CANCEL: &[Verb] = &[
    Verb::ServerStop,
    Verb::ServerEdit,
    Verb::ServerDelete,
    Verb::ServerBackup,
    Verb::ServerFilesWrite,
    Verb::HostManage,
];

/// Routes for activities.
pub fn routes() -> Routes {
    Routes::new()
        .get("/v1/activity", list, Policy::Scoped(VIEW))
        .get("/v1/activity/{id}", get_one, Policy::Scoped(VIEW))
        .post("/v1/activity/{id}/cancel", cancel, Policy::Scoped(CANCEL))
        .post(
            "/v1/activity/{id}/steam-guard",
            steam_guard,
            Policy::Scoped(&[Verb::ServerView]),
        )
}

/// One activity: a command for a Woven host.
#[derive(Debug, Serialize, ToSchema)]
pub struct ActivityView {
    /// Activity id.
    id: String,
    /// Command kind, such as `server_install` or `woven_update`.
    kind: String,
    /// The host it runs on.
    host_id: String,
    /// Name of the host; null when the caller cannot see the host.
    #[schema(required = true)]
    host_name: Option<String>,
    /// The game server, for server activities.
    #[schema(required = true)]
    server_id: Option<String>,
    /// Name of the game server; null for host activities and for a server that is gone or
    /// that the caller cannot see.
    #[schema(required = true)]
    server_name: Option<String>,
    /// `queued`, `dispatched`, `acked`, `running`, `succeeded`, `failed`, `canceled` or
    /// `expired`.
    state: String,
    /// Deliveries to the host so far.
    attempt: i64,
    /// Deliveries allowed.
    max_attempts: i64,
    /// Phase while running, such as `downloading`.
    #[schema(required = true)]
    phase: Option<String>,
    /// Completion of the phase, 0 to 100.
    #[schema(required = true)]
    percent: Option<i64>,
    /// Latest progress detail, or the failure detail.
    #[schema(required = true)]
    message: Option<String>,
    /// Stable code of a failure or expiry.
    #[schema(required = true)]
    error_code: Option<String>,
    /// The account that started it; null for activities the server started.
    #[schema(required = true)]
    actor_id: Option<String>,
    /// The activity this one acts on (cancellations and Steam Guard codes).
    #[schema(required = true)]
    target_id: Option<String>,
    /// Whether the kind can be canceled at all; the caller still needs the kind's verb.
    cancelable: bool,
    /// A result arrived after the activity had expired; it is recorded anyway.
    completed_after_expiry: bool,
    /// When it was queued.
    created_at: String,
    /// First delivery to the host.
    #[schema(required = true)]
    started_at: Option<String>,
    /// When it finished.
    #[schema(required = true)]
    finished_at: Option<String>,
    /// Last change.
    updated_at: String,
}

/// The names of the hosts and servers one caller can see, by id.
struct Names {
    hosts: BTreeMap<String, String>,
    servers: BTreeMap<String, String>,
}

impl Names {
    async fn load(state: &AppState, authz: &Authz) -> Result<Self, ApiError> {
        let db = state.db()?;
        let hosts = SqlHostRepo::new(db.clone())
            .list()
            .await
            .map_err(ApiError::internal)?
            .into_iter()
            .filter(|row| authz.can_view(&Scope::host(row.id.clone())))
            .map(|row| (row.id, row.name))
            .collect();
        let servers = SqlGameServerRepo::new(db.clone())
            .list(&GameServerQuery::all())
            .await
            .map_err(ApiError::internal)?
            .into_iter()
            .filter(|row| authz.can_view(&scope_of(row)))
            .filter(|row| !row.is_private || has_direct_grant(authz, row))
            .map(|row| (row.id, row.name))
            .collect();
        Ok(Self { hosts, servers })
    }

    fn view(&self, row: CommandRow) -> ActivityView {
        let cancelable =
            commands::stored_kind(&row).is_some_and(|kind| policy(&kind).cancel != CancelRule::No);
        ActivityView {
            host_name: self.hosts.get(&row.host_id).cloned(),
            server_name: row
                .server_id
                .as_ref()
                .and_then(|id| self.servers.get(id).cloned()),
            id: row.id,
            kind: row.kind,
            host_id: row.host_id,
            server_id: row.server_id,
            state: row.state,
            attempt: row.attempt,
            max_attempts: row.max_attempts,
            phase: row.phase,
            percent: row.percent,
            message: row.message,
            error_code: row.error_code,
            actor_id: row.actor_id,
            target_id: row.target_id,
            cancelable,
            completed_after_expiry: row.completed_after_expiry,
            created_at: row.created_at,
            started_at: row.started_at,
            finished_at: row.finished_at,
            updated_at: row.updated_at,
        }
    }
}

/// List parameters of `GET /api/v1/activity`.
struct ActivityList;

impl ListSpec for ActivityList {
    const SORT_FIELDS: &'static [&'static str] = &["created_at", "updated_at", "state", "kind"];
    const DEFAULT_SORT: &'static str = "created_at";
    const DEFAULT_DIR: SortDir = SortDir::Desc;
    const FILTER_KEYS: &'static [&'static str] =
        &["server_id", "host_id", "state", "kind", "since", "lookups"];
}

/// The states named by `filter[state]`: `open`, or at most one entry per known state.
fn state_list(value: &str) -> Result<Vec<String>, ApiError> {
    if value == OPEN_STATES {
        return Ok(states::OPEN.iter().map(|s| (*s).to_owned()).collect());
    }
    let named: Vec<&str> = value.split(',').collect();
    if named.len() > states::STATES.len() || !named.iter().all(|s| states::STATES.contains(s)) {
        return Err(ApiError::Validation(format!(
            "filter[state]: must be {OPEN_STATES}, or one or more of {}, separated by commas",
            states::STATES.join(", ")
        )));
    }
    Ok(named.into_iter().map(str::to_owned).collect())
}

/// The earliest last change of `filter[since]=<hours>h`, as stored timestamps are written.
pub(super) fn changed_within(hours: u32) -> String {
    timestamp(now() - time::Duration::hours(i64::from(hours)))
}

fn since_hours(value: &str) -> Result<u32, ApiError> {
    value
        .strip_suffix('h')
        .filter(|n| n.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|n| n.parse().ok())
        .filter(|n| (1..=MAX_SINCE_HOURS).contains(n))
        .ok_or_else(|| {
            ApiError::Validation(format!(
                "filter[since]: must be a number of hours from 1h to {MAX_SINCE_HOURS}h"
            ))
        })
}

/// Body of `POST /api/v1/activity/{id}/steam-guard`.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct SteamGuardBody {
    /// The one-time code from the Steam Guard email or app.
    #[schema(value_type = String, format = Password)]
    code: String,
}

impl std::fmt::Debug for SteamGuardBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SteamGuardBody([redacted])")
    }
}

/// Activities the caller may see.
///
/// Filters: `filter[server_id]`, `filter[host_id]`, `filter[kind]`, `filter[state]` (one or
/// more states separated by commas, or `open` for every unfinished one), `filter[since]`
/// (`24h`: last changed in the past 24 hours, up to `8760h`) and `filter[lookups]=false` (leave
/// out the kinds that only read from a host, such as file lists).
/// `q` matches the kind or the latest message. Sort by `created_at` (default, newest first),
/// `updated_at`, `state` or `kind`.
#[utoipa::path(
    get,
    path = "/api/v1/activity",
    operation_id = "activity_list",
    tag = "activity",
    security(("session_cookie" = [])),
    params(ListDoc),
    responses(
        (status = 200, description = "A page of activities", body = ListPage<ActivityView>),
        BadRequest,
        Unauthorized,
    ),
)]
async fn list(
    State(state): State<AppState>,
    authz: Authz,
    query: ListQuery<ActivityList>,
) -> Result<Json<ListPage<ActivityView>>, ApiError> {
    let params = query.into_params();
    let states = match params.filters.get("state") {
        Some(value) => state_list(value)?,
        None => Vec::new(),
    };
    let since = match params.filters.get("since") {
        Some(value) => Some(changed_within(since_hours(value)?)),
        None => None,
    };
    let exclude_kinds = match params.filters.get("lookups").map(String::as_str) {
        None | Some("true") => Vec::new(),
        Some("false") => LOOKUP_KINDS.iter().map(|k| (*k).to_owned()).collect(),
        Some(_) => {
            return Err(ApiError::Validation(
                "filter[lookups]: must be true or false".into(),
            ));
        }
    };
    let sort = match params.sort {
        "updated_at" => CommandSort::Updated,
        "state" => CommandSort::State,
        "kind" => CommandSort::Kind,
        _ => CommandSort::Created,
    };
    let filter = CommandFilter {
        visibility: visibility(&authz),
        server_id: params.filters.get("server_id").cloned(),
        host_id: params.filters.get("host_id").cloned(),
        states,
        since,
        kind: params.filters.get("kind").cloned(),
        exclude_kinds,
        q: params.q.clone(),
        sort,
        descending: params.dir == SortDir::Desc,
        offset: params.offset(),
        limit: params.limit(),
    };
    let (rows, total) = state
        .woven()?
        .commands()
        .list(&filter)
        .await
        .map_err(ApiError::internal)?;
    let names = Names::load(&state, &authz).await?;
    Ok(Json(params.page_of(
        rows.into_iter().map(|row| names.view(row)).collect(),
        total,
    )))
}

/// One activity.
#[utoipa::path(
    get,
    path = "/api/v1/activity/{id}",
    operation_id = "activity_get",
    tag = "activity",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Activity id")),
    responses(
        (status = 200, description = "The activity", body = ActivityView),
        Unauthorized,
        NotFound,
    ),
)]
async fn get_one(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Json<ActivityView>, ApiError> {
    let row = state.woven()?.commands().visible(&authz, &id).await?;
    Ok(Json(Names::load(&state, &authz).await?.view(row)))
}

/// Cancel an activity. A queued one is canceled at once; a running one is asked to stop and
/// ends as `canceled` when the host confirms. Asking again changes nothing.
#[utoipa::path(
    post,
    path = "/api/v1/activity/{id}/cancel",
    operation_id = "activity_cancel",
    tag = "activity",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Activity id")),
    responses(
        (status = 202, description = "The activity, canceled or asked to stop", body = ActivityView),
        Unauthorized,
        (status = 403, description = "The caller lacks the verb that cancels this kind", body = ApiErrorBody),
        NotFound,
        (status = 409, description = "The kind cannot be canceled (`not_cancelable`) or the activity has finished (`already_finished`)", body = ApiErrorBody),
    ),
)]
async fn cancel(
    State(state): State<AppState>,
    authz: Authz,
    ip: ClientIp,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<ActivityView>), ApiError> {
    let row = state
        .woven()?
        .commands()
        .cancel(&authz, &id, ip.addr)
        .await?;
    let names = Names::load(&state, &authz).await?;
    Ok((StatusCode::ACCEPTED, Json(names.view(row))))
}

/// Send a Steam Guard code to an install or update that waits for one. Only the person who
/// started the activity or the owner of the Steam account it uses may send it.
#[utoipa::path(
    post,
    path = "/api/v1/activity/{id}/steam-guard",
    operation_id = "activity_steam_guard",
    tag = "activity",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Id of the install or update activity")),
    request_body = SteamGuardBody,
    responses(
        (status = 202, description = "The activity that carries the code to the host", body = ActivityView),
        BadRequest,
        Unauthorized,
        (status = 403, description = "The caller is neither the activity's actor nor the Steam account's owner (`steam_guard_forbidden`)", body = ApiErrorBody),
        NotFound,
        (status = 409, description = "The activity is not an install or update waiting for a code (`not_waiting_for_code`)", body = ApiErrorBody),
    ),
)]
async fn steam_guard(
    State(state): State<AppState>,
    authz: Authz,
    ip: ClientIp,
    Path(id): Path<String>,
    JsonBody(body): JsonBody<SteamGuardBody>,
) -> Result<(StatusCode, Json<ActivityView>), ApiError> {
    let code = body.code.trim().to_owned();
    if code.is_empty() || code.len() > 32 || !code.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(ApiError::Validation(
            "code: 1 to 32 letters and digits".into(),
        ));
    }
    let row = state
        .woven()?
        .commands()
        .relay_steam_guard(&authz, &id, code, ip.addr)
        .await?;
    let names = Names::load(&state, &authz).await?;
    Ok((StatusCode::ACCEPTED, Json(names.view(row))))
}
