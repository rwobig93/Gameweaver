//! Linking a game to its catalog entry under `/api/v1/games/{id}/catalog-link`.
//!
//! Needs `game.manage`, like every change of a game. Linking also needs `settings.manage` when
//! the local differences it moves to a shared profile hold a part only an admin may write.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use gw_db::DbError;
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::{IntoParams, OpenApi, ToSchema};

use super::auth::JsonBody;
use super::openapi::{BadRequest, Conflict, Forbidden, NotFound, Unauthorized};
use crate::app::AppState;
use crate::audit::AuditEvent;
use crate::catalog::link::{Cause, LinkTarget, Links, Outcome, target_for};
use crate::catalog::profiles::{ProfileRules, authorize_overlay};
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::catalog::Verb;
use crate::rbac::manage::audit_actor;
use crate::rbac::{Authorized, Authz, Invalidation, Policy, Routes, verb};
use crate::servers::service::scope_of;

/// Most servers without a port that an answer names.
const MAX_SERVERS_LISTED: usize = 200;

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(preview, link, unlink))]
pub(super) struct Doc;

/// Routes that link games to the catalog.
pub fn routes() -> Routes {
    Routes::new()
        .get(
            "/v1/games/{id}/catalog-link/preview",
            preview,
            Policy::Global(Verb::GameManage),
        )
        .post(
            "/v1/games/{id}/catalog-link",
            link,
            Policy::Global(Verb::GameManage),
        )
        .delete(
            "/v1/games/{id}/catalog-link",
            unlink,
            Policy::Global(Verb::GameManage),
        )
}

/// A local difference that no profile can keep.
#[derive(Debug, Serialize, ToSchema)]
struct NotMovedView {
    /// Where it is, for example `resources.world.path_linux`.
    location: String,
    /// What applies instead.
    message: String,
}

/// A server without a port its game needs from now on.
#[derive(Debug, Serialize, ToSchema)]
struct MissingPortsView {
    /// The server.
    server_id: String,
    /// Its name.
    server_name: String,
    /// The roles without a port: `game`, `peer`, `query` or `rcon`.
    roles: Vec<&'static str>,
}

/// What linking a game does.
#[derive(Debug, Serialize, ToSchema)]
struct CatalogLinkView {
    /// Id of the catalog entry.
    entry_id: String,
    /// Name of the game in the catalog.
    entry_name: String,
    /// Version of the default profile this describes; 0 when the game has none.
    default_version: i64,
    /// The local differences, as the document of the new shared profile; null when there are
    /// none.
    #[schema(required = true)]
    moved: Option<Value>,
    /// Why moving them needs `settings.manage`; empty when it does not.
    admin_reasons: Vec<String>,
    /// The new shared profile; null before linking and when there are no differences.
    #[schema(required = true)]
    shared_profile_id: Option<String>,
    /// Servers of the game.
    servers: usize,
    /// Servers without a shared profile, which get the new one.
    servers_assigned: usize,
    /// Existing shared and server profiles that change so their servers keep their
    /// configuration.
    profiles_changed: usize,
    /// Servers whose configuration gets problems it did not have before.
    servers_with_new_issues: usize,
    /// Servers that need a port the entry adds and whose host has none free in its port ranges.
    /// The others get theirs with the link.
    servers_missing_ports: usize,
    /// Those of them the caller can see, at most 200.
    missing_ports: Vec<MissingPortsView>,
    /// Where the game looks for its files somewhere else from now on, or that it comes from another
    /// Steam branch. The files of existing servers are not moved.
    paths_changed: Vec<String>,
    /// Differences that are lost.
    not_moved: Vec<NotMovedView>,
}

impl CatalogLinkView {
    fn new(authz: &Authz, target: &LinkTarget, outcome: Outcome) -> Result<Self, ApiError> {
        Ok(Self {
            entry_id: target.entry.id.clone(),
            entry_name: target.entry.game.name.clone(),
            default_version: outcome.default_version,
            admin_reasons: outcome
                .moved
                .iter()
                .flat_map(|overlay| overlay.admin_changes(None))
                .map(|reason| reason.to_string())
                .collect(),
            moved: outcome
                .moved
                .as_ref()
                .map(serde_json::to_value)
                .transpose()
                .map_err(ApiError::internal)?,
            shared_profile_id: outcome.shared_profile_id,
            servers: outcome.servers,
            servers_assigned: outcome.servers_assigned,
            profiles_changed: outcome.profiles_changed,
            servers_with_new_issues: outcome.servers_with_new_issues.len(),
            servers_missing_ports: outcome.missing_ports.len(),
            missing_ports: outcome
                .missing_ports
                .into_iter()
                .filter(|m| {
                    authz
                        .authorize(Verb::ServerView, Some(&scope_of(&m.server)))
                        .is_ok()
                })
                .take(MAX_SERVERS_LISTED)
                .map(|m| MissingPortsView {
                    server_id: m.server.id,
                    server_name: m.server.name,
                    roles: m.roles,
                })
                .collect(),
            paths_changed: outcome.paths_changed,
            not_moved: outcome
                .not_moved
                .into_iter()
                .map(|d| NotMovedView {
                    location: d.location,
                    message: d.message,
                })
                .collect(),
        })
    }
}

async fn find(state: &AppState, id: &str) -> Result<GameRow, ApiError> {
    match SqlGameRepo::new(state.db()?.clone()).get(id).await {
        Ok(row) => Ok(row),
        Err(DbError::NotFound) => Err(ApiError::not_found("no such game")),
        Err(e) => Err(ApiError::internal(e)),
    }
}

fn links(state: &AppState) -> Result<Links, ApiError> {
    let settings = state.settings()?;
    let rules = ProfileRules::from_settings(settings)?;
    Ok(Links::new(state.db()?, rules).with_settings(Some(settings)))
}

/// Which entry to preview.
#[derive(Debug, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
struct PreviewQuery {
    /// Catalog entry; by default the one the game followed until it was unlinked, else the one
    /// with its Steam server app or slug.
    entry_id: Option<String>,
}

/// What linking a game to its catalog entry would do. Nothing is written. 404 when the catalog
/// has no entry for the game. Needs `game.manage`.
#[utoipa::path(
    get,
    path = "/api/v1/games/{id}/catalog-link/preview",
    operation_id = "games_catalog_link_preview",
    tag = "games",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Game id"), PreviewQuery),
    responses(
        (status = 200, description = "What would change", body = CatalogLinkView),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn preview(
    State(state): State<AppState>,
    Authorized(authz, _): Authorized<verb::GameManage>,
    Path(id): Path<String>,
    Query(query): Query<PreviewQuery>,
) -> Result<Json<CatalogLinkView>, ApiError> {
    let game = find(&state, &id).await?;
    let former = SqlGameRepo::new(state.db()?.clone()).former().await;
    let mut former = former.map_err(ApiError::internal)?.into_iter();
    let former = former
        .find(|(of, _)| *of == game.id)
        .map(|(_, entry)| entry);
    let target = target_for(
        &*state.current_catalog().await?,
        &game,
        query.entry_id.as_deref(),
        former.as_ref(),
    )?;
    let outcome = links(&state)?
        .replace_default(
            &game,
            &target,
            Cause::Link {
                owner: None,
                unasked: false,
                edited: true,
            },
            true,
            Box::new(|_| Ok(())),
        )
        .await?;
    CatalogLinkView::new(&authz, &target, outcome).map(Json)
}

/// What to link to.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct CatalogLinkRequest {
    /// Entry from the preview.
    entry_id: String,
    /// `default_version` from the preview; 409 when the default profile changed since.
    default_version: i64,
}

/// Link a game to its catalog entry. The entry's definition becomes the default profile, which
/// is read only from then on. What the old default profile said differently moves to a new
/// shared profile for the servers that have none, and into the existing shared profiles of the
/// game. Needs `game.manage`, and `settings.manage` when the differences hold a part only an
/// admin may write.
#[utoipa::path(
    post,
    path = "/api/v1/games/{id}/catalog-link",
    operation_id = "games_catalog_link",
    tag = "games",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Game id")),
    request_body = CatalogLinkRequest,
    responses(
        (status = 200, description = "What changed", body = CatalogLinkView),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn link(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::GameManage>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody<CatalogLinkRequest>,
) -> Result<Json<CatalogLinkView>, ApiError> {
    let game = find(&state, &id).await?;
    let target = target_for(
        &*state.current_catalog().await?,
        &game,
        Some(&body.entry_id),
        None,
    )?;
    let actor = authz.clone();
    let expected = body.default_version;
    let outcome = links(&state)?
        .replace_default(
            &game,
            &target,
            Cause::Link {
                owner: authz.account_id().map(str::to_owned),
                unasked: false,
                edited: true,
            },
            false,
            Box::new(move |outcome| {
                if outcome.default_version != expected {
                    return Err(ApiError::Conflict(
                        "the default profile changed since the preview; look at it again".into(),
                    ));
                }
                match &outcome.moved {
                    Some(overlay) => authorize_overlay(&actor, overlay, None),
                    None => Ok(()),
                }
            }),
        )
        .await?;
    state.rbac.cache.invalidate(&Invalidation::All);
    state.game_images.request_run();
    state.auth.audit(
        AuditEvent::new("game.catalog_link", audit_actor(&authz))
            .target("game", &game.id)
            .ip(ip.addr)
            .summary(format!(
                "linked {} to the catalog entry {}; {} profiles changed, {} servers got the \
                 shared profile with the local changes",
                crate::audit::summary::label(&game.name),
                target.entry.id,
                outcome.profiles_changed,
                outcome.servers_assigned
            )),
    );
    CatalogLinkView::new(&authz, &target, outcome).map(Json)
}

/// Unlink a game from the catalog. Its default profile stays as it is and can be edited again;
/// it gets no more catalog updates. Needs `game.manage`.
#[utoipa::path(
    delete,
    path = "/api/v1/games/{id}/catalog-link",
    operation_id = "games_catalog_unlink",
    tag = "games",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Game id")),
    responses(
        (status = 204, description = "The game is local"),
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn unlink(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::GameManage>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let game = find(&state, &id).await?;
    let was = links(&state)?.unlink(&game.id).await?;
    state.auth.audit(
        AuditEvent::new("game.catalog_unlink", audit_actor(&authz))
            .target("game", &game.id)
            .ip(ip.addr)
            .summary(format!(
                "unlinked {} from the {} entry {}",
                crate::audit::summary::label(&game.name),
                was.managed_by,
                was.catalog_entry_id.unwrap_or_default()
            )),
    );
    Ok(StatusCode::NO_CONTENT)
}
