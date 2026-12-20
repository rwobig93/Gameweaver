//! The caller's own interface data under `/api/v1/me`: preferences, avatar and sessions, and
//! the public avatar route `/api/v1/users/{id}/avatar`.

use axum::Json;
use axum::extract::{DefaultBodyLimit, FromRequest, Multipart, Path, Query, Request, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_TYPE, ETAG, IF_NONE_MATCH, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use gw_db::repo::preferences::{AvatarRow, PreferenceRepo, SqlPreferenceRepo};
use gw_db::repo::sessions::{SessionRepo, SqlSessionRepo};
use gw_db::repo::users::{SqlUserRepo, UserRepo};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, OpenApi, ToSchema};

use super::auth::JsonBody;
use super::openapi::{ApiErrorBody, BadRequest, NotFound, Unauthorized};
use crate::app::AppState;
use crate::audit::AuditEvent;
use crate::auth::session::{CurrentSession, SessionKey, Sessions};
use crate::auth::{now, timestamp};
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::manage::audit_actor;
use crate::rbac::{Authz, Policy, Routes};
use crate::users::avatar;
use crate::users::preferences::{Preferences, PreferencesPatch};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(
    get_preferences,
    patch_preferences,
    patch_profile,
    put_avatar,
    delete_avatar,
    get_avatar,
    list_sessions,
    revoke_session
))]
pub(super) struct Doc;

/// Multipart framing allowed on top of the avatar limit.
const MULTIPART_OVERHEAD: u64 = 4096;
/// Stored avatars are immutable per validator, so clients may keep them for a year.
const AVATAR_CACHE: &str = "private, max-age=31536000, immutable";

/// Routes of the account's own preferences, avatar and sessions.
pub fn routes() -> Routes {
    Routes::new()
        .get("/v1/me/preferences", get_preferences, Policy::Authenticated)
        .patch(
            "/v1/me/preferences",
            patch_preferences,
            Policy::Authenticated,
        )
        .patch("/v1/me/profile", patch_profile, Policy::Authenticated)
        .put(
            "/v1/me/avatar",
            axum::handler::Handler::layer(put_avatar, DefaultBodyLimit::disable()),
            Policy::Authenticated,
        )
        .delete("/v1/me/avatar", delete_avatar, Policy::Authenticated)
        .get("/v1/users/{id}/avatar", get_avatar, Policy::Authenticated)
        .get("/v1/me/sessions", list_sessions, Policy::Authenticated)
        .delete(
            "/v1/me/sessions/{id}",
            revoke_session,
            Policy::Authenticated,
        )
}

fn caller(authz: &Authz) -> Result<&str, ApiError> {
    authz
        .account_id()
        .ok_or_else(|| ApiError::Forbidden("only accounts have preferences".into()))
}

/// The preferences with the avatar's validator.
#[derive(Debug, Serialize, ToSchema)]
pub struct PreferencesView {
    #[serde(flatten)]
    preferences: Preferences,
    /// Validator of the account's avatar; absent when there is none. Pass it as `v` to
    /// `GET /api/v1/users/{id}/avatar` so a new upload is not served from cache.
    #[schema(required = true)]
    avatar_etag: Option<String>,
}

async fn view(state: &AppState, user_id: &str) -> Result<PreferencesView, ApiError> {
    let repo = SqlPreferenceRepo::new(state.db()?.clone());
    let preferences = Preferences::from_stored(repo.get(user_id).await.map_err(store)?.as_deref());
    let avatar_etag = repo.avatar_etag(user_id).await.map_err(store)?;
    Ok(PreferencesView {
        preferences,
        avatar_etag,
    })
}

/// The caller's preferences; defaults until something is saved.
#[utoipa::path(
    get,
    path = "/api/v1/me/preferences",
    operation_id = "me_preferences_get",
    tag = "me",
    security(("session_cookie" = [])),
    responses((status = 200, description = "The preferences", body = PreferencesView), Unauthorized),
)]
async fn get_preferences(
    State(state): State<AppState>,
    authz: Authz,
) -> Result<Json<PreferencesView>, ApiError> {
    Ok(Json(view(&state, caller(&authz)?).await?))
}

/// Change the fields that are present; colours must be `#RRGGBB`.
#[utoipa::path(
    patch,
    path = "/api/v1/me/preferences",
    operation_id = "me_preferences_patch",
    tag = "me",
    security(("session_cookie" = [])),
    request_body = PreferencesPatch,
    responses((status = 200, description = "The preferences after the change", body = PreferencesView), BadRequest, Unauthorized),
)]
async fn patch_preferences(
    State(state): State<AppState>,
    authz: Authz,
    JsonBody(patch): JsonBody<PreferencesPatch>,
) -> Result<Json<PreferencesView>, ApiError> {
    let user_id = caller(&authz)?;
    let repo = SqlPreferenceRepo::new(state.db()?.clone());
    let current = Preferences::from_stored(repo.get(user_id).await.map_err(store)?.as_deref());
    let next = current.patched(patch)?;
    let text = serde_json::to_string(&next).map_err(ApiError::internal)?;
    repo.put(user_id, &text, &timestamp(now()))
        .await
        .map_err(store)?;
    Ok(Json(view(&state, user_id).await?))
}

/// An avatar upload: one `file` field.
#[derive(Debug, ToSchema)]
#[allow(dead_code)]
struct AvatarUpload {
    /// A PNG, JPEG or WebP image.
    #[schema(format = Binary)]
    file: String,
}

fn too_large(limit: u64) -> ApiError {
    ApiError::Coded {
        status: StatusCode::PAYLOAD_TOO_LARGE,
        code: "avatar_too_large",
        message: format!(
            "the image is larger than {limit} bytes ({})",
            avatar::MAX_BYTES_SETTING
        ),
    }
}

/// Longest display name, in characters.
const MAX_DISPLAY_NAME: usize = 64;

/// The profile fields the caller may change.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct ProfilePatch {
    /// New display name: 1 to 64 characters without control characters.
    display_name: String,
}

/// The caller's profile after a change.
#[derive(Debug, Serialize, ToSchema)]
struct AccountProfileView {
    /// The display name now stored.
    display_name: String,
}

/// Change the caller's display name.
#[utoipa::path(
    patch,
    path = "/api/v1/me/profile",
    operation_id = "me_profile_patch",
    tag = "me",
    security(("session_cookie" = [])),
    request_body = ProfilePatch,
    responses((status = 200, description = "The profile after the change", body = AccountProfileView), BadRequest, Unauthorized),
)]
async fn patch_profile(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    JsonBody(patch): JsonBody<ProfilePatch>,
) -> Result<Json<AccountProfileView>, ApiError> {
    let user_id = caller(&authz)?.to_owned();
    let name = patch.display_name.trim().to_owned();
    if name.is_empty()
        || name.chars().count() > MAX_DISPLAY_NAME
        || name.chars().any(char::is_control)
    {
        return Err(ApiError::Validation(format!(
            "display_name: must be 1 to {MAX_DISPLAY_NAME} characters without control characters"
        )));
    }
    SqlUserRepo::new(state.db()?.clone())
        .set_display_name(&user_id, &name, &timestamp(now()))
        .await
        .map_err(store)?;
    state.auth.audit(
        AuditEvent::new("user.display_name_change", audit_actor(&authz))
            .target("user", &user_id)
            .ip(ip.addr)
            .summary("changed the display name"),
    );
    Ok(Json(AccountProfileView { display_name: name }))
}

/// Replace the caller's avatar as `multipart/form-data` with one `file` field. The image is
/// decoded and stored again as a PNG of at most 256x256 pixels without metadata. Larger than
/// `users.avatar_max_bytes` is 413 `avatar_too_large`; anything but PNG, JPEG or WebP (SVG
/// included) is 400.
#[utoipa::path(
    put,
    path = "/api/v1/me/avatar",
    operation_id = "me_avatar_put",
    tag = "me",
    security(("session_cookie" = [])),
    request_body(content = AvatarUpload, content_type = "multipart/form-data"),
    responses(
        (status = 200, description = "The preferences with the new avatar validator", body = PreferencesView),
        BadRequest,
        Unauthorized,
        (status = 413, description = "Larger than users.avatar_max_bytes", body = ApiErrorBody),
    ),
)]
async fn put_avatar(
    State(state): State<AppState>,
    authz: Authz,
    request: Request,
) -> Result<Json<PreferencesView>, ApiError> {
    let user_id = caller(&authz)?.to_owned();
    let limit = avatar::max_bytes(state.settings.as_deref());
    let declared = request
        .headers()
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|len| len > limit.saturating_add(MULTIPART_OVERHEAD)) {
        return Err(too_large(limit));
    }
    let invalid = |message: &str| ApiError::Validation(message.to_owned());
    let mut multipart = Multipart::from_request(request, &state)
        .await
        .map_err(|_| invalid("the body must be multipart/form-data"))?;
    let mut upload: Option<Vec<u8>> = None;
    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|_| invalid("invalid multipart body"))?
    {
        if field.name() != Some("file") || upload.is_some() {
            return Err(invalid("send one field named `file`"));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = field
            .chunk()
            .await
            .map_err(|_| invalid("the upload was interrupted"))?
        {
            if (bytes.len() + chunk.len()) as u64 > limit {
                return Err(too_large(limit));
            }
            bytes.extend_from_slice(&chunk);
        }
        upload = Some(bytes);
    }
    let upload = upload.ok_or_else(|| invalid("send the image in a field named `file`"))?;
    let processed = tokio::task::spawn_blocking(move || avatar::process(&upload))
        .await
        .map_err(ApiError::internal)??;
    SqlPreferenceRepo::new(state.db()?.clone())
        .put_avatar(
            &user_id,
            &AvatarRow {
                content_type: avatar::CONTENT_TYPE.into(),
                bytes: processed.bytes,
                etag: processed.etag,
                updated_at: timestamp(now()),
            },
        )
        .await
        .map_err(store)?;
    Ok(Json(view(&state, &user_id).await?))
}

/// Remove the caller's avatar.
#[utoipa::path(
    delete,
    path = "/api/v1/me/avatar",
    operation_id = "me_avatar_delete",
    tag = "me",
    security(("session_cookie" = [])),
    responses((status = 204, description = "No avatar is set"), Unauthorized),
)]
async fn delete_avatar(
    State(state): State<AppState>,
    authz: Authz,
) -> Result<StatusCode, ApiError> {
    SqlPreferenceRepo::new(state.db()?.clone())
        .delete_avatar(caller(&authz)?)
        .await
        .map_err(store)?;
    Ok(StatusCode::NO_CONTENT)
}

/// The avatar cache key; not interpreted.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct AvatarQuery {
    /// The validator from the preferences, so a new upload replaces cached copies.
    #[allow(dead_code)]
    v: Option<String>,
}

/// The avatar of an account as a PNG, for any signed-in caller. Served with
/// `X-Content-Type-Options: nosniff`, a long private cache and an `ETag`; 304 on a matching
/// `If-None-Match`; 404 without an avatar.
#[utoipa::path(
    get,
    path = "/api/v1/users/{id}/avatar",
    operation_id = "users_avatar_get",
    tag = "me",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Account id"), AvatarQuery),
    responses(
        (status = 200, description = "The image", content_type = "image/png", body = Vec<u8>),
        (status = 304, description = "Unchanged"),
        Unauthorized,
        NotFound,
    ),
)]
async fn get_avatar(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(_query): Query<AvatarQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let repo = SqlPreferenceRepo::new(state.db()?.clone());
    let etag = repo
        .avatar_etag(&id)
        .await
        .map_err(store)?
        .ok_or_else(|| ApiError::not_found("no avatar"))?;
    let fixed = [
        (CACHE_CONTROL, HeaderValue::from_static(AVATAR_CACHE)),
        (X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")),
    ];
    let etag_value = HeaderValue::from_str(&etag).map_err(ApiError::internal)?;
    let matches = headers
        .get(IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|sent| sent.split(',').any(|t| t.trim() == etag || t.trim() == "*"));
    if matches {
        return Ok((StatusCode::NOT_MODIFIED, fixed, [(ETAG, etag_value)]).into_response());
    }
    let row = repo
        .avatar(&id)
        .await
        .map_err(store)?
        .ok_or_else(|| ApiError::not_found("no avatar"))?;
    Ok((
        fixed,
        [
            (CONTENT_TYPE, HeaderValue::from_static(avatar::CONTENT_TYPE)),
            (
                ETAG,
                HeaderValue::from_str(&row.etag).map_err(ApiError::internal)?,
            ),
        ],
        row.bytes,
    )
        .into_response())
}

/// One browser session of the caller.
#[derive(Debug, Serialize, ToSchema)]
struct SessionEntry {
    /// Opaque id for revoking the session.
    id: String,
    created_at: String,
    last_seen_at: String,
    absolute_expiry: String,
    #[schema(required = true)]
    ip: Option<String>,
    #[schema(required = true)]
    user_agent: Option<String>,
    /// The session making this request.
    current: bool,
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

fn parse_key(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.is_ascii() {
        return None;
    }
    let mut key = [0_u8; 32];
    for (slot, pair) in key.iter_mut().zip(text.as_bytes().chunks(2)) {
        *slot = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(key)
}

/// The caller's sessions, newest first.
#[utoipa::path(
    get,
    path = "/api/v1/me/sessions",
    operation_id = "me_sessions_list",
    tag = "me",
    security(("session_cookie" = [])),
    responses((status = 200, description = "The sessions", body = Vec<SessionEntry>), Unauthorized),
)]
async fn list_sessions(
    State(state): State<AppState>,
    current: CurrentSession,
) -> Result<Json<Vec<SessionEntry>>, ApiError> {
    let mut rows = SqlSessionRepo::new(state.db()?.clone())
        .list_for_user(&current.user.id)
        .await
        .map_err(store)?;
    rows.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    Ok(Json(
        rows.into_iter()
            .map(|row| SessionEntry {
                current: row.id_hash == current.key.0,
                id: hex(&row.id_hash),
                created_at: row.created_at,
                last_seen_at: row.last_seen_at,
                absolute_expiry: row.absolute_expiry,
                ip: row.ip,
                user_agent: row.user_agent,
            })
            .collect(),
    ))
}

/// End one of the caller's other sessions; the current one ends through sign-out.
#[utoipa::path(
    delete,
    path = "/api/v1/me/sessions/{id}",
    operation_id = "me_sessions_revoke",
    tag = "me",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Session id from the list")),
    responses((status = 204, description = "The session ended"), BadRequest, Unauthorized, NotFound),
)]
async fn revoke_session(
    State(state): State<AppState>,
    current: CurrentSession,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let key = parse_key(&id).ok_or_else(|| ApiError::not_found("no such session"))?;
    if key == current.key.0 {
        return Err(ApiError::Validation(
            "sign out to end the current session".into(),
        ));
    }
    let owned = SqlSessionRepo::new(state.db()?.clone())
        .list_for_user(&current.user.id)
        .await
        .map_err(store)?
        .iter()
        .any(|row| row.id_hash == key);
    if !owned {
        return Err(ApiError::not_found("no such session"));
    }
    Sessions::new(state.db()?, &state.auth)
        .revoke(&current.user.id, SessionKey(key))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

fn store(error: gw_db::DbError) -> ApiError {
    match error {
        gw_db::DbError::Conflict | gw_db::DbError::NotFound => {
            ApiError::not_found("no such account")
        }
        other => ApiError::internal(other),
    }
}
