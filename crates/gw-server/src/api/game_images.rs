//! The images of games under `/api/v1/games/{id}/images/{kind}`: this server's own copies, the
//! admin's image when there is one and the default from Steam otherwise. Holders of
//! `game.manage` upload a file here or go back to the default; links are fields of the game.

use axum::Json;
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_TYPE, ETAG, IF_NONE_MATCH, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use gw_db::repo::game_images::{GameImageRepo, SqlGameImageRepo};
use gw_db::repo::games::{GameManager, GameRepo, GameRow, SqlGameRepo};
use gw_db::{Db, DbError};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, OpenApi, ToSchema};

use super::games::GameView;
use super::openapi::{ApiErrorBody, BadRequest, Forbidden, NotFound, Unauthorized};
use super::upload::{MULTIPART_OVERHEAD, read_file};
use crate::app::AppState;
use crate::audit::AuditEvent;
use crate::auth::{now, timestamp};
use crate::catalog::details::{Chosen, StoredSources};
use crate::catalog::images::fetch::{ImageError, MAX_DOWNLOAD_BYTES};
use crate::catalog::images::{
    self, CustomType, ImageKind, ImageSource, LinkProblem, Shown, StoredImages,
};
use crate::catalog::link::Links;
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::catalog::Verb;
use crate::rbac::manage::audit_actor;
use crate::rbac::{Authorized, Policy, Routes, verb};

/// Characters of the content hash that make an address change with its image.
const VERSION_LEN: usize = 16;
/// For an address naming the current version: the content behind it never changes.
const CACHE_VERSIONED: &str = "private, max-age=31536000, immutable";
/// For any other address: ask again every time.
const CACHE_CURRENT: &str = "private, no-cache";

/// Body limit of an upload request.
#[allow(clippy::cast_possible_wrap)]
pub const MAX_BODY_BYTES: i64 = MAX_DOWNLOAD_BYTES as i64 + MULTIPART_OVERHEAD as i64;

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(get_image, put_image, delete_image))]
pub(super) struct Doc;

/// Routes of the game images.
pub fn routes() -> Routes {
    const PATH: &str = "/v1/games/{id}/images/{kind}";
    Routes::new()
        .get(PATH, get_image, Policy::Global(Verb::GameView))
        .put(
            PATH,
            axum::handler::Handler::layer(put_image, DefaultBodyLimit::disable()),
            Policy::Global(Verb::GameManage),
        )
        .delete(PATH, delete_image, Policy::Global(Verb::GameManage))
}

/// The image shown for a game. When the game has a link of its own and `source` is not
/// `custom`, the server has no copy of the image behind that link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct GameImageView {
    /// Address of the image on this server; null when the game has none.
    #[schema(required = true)]
    url: Option<String>,
    /// `custom` for the image an admin set, `steam` for the default from Steam; null when the
    /// game has none.
    #[schema(required = true)]
    source: Option<ImageSource>,
    /// `link` or `file` when `source` is `custom`; null otherwise.
    #[schema(required = true)]
    custom_type: Option<CustomType>,
}

impl GameImageView {
    /// The image of `kind` for `game` among the stored ones.
    pub fn new(game: &GameRow, kind: ImageKind, stored: &StoredImages) -> Self {
        let Some(shown) = stored.effective(game, kind) else {
            return Self {
                url: None,
                source: None,
                custom_type: None,
            };
        };
        Self {
            url: Some(format!(
                "/api/v1/games/{}/images/{}?v={}",
                game.id,
                kind.as_str(),
                version(shown)
            )),
            source: Some(shown.source),
            custom_type: shown.custom_type,
        }
    }
}

fn version(shown: Shown<'_>) -> &str {
    shown.sha256.get(..VERSION_LEN).unwrap_or(shown.sha256)
}

/// A link that was saved although its image could not be stored.
#[derive(Debug, Serialize, ToSchema)]
pub struct ImageWarning {
    /// `cover` or `header`.
    kind: &'static str,
    /// `refused`, `unreachable`, `http_status`, `too_large`, `not_an_image`,
    /// `too_many_pixels`, `store_full` or `storage_failed`.
    code: &'static str,
    /// The reason in words.
    message: String,
}

impl From<LinkProblem> for ImageWarning {
    fn from(problem: LinkProblem) -> Self {
        Self {
            kind: problem.kind.as_str(),
            code: problem.error.code(),
            message: problem.error.to_string(),
        }
    }
}

/// A game after it was added or changed.
#[derive(Debug, Serialize, ToSchema)]
pub struct SavedGame {
    /// The game.
    #[serde(flatten)]
    game: GameView,
    /// Image links that were saved without a copy of their image; the server tries again later
    /// and shows the default until then.
    image_warnings: Vec<ImageWarning>,
}

impl SavedGame {
    /// Fetch the images behind the links just saved for `kinds` and answer with the game.
    pub async fn adopt(
        state: &AppState,
        game: GameRow,
        kinds: &[ImageKind],
    ) -> Result<Json<Self>, ApiError> {
        let db = state.db()?;
        let problems = state
            .game_images
            .adopt_links(db, state.settings.as_deref(), &game, kinds)
            .await
            .map_err(ApiError::internal)?;
        Ok(Json(Self {
            game: with_image(state, game).await?,
            image_warnings: problems.into_iter().map(ImageWarning::from).collect(),
        }))
    }
}

/// The views of `games` with their images and where their texts come from.
pub async fn with_images(state: &AppState, games: Vec<GameRow>) -> Result<Vec<GameView>, ApiError> {
    let db = state.db()?;
    let ids: Vec<String> = games.iter().map(|game| game.id.clone()).collect();
    let stored = StoredImages::load(db, &ids)
        .await
        .map_err(ApiError::internal)?;
    let mut managers = Links::managers(db).await?;
    let sources = StoredSources::load(db, Some(&ids))
        .await
        .map_err(ApiError::internal)?;
    let prefer = Chosen::of(state.settings.as_deref()).now();
    Ok(games
        .into_iter()
        .map(|game| {
            let manager = managers.remove(&game.id).unwrap_or_else(GameManager::local);
            let origins = manager
                .is_linked()
                .then(|| sources.of(&game.id).origins(&game, prefer));
            GameView::new(game, &stored, manager, origins)
        })
        .collect())
}

/// The view of one game with its images.
pub async fn with_image(state: &AppState, game: GameRow) -> Result<GameView, ApiError> {
    with_images(state, vec![game])
        .await?
        .pop()
        .ok_or_else(|| ApiError::internal(anyhow::anyhow!("the game has no view")))
}

/// The game and image kind a request names.
async fn find(db: &Db, id: &str, kind: &str) -> Result<(GameRow, ImageKind), ApiError> {
    let kind = ImageKind::parse(kind).ok_or_else(|| ApiError::not_found("no such image"))?;
    match SqlGameRepo::new(db.clone()).get(id).await {
        Ok(game) => Ok((game, kind)),
        Err(error) => Err(game_error(error)),
    }
}

fn game_error(error: DbError) -> ApiError {
    match error {
        DbError::NotFound => ApiError::not_found("no such game"),
        other => ApiError::internal(other),
    }
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct ImageQuery {
    /// The version from the game's image address, so a new image replaces cached copies.
    v: Option<String>,
}

/// The cover or header image of a game as a JPEG. An address with the current `v` may be kept
/// for a year; any other is checked again with its `ETag`. 404 for a game without an image,
/// which is when the UI shows its placeholder.
#[utoipa::path(
    get,
    path = "/api/v1/games/{id}/images/{kind}",
    operation_id = "games_image",
    tag = "games",
    security(("session_cookie" = [])),
    params(
        ("id" = String, Path, description = "Game id"),
        ("kind" = String, Path, description = "`cover` or `header`"),
        ImageQuery,
    ),
    responses(
        (status = 200, description = "The image", content_type = "image/jpeg", body = Vec<u8>),
        (status = 304, description = "Unchanged"),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn get_image(
    State(state): State<AppState>,
    Path((id, kind)): Path<(String, String)>,
    Query(query): Query<ImageQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let db = state.db()?;
    let (game, kind) = find(db, &id, &kind).await?;
    let stored = StoredImages::load(db, std::slice::from_ref(&game.id))
        .await
        .map_err(ApiError::internal)?;
    let shown = stored
        .effective(&game, kind)
        .ok_or_else(|| ApiError::not_found("the game has no such image"))?;
    let etag = format!("\"{}\"", shown.sha256);
    let cache = if query.v.as_deref() == Some(version(shown)) {
        CACHE_VERSIONED
    } else {
        CACHE_CURRENT
    };
    let fixed = [
        (CACHE_CONTROL, HeaderValue::from_static(cache)),
        (X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")),
        (
            ETAG,
            HeaderValue::from_str(&etag).map_err(ApiError::internal)?,
        ),
    ];
    let unchanged = headers
        .get(IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|sent| {
            sent.split(',')
                .map(|tag| tag.trim().trim_start_matches("W/"))
                .any(|tag| tag == etag || tag == "*")
        });
    if unchanged {
        return Ok((StatusCode::NOT_MODIFIED, fixed).into_response());
    }
    let bytes = state
        .game_images
        .read(db, &game.id, kind, shown)
        .await
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("the image is missing"))?;
    Ok((
        fixed,
        [(CONTENT_TYPE, HeaderValue::from_static(images::CONTENT_TYPE))],
        bytes,
    )
        .into_response())
}

/// A game image upload: one `file` field.
#[derive(Debug, ToSchema)]
#[allow(dead_code)]
struct GameImageUploadBody {
    /// A PNG, JPEG or WebP image.
    #[schema(format = Binary)]
    file: String,
}

fn upload_error(error: &ImageError) -> ApiError {
    let status = match error {
        ImageError::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
        ImageError::NotAnImage | ImageError::TooManyPixels => StatusCode::BAD_REQUEST,
        other => return ApiError::internal(anyhow::anyhow!("game image upload: {other}")),
    };
    ApiError::Coded {
        status,
        code: error.code(),
        message: error.to_string(),
    }
}

/// Upload the cover or header image of a game as `multipart/form-data` with one `file` field. It
/// replaces an earlier upload and the link of the same kind. The picture is decoded and stored
/// again as a JPEG without metadata, the cover at most 600 and the header at most 920 pixels
/// wide; of an animated file only one still picture is kept. Larger than 8 MiB is 413
/// `too_large`. Anything but PNG, JPEG or WebP (SVG included) is 400 `not_an_image`, and more
/// than 8192 pixels per side or 16 megapixels is 400 `too_many_pixels`. Needs `game.manage`.
#[utoipa::path(
    put,
    path = "/api/v1/games/{id}/images/{kind}",
    operation_id = "games_image_put",
    tag = "games",
    security(("session_cookie" = [])),
    params(
        ("id" = String, Path, description = "Game id"),
        ("kind" = String, Path, description = "`cover` or `header`"),
    ),
    request_body(content = GameImageUploadBody, content_type = "multipart/form-data"),
    responses(
        (status = 200, description = "The game with its new image", body = GameView),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        (status = 413, description = "Larger than 8 MiB", body = ApiErrorBody),
    ),
)]
async fn put_image(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::GameManage>,
    Path((id, kind)): Path<(String, String)>,
    request: Request,
) -> Result<Json<GameView>, ApiError> {
    let db = state.db()?;
    let (game, kind) = find(db, &id, &kind).await?;
    let bytes = read_file(&state, request, MAX_DOWNLOAD_BYTES as u64, || {
        upload_error(&ImageError::TooLarge)
    })
    .await?;
    state
        .game_images
        .upload(db, &game.id, kind, bytes)
        .await
        .map_err(game_error)?
        .map_err(|error| upload_error(&error))?;
    state.auth.audit(
        AuditEvent::new("game.update", audit_actor(&authz))
            .target("game", &game.id)
            .ip(ip.addr)
            .summary(format!(
                "uploaded the {} image of {}",
                kind.as_str(),
                crate::audit::summary::label(&game.name)
            )),
    );
    let (game, _) = find(db, &game.id, kind.as_str()).await?;
    Ok(Json(with_image(&state, game).await?))
}

/// Remove the uploaded file or the link of an image, so the game shows the image from Steam again
/// when there is one. Does nothing when the game has neither. Needs `game.manage`.
#[utoipa::path(
    delete,
    path = "/api/v1/games/{id}/images/{kind}",
    operation_id = "games_image_delete",
    tag = "games",
    security(("session_cookie" = [])),
    params(
        ("id" = String, Path, description = "Game id"),
        ("kind" = String, Path, description = "`cover` or `header`"),
    ),
    responses(
        (status = 200, description = "The game with the image it shows now", body = GameView),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn delete_image(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::GameManage>,
    Path((id, kind)): Path<(String, String)>,
) -> Result<Json<GameView>, ApiError> {
    let db = state.db()?;
    let (game, kind) = find(db, &id, &kind).await?;
    let (repo, game_id, at) = (
        SqlGameImageRepo::new(db.clone()),
        game.id.clone(),
        timestamp(now()),
    );
    let removed = db
        .tx(move |tx| {
            Box::pin(async move { repo.clear_custom_in(tx, &game_id, kind.as_str(), &at).await })
        })
        .await
        .map_err(game_error)?;
    if removed {
        state.auth.audit(
            AuditEvent::new("game.update", audit_actor(&authz))
                .target("game", &game.id)
                .ip(ip.addr)
                .summary(format!(
                    "removed the {} image set for {}",
                    kind.as_str(),
                    crate::audit::summary::label(&game.name)
                )),
        );
    }
    let (game, _) = find(db, &game.id, kind.as_str()).await?;
    Ok(Json(with_image(&state, game).await?))
}
