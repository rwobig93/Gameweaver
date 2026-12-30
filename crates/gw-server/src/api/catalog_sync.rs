//! The state of the game catalog under `/api/v1/catalog/status` and the updates that wait under
//! `/api/v1/catalog/updates`.
//!
//! The status needs `settings.manage`, like the settings it is about. The updates need
//! `game.manage`; servers the caller cannot see are counted, not named. The sync itself is the
//! job `catalog.sync`, which the jobs API starts.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use gw_db::DbError;
use gw_db::repo::catalog::{CatalogRepo, SqlCatalogRepo};
use gw_db::repo::game_servers::{GameServerRepo, SqlGameServerRepo};
use gw_db::repo::games::{GameRepo, GameRow, MANAGED_CATALOG, SqlGameRepo};
use serde::{Deserialize, Serialize};
use utoipa::{OpenApi, ToSchema};

use super::auth::JsonBody;
use super::openapi::{BadRequest, Conflict, Forbidden, NotFound, Unauthorized};
use crate::app::AppState;
use crate::audit::AuditEvent;
use crate::audit::summary::label;
use crate::catalog::link::{Cause, entry_of};
use crate::catalog::repo_sync::apply::{Applier, Attempt, HELD_CODE, HeldDetail, HeldReason};
use crate::catalog::repo_sync::fetch::Site;
use crate::catalog::repo_sync::state::{Status, SyncState};
use crate::catalog::repo_sync::store::Selection;
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::catalog::Verb;
use crate::rbac::manage::audit_actor;
use crate::rbac::{Authorized, Authz, Policy, Routes, verb};
use crate::servers::service::scope_of;

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(status, updates, accept))]
pub(super) struct Doc;

/// Routes of the catalog sync.
pub fn routes() -> Routes {
    Routes::new()
        .get(
            "/v1/catalog/status",
            status,
            Policy::Global(Verb::SettingsManage),
        )
        .get(
            "/v1/catalog/updates",
            updates,
            Policy::Global(Verb::GameManage),
        )
        .post(
            "/v1/games/{id}/catalog-update",
            accept,
            Policy::Global(Verb::GameManage),
        )
}

/// What one address of the catalog last answered.
#[derive(Debug, Serialize, ToSchema)]
struct CatalogSiteView {
    /// The address.
    site: Site,
    /// When it was last asked.
    #[schema(required = true)]
    checked_at: Option<String>,
    /// Number of the publish it had; 0 when none.
    sequence: u64,
    /// When that was made.
    #[schema(required = true)]
    created_at: Option<String>,
    /// Why it gave nothing usable; empty when it did.
    error: String,
}

/// An entry this server does not use.
#[derive(Debug, Serialize, ToSchema)]
struct CatalogSkippedView {
    /// The entry.
    entry: String,
    /// Why.
    reason: String,
}

/// The game catalog of this server.
#[derive(Debug, Serialize, ToSchema)]
struct CatalogStatusView {
    /// How the last run of the sync ended.
    status: Status,
    /// The same in words.
    message: String,
    /// When it last ran.
    #[schema(required = true)]
    last_run_at: Option<String>,
    /// When a run last found a usable catalog.
    #[schema(required = true)]
    last_success_at: Option<String>,
    /// Runs without one since then.
    failures: u32,
    /// The catalog in use is the one compiled into the server.
    built_in: bool,
    /// The address the catalog in use came from; null for the built-in one.
    #[schema(required = true)]
    used_site: Option<Site>,
    /// Number of the publish in use; 0 when it has none.
    sequence: u64,
    /// When it was made.
    #[schema(required = true)]
    created_at: Option<String>,
    /// Commit of its files; empty when unknown.
    commit: String,
    /// Key that signed it; empty for the built-in one and an unsigned one.
    key_id: String,
    /// Games in it.
    games: usize,
    /// Entries this server does not use.
    skipped: Vec<CatalogSkippedView>,
    /// The addresses that were asked.
    sites: Vec<CatalogSiteView>,
}

/// The game catalog in use and how the last sync went. Needs `settings.manage`.
#[utoipa::path(
    get,
    path = "/api/v1/catalog/status",
    operation_id = "catalog_status",
    tag = "games",
    security(("session_cookie" = [])),
    responses(
        (status = 200, description = "The state", body = CatalogStatusView),
        Unauthorized,
        Forbidden,
    ),
)]
async fn status(State(state): State<AppState>) -> Result<Json<CatalogStatusView>, ApiError> {
    let selection = Selection::of(state.settings.as_deref());
    let sync = SyncState::load(state.db()?)
        .await
        .map_err(ApiError::internal)?;
    let catalog = state.current_catalog().await?;
    let edition = catalog.edition();
    let built_in = edition.digest.is_empty();
    // What an earlier source answered says nothing about the one chosen now.
    let sync = match selection.scope() {
        Some(scope) => sync.for_scope(&scope),
        None => sync,
    };
    Ok(Json(CatalogStatusView {
        status: sync.status,
        message: sync.message,
        last_run_at: sync.last_run_at,
        last_success_at: sync.last_success_at,
        failures: sync.failures,
        built_in,
        used_site: sync.used.filter(|_| !built_in),
        sequence: edition.sequence,
        created_at: edition.created_at.map(|t| t.to_string()),
        commit: edition.commit.clone(),
        key_id: edition.key_id.clone(),
        games: catalog.list().len(),
        skipped: catalog
            .skipped()
            .iter()
            .map(|s| CatalogSkippedView {
                entry: s.entry.clone(),
                reason: s.reason.clone(),
            })
            .collect(),
        sites: sync
            .sites
            .into_iter()
            .filter(|(site, _)| selection.asks(*site))
            .map(|(site, known)| CatalogSiteView {
                site,
                checked_at: known.checked_at,
                sequence: known.sequence,
                created_at: known.created_at.map(|t| t.to_string()),
                error: known.error,
            })
            .collect(),
    }))
}

/// A catalog update that was not applied.
#[derive(Debug, Serialize, ToSchema)]
struct CatalogUpdateView {
    /// The game.
    game_id: String,
    /// Its name.
    game_name: String,
    /// Names the version of the entry that waits; send it to accept the update.
    digest: String,
    /// Why it waits. Only `paths_changed` can be accepted; the others go away when their cause
    /// does.
    reason: HeldReason,
    /// Since when it waits.
    #[schema(required = true)]
    held_at: Option<String>,
    /// What stands in the way, for the servers the caller can see.
    details: Vec<HeldDetail>,
    /// Servers with problems that the caller cannot see.
    hidden_servers: usize,
}

/// Keep the details of the servers `authz` may see and count the others.
async fn visible(
    servers: &SqlGameServerRepo,
    authz: &Authz,
    details: Vec<HeldDetail>,
) -> Result<(Vec<HeldDetail>, usize), ApiError> {
    let (mut shown, mut hidden) = (Vec::new(), 0);
    for mut detail in details {
        let Some(id) = &detail.server_id else {
            shown.push(detail);
            continue;
        };
        match servers.get(id).await {
            Ok(row) => {
                let scope = scope_of(&row);
                if authz.authorize(Verb::ServerView, Some(&scope)).is_ok() {
                    detail.server_name = row.name;
                    shown.push(detail);
                } else {
                    hidden += 1;
                }
            }
            Err(DbError::NotFound) => {}
            Err(error) => return Err(ApiError::internal(error)),
        }
    }
    Ok((shown, hidden))
}

/// The catalog updates that were not applied, with the reason. The sync tries them again with
/// every run. Needs `game.manage`.
#[utoipa::path(
    get,
    path = "/api/v1/catalog/updates",
    operation_id = "catalog_updates",
    tag = "games",
    security(("session_cookie" = [])),
    responses(
        (status = 200, description = "The updates that wait", body = Vec<CatalogUpdateView>),
        Unauthorized,
        Forbidden,
    ),
)]
async fn updates(
    State(state): State<AppState>,
    Authorized(authz, _): Authorized<verb::GameManage>,
) -> Result<Json<Vec<CatalogUpdateView>>, ApiError> {
    let db = state.db()?;
    let (games, servers) = (
        SqlGameRepo::new(db.clone()),
        SqlGameServerRepo::new(db.clone()),
    );
    let mut out = Vec::new();
    for row in SqlCatalogRepo::new(db.clone())
        .games()
        .await
        .map_err(ApiError::internal)?
    {
        let Some(reason) = HeldReason::parse(&row.held_reason) else {
            continue;
        };
        let game = match games.get(&row.game_id).await {
            Ok(game) => game,
            Err(DbError::NotFound) => continue,
            Err(error) => return Err(ApiError::internal(error)),
        };
        let details = serde_json::from_str(&row.held_details).map_err(ApiError::internal)?;
        let (details, hidden_servers) = visible(&servers, &authz, details).await?;
        out.push(CatalogUpdateView {
            game_id: game.id,
            game_name: game.name,
            digest: row.held_digest,
            reason,
            held_at: row.held_at,
            details,
            hidden_servers,
        });
    }
    out.sort_by(|a, b| a.game_name.cmp(&b.game_name));
    Ok(Json(out))
}

/// The update to accept.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct AcceptCatalogUpdate {
    /// `digest` of the update that waits; 409 when the catalog has another one by now.
    digest: String,
}

async fn find(repo: &SqlGameRepo, id: &str) -> Result<GameRow, ApiError> {
    match repo.get(id).await {
        Ok(row) => Ok(row),
        Err(DbError::NotFound) => Err(ApiError::not_found("no such game")),
        Err(e) => Err(ApiError::internal(e)),
    }
}

/// Apply a catalog update that waits because the game keeps its files somewhere else from now
/// on. The files of existing servers are not moved. 409 when nothing waits, and
/// `catalog_update_held` when the update has other problems. Needs `game.manage`.
#[utoipa::path(
    post,
    path = "/api/v1/games/{id}/catalog-update",
    operation_id = "games_catalog_update",
    tag = "games",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Game id")),
    request_body = AcceptCatalogUpdate,
    responses(
        (status = 204, description = "The game has the new entry"),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn accept(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::GameManage>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody<AcceptCatalogUpdate>,
) -> Result<StatusCode, ApiError> {
    let db = state.db()?;
    let games = SqlGameRepo::new(db.clone());
    let game = find(&games, &id).await?;
    let held = SqlCatalogRepo::new(db.clone())
        .game(&game.id)
        .await
        .map_err(ApiError::internal)?
        .filter(|row| !row.held_digest.is_empty())
        .ok_or_else(|| ApiError::Conflict("no catalog update waits for this game".into()))?;
    let changed = || {
        ApiError::Conflict("the catalog has another version of the entry; look at it again".into())
    };
    if held.held_digest != body.digest {
        return Err(changed());
    }
    let catalog = state.current_catalog().await?;
    let manager = games.manager(&game.id).await.map_err(ApiError::internal)?;
    let entry = if manager.managed_by == MANAGED_CATALOG {
        manager
            .catalog_entry_id
            .as_deref()
            .and_then(|id| catalog.get(id))
    } else {
        entry_of(&catalog, &game)
    }
    .filter(|entry| entry.digest() == body.digest)
    .ok_or_else(changed)?;
    let applier = Applier::new(db, state.settings.as_deref(), &state.auth)?;
    let cause = if manager.is_linked() {
        Cause::Update
    } else {
        let (untouched, _) = applier
            .untouched(&game, entry)
            .await
            .map_err(ApiError::internal)?;
        Cause::Link {
            owner: None,
            unasked: true,
            edited: !untouched,
        }
    };
    let attempt = applier
        .attempt(&game, &entry.link_target(), cause, None, true)
        .await?;
    if let Attempt::Held(held) = attempt {
        return Err(ApiError::Coded {
            status: StatusCode::CONFLICT,
            code: HELD_CODE,
            message: held
                .details
                .first()
                .and_then(|d| d.problems.first())
                .map_or_else(
                    || "the update has other problems".to_owned(),
                    |problem| format!("the update has other problems, such as: {problem}"),
                ),
        });
    }
    state.auth.audit(
        AuditEvent::new("game.catalog_update", audit_actor(&authz))
            .target("game", &game.id)
            .ip(ip.addr)
            .summary(format!(
                "accepted the update of {} from the catalog entry {}, which moves files",
                label(&game.name),
                entry.id()
            )),
    );
    state.game_images.request_run();
    Ok(StatusCode::NO_CONTENT)
}
