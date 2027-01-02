//! The games of the catalog under `/api/v1/catalog/builtins`: the list of what can be added
//! and the operations that add one or all of them.
//!
//! The catalog is the last copy the sync got, or the one compiled into the server when that is
//! newer. The list needs `game.view`; adding needs `game.manage`. A game that is added follows
//! its entry from the start.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use gw_db::repo::games::{GameManager, MANAGED_CATALOG};
use serde::{Deserialize, Serialize};
use utoipa::{OpenApi, ToSchema};

use super::auth::JsonBody;
use super::games::GameView;
use super::openapi::{BadRequest, Conflict, Forbidden, NotFound, Unauthorized};
use crate::app::AppState;
use crate::audit::AuditEvent;
use crate::catalog::add::{AddAllInput, JOB_NAME, Presence};
use crate::catalog::collection::CatalogGame;
use crate::catalog::images::StoredImages;
use crate::catalog::link::Links;
use crate::catalog::profiles::ProfileRules;
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::jobs::JobError;
use crate::rbac::catalog::Verb;
use crate::rbac::manage::audit_actor;
use crate::rbac::{Authorized, Policy, Routes, verb};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(list, add, add_all))]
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
        .post(
            "/v1/catalog/builtins/add-all",
            add_all,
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
    /// Somebody removed the game, so no sync adds it again.
    removed: bool,
    /// Lowest Java major version the game needs on the host, if it needs Java.
    #[schema(required = true)]
    java_min_major: Option<u16>,
    /// Where the license agreement the user must accept is published.
    #[schema(required = true)]
    eula_url: Option<String>,
}

impl BuiltinView {
    fn new(game: &CatalogGame, here: &Presence) -> Self {
        let own = here
            .game(game)
            .map(|(row, linked)| (row.id.clone(), linked));
        let removed = own.is_none() && here.removed_at(&game.link_target()).is_some();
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
            removed,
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
    let catalog = state.current_catalog().await?;
    let here = Presence::load(state.db()?)
        .await
        .map_err(ApiError::internal)?;
    let views = catalog
        .list()
        .iter()
        .map(|game| BuiltinView::new(game, &here));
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

/// What to add.
#[derive(Debug, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AddAllRequest {
    /// Add the games too that somebody removed here.
    #[serde(default)]
    include_removed: bool,
}

/// Answer of a started run.
#[derive(Debug, Serialize, ToSchema)]
pub struct AddAllStarted {
    /// Always `started`; the run holds the result or the error.
    status: &'static str,
    /// Id of the run; `GET /api/v1/jobs/runs/{id}` tells how it goes.
    run_id: String,
}

/// Add every game of the catalog that this server does not have, as a run of the job
/// `catalog.add_all`. Games that are here stay as they are, and a license is never accepted. While
/// the catalog is synced, the run waits for the end of that. 409 while such a run goes on. Needs
/// `game.manage`.
#[utoipa::path(
    post,
    path = "/api/v1/catalog/builtins/add-all",
    operation_id = "builtins_add_all",
    tag = "games",
    security(("session_cookie" = [])),
    request_body = AddAllRequest,
    responses(
        (status = 202, description = "The run started", body = AddAllStarted),
        BadRequest,
        Unauthorized,
        Forbidden,
        Conflict,
    ),
)]
async fn add_all(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::GameManage>,
    JsonBody(body): JsonBody<AddAllRequest>,
) -> Result<(StatusCode, Json<AddAllStarted>), ApiError> {
    let input = serde_json::to_value(AddAllInput {
        include_removed: body.include_removed,
    })
    .map_err(ApiError::internal)?;
    let started = state
        .jobs()?
        .trigger_with(JOB_NAME, authz.account_id(), input)
        .await;
    let run_id = match started {
        Ok(run_id) => run_id,
        Err(JobError::AlreadyRunning) => {
            return Err(ApiError::Conflict(
                "the games of the catalog are being added already".into(),
            ));
        }
        Err(error) => return Err(error.into()),
    };
    let removed = if body.include_removed {
        ", with the removed ones"
    } else {
        ""
    };
    state.auth.audit(
        AuditEvent::new("game.add_all", audit_actor(&authz))
            .ip(ip.addr)
            .summary(format!(
                "asked for all games of the catalog{removed}, run {run_id}"
            )),
    );
    Ok((
        StatusCode::ACCEPTED,
        Json(AddAllStarted {
            status: "started",
            run_id,
        }),
    ))
}
