//! The game catalog under `/api/v1/games`.
//!
//! Reading needs `game.view`, changing needs `game.manage`; both are global verbs. A game is
//! installed from Steam or from files the owner supplies (manual); only Steam games need Steam
//! ids. An image link an admin sets must be `https` on a host of `ui.allowed_image_hosts`; the
//! server fetches it once and serves its own copy. Files are uploaded in `game_images`.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use gw_db::DbError;
use gw_db::repo::catalog_dismissed::{DismissedRepo, DismissedRow, EntryKeys, SqlDismissedRepo};
use gw_db::repo::game_images::{GameImageRepo, SqlGameImageRepo};
use gw_db::repo::games::{
    GameManager, GameQuery, GameRepo, GameRow, GameSort, GameVersionRow, MANAGED_CATALOG,
    SqlGameRepo,
};
use serde::{Deserialize, Serialize};
use utoipa::{OpenApi, ToSchema};

use super::auth::JsonBody;
use super::game_images::{GameImageView, SavedGame, with_image, with_images};
use super::list::{ListDoc, ListPage, ListQuery, ListSpec, SortDir};
use super::openapi::{BadRequest, Conflict, Forbidden, NotFound, Unauthorized};
use crate::app::AppState;
use crate::audit::AuditEvent;
use crate::auth::{now, timestamp};
use crate::catalog::details::{Details, Origins};
use crate::catalog::games::{
    GameUsages, ImagePolicy, Slug, clean_description, clean_name, list_from_json, list_json,
    store_url,
};
use crate::catalog::images::{ImageKind, StoredImages};
use crate::catalog::profiles::entry_decides;
use crate::catalog::source::GameSource;
use crate::catalog::systems::{Systems, system_in_use};
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::catalog::Verb;
use crate::rbac::manage::audit_actor;
use crate::rbac::{Authorized, Policy, Routes, verb};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(list, get_one, create, patch, delete, versions))]
pub(super) struct Doc;

/// Routes of the game catalog.
pub fn routes() -> Routes {
    Routes::new()
        .get("/v1/games", list, Policy::Global(Verb::GameView))
        .post("/v1/games", create, Policy::Global(Verb::GameManage))
        .get("/v1/games/{id}", get_one, Policy::Global(Verb::GameView))
        .patch("/v1/games/{id}", patch, Policy::Global(Verb::GameManage))
        .delete("/v1/games/{id}", delete, Policy::Global(Verb::GameManage))
        .get(
            "/v1/games/{id}/versions",
            versions,
            Policy::Global(Verb::GameView),
        )
}

struct GameList;

impl ListSpec for GameList {
    const SORT_FIELDS: &'static [&'static str] = &["name", "created_at", "updated_at", "source"];
    const DEFAULT_SORT: &'static str = "name";
    const FILTER_KEYS: &'static [&'static str] = &["source", "os", "has_servers"];
}

/// A game.
#[derive(Debug, Serialize, ToSchema)]
pub struct GameView {
    /// Game id.
    id: String,
    /// Name shown in the UI.
    name: String,
    /// Unique URL-safe name.
    slug: String,
    /// Free text.
    description: String,
    /// `steam` or `manual`.
    source_kind: &'static str,
    /// Steam app id of the game; null when unknown.
    #[schema(required = true)]
    steam_app_id: Option<i64>,
    /// Steam app id of the dedicated server; null for manual games.
    #[schema(required = true)]
    steam_server_app_id: Option<i64>,
    /// Servers can be created on Windows hosts.
    supports_windows: bool,
    /// Servers can be created on Linux hosts.
    supports_linux: bool,
    /// Newest known version; empty before the first check.
    latest_version: String,
    /// When the newest version was last checked.
    #[schema(required = true)]
    latest_version_checked_at: Option<String>,
    /// Profile new servers start from.
    #[schema(required = true)]
    default_profile_id: Option<String>,
    /// Cover image link an admin set; empty when none or when the image is an uploaded file.
    cover_image_url: String,
    /// Header image link an admin set; empty when none or when the image is an uploaded file.
    header_image_url: String,
    /// The tall image to show: the admin's, else the one from Steam.
    cover_image: GameImageView,
    /// The wide image to show: the admin's, else the one from Steam.
    header_image: GameImageView,
    /// Store page URL; empty when none.
    store_url: String,
    /// Developers.
    developers: Vec<String>,
    /// Publishers.
    publishers: Vec<String>,
    /// Genres.
    genres: Vec<String>,
    /// Who writes the default profile: `local` (this instance, so it can be edited), `catalog`
    /// or `upstream` (read only here).
    managed_by: String,
    /// The catalog entry the game follows; null for a local game.
    #[schema(required = true)]
    catalog_entry_id: Option<String>,
    /// Where the texts of a game that follows a catalog come from; null for a local game.
    #[schema(required = true)]
    text_origins: Option<Origins>,
    /// Creation time.
    created_at: String,
    /// Last change.
    updated_at: String,
}

impl GameView {
    /// The view of `row`, which `manager` manages, with its images among those in `images` and
    /// the `origins` of its texts.
    pub fn new(
        row: GameRow,
        images: &StoredImages,
        manager: GameManager,
        origins: Option<Origins>,
    ) -> Self {
        Self {
            text_origins: origins,
            managed_by: manager.managed_by,
            catalog_entry_id: manager.catalog_entry_id,
            cover_image: GameImageView::new(&row, ImageKind::Cover, images),
            header_image: GameImageView::new(&row, ImageKind::Header, images),
            source_kind: GameSource::parse(&row.source_kind).map_or("manual", GameSource::as_str),
            developers: list_from_json(&row.developers),
            publishers: list_from_json(&row.publishers),
            genres: list_from_json(&row.genres),
            id: row.id,
            name: row.name,
            slug: row.slug,
            description: row.description,
            steam_app_id: row.steam_app_id,
            steam_server_app_id: row.steam_server_app_id,
            supports_windows: row.supports_windows,
            supports_linux: row.supports_linux,
            latest_version: row.latest_version,
            latest_version_checked_at: row.latest_version_checked_at,
            default_profile_id: row.default_profile_id,
            cover_image_url: row.cover_image_url,
            header_image_url: row.header_image_url,
            store_url: row.store_url,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

fn invalid(reason: String) -> ApiError {
    ApiError::Validation(reason)
}

fn steam_id(what: &str, value: Option<i64>) -> Result<Option<i64>, ApiError> {
    match value {
        Some(id) if id < 1 => Err(invalid(format!("{what}: must be a positive number"))),
        other => Ok(other),
    }
}

fn steam_ids(row: &GameRow) -> (Option<i64>, Option<i64>) {
    (row.steam_app_id, row.steam_server_app_id)
}

async fn find(repo: &SqlGameRepo, id: &str) -> Result<GameRow, ApiError> {
    match repo.get(id).await {
        Ok(row) => Ok(row),
        Err(DbError::NotFound) => Err(ApiError::not_found("no such game")),
        Err(e) => Err(ApiError::internal(e)),
    }
}

fn write_error(error: DbError) -> ApiError {
    match error {
        DbError::Conflict => ApiError::Conflict("the slug is already in use".into()),
        DbError::NotFound => ApiError::not_found("no such game"),
        DbError::SystemInUse(system) => system_in_use(system),
        other => ApiError::internal(other),
    }
}

/// Games in the catalog.
///
/// Filters: `filter[source]` (`steam` or `manual`), `filter[os]` (`windows` or `linux`) and
/// `filter[has_servers]` (`true` or `false`). `q` matches the name or slug. Sort by `name`
/// (default), `created_at`, `updated_at` or `source`.
#[utoipa::path(
    get,
    path = "/api/v1/games",
    operation_id = "games_list",
    tag = "games",
    security(("session_cookie" = [])),
    params(ListDoc),
    responses(
        (status = 200, description = "A page of games", body = ListPage<GameView>),
        BadRequest,
        Unauthorized,
        Forbidden,
    ),
)]
async fn list(
    State(state): State<AppState>,
    query: ListQuery<GameList>,
) -> Result<Json<ListPage<GameView>>, ApiError> {
    let params = query.into_params();
    let filter = |key: &str, allowed: &[&str]| -> Result<Option<String>, ApiError> {
        match params.filters.get(key) {
            Some(v) if allowed.contains(&v.as_str()) => Ok(Some(v.clone())),
            Some(_) => Err(invalid(format!(
                "filter[{key}]: must be {}",
                allowed.join(" or ")
            ))),
            None => Ok(None),
        }
    };
    let source_kind = filter("source", &["steam", "manual"])?;
    let os = filter("os", &["windows", "linux"])?;
    let has_servers = filter("has_servers", &["true", "false"])?;
    let ids = match has_servers {
        Some(flag) => Some((
            flag == "true",
            GameUsages::with_servers()
                .await
                .map_err(ApiError::internal)?
                .into_iter()
                .collect(),
        )),
        None => None,
    };
    let query = GameQuery {
        q: params.q.clone(),
        source_kind,
        windows: os.as_deref() == Some("windows"),
        linux: os.as_deref() == Some("linux"),
        ids,
        sort: match params.sort {
            "created_at" => GameSort::CreatedAt,
            "updated_at" => GameSort::UpdatedAt,
            "source" => GameSort::Source,
            _ => GameSort::Name,
        },
        descending: params.dir == SortDir::Desc,
        offset: params.offset(),
        limit: params.limit(),
    };
    let db = state.db()?;
    let (rows, total) = SqlGameRepo::new(db.clone())
        .list(&query)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(
        params.page_of(with_images(&state, rows).await?, total),
    ))
}

/// One game.
#[utoipa::path(
    get,
    path = "/api/v1/games/{id}",
    operation_id = "games_get",
    tag = "games",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Game id")),
    responses(
        (status = 200, description = "The game", body = GameView),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn get_one(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<GameView>, ApiError> {
    let db = state.db()?;
    let row = find(&SqlGameRepo::new(db.clone()), &id).await?;
    Ok(Json(with_image(&state, row).await?))
}

/// A game to add.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct CreateGame {
    /// Name, 1 to 128 characters.
    name: String,
    /// URL-safe name; derived from the name when absent.
    #[serde(default)]
    slug: Option<String>,
    /// Free text, at most 4000 characters.
    #[serde(default)]
    description: String,
    /// `steam` or `manual`.
    source_kind: String,
    /// Steam app id of the game.
    #[serde(default)]
    steam_app_id: Option<i64>,
    /// Steam app id of the dedicated server; required for Steam games, not needed for manual.
    #[serde(default)]
    steam_server_app_id: Option<i64>,
    /// A Windows build exists.
    #[serde(default)]
    supports_windows: bool,
    /// A Linux build exists.
    #[serde(default)]
    supports_linux: bool,
    /// Cover image: empty or an https URL on an allowed image host.
    #[serde(default)]
    cover_image_url: String,
    /// Header image: empty or an https URL on an allowed image host.
    #[serde(default)]
    header_image_url: String,
    /// Store page: empty or an https URL.
    #[serde(default)]
    store_url: String,
    /// Developers, at most 16 entries.
    #[serde(default)]
    developers: Vec<String>,
    /// Publishers, at most 16 entries.
    #[serde(default)]
    publishers: Vec<String>,
    /// Genres, at most 16 entries.
    #[serde(default)]
    genres: Vec<String>,
}

/// Add a game. A manual game needs no Steam ids; a Steam game needs `steam_server_app_id`. At
/// least one of `supports_windows` and `supports_linux` must be true.
/// Needs `game.manage`.
#[utoipa::path(
    post,
    path = "/api/v1/games",
    operation_id = "games_create",
    tag = "games",
    security(("session_cookie" = [])),
    request_body = CreateGame,
    responses(
        (status = 201, description = "The new game", body = SavedGame),
        BadRequest,
        Unauthorized,
        Forbidden,
        Conflict,
    ),
)]
async fn create(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::GameManage>,
    JsonBody(body): JsonBody<CreateGame>,
) -> Result<(StatusCode, Json<SavedGame>), ApiError> {
    let source = GameSource::parse(&body.source_kind)
        .ok_or_else(|| invalid("source_kind: must be steam or manual".into()))?;
    let steam_server_app_id = steam_id("steam_server_app_id", body.steam_server_app_id)?;
    if source == GameSource::Steam && steam_server_app_id.is_none() {
        return Err(invalid(
            "steam_server_app_id: required for a Steam game".into(),
        ));
    }
    let systems = Systems {
        windows: body.supports_windows,
        linux: body.supports_linux,
    };
    systems.check().map_err(invalid)?;
    let name = clean_name(&body.name).map_err(invalid)?;
    let slug = match &body.slug {
        Some(slug) => Slug::check(slug).map_err(invalid)?,
        None => Slug::from_name(&name)
            .ok_or_else(|| invalid("slug: the name has no letters or digits".into()))?,
    };
    let images = ImagePolicy::from_settings(Some(state.settings()?));
    let at = timestamp(now());
    let row = GameRow {
        id: gw_db::new_id(),
        name,
        slug,
        description: clean_description(&body.description).map_err(invalid)?,
        source_kind: source.as_str().to_owned(),
        steam_app_id: steam_id("steam_app_id", body.steam_app_id)?,
        steam_server_app_id,
        supports_windows: body.supports_windows,
        supports_linux: body.supports_linux,
        latest_version: String::new(),
        latest_version_checked_at: None,
        default_profile_id: None,
        cover_image_url: images
            .image("cover_image_url", &body.cover_image_url)
            .map_err(invalid)?,
        header_image_url: images
            .image("header_image_url", &body.header_image_url)
            .map_err(invalid)?,
        store_url: store_url(&body.store_url).map_err(invalid)?,
        created_at: at.clone(),
        updated_at: at,
        developers: list_json("developers", &body.developers).map_err(invalid)?,
        publishers: list_json("publishers", &body.publishers).map_err(invalid)?,
        genres: list_json("genres", &body.genres).map_err(invalid)?,
    };
    let db = state.db()?.clone();
    let (repo, insert) = (SqlGameRepo::new(db.clone()), row.clone());
    let dismissed = SqlDismissedRepo::new(db.clone());
    db.tx(move |tx| {
        Box::pin(async move {
            dismissed.lock_in(tx).await?;
            // Somebody wants the game again, so its removal no longer counts.
            let keys = EntryKeys {
                entry_id: None,
                steam_server_app_id: insert.steam_server_app_id,
                slug: Some(insert.slug.clone()),
            };
            dismissed.clear_in(tx, &keys).await?;
            repo.create_in(tx, &insert).await
        })
    })
    .await
    .map_err(write_error)?;
    state.auth.audit(
        AuditEvent::new("game.create", audit_actor(&authz))
            .target("game", &row.id)
            .ip(ip.addr)
            .summary(format!(
                "added {} ({})",
                crate::audit::summary::label(&row.name),
                row.source_kind
            )),
    );
    if row.steam_app_id.or(row.steam_server_app_id).is_some() {
        state.game_images.request_run();
    }
    let saved = SavedGame::adopt(&state, row, &ImageKind::ALL).await?;
    Ok((StatusCode::CREATED, saved))
}

/// Fields to change; at least one. The source kind never changes.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct PatchGame {
    /// New name.
    #[serde(default)]
    name: Option<String>,
    /// New slug.
    #[serde(default)]
    slug: Option<String>,
    /// New description.
    #[serde(default)]
    description: Option<String>,
    /// New Steam app id of the game.
    #[serde(default)]
    steam_app_id: Option<i64>,
    /// New Steam app id of the dedicated server.
    #[serde(default)]
    steam_server_app_id: Option<i64>,
    /// A Windows build exists.
    #[serde(default)]
    supports_windows: Option<bool>,
    /// A Linux build exists.
    #[serde(default)]
    supports_linux: Option<bool>,
    /// Cover image link. A link replaces an uploaded file; empty clears the link only.
    #[serde(default)]
    cover_image_url: Option<String>,
    /// Header image link. A link replaces an uploaded file; empty clears the link only.
    #[serde(default)]
    header_image_url: Option<String>,
    /// Store page; empty clears it.
    #[serde(default)]
    store_url: Option<String>,
    /// Replaces the developers.
    #[serde(default)]
    developers: Option<Vec<String>>,
    /// Replaces the publishers.
    #[serde(default)]
    publishers: Option<Vec<String>>,
    /// Replaces the genres.
    #[serde(default)]
    genres: Option<Vec<String>>,
}

impl PatchGame {
    /// Write the fields that were sent to `row`, when every one of them is valid.
    fn apply(&self, row: &mut GameRow, images: &ImagePolicy) -> Result<(), ApiError> {
        if let Some(name) = &self.name {
            row.name = clean_name(name).map_err(invalid)?;
        }
        if let Some(slug) = &self.slug {
            row.slug = Slug::check(slug).map_err(invalid)?;
        }
        if let Some(text) = &self.description {
            row.description = clean_description(text).map_err(invalid)?;
        }
        if self.steam_app_id.is_some() {
            row.steam_app_id = steam_id("steam_app_id", self.steam_app_id)?;
        }
        if self.steam_server_app_id.is_some() {
            row.steam_server_app_id = steam_id("steam_server_app_id", self.steam_server_app_id)?;
        }
        if let Some(flag) = self.supports_windows {
            row.supports_windows = flag;
        }
        if let Some(flag) = self.supports_linux {
            row.supports_linux = flag;
        }
        if self.supports_windows.is_some() || self.supports_linux.is_some() {
            Systems::of(row).check().map_err(invalid)?;
        }
        if let Some(url) = &self.cover_image_url {
            row.cover_image_url = images.image("cover_image_url", url).map_err(invalid)?;
        }
        if let Some(url) = &self.header_image_url {
            row.header_image_url = images.image("header_image_url", url).map_err(invalid)?;
        }
        if let Some(url) = &self.store_url {
            row.store_url = store_url(url).map_err(invalid)?;
        }
        if let Some(items) = &self.developers {
            row.developers = list_json("developers", items).map_err(invalid)?;
        }
        if let Some(items) = &self.publishers {
            row.publishers = list_json("publishers", items).map_err(invalid)?;
        }
        if let Some(items) = &self.genres {
            row.genres = list_json("genres", items).map_err(invalid)?;
        }
        Ok(())
    }

    fn is_empty(&self) -> bool {
        self.name.is_none()
            && self.slug.is_none()
            && self.description.is_none()
            && self.steam_app_id.is_none()
            && self.steam_server_app_id.is_none()
            && self.supports_windows.is_none()
            && self.supports_linux.is_none()
            && self.cover_image_url.is_none()
            && self.header_image_url.is_none()
            && self.store_url.is_none()
            && self.developers.is_none()
            && self.publishers.is_none()
            && self.genres.is_none()
    }
}

/// The audit sentence naming the fields that differ; `sent` lists the image links the request
/// carried, which replace uploaded files even when the link text is the same.
fn changed_summary(before: &GameRow, after: &GameRow, sent: &[ImageKind]) -> String {
    crate::audit::summary::changed(
        &format!("game {}", crate::audit::summary::label(&after.name)),
        &[
            ("name", after.name != before.name),
            ("slug", after.slug != before.slug),
            ("description", after.description != before.description),
            (
                "Steam app ids",
                (after.steam_app_id, after.steam_server_app_id)
                    != (before.steam_app_id, before.steam_server_app_id),
            ),
            (
                "supported systems",
                (after.supports_windows, after.supports_linux)
                    != (before.supports_windows, before.supports_linux),
            ),
            ("cover image", sent.contains(&ImageKind::Cover)),
            ("header image", sent.contains(&ImageKind::Header)),
            ("store page", after.store_url != before.store_url),
            ("developers", after.developers != before.developers),
            ("publishers", after.publishers != before.publishers),
            ("genres", after.genres != before.genres),
        ],
    )
}

/// Change a game. Needs `game.manage`.
///
/// A description, developers, publishers or genres that are neither those of the catalog entry nor
/// those of Steam are an edit, which no sync changes. Sending them empty brings the text of the
/// source back in a game that follows a catalog.
///
/// Refused with 409 `game_system_in_use` when it takes away a system that hosts of the game's
/// servers run, and with 409 `game_linked` when it changes the systems or Steam ids of a game
/// that follows the catalog.
#[utoipa::path(
    patch,
    path = "/api/v1/games/{id}",
    operation_id = "games_patch",
    tag = "games",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Game id")),
    request_body = PatchGame,
    responses(
        (status = 200, description = "The game after the change", body = SavedGame),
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
    Authorized(authz, _): Authorized<verb::GameManage>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody<PatchGame>,
) -> Result<Json<SavedGame>, ApiError> {
    let db = state.db()?.clone();
    let repo = SqlGameRepo::new(db.clone());
    find(&repo, &id).await?;
    if body.is_empty() {
        return Err(invalid("send at least one field to change".into()));
    }
    let settings = state.settings()?;
    let policy = ImagePolicy::from_settings(Some(settings));
    let sent: Vec<ImageKind> = [
        (ImageKind::Cover, body.cover_image_url.is_some()),
        (ImageKind::Header, body.header_image_url.is_some()),
    ]
    .into_iter()
    .filter_map(|(kind, sent)| sent.then_some(kind))
    .collect();
    let (games, details, linked) = (
        repo.clone(),
        Details::new(&db, Some(settings)),
        sent.clone(),
    );
    let images = SqlGameImageRepo::new(db.clone());
    let (original, row) = db
        .tx(move |tx| {
            Box::pin(async move {
                // As it is now: a job may have written the game since the request came.
                let manager = games.manager_in(tx, &id).await?;
                let original = games.get_in(tx, &id).await?;
                let mut row = original.clone();
                if let Err(error) = body.apply(&mut row, &policy) {
                    return Ok(Err(error));
                }
                if (steam_ids(&row) != steam_ids(&original)
                    || Systems::of(&row) != Systems::of(&original))
                    && manager.managed_by == MANAGED_CATALOG
                {
                    return Ok(Err(entry_decides("its systems and Steam ids")));
                }
                if manager.is_linked() {
                    let sources = details.sources_in(tx, &id).await?;
                    sources.follow(&sources, &mut row, details.preference());
                }
                row.updated_at = timestamp(now());
                for kind in linked {
                    if !kind.link(&row).is_empty() {
                        images.delete_upload_in(tx, &row.id, kind.as_str()).await?;
                    }
                }
                games.update_in(tx, &row).await?;
                Ok(Ok((original, row)))
            })
        })
        .await
        .map_err(write_error)??;
    state.auth.audit(
        AuditEvent::new("game.update", audit_actor(&authz))
            .target("game", &row.id)
            .ip(ip.addr)
            .summary(changed_summary(&original, &row, &sent)),
    );
    if steam_ids(&row) != steam_ids(&original) {
        state.game_images.request_run();
    }
    SavedGame::adopt(&state, find(&repo, &row.id).await?, &sent).await
}

/// Remove a game. Refused with 409 while servers use it. No sync adds it again until somebody
/// does. Needs `game.manage`.
#[utoipa::path(
    delete,
    path = "/api/v1/games/{id}",
    operation_id = "games_delete",
    tag = "games",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Game id")),
    responses(
        (status = 204, description = "The game is removed"),
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn delete(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::GameManage>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let db = state.db()?.clone();
    let repo = SqlGameRepo::new(db.clone());
    let row = find(&repo, &id).await?;
    if GameUsages::with_servers()
        .await
        .map_err(ApiError::internal)?
        .contains(&row.id)
    {
        return Err(ApiError::Coded {
            status: StatusCode::CONFLICT,
            code: "game_has_servers",
            message: "servers use this game; delete them first".into(),
        });
    }
    let game_id = row.id.clone();
    let dismissed = SqlDismissedRepo::new(db.clone());
    let (at, by) = (timestamp(now()), authz.account_id().map(str::to_owned));
    db.tx(move |tx| {
        Box::pin(async move {
            dismissed.lock_in(tx).await?;
            // As it is now: a sync may have linked or changed the game since it was read.
            let game = repo.get_in(tx, &game_id).await?;
            let manager = repo.manager_in(tx, &game_id).await?;
            let former = repo.former_in(tx, &game_id).await?;
            let entry = manager.catalog_entry_id;
            let removed = DismissedRow {
                id: gw_db::new_id(),
                entry_id: entry.or_else(|| former?.catalog_entry_id),
                steam_server_app_id: game.steam_server_app_id,
                slug: game.slug,
                name: game.name,
                dismissed_at: at,
                dismissed_by: by,
            };
            repo.delete_in(tx, &game_id).await?;
            dismissed.insert_in(tx, &removed).await
        })
    })
    .await
    .map_err(write_error)?;
    state.auth.audit(
        AuditEvent::new("game.delete", audit_actor(&authz))
            .target("game", &row.id)
            .ip(ip.addr)
            .summary(format!(
                "removed {}",
                crate::audit::summary::label(&row.name)
            )),
    );
    Ok(StatusCode::NO_CONTENT)
}

/// One version a game was seen at.
#[derive(Debug, Serialize, ToSchema)]
pub struct VersionView {
    /// Version row id.
    id: String,
    /// Version text.
    version: String,
    /// Build id; empty when the source has none.
    build_id: String,
    /// When the version was detected.
    detected_at: String,
    /// `steam`, `manual_url`, `manual_upload` or `manual`.
    source: String,
    /// Free text.
    notes: String,
    /// The game is at this version now.
    is_current: bool,
}

impl From<GameVersionRow> for VersionView {
    fn from(row: GameVersionRow) -> Self {
        Self {
            id: row.id,
            version: row.version,
            build_id: row.build_id,
            detected_at: row.detected_at,
            source: row.source,
            notes: row.notes,
            is_current: row.is_current,
        }
    }
}

/// Version history of a game, newest detection first.
#[utoipa::path(
    get,
    path = "/api/v1/games/{id}/versions",
    operation_id = "games_versions",
    tag = "games",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Game id")),
    responses(
        (status = 200, description = "The versions", body = Vec<VersionView>),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn versions(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Vec<VersionView>>, ApiError> {
    let repo = SqlGameRepo::new(state.db()?.clone());
    let game = find(&repo, &id).await?;
    let rows = repo.versions(&game.id).await.map_err(ApiError::internal)?;
    Ok(Json(rows.into_iter().map(VersionView::from).collect()))
}
