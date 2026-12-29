//! Built-in games under `/api/v1/catalog/builtins`: the list of games compiled into the
//! server and the operation that adds one to the catalog.
//!
//! The list needs `game.view`; adding needs `game.manage`. Adding writes the game, its
//! default profile and its version check in one transaction.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use gw_db::repo::games::{GameManager, GameQuery, GameRepo, GameSort, SqlGameRepo};
use serde::Serialize;
use utoipa::{OpenApi, ToSchema};

use super::games::GameView;
use super::openapi::{Conflict, Forbidden, NotFound, Unauthorized};
use crate::app::AppState;
use crate::audit::AuditEvent;
use crate::catalog::builtin::{BuiltinGame, Builtins};
use crate::catalog::images::StoredImages;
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

/// A built-in game and whether the catalog has it already.
#[derive(Debug, Serialize, ToSchema)]
pub struct BuiltinView {
    /// Stable id of the built-in; send it to the add operation.
    id: String,
    /// Slug the game gets in the catalog.
    slug: String,
    /// Name shown in the UI.
    name: String,
    /// Free text.
    description: String,
    /// Whether a game with this slug is in the catalog.
    added: bool,
    /// Lowest Java major version the game needs on the host, if it needs Java.
    #[schema(required = true)]
    java_min_major: Option<u16>,
    /// Where the license agreement the user must accept is published.
    #[schema(required = true)]
    eula_url: Option<String>,
}

impl BuiltinView {
    fn new(game: &BuiltinGame, added: bool) -> Self {
        Self {
            id: game.id().to_owned(),
            slug: game.info().slug.clone(),
            name: game.info().name.clone(),
            description: game.info().description.clone(),
            added,
            java_min_major: game.requires().and_then(|r| r.java_min_major),
            eula_url: game.eula().map(|e| e.url.clone()),
        }
    }
}

pub(super) fn builtins() -> Result<Builtins, ApiError> {
    Builtins::load().map_err(ApiError::internal)
}

/// Whether the catalog has a game with `slug`.
async fn slug_taken(repo: &SqlGameRepo, slug: &str) -> Result<bool, ApiError> {
    let (rows, _) = repo
        .list(&GameQuery {
            q: Some(slug.to_owned()),
            source_kind: None,
            windows: false,
            linux: false,
            ids: None,
            sort: GameSort::Name,
            descending: false,
            offset: 0,
            limit: 500,
        })
        .await
        .map_err(ApiError::internal)?;
    Ok(rows.iter().any(|g| g.slug == slug))
}

/// The games compiled into the server, with whether each is in the catalog already. Needs
/// `game.view`.
#[utoipa::path(
    get,
    path = "/api/v1/catalog/builtins",
    operation_id = "builtins_list",
    tag = "games",
    security(("session_cookie" = [])),
    responses(
        (status = 200, description = "The built-in games", body = Vec<BuiltinView>),
        Unauthorized,
        Forbidden,
    ),
)]
async fn list(State(state): State<AppState>) -> Result<Json<Vec<BuiltinView>>, ApiError> {
    let repo = SqlGameRepo::new(state.db()?.clone());
    let mut out = Vec::new();
    for game in builtins()?.list() {
        let added = slug_taken(&repo, &game.info().slug).await?;
        out.push(BuiltinView::new(game, added));
    }
    Ok(Json(out))
}

/// Add a built-in game: the game, its default profile and its version check. 409 when the slug
/// is taken, 404 for an unknown id. The license the game names is never accepted here. Needs
/// `game.manage`.
#[utoipa::path(
    post,
    path = "/api/v1/catalog/builtins/{id}",
    operation_id = "builtins_add",
    tag = "games",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Built-in id")),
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
    let row = builtins()?
        .add(state.db()?, &rules, &id, by.as_deref())
        .await?;
    state.auth.audit(
        AuditEvent::new("game.add_builtin", audit_actor(&authz))
            .target("game", &row.id)
            .ip(ip.addr)
            .summary(format!(
                "added the built-in game {}",
                crate::audit::summary::label(&row.name)
            )),
    );
    Ok((
        StatusCode::CREATED,
        Json(GameView::new(
            row,
            &StoredImages::default(),
            GameManager::local(),
        )),
    ))
}
