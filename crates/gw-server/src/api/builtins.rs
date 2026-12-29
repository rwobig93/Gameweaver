//! The games of the catalog under `/api/v1/catalog/builtins`: the list of what can be added
//! and the operation that adds one.
//!
//! The catalog is the last copy the sync got, or the one compiled into the server when that is
//! newer. The list needs `game.view`; adding needs `game.manage`. A game that is added follows
//! its entry from the start.

use std::collections::HashMap;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use gw_db::repo::games::{GameManager, MANAGED_CATALOG, SqlGameRepo};
use serde::Serialize;
use utoipa::{OpenApi, ToSchema};

use super::games::GameView;
use super::openapi::{Conflict, Forbidden, NotFound, Unauthorized};
use crate::app::AppState;
use crate::audit::AuditEvent;
use crate::catalog::collection::CatalogGame;
use crate::catalog::games::every_game;
use crate::catalog::images::StoredImages;
use crate::catalog::link::Links;
use crate::catalog::profiles::ProfileRules;
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::catalog::Verb;
use crate::rbac::manage::audit_actor;
use crate::rbac::{Authorized, Policy, Routes, verb};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(list, add))]
pub(super) struct Doc;

/// Routes of the built-in games.
pub fn routes() -> Routes {
    Routes::new()
        .get("/v1/catalog/builtins", list, Policy::Global(Verb::GameView))
        .post(
            "/v1/catalog/builtins/{id}",
            add,
            Policy::Global(Verb::GameManage),
        )
}

/// A game of the catalog and whether this server has it already.
#[derive(Debug, Serialize, ToSchema)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent facts of an entry"
)]
pub struct BuiltinView {
    /// Stable id of the entry; send it to the add operation.
    id: String,
    /// Slug the game gets.
    slug: String,
    /// Name shown in the UI.
    name: String,
    /// Free text.
    description: String,
    /// `steam` or `manual`.
    source_kind: &'static str,
    /// Steam app id of the dedicated server; null for manual games.
    #[schema(required = true)]
    steam_server_app_id: Option<i64>,
    /// Servers can be created on Windows hosts.
    supports_windows: bool,
    /// Servers can be created on Linux hosts.
    supports_linux: bool,
    /// Somebody ran a server with this entry; the settings of one that nobody ran may be wrong.
    tested: bool,
    /// Lowest Woven version a host needs for it.
    min_woven_version: String,
    /// Whether this server has the game: one with this slug or Steam server app, or one that
    /// follows the entry.
    added: bool,
    /// That game; null when there is none.
    #[schema(required = true)]
    game_id: Option<String>,
    /// It follows the entry.
    linked: bool,
    /// Lowest Java major version the game needs on the host, if it needs Java.
    #[schema(required = true)]
    java_min_major: Option<u16>,
    /// Where the license agreement the user must accept is published.
    #[schema(required = true)]
    eula_url: Option<String>,
}

impl BuiltinView {
    fn new(game: &CatalogGame, own: Option<(String, bool)>) -> Self {
        let (game_id, linked) = own.map_or((None, false), |(id, linked)| (Some(id), linked));
        Self {
            id: game.id().to_owned(),
            slug: game.info().slug.clone(),
            name: game.info().name.clone(),
            description: game.info().description.clone(),
            source_kind: game.entry().source().as_str(),
            steam_server_app_id: game.entry().steam_server_app_id,
            supports_windows: game.info().supports_windows,
            supports_linux: game.info().supports_linux,
            tested: game.tested(),
            min_woven_version: game.min_woven().to_string(),
            added: game_id.is_some(),
            game_id,
            linked,
            java_min_major: game.requires().and_then(|r| r.java_min_major),
            eula_url: game.eula().map(|e| e.url.clone()),
        }
    }
}

/// The games of the catalog, with whether this server has each already. Needs `game.view`.
#[utoipa::path(
    get,
    path = "/api/v1/catalog/builtins",
    operation_id = "builtins_list",
    tag = "games",
    security(("session_cookie" = [])),
    responses(
        (status = 200, description = "The games of the catalog", body = Vec<BuiltinView>),
        Unauthorized,
        Forbidden,
    ),
)]
async fn list(State(state): State<AppState>) -> Result<Json<Vec<BuiltinView>>, ApiError> {
    let repo = SqlGameRepo::new(state.db()?.clone());
    let catalog = state.current_catalog().await?;
    let games = every_game(&repo).await.map_err(ApiError::internal)?;
    let followed: HashMap<String, String> = Links::managers(state.db()?)
        .await?
        .into_iter()
        .filter(|(_, m)| m.managed_by == MANAGED_CATALOG)
        .filter_map(|(id, m)| Some((m.catalog_entry_id?, id)))
        .collect();
    let mut by_slug = HashMap::new();
    let mut by_app = HashMap::new();
    for game in &games {
        by_slug.insert(game.slug.as_str(), &game.id);
        if let Some(app) = game.steam_server_app_id {
            by_app.insert(app, &game.id);
        }
    }
    let views = catalog.list().iter().map(|game| {
        let own = match followed.get(game.id()) {
            Some(id) => Some((id.clone(), true)),
            None => game
                .entry()
                .steam_server_app_id
                .and_then(|app| by_app.get(&app))
                .or_else(|| by_slug.get(game.info().slug.as_str()))
                .map(|id| ((*id).clone(), false)),
        };
        BuiltinView::new(game, own)
    });
    Ok(Json(views.collect()))
}

/// Add a game of the catalog: the game, its default profile and its version check. It follows its
/// entry from then on. 409 when the slug is taken, 404 for an unknown id. The license the
/// game names is never accepted here. Needs `game.manage`.
#[utoipa::path(
    post,
    path = "/api/v1/catalog/builtins/{id}",
    operation_id = "builtins_add",
    tag = "games",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Entry id")),
    responses(
        (status = 201, description = "The new game", body = GameView),
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn add(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::GameManage>,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<GameView>), ApiError> {
    let rules = ProfileRules::from_settings(state.settings()?)?;
    let by = authz.account_id().map(str::to_owned);
    let catalog = state.current_catalog().await?;
    let entry = catalog
        .get(&id)
        .ok_or_else(|| ApiError::not_found("the catalog has no such game"))?;
    let row = Links::new(state.db()?, rules)
        .add(&entry.link_target(), by.as_deref())
        .await?;
    let manager = GameManager::linked(MANAGED_CATALOG, entry.id());
    state.game_images.request_run();
    state.auth.audit(
        AuditEvent::new("game.add_builtin", audit_actor(&authz))
            .target("game", &row.id)
            .ip(ip.addr)
            .summary(format!(
                "added {} from the catalog",
                crate::audit::summary::label(&row.name)
            )),
    );
    Ok((
        StatusCode::CREATED,
        Json(GameView::new(row, &StoredImages::default(), manager)),
    ))
}
