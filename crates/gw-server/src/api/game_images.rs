//! The images of games under `/api/v1/games/{id}/images/{kind}`: this server's own copies, the
//! admin's image when there is one and the default from Steam otherwise.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_TYPE, ETAG, IF_NONE_MATCH, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use gw_db::repo::game_images::{GameImageRepo, GameImageRow, SqlGameImageRepo};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::{Db, DbError};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, OpenApi, ToSchema};

use super::games::GameView;
use super::openapi::{Forbidden, NotFound, Unauthorized};
use crate::app::AppState;
use crate::catalogue::images::{self, ImageKind, ImageSource, LinkProblem};
use crate::error::ApiError;
use crate::rbac::catalog::Verb;
use crate::rbac::{Policy, Routes};

/// Characters of the content hash that make an address change with its image.
const VERSION_LEN: usize = 16;
/// For an address naming the current version: the content behind it never changes.
const CACHE_VERSIONED: &str = "private, max-age=31536000, immutable";
/// For any other address: ask again every time.
const CACHE_CURRENT: &str = "private, no-cache";

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(get_image))]
pub(super) struct Doc;

/// Routes of the game images.
pub fn routes() -> Routes {
    Routes::new().get(
        "/v1/games/{id}/images/{kind}",
        get_image,
        Policy::Global(Verb::GameView),
    )
}

/// The image shown for a game. When the game has a link of its own and `source` is not
/// `custom`, the server has no copy of the image behind that link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct GameImageView {
    /// Address of the image on this server; null when the game has none.
    #[schema(required = true)]
    url: Option<String>,
    /// `custom` for the image behind an admin's link, `steam` for the default from Steam; null
    /// when the game has none.
    #[schema(required = true)]
    source: Option<ImageSource>,
}

impl GameImageView {
    /// The image of `kind` for `game`, given its stored copies.
    pub fn new(game: &GameRow, kind: ImageKind, rows: &[GameImageRow]) -> Self {
        let Some((source, row)) = images::effective(game, kind, rows) else {
            return Self {
                url: None,
                source: None,
            };
        };
        Self {
            url: Some(format!(
                "/api/v1/games/{}/images/{}?v={}",
                game.id,
                kind.as_str(),
                version(row)
            )),
            source: Some(source),
        }
    }
}

fn version(row: &GameImageRow) -> &str {
    row.sha256.get(..VERSION_LEN).unwrap_or(&row.sha256)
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
        let mut views = with_images(db, vec![game]).await?;
        let game = views
            .pop()
            .ok_or_else(|| ApiError::internal(anyhow::anyhow!("the game has no view")))?;
        Ok(Json(Self {
            game,
            image_warnings: problems.into_iter().map(ImageWarning::from).collect(),
        }))
    }
}

/// The views of `games` with their images.
pub async fn with_images(db: &Db, games: Vec<GameRow>) -> Result<Vec<GameView>, ApiError> {
    let ids: Vec<String> = games.iter().map(|game| game.id.clone()).collect();
    let rows = SqlGameImageRepo::new(db.clone())
        .for_games(&ids)
        .await
        .map_err(ApiError::internal)?;
    Ok(games
        .into_iter()
        .map(|game| GameView::new(game, &rows))
        .collect())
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
    let kind = ImageKind::parse(&kind).ok_or_else(|| ApiError::not_found("no such image"))?;
    let db = state.db()?;
    let game = match SqlGameRepo::new(db.clone()).get(&id).await {
        Ok(game) => game,
        Err(DbError::NotFound) => return Err(ApiError::not_found("no such game")),
        Err(error) => return Err(ApiError::internal(error)),
    };
    let rows = SqlGameImageRepo::new(db.clone())
        .for_games(std::slice::from_ref(&game.id))
        .await
        .map_err(ApiError::internal)?;
    let (_, row) = images::effective(&game, kind, &rows)
        .ok_or_else(|| ApiError::not_found("the game has no such image"))?;
    let etag = format!("\"{}\"", row.sha256);
    let cache = if query.v.as_deref() == Some(version(row)) {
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
    let (store, sha256) = (state.game_images.store().clone(), row.sha256.clone());
    let bytes = tokio::task::spawn_blocking(move || store.read(&sha256))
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
