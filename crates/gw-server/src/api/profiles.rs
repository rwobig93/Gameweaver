//! Profiles under `/api/v1/profiles`: the game default profile, shared profiles that servers
//! inherit from, and the effective-config preview.
//!
//! Reading needs `profile.view` and changing needs `profile.edit`, globally or granted on the
//! profile; the creator of a shared profile owns it. A game's default profile is part of the
//! catalog, so changing it needs the global `game.manage` instead. Free-form extra
//! arguments and new resources in a shared profile need the global `settings.manage`.
//! `GET` returns the version as an `ETag`; `PATCH` needs it back as `If-Match` or as
//! `expected_version` and answers 412 `version_conflict` with the current profile otherwise.

use axum::Json;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::handler::Handler;
use axum::http::header::{ETAG, IF_MATCH};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use gw_db::DbError;
use gw_db::repo::games::{GameRepo, SqlGameRepo};
use gw_db::repo::grants::{GrantRepo, SqlGrantRepo};
use gw_db::repo::profiles::{
    KIND_DEFAULT, KIND_SHARED, ProfileQuery, ProfileRepo, ProfileRow, ProfileSort,
    ProfileSummaryRow, SqlProfileRepo,
};
use gw_gamedef::{Issue, ProfileOverlay};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{OpenApi, ToSchema};

use super::auth::JsonBody;
use super::list::{ListDoc, ListPage, ListQuery, ListSpec, SortDir};
use super::openapi::{BadRequest, Conflict, Forbidden, NotFound, Unauthorized};
use crate::app::AppState;
use crate::audit::AuditEvent;
use crate::auth::{now, timestamp};
use crate::catalog::profiles::{
    Checked, ProfileKind, ProfileLayers, ProfileRules, ProfileUsages, authorize_overlay,
    authorize_profile_backups, game_linked, stored_overlay,
};
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::manage::{audit_actor, grant_owner_in};
use crate::rbac::{Authz, Invalidation, Policy, Routes, Scope, Verb};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(list, create, preview, get_one, patch, delete, clone))]
pub(super) struct Doc;

const VIEW: &[Verb] = &[Verb::ProfileView];
const EDIT: &[Verb] = &[Verb::ProfileEdit, Verb::GameManage];

/// Longest profile name.
const MAX_NAME: usize = 128;

/// Routes of the profiles.
pub fn routes() -> Routes {
    Routes::new()
        .get("/v1/profiles", list, Policy::Scoped(VIEW))
        .post(
            "/v1/profiles",
            Handler::layer(create, DefaultBodyLimit::disable()),
            Policy::AnyGlobal(&[Verb::ProfileEdit, Verb::GameManage]),
        )
        .post(
            "/v1/profiles/preview",
            Handler::layer(preview, DefaultBodyLimit::disable()),
            Policy::Global(Verb::GameView),
        )
        .get("/v1/profiles/{id}", get_one, Policy::Scoped(VIEW))
        .patch(
            "/v1/profiles/{id}",
            Handler::layer(patch, DefaultBodyLimit::disable()),
            Policy::Scoped(EDIT),
        )
        .delete("/v1/profiles/{id}", delete, Policy::Scoped(EDIT))
        .post("/v1/profiles/{id}/clone", clone, Policy::Scoped(VIEW))
}

struct ProfileList;

impl ListSpec for ProfileList {
    const SORT_FIELDS: &'static [&'static str] = &["name", "created_at", "updated_at", "kind"];
    const DEFAULT_SORT: &'static str = "name";
    const FILTER_KEYS: &'static [&'static str] = &["game_id", "kind", "in_use"];
}

/// A profile in the list, without its document.
#[derive(Debug, Serialize, ToSchema)]
pub struct ProfileSummary {
    /// Profile id.
    id: String,
    /// The game it belongs to.
    game_id: String,
    /// `default`, `shared` or `server`.
    kind: String,
    /// Name shown in the UI.
    name: String,
    /// The account that created it; null once that account is gone.
    #[schema(required = true)]
    owner_id: Option<String>,
    /// The cleanup job may delete it once no server uses it.
    allow_auto_delete: bool,
    /// `native`, or `legacy` for a conversion of an original `GameWeaver` export.
    origin: String,
    /// A converted profile needs a review; clear it with `PATCH` once reviewed.
    review_required: bool,
    /// Schema version of the document.
    schema_version: i64,
    /// Version for `If-Match`; also the `ETag` of the profile.
    version: i64,
    /// Size of the stored document in bytes.
    size_bytes: i64,
    /// Servers that use the profile, including ones the caller cannot see. A default profile
    /// counts every server of its game.
    server_count: i64,
    /// Creation time.
    created_at: String,
    /// Last change.
    updated_at: String,
}

impl From<ProfileSummaryRow> for ProfileSummary {
    fn from(row: ProfileSummaryRow) -> Self {
        Self {
            id: row.id,
            game_id: row.game_id,
            kind: row.kind,
            name: row.name,
            owner_id: row.owner_id,
            allow_auto_delete: row.allow_auto_delete,
            origin: row.origin,
            review_required: row.review_required,
            schema_version: row.schema_version,
            version: row.version,
            size_bytes: row.size_bytes,
            server_count: row.server_count,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

/// A profile with its document.
#[derive(Debug, Serialize, ToSchema)]
pub struct ProfileView {
    /// Profile id.
    id: String,
    /// The game it belongs to.
    game_id: String,
    /// `default`, `shared` or `server`.
    kind: String,
    /// Name shown in the UI.
    name: String,
    /// The account that created it; null once that account is gone.
    #[schema(required = true)]
    owner_id: Option<String>,
    /// The cleanup job may delete it once no server uses it.
    allow_auto_delete: bool,
    /// `native`, or `legacy` for a conversion of an original `GameWeaver` export.
    origin: String,
    /// A converted profile needs a review; clear it with `PATCH` once reviewed.
    review_required: bool,
    /// Schema version of the document.
    schema_version: i64,
    /// Version for `If-Match`; also the `ETag` of the profile.
    version: i64,
    /// A game definition for `default` profiles, a profile overlay for the others; see
    /// `docs/dev/game-definitions.md`.
    #[schema(value_type = Object)]
    definition: Value,
    /// Creation time.
    created_at: String,
    /// Last change.
    updated_at: String,
    /// Config items that stand in each other's way, so the next config apply may refuse one of
    /// them. They do not stop a save. Empty in the answer to a version conflict.
    warnings: Vec<IssueView>,
}

fn views(issues: Vec<Issue>) -> Vec<IssueView> {
    issues.into_iter().map(IssueView::from).collect()
}

/// What the stored document of `row` has to warn about.
async fn stored_warnings(repo: &SqlProfileRepo, row: &ProfileRow) -> Result<Vec<Issue>, ApiError> {
    let Some(default) = repo
        .default_for_game(&row.game_id)
        .await
        .map_err(ApiError::internal)?
    else {
        return Ok(Vec::new());
    };
    let overlay = if row.kind == KIND_DEFAULT {
        ProfileOverlay::default()
    } else {
        stored_overlay(row)?
    };
    let layers = ProfileLayers::parse(&default, None)?;
    Ok(layers.effective(&overlay).warnings)
}

fn view(row: ProfileRow, warnings: Vec<Issue>) -> Result<ProfileView, ApiError> {
    let definition = serde_json::from_str(&row.definition_json)
        .map_err(|e| ApiError::internal(anyhow::anyhow!("stored profile {}: {e}", row.id)))?;
    Ok(ProfileView {
        id: row.id,
        game_id: row.game_id,
        kind: row.kind,
        name: row.name,
        owner_id: row.owner_id,
        allow_auto_delete: row.allow_auto_delete,
        origin: row.origin,
        review_required: row.review_required,
        schema_version: row.schema_version,
        version: row.version,
        definition,
        created_at: row.created_at,
        updated_at: row.updated_at,
        warnings: views(warnings),
    })
}

fn etag(version: i64) -> HeaderValue {
    HeaderValue::from_str(&format!("\"{version}\"")).unwrap_or(HeaderValue::from_static("\"0\""))
}

/// A profile response with its `ETag`.
fn with_etag(
    status: StatusCode,
    row: ProfileRow,
    warnings: Vec<Issue>,
) -> Result<Response, ApiError> {
    let version = row.version;
    let mut response = (status, Json(view(row, warnings)?)).into_response();
    response.headers_mut().insert(ETAG, etag(version));
    Ok(response)
}

/// Body of the 412 `version_conflict` answer.
#[derive(Debug, Serialize, ToSchema)]
pub struct ProfileConflict {
    /// `version_conflict`.
    code: &'static str,
    /// What happened.
    message: &'static str,
    /// The profile as it is now.
    current: ProfileView,
}

fn stale(current: ProfileRow) -> Result<Response, ApiError> {
    let version = current.version;
    let mut response = (
        StatusCode::PRECONDITION_FAILED,
        Json(ProfileConflict {
            code: "version_conflict",
            message: "the profile changed since it was read; the current profile is attached",
            current: view(current, Vec::new())?,
        }),
    )
        .into_response();
    response.headers_mut().insert(ETAG, etag(version));
    Ok(response)
}

fn clean_name(raw: &str) -> Result<String, ApiError> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME || name.chars().any(char::is_control) {
        return Err(ApiError::Validation(format!(
            "name: 1 to {MAX_NAME} characters without control characters"
        )));
    }
    Ok(name.to_owned())
}

async fn find(repo: &SqlProfileRepo, id: &str) -> Result<ProfileRow, ApiError> {
    match repo.get(id).await {
        Ok(row) => Ok(row),
        Err(DbError::NotFound) => Err(ApiError::not_found("no such profile")),
        Err(e) => Err(ApiError::internal(e)),
    }
}

/// The profile when the caller can see it; 404 otherwise.
async fn find_visible(
    state: &AppState,
    authz: &Authz,
    id: &str,
) -> Result<(SqlProfileRepo, ProfileRow), ApiError> {
    let repo = SqlProfileRepo::new(state.db()?.clone());
    let row = find(&repo, id).await?;
    authz.authorize(Verb::ProfileView, Some(&Scope::profile(row.id.clone())))?;
    Ok((repo, row))
}

/// Whether the caller may change `row`: a default profile needs `game.manage`, the others
/// `profile.edit` on the profile.
fn authorize_edit(authz: &Authz, row: &ProfileRow) -> Result<(), ApiError> {
    if row.kind == KIND_DEFAULT {
        authz.authorize(Verb::GameManage, None)
    } else {
        authz.authorize(Verb::ProfileEdit, Some(&Scope::profile(row.id.clone())))
    }
}

async fn game_default(repo: &SqlProfileRepo, game_id: &str) -> Result<ProfileRow, ApiError> {
    repo.default_for_game(game_id)
        .await
        .map_err(ApiError::internal)?
        .ok_or_else(|| {
            ApiError::Conflict("the game has no default profile; create it first".into())
        })
}

/// Profiles the caller can see.
///
/// Filters: `filter[game_id]`, `filter[kind]` (`default`, `shared` or `server`) and
/// `filter[in_use]` (`true` or `false`). `q` matches the name. Sort by `name` (default), `created_at`, `updated_at` or `kind`.
#[utoipa::path(
    get,
    path = "/api/v1/profiles",
    operation_id = "profiles_list",
    tag = "profiles",
    security(("session_cookie" = [])),
    params(ListDoc),
    responses(
        (status = 200, description = "A page of profiles", body = ListPage<ProfileSummary>),
        BadRequest,
        Unauthorized,
    ),
)]
async fn list(
    State(state): State<AppState>,
    authz: Authz,
    query: ListQuery<ProfileList>,
) -> Result<Json<ListPage<ProfileSummary>>, ApiError> {
    let params = query.into_params();
    let kind = match params.filters.get("kind") {
        Some(kind) if ProfileKind::parse(kind).is_some() => Some(kind.clone()),
        Some(_) => {
            return Err(ApiError::Validation(
                "filter[kind]: must be default, shared or server".into(),
            ));
        }
        None => None,
    };
    let in_use = match params.filters.get("in_use").map(String::as_str) {
        Some("true") => Some(true),
        Some("false") => Some(false),
        Some(_) => {
            return Err(ApiError::Validation(
                "filter[in_use]: must be true or false".into(),
            ));
        }
        None => None,
    };
    let query = ProfileQuery {
        q: params.q.clone(),
        game_id: params.filters.get("game_id").cloned(),
        kind,
        sort: match params.sort {
            "created_at" => ProfileSort::CreatedAt,
            "updated_at" => ProfileSort::UpdatedAt,
            "kind" => ProfileSort::Kind,
            _ => ProfileSort::Name,
        },
        descending: params.dir == SortDir::Desc,
    };
    let visible: Vec<ProfileSummary> = SqlProfileRepo::new(state.db()?.clone())
        .list(&query)
        .await
        .map_err(ApiError::internal)?
        .into_iter()
        .filter(|row| authz.can_view(&Scope::profile(row.id.clone())))
        .filter(|row| in_use.is_none_or(|wanted| (row.server_count > 0) == wanted))
        .map(ProfileSummary::from)
        .collect();
    let total = visible.len() as u64;
    let page = visible
        .into_iter()
        .skip(usize::try_from(params.offset()).unwrap_or(usize::MAX))
        .take(usize::try_from(params.limit()).unwrap_or(usize::MAX))
        .collect();
    Ok(Json(params.page_of(page, total)))
}

/// One profile with its document. The `ETag` header holds its version. Needs `profile.view`
/// on the profile.
#[utoipa::path(
    get,
    path = "/api/v1/profiles/{id}",
    operation_id = "profiles_get",
    tag = "profiles",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Profile id")),
    responses(
        (status = 200, description = "The profile", body = ProfileView),
        Unauthorized,
        NotFound,
    ),
)]
async fn get_one(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let (repo, row) = find_visible(&state, &authz, &id).await?;
    let warnings = stored_warnings(&repo, &row).await?;
    with_etag(StatusCode::OK, row, warnings)
}

/// A profile to add.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct CreateProfile {
    /// The game the profile belongs to.
    game_id: String,
    /// `shared` (default) or `default`; a game has one default profile.
    #[serde(default = "shared_kind")]
    kind: String,
    /// Name, 1 to 128 characters.
    name: String,
    /// The cleanup job may delete the profile once no server uses it; shared profiles only.
    #[serde(default)]
    allow_auto_delete: bool,
    /// A game definition for `default`, a profile overlay for `shared`.
    #[schema(value_type = Object)]
    definition: Value,
}

fn shared_kind() -> String {
    KIND_SHARED.to_owned()
}

/// Add a profile. A `default` profile needs `game.manage`; a `shared` profile needs
/// `profile.edit` and the game's default profile to exist, and the caller owns it.
#[utoipa::path(
    post,
    path = "/api/v1/profiles",
    operation_id = "profiles_create",
    tag = "profiles",
    security(("session_cookie" = [])),
    request_body = CreateProfile,
    responses(
        (status = 201, description = "The new profile", body = ProfileView),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
        (status = 413, description = "The document or a raw file is over `profiles.max_file_bytes` (`payload_too_large`)", body = super::openapi::ApiErrorBody),
    ),
)]
async fn create(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    JsonBody(body): JsonBody<CreateProfile>,
) -> Result<Response, ApiError> {
    let Some(kind @ (ProfileKind::Default | ProfileKind::Shared)) = ProfileKind::parse(&body.kind)
    else {
        return Err(ApiError::Validation(
            "kind: must be default or shared".into(),
        ));
    };
    if kind == ProfileKind::Default {
        authz.authorize(Verb::GameManage, None)?;
    } else {
        authz.authorize(Verb::ProfileEdit, None)?;
    }
    let name = clean_name(&body.name)?;
    if body.allow_auto_delete && kind != ProfileKind::Shared {
        return Err(ApiError::Validation(
            "allow_auto_delete: only shared profiles can be deleted automatically".into(),
        ));
    }
    let db = state.db()?.clone();
    SqlGameRepo::new(db.clone())
        .get(&body.game_id)
        .await
        .map_err(|e| match e {
            DbError::NotFound => ApiError::not_found("no such game"),
            other => ApiError::internal(other),
        })?;
    let rules = ProfileRules::from_settings(state.settings()?)?;
    let repo = SqlProfileRepo::new(db.clone());
    let checked = if kind == ProfileKind::Default {
        rules.check_default(&body.definition)?
    } else {
        let default = game_default(&repo, &body.game_id).await?;
        let layers = ProfileLayers::parse(&default, None)?;
        let checked = rules.check_overlay(&layers.game_default, &body.definition)?;
        authorize_overlay(&authz, &checked.overlay, None)?;
        checked.document
    };
    let at = timestamp(now());
    let owner = (kind == ProfileKind::Shared)
        .then(|| authz.account_id().map(str::to_owned))
        .flatten();
    let row = ProfileRow {
        id: gw_db::new_id(),
        game_id: body.game_id,
        kind: kind.as_str().to_owned(),
        name,
        owner_id: owner.clone(),
        allow_auto_delete: body.allow_auto_delete,
        origin: gw_db::repo::profiles::ORIGIN_NATIVE.to_owned(),
        review_required: false,
        definition_json: checked.json,
        schema_version: checked.schema_version,
        version: 1,
        created_at: at.clone(),
        updated_at: at,
    };
    insert(&state, &repo, &row, owner.as_deref()).await?;
    state.auth.audit(
        AuditEvent::new("profile.create", audit_actor(&authz))
            .target("profile", &row.id)
            .ip(ip.addr)
            .summary(format!(
                "added {} profile {}",
                row.kind,
                crate::audit::summary::label(&row.name)
            )),
    );
    with_etag(StatusCode::CREATED, row, checked.warnings)
}

/// Insert `row`; the owner, if any, becomes the profile's owner in the same transaction.
async fn insert(
    state: &AppState,
    repo: &SqlProfileRepo,
    row: &ProfileRow,
    owner: Option<&str>,
) -> Result<(), ApiError> {
    let db = state.db()?.clone();
    let (profiles, grants, insert, owner) = (
        repo.clone(),
        SqlGrantRepo::new(db.clone()),
        row.clone(),
        owner.map(str::to_owned),
    );
    db.tx(move |tx| {
        Box::pin(async move {
            profiles.create_in(tx, &insert).await?;
            if let Some(owner) = owner {
                let key = Scope::profile(insert.id.clone()).key().clone();
                grant_owner_in(tx, &grants, &key, &owner).await?;
            }
            Ok(())
        })
    })
    .await
    .map_err(|e| match e {
        DbError::Conflict if row.kind == KIND_DEFAULT => {
            ApiError::Conflict("the game already has a default profile".into())
        }
        DbError::Conflict => ApiError::Conflict("the profile conflicts with existing data".into()),
        DbError::GameLinked => game_linked(),
        other => ApiError::internal(other),
    })?;
    state.rbac.cache.invalidate(&Invalidation::All);
    Ok(())
}

/// Fields to change; at least one of the first three.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct PatchProfile {
    /// New name.
    #[serde(default)]
    name: Option<String>,
    /// New auto-delete flag; shared profiles only.
    #[serde(default)]
    allow_auto_delete: Option<bool>,
    /// New document, replacing the old one.
    #[serde(default)]
    #[schema(value_type = Option<Object>)]
    definition: Option<Value>,
    /// Only `false` is accepted: it marks a converted profile as reviewed.
    #[serde(default)]
    review_required: Option<bool>,
    /// The version the change is based on, when no `If-Match` header is sent.
    #[serde(default)]
    expected_version: Option<i64>,
}

/// The version named by `If-Match`, which carries the `ETag` of the profile.
fn if_match(headers: &HeaderMap) -> Result<Option<i64>, ApiError> {
    let Some(value) = headers.get(IF_MATCH) else {
        return Ok(None);
    };
    let bad = || ApiError::Validation("If-Match: send the ETag of the profile".into());
    let text = value.to_str().map_err(|_| bad())?.trim();
    let text = text.strip_prefix("W/").unwrap_or(text);
    text.trim_matches('"').parse().map(Some).map_err(|_| bad())
}

fn expected_version(headers: &HeaderMap, body: Option<i64>) -> Result<i64, ApiError> {
    match (if_match(headers)?, body) {
        (Some(a), Some(b)) if a != b => Err(ApiError::Validation(
            "If-Match and expected_version name different versions".into(),
        )),
        (Some(version), _) | (None, Some(version)) => Ok(version),
        (None, None) => Err(ApiError::Coded {
            status: StatusCode::PRECONDITION_REQUIRED,
            code: "precondition_required",
            message: "send the profile's version as If-Match or expected_version".into(),
        }),
    }
}

/// Change a profile. Send the version you read as `If-Match` or `expected_version`; a stale
/// version gets 412 `version_conflict` with the current profile. Needs `profile.edit` on the
/// profile, or `game.manage` for a default profile.
#[utoipa::path(
    patch,
    path = "/api/v1/profiles/{id}",
    operation_id = "profiles_patch",
    tag = "profiles",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Profile id")),
    request_body = PatchProfile,
    responses(
        (status = 200, description = "The profile after the change", body = ProfileView),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        (status = 412, description = "The profile changed since the given version (`version_conflict`)", body = ProfileConflict),
        (status = 413, description = "The document or a raw file is over `profiles.max_file_bytes` (`payload_too_large`)", body = super::openapi::ApiErrorBody),
        (status = 428, description = "Neither `If-Match` nor `expected_version` was sent (`precondition_required`)", body = super::openapi::ApiErrorBody),
    ),
)]
async fn patch(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
    headers: HeaderMap,
    JsonBody(body): JsonBody<PatchProfile>,
) -> Result<Response, ApiError> {
    let (repo, row) = find_visible(&state, &authz, &id).await?;
    authorize_edit(&authz, &row)?;
    let expected = expected_version(&headers, body.expected_version)?;
    if body.name.is_none()
        && body.allow_auto_delete.is_none()
        && body.definition.is_none()
        && body.review_required.is_none()
    {
        return Err(ApiError::Validation(
            "send at least one of name, allow_auto_delete, definition and review_required".into(),
        ));
    }
    if body.review_required == Some(true) {
        return Err(ApiError::Validation(
            "review_required: can only be cleared".into(),
        ));
    }
    if row.version != expected {
        return stale(row);
    }
    let mut next = row.clone();
    if body.review_required == Some(false) {
        next.review_required = false;
    }
    if let Some(name) = &body.name {
        next.name = clean_name(name)?;
    }
    if let Some(flag) = body.allow_auto_delete {
        if flag && row.kind != KIND_SHARED {
            return Err(ApiError::Validation(
                "allow_auto_delete: only shared profiles can be deleted automatically".into(),
            ));
        }
        next.allow_auto_delete = flag;
    }
    if let Some(document) = &body.definition {
        let rules = ProfileRules::from_settings(state.settings()?)?;
        let checked: Checked = if row.kind == KIND_DEFAULT {
            rules.check_default(document)?
        } else {
            let default = game_default(&repo, &row.game_id).await?;
            let layers = ProfileLayers::parse(&default, None)?;
            let checked = rules.check_overlay(&layers.game_default, document)?;
            // The version check below makes `row` the document this one replaces.
            authorize_overlay(&authz, &checked.overlay, Some(&stored_overlay(&row)?))?;
            authorize_profile_backups(
                state.db()?,
                &authz,
                &layers.game_default,
                &row,
                &checked.overlay,
            )
            .await?;
            checked.document
        };
        next.definition_json = checked.json;
        next.schema_version = checked.schema_version;
    }
    next.updated_at = timestamp(now());
    let db = state.db()?.clone();
    let (write, update) = (repo.clone(), next.clone());
    let saved = db
        .tx(move |tx| Box::pin(async move { write.update_in(tx, &update, expected).await }))
        .await;
    match saved {
        Ok(()) => {}
        Err(DbError::VersionConflict) => return stale(find(&repo, &row.id).await?),
        Err(DbError::NotFound) => return Err(ApiError::not_found("no such profile")),
        Err(DbError::GameLinked) => return Err(game_linked()),
        Err(other) => return Err(ApiError::internal(other)),
    }
    state.auth.audit(
        AuditEvent::new("profile.update", audit_actor(&authz))
            .target("profile", &row.id)
            .ip(ip.addr)
            .summary(crate::audit::summary::changed(
                &format!("profile {}", crate::audit::summary::label(&next.name)),
                &[
                    ("name", next.name != row.name),
                    (
                        "automatic deletion",
                        next.allow_auto_delete != row.allow_auto_delete,
                    ),
                    ("settings", next.definition_json != row.definition_json),
                    ("review flag", next.review_required != row.review_required),
                ],
            )),
    );
    let saved = find(&repo, &row.id).await?;
    let warnings = stored_warnings(&repo, &saved).await?;
    with_etag(StatusCode::OK, saved, warnings)
}

/// Remove a profile. Refused with 409 `game_linked` for the default profile of a game that
/// follows a catalog, and with 409 `profile_in_use` while servers use it. Needs `profile.edit`
/// on the profile, or `game.manage` for a default profile.
#[utoipa::path(
    delete,
    path = "/api/v1/profiles/{id}",
    operation_id = "profiles_delete",
    tag = "profiles",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Profile id")),
    responses(
        (status = 204, description = "The profile is removed"),
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn delete(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let (repo, row) = find_visible(&state, &authz, &id).await?;
    authorize_edit(&authz, &row)?;
    // Moving the servers away would not help here, so this reason comes before the usage.
    if row.kind == KIND_DEFAULT
        && SqlGameRepo::new(state.db()?.clone())
            .manager(&row.game_id)
            .await
            .map_err(|e| match e {
                DbError::NotFound => ApiError::not_found("no such profile"),
                other => ApiError::internal(other),
            })?
            .is_linked()
    {
        return Err(game_linked());
    }
    if ProfileUsages::in_use()
        .await
        .map_err(ApiError::internal)?
        .contains(&row.id)
    {
        return Err(ApiError::Coded {
            status: StatusCode::CONFLICT,
            code: "profile_in_use",
            message: "servers use this profile; change them first".into(),
        });
    }
    let db = state.db()?.clone();
    let (grants, scoped) = (SqlGrantRepo::new(db.clone()), row.id.clone());
    db.tx(move |tx| {
        Box::pin(async move {
            grants
                .delete_scope_in(tx, crate::rbac::ScopeKind::Profile.as_str(), &scoped)
                .await?;
            repo.delete_in(tx, &scoped).await
        })
    })
    .await
    .map_err(|e| match e {
        DbError::NotFound => ApiError::not_found("no such profile"),
        DbError::GameLinked => game_linked(),
        other => ApiError::internal(other),
    })?;
    state.rbac.cache.invalidate(&Invalidation::All);
    state.auth.audit(
        AuditEvent::new("profile.delete", audit_actor(&authz))
            .target("profile", &row.id)
            .ip(ip.addr)
            .summary(format!(
                "removed {} profile {}",
                row.kind,
                crate::audit::summary::label(&row.name)
            )),
    );
    Ok(StatusCode::NO_CONTENT)
}

/// Options of a clone.
#[derive(Debug, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct CloneProfile {
    /// Name of the copy; defaults to the original's name followed by ` (copy)`.
    #[serde(default)]
    name: Option<String>,
}

/// Copy a shared or server profile into a new shared profile owned by the caller. Needs
/// `profile.view` on the original and the global `profile.edit`.
#[utoipa::path(
    post,
    path = "/api/v1/profiles/{id}/clone",
    operation_id = "profiles_clone",
    tag = "profiles",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Profile id")),
    request_body = CloneProfile,
    responses(
        (status = 201, description = "The copy", body = ProfileView),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
        (status = 413, description = "The copy is over `profiles.max_file_bytes` (`payload_too_large`)", body = super::openapi::ApiErrorBody),
    ),
)]
async fn clone(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
    JsonBody(body): JsonBody<CloneProfile>,
) -> Result<Response, ApiError> {
    let (repo, source) = find_visible(&state, &authz, &id).await?;
    authz.authorize(Verb::ProfileEdit, None)?;
    if source.kind == KIND_DEFAULT {
        return Err(ApiError::Validation(
            "a default profile cannot be cloned; create a shared profile instead".into(),
        ));
    }
    let name = clean_name(&body.name.unwrap_or_else(|| {
        let base: String = source
            .name
            .chars()
            .take(MAX_NAME - " (copy)".len())
            .collect();
        format!("{base} (copy)")
    }))?;
    let document: Value = serde_json::from_str(&source.definition_json)
        .map_err(|e| ApiError::internal(anyhow::anyhow!("stored profile {}: {e}", source.id)))?;
    let rules = ProfileRules::from_settings(state.settings()?)?;
    let default = game_default(&repo, &source.game_id).await?;
    let layers = ProfileLayers::parse(&default, None)?;
    let checked = rules.check_overlay(&layers.game_default, &document)?;
    authorize_overlay(&authz, &checked.overlay, None)?;
    let checked = checked.document;
    let owner = authz.account_id().map(str::to_owned);
    let at = timestamp(now());
    let row = ProfileRow {
        id: gw_db::new_id(),
        game_id: source.game_id.clone(),
        kind: KIND_SHARED.to_owned(),
        name,
        owner_id: owner.clone(),
        allow_auto_delete: false,
        origin: gw_db::repo::profiles::ORIGIN_NATIVE.to_owned(),
        review_required: false,
        definition_json: checked.json,
        schema_version: checked.schema_version,
        version: 1,
        created_at: at.clone(),
        updated_at: at,
    };
    insert(&state, &repo, &row, owner.as_deref()).await?;
    state.auth.audit(
        AuditEvent::new("profile.clone", audit_actor(&authz))
            .target("profile", &row.id)
            .ip(ip.addr)
            .summary(format!(
                "copied profile {} as {}",
                crate::audit::summary::label(&source.name),
                crate::audit::summary::label(&row.name)
            )),
    );
    with_etag(StatusCode::CREATED, row, checked.warnings)
}

/// What to resolve.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct PreviewRequest {
    /// The game whose default profile is the base layer.
    game_id: String,
    /// A shared profile of the game to apply on top of the default.
    #[serde(default)]
    shared_profile_id: Option<String>,
    /// The server override overlay to apply last; empty when absent.
    #[serde(default, rename = "override")]
    #[schema(value_type = Option<Object>)]
    server_override: Option<Value>,
}

/// One problem found in the resolved configuration.
#[derive(Debug, Serialize, ToSchema)]
pub struct IssueView {
    /// Where, for example `resources[2].items[0].value`.
    location: String,
    /// Category, such as `template` or `invalid_path`.
    code: String,
    /// What is wrong.
    message: String,
}

impl From<Issue> for IssueView {
    fn from(issue: Issue) -> Self {
        Self {
            code: serde_json::to_value(issue.code)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default(),
            location: issue.location,
            message: issue.message,
        }
    }
}

/// The effective configuration.
#[derive(Debug, Serialize, ToSchema)]
pub struct PreviewView {
    /// The game.
    game_id: String,
    /// The shared profile applied, if any.
    #[schema(required = true)]
    shared_profile_id: Option<String>,
    /// The resolved definition: every resource, item, launch option and the stall timeout
    /// carry a `provenance` of `game_default`, `shared_profile` or `server_override`;
    /// `removals` and `warnings` list what later layers removed or could not apply. Values
    /// are templates; secrets stay as `{{gw.password}}` style placeholders.
    #[schema(value_type = Object)]
    resolved: Value,
    /// Problems with the overlays or the resolved definition; empty when it is valid.
    issues: Vec<IssueView>,
    /// Config items that stand in each other's way, so the next config apply may refuse one of
    /// them. They block nothing.
    warnings: Vec<IssueView>,
}

/// Resolve a game default, an optional shared profile and a server override into the
/// effective configuration with the layer each value came from. Nothing is stored. Needs
/// `game.view`, and `profile.view` on the shared profile.
#[utoipa::path(
    post,
    path = "/api/v1/profiles/preview",
    operation_id = "profiles_preview",
    tag = "profiles",
    security(("session_cookie" = [])),
    request_body = PreviewRequest,
    responses(
        (status = 200, description = "The effective configuration", body = PreviewView),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
        (status = 413, description = "The override is over `profiles.max_file_bytes` (`payload_too_large`)", body = super::openapi::ApiErrorBody),
    ),
)]
async fn preview(
    State(state): State<AppState>,
    authz: Authz,
    JsonBody(body): JsonBody<PreviewRequest>,
) -> Result<Json<PreviewView>, ApiError> {
    let db = state.db()?.clone();
    SqlGameRepo::new(db.clone())
        .get(&body.game_id)
        .await
        .map_err(|e| match e {
            DbError::NotFound => ApiError::not_found("no such game"),
            other => ApiError::internal(other),
        })?;
    let repo = SqlProfileRepo::new(db);
    let shared = match &body.shared_profile_id {
        Some(id) => {
            let (_, row) = find_visible(&state, &authz, id).await?;
            if row.game_id != body.game_id || row.kind != KIND_SHARED {
                return Err(ApiError::Validation(
                    "shared_profile_id: must be a shared profile of the game".into(),
                ));
            }
            Some(row)
        }
        None => None,
    };
    let default = game_default(&repo, &body.game_id).await?;
    let layers = ProfileLayers::parse(&default, shared.as_ref())?;
    let rules = ProfileRules::from_settings(state.settings()?)?;
    let document = body
        .server_override
        .filter(|v| !v.is_null())
        .unwrap_or_else(|| json!({ "schema_version": gw_gamedef::SCHEMA_VERSION }));
    let server_override = rules.parse_overlay(&document)?;
    let effective = layers.effective(&server_override);
    Ok(Json(PreviewView {
        game_id: body.game_id,
        shared_profile_id: body.shared_profile_id,
        resolved: serde_json::to_value(&effective.resolved).map_err(ApiError::internal)?,
        issues: views(effective.issues),
        warnings: views(effective.warnings),
    }))
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    fn headers(value: &str) -> HeaderMap {
        let mut map = HeaderMap::new();
        map.insert(
            IF_MATCH,
            HeaderValue::from_str(value).unwrap_or(HeaderValue::from_static("")),
        );
        map
    }

    #[test]
    fn if_match_accepts_the_etag_forms() {
        for text in ["\"3\"", "3", "W/\"3\""] {
            assert_eq!(if_match(&headers(text)).ok().flatten(), Some(3), "{text}");
        }
        assert!(if_match(&headers("\"x\"")).is_err());
        assert_eq!(if_match(&HeaderMap::new()).ok().flatten(), None);
    }

    #[test]
    fn a_version_is_required_and_must_agree() {
        assert!(matches!(
            expected_version(&HeaderMap::new(), None),
            Err(ApiError::Coded {
                status: StatusCode::PRECONDITION_REQUIRED,
                ..
            })
        ));
        assert_eq!(expected_version(&HeaderMap::new(), Some(2)).ok(), Some(2));
        assert!(expected_version(&headers("\"1\""), Some(2)).is_err());
        assert_eq!(expected_version(&headers("\"2\""), Some(2)).ok(), Some(2));
    }

    #[test]
    fn names_are_trimmed_and_bounded() {
        assert_eq!(
            clean_name("  Hard mode ").ok().as_deref(),
            Some("Hard mode")
        );
        assert!(clean_name(" ").is_err());
        assert!(clean_name("a\nb").is_err());
        assert!(clean_name(&"x".repeat(129)).is_err());
    }

    #[test]
    fn the_preview_override_field_keeps_its_wire_name() {
        // The preview request keeps the override field name of the wire form.
        let request: Result<PreviewRequest, _> =
            serde_json::from_value(json!({ "game_id": "g", "override": { "schema_version": 1 } }));
        assert!(request.is_ok_and(|r| r.server_override.is_some()));
    }
}
