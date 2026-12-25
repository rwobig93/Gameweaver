//! Steam catalogue operations under `/api/v1/catalogue/steam`: start a sync, check one game's
//! build and manage the apps the sync gave up on. All of them need `game.manage`.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::steam_import_failures::{
    FailureQuery, FailureSort, SqlSteamImportFailureRepo, SteamImportFailureRepo,
    SteamImportFailureRow,
};
use serde::Serialize;
use utoipa::{OpenApi, ToSchema};

use super::list::{ListDoc, ListPage, ListQuery, ListSpec, SortDir};
use super::openapi::{BadRequest, Conflict, Forbidden, NotFound, Unauthorized};
use crate::app::AppState;
use crate::audit::AuditEvent;
use crate::catalogue::source::GameSource;
use crate::catalogue::steam::SteamCatalogue;
use crate::catalogue::steam::sync_job::SyncError;
use crate::catalogue::steam::version_job::{CheckOutcome, ServerOwnerSources};
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::catalog::Verb;
use crate::rbac::manage::audit_actor;
use crate::rbac::{Authorized, Policy, Routes, verb};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(start_sync, check, failures, clear_failure))]
pub(super) struct Doc;

/// Routes of the Steam catalogue operations.
pub fn routes() -> Routes {
    Routes::new()
        .post(
            "/v1/catalogue/steam/sync",
            start_sync,
            Policy::Global(Verb::GameManage),
        )
        .post(
            "/v1/catalogue/steam/check/{game_id}",
            check,
            Policy::Global(Verb::GameManage),
        )
        .get(
            "/v1/catalogue/steam/failures",
            failures,
            Policy::Global(Verb::GameManage),
        )
        .delete(
            "/v1/catalogue/steam/failures/{app_id}",
            clear_failure,
            Policy::Global(Verb::GameManage),
        )
}

/// Answer of a started sync.
#[derive(Debug, Serialize, ToSchema)]
pub struct SyncStarted {
    /// Always `started`; the result is in the server log and the games list.
    status: &'static str,
}

/// Start a Steam sync in the background. It runs even when the daily run is off, but the
/// operator must have turned `steam.sync_enabled` on to opt in to contacting Steam. Needs
/// `game.manage`.
#[utoipa::path(
    post,
    path = "/api/v1/catalogue/steam/sync",
    operation_id = "steam_sync_start",
    tag = "games",
    security(("session_cookie" = [])),
    responses(
        (status = 202, description = "The sync started", body = SyncStarted),
        Unauthorized,
        Forbidden,
        Conflict,
    ),
)]
async fn start_sync(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::GameManage>,
) -> Result<(StatusCode, Json<SyncStarted>), ApiError> {
    let catalogue = SteamCatalogue::from_state(&state)?;
    if !catalogue.sync_enabled() {
        return Err(ApiError::Coded {
            status: StatusCode::CONFLICT,
            code: "steam_sync_disabled",
            message: "turn on steam.sync_enabled to let the server contact Steam".into(),
        });
    }
    if SteamCatalogue::sync_running() {
        return Err(ApiError::Conflict("a Steam sync is running already".into()));
    }
    let cancel = state.shutdown.clone();
    let images = std::sync::Arc::clone(&state.game_images);
    tokio::spawn(async move {
        match catalogue.sync(&cancel).await {
            Ok(report) => {
                tracing::info!(%report, "Steam sync finished");
                if report.imported > 0 {
                    images.request_run();
                }
            }
            Err(SyncError::AlreadyRunning) => {}
            Err(SyncError::Failed(error)) => tracing::warn!(%error, "Steam sync failed"),
        }
    });
    state.auth.audit(
        AuditEvent::new("steam.sync", audit_actor(&authz))
            .ip(ip.addr)
            .summary("started a Steam sync"),
    );
    Ok((
        StatusCode::ACCEPTED,
        Json(SyncStarted { status: "started" }),
    ))
}

/// What a version check found.
#[derive(Debug, Serialize, ToSchema)]
pub struct SteamCheckView {
    /// `no_build`, `unchanged`, `first` or `updated`.
    outcome: &'static str,
    /// The game's newest version after the check; empty when none is known.
    latest_version: String,
}

/// Check the public build of one Steam game now and record a new one. Needs `game.manage`.
#[utoipa::path(
    post,
    path = "/api/v1/catalogue/steam/check/{game_id}",
    operation_id = "steam_check",
    tag = "games",
    security(("session_cookie" = [])),
    params(("game_id" = String, Path, description = "Game id")),
    responses(
        (status = 200, description = "The result of the check", body = SteamCheckView),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn check(
    State(state): State<AppState>,
    Authorized(_, _): Authorized<verb::GameManage>,
    Path(game_id): Path<String>,
) -> Result<Json<SteamCheckView>, ApiError> {
    let repo = SqlGameRepo::new(state.db()?.clone());
    let game: GameRow = match repo.get(&game_id).await {
        Ok(game) => game,
        Err(gw_db::DbError::NotFound) => return Err(ApiError::not_found("no such game")),
        Err(error) => return Err(ApiError::internal(error)),
    };
    if GameSource::parse(&game.source_kind) != Some(GameSource::Steam) {
        return Err(ApiError::Validation(
            "the game does not come from Steam".into(),
        ));
    }
    let catalogue = SteamCatalogue::from_state(&state)?;
    let outcome = catalogue
        .check_game(&game, &ServerOwnerSources::all())
        .await
        .map_err(|error| {
            tracing::warn!(%error, "Steam version check failed");
            ApiError::Coded {
                status: StatusCode::BAD_GATEWAY,
                code: "steam_unavailable",
                message: "Steam could not be reached or answered something unusable".into(),
            }
        })?;
    let (name, latest) = match outcome {
        CheckOutcome::NoBuild => ("no_build", game.latest_version),
        CheckOutcome::Unchanged => ("unchanged", game.latest_version),
        CheckOutcome::First(to) => ("first", to),
        CheckOutcome::Updated { to, .. } => ("updated", to),
    };
    Ok(Json(SteamCheckView {
        outcome: name,
        latest_version: latest,
    }))
}

struct FailureList;

impl ListSpec for FailureList {
    const SORT_FIELDS: &'static [&'static str] = &["app_id", "last_attempt_at", "failure_count"];
    const DEFAULT_SORT: &'static str = "last_attempt_at";
    const DEFAULT_DIR: SortDir = SortDir::Desc;
    const FILTER_KEYS: &'static [&'static str] = &["reason", "excluded"];
}

/// A Steam app the sync could not import.
#[derive(Debug, Serialize, ToSchema)]
pub struct FailureView {
    /// Steam app id.
    app_id: i64,
    /// Name Steam gave the app.
    name: String,
    /// `not_game`, `no_server`, `no_match`, `ambiguous` or `error`.
    reason: String,
    /// Failed attempts so far.
    failure_count: i32,
    /// When the last attempt failed.
    last_attempt_at: String,
    /// When an excluded app is tried again; null excludes it for good.
    #[schema(required = true)]
    next_recheck_at: Option<String>,
    /// The sync skips the app.
    excluded: bool,
}

impl From<SteamImportFailureRow> for FailureView {
    fn from(row: SteamImportFailureRow) -> Self {
        Self {
            app_id: row.app_id,
            name: row.name,
            reason: row.reason,
            failure_count: row.failure_count,
            last_attempt_at: row.last_attempt_at,
            next_recheck_at: row.next_recheck_at,
            excluded: row.excluded,
        }
    }
}

/// Steam apps the sync gave up on or is skipping.
///
/// Filters: `filter[reason]` (`not_game`, `no_server`, `no_match`, `ambiguous` or `error`) and
/// `filter[excluded]` (`true` or `false`). Sort by `last_attempt_at` (default, newest first),
/// `app_id` or `failure_count`. Needs `game.manage`.
#[utoipa::path(
    get,
    path = "/api/v1/catalogue/steam/failures",
    operation_id = "steam_failures_list",
    tag = "games",
    security(("session_cookie" = [])),
    params(ListDoc),
    responses(
        (status = 200, description = "A page of failures", body = ListPage<FailureView>),
        BadRequest,
        Unauthorized,
        Forbidden,
    ),
)]
async fn failures(
    State(state): State<AppState>,
    Authorized(_, _): Authorized<verb::GameManage>,
    query: ListQuery<FailureList>,
) -> Result<Json<ListPage<FailureView>>, ApiError> {
    let params = query.into_params();
    let reason = match params.filters.get("reason") {
        Some(v)
            if ["not_game", "no_server", "no_match", "ambiguous", "error"]
                .contains(&v.as_str()) =>
        {
            Some(v.clone())
        }
        Some(_) => {
            return Err(ApiError::Validation(
                "filter[reason]: unknown reason".into(),
            ));
        }
        None => None,
    };
    let excluded = match params.filters.get("excluded").map(String::as_str) {
        Some("true") => Some(true),
        Some("false") => Some(false),
        Some(_) => {
            return Err(ApiError::Validation(
                "filter[excluded]: must be true or false".into(),
            ));
        }
        None => None,
    };
    let query = FailureQuery {
        reason,
        excluded,
        sort: match params.sort {
            "app_id" => FailureSort::AppId,
            "failure_count" => FailureSort::FailureCount,
            _ => FailureSort::LastAttemptAt,
        },
        descending: params.dir == SortDir::Desc,
        offset: params.offset(),
        limit: params.limit(),
    };
    let (rows, total) = SqlSteamImportFailureRepo::new(state.db()?.clone())
        .list(&query)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(params.page_of(
        rows.into_iter().map(FailureView::from).collect(),
        total,
    )))
}

/// Forget a failed app, so the next sync looks at it again. Needs `game.manage`.
#[utoipa::path(
    delete,
    path = "/api/v1/catalogue/steam/failures/{app_id}",
    operation_id = "steam_failures_clear",
    tag = "games",
    security(("session_cookie" = [])),
    params(("app_id" = i64, Path, description = "Steam app id")),
    responses(
        (status = 204, description = "The entry is removed"),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn clear_failure(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::GameManage>,
    Path(app_id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let removed = SqlSteamImportFailureRepo::new(state.db()?.clone())
        .clear(app_id)
        .await
        .map_err(ApiError::internal)?;
    if !removed {
        return Err(ApiError::not_found("no such entry"));
    }
    state.auth.audit(
        AuditEvent::new("steam.failure_clear", audit_actor(&authz))
            .target("steam_app", app_id.to_string())
            .ip(ip.addr)
            .summary(format!("cleared Steam app {app_id}")),
    );
    Ok(StatusCode::NO_CONTENT)
}
