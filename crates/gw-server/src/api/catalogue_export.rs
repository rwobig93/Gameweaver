//! Sharing the catalogue under `/api/v1/catalogue`: the games changed since a time, a full or
//! partial export and the import of a bundle.
//!
//! `changes` and `export` need `game.view`, or nothing at all while
//! `catalogue.public_export` is on. `import` needs `game.manage`; free-form launch arguments
//! of imported definitions are kept only when the caller also holds `settings.manage`.

use std::collections::BTreeSet;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Query, State};
use axum::handler::Handler;
use axum::http::request::Parts;
use serde::Deserialize;
use utoipa::OpenApi;

use super::openapi::{BadRequest, Forbidden, Unauthorized};
use crate::app::AppState;
use crate::audit::AuditEvent;
use crate::catalogue::export::{
    Bundle, DEFAULT_MAX_IMPORT_BYTES, Exporter, ImportReport, Importer, MAX_EXPORT_SLUGS,
    MAX_IMPORT_SETTING, PUBLIC_EXPORT_SETTING, RawBundle, parse_since,
};
use crate::catalogue::games::Slug;
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::catalog::Verb;
use crate::rbac::manage::audit_actor;
use crate::rbac::{Authorized, Authz, Policy, Routes, verb};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(changes, export, import))]
pub(super) struct Doc;

/// Routes of the catalogue sharing operations.
pub fn routes() -> Routes {
    Routes::new()
        .get("/v1/catalogue/changes", changes, Policy::Public)
        .get("/v1/catalogue/export", export, Policy::Public)
        .post(
            "/v1/catalogue/import",
            import.layer(DefaultBodyLimit::disable()),
            Policy::Global(Verb::GameManage),
        )
}

/// `game.view`, or anyone while `catalogue.public_export` is on. The handlers decide because
/// the route policy cannot depend on a setting.
async fn require_reader(state: &AppState, parts: &mut Parts) -> Result<(), ApiError> {
    let public = state
        .settings
        .as_ref()
        .and_then(|s| s.get::<bool>(PUBLIC_EXPORT_SETTING).ok())
        .unwrap_or(false);
    let checked = async {
        let authz = Authz::resolve(parts, state).await?;
        if authz.disabled {
            return Err(ApiError::Forbidden("the account is disabled".into()));
        }
        crate::auth::mfa::gate(state, &authz, crate::auth::mfa::MfaAllowance::Complete).await?;
        authz.authorize(Verb::GameView, None)
    }
    .await;
    match checked {
        Err(_) if public => Ok(()),
        other => other,
    }
}

fn query<T: serde::de::DeserializeOwned>(parts: &Parts) -> Result<T, ApiError> {
    Query::<T>::try_from_uri(&parts.uri)
        .map(|q| q.0)
        .map_err(|e| ApiError::Validation(format!("invalid query: {e}")))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangesQuery {
    since: Option<String>,
}

/// Games created or changed since a time, as a catalogue bundle.
///
/// `since` is an RFC 3339 timestamp and defaults to 26 hours ago. A game counts as changed
/// when its record or its default profile changed. Needs `game.view`, or no sign-in while
/// `catalogue.public_export` is on.
#[utoipa::path(
    get,
    path = "/api/v1/catalogue/changes",
    operation_id = "catalogue_changes",
    tag = "games",
    security((), ("session_cookie" = [])),
    params(("since" = Option<String>, Query, description = "RFC 3339 timestamp; default 26 hours ago")),
    responses(
        (status = 200, description = "The changed games", body = Bundle),
        BadRequest,
        Unauthorized,
        Forbidden,
    ),
)]
async fn changes(
    State(state): State<AppState>,
    mut parts: Parts,
) -> Result<Json<Bundle>, ApiError> {
    require_reader(&state, &mut parts).await?;
    let params: ChangesQuery = query(&parts)?;
    let since = parse_since(params.since.as_deref())?;
    Ok(Json(
        Exporter::new(state.db()?.clone()).changes(&since).await?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportQuery {
    games: Option<String>,
}

/// The whole catalogue, or the games named in `games`, as a catalogue bundle.
///
/// `games` is a comma-separated list of slugs (at most 200); slugs that do not exist are
/// skipped. Needs `game.view`, or no sign-in while `catalogue.public_export` is on.
#[utoipa::path(
    get,
    path = "/api/v1/catalogue/export",
    operation_id = "catalogue_export",
    tag = "games",
    security((), ("session_cookie" = [])),
    params(("games" = Option<String>, Query, description = "Comma-separated slugs; all games when absent")),
    responses(
        (status = 200, description = "The games", body = Bundle),
        BadRequest,
        Unauthorized,
        Forbidden,
    ),
)]
async fn export(State(state): State<AppState>, mut parts: Parts) -> Result<Json<Bundle>, ApiError> {
    require_reader(&state, &mut parts).await?;
    let params: ExportQuery = query(&parts)?;
    let slugs = match params.games.as_deref() {
        None => None,
        Some(list) => {
            let mut slugs = BTreeSet::new();
            for slug in list.split(',') {
                slugs.insert(Slug::check(slug.trim()).map_err(ApiError::Validation)?);
            }
            if slugs.len() > MAX_EXPORT_SLUGS {
                return Err(ApiError::Validation(format!(
                    "games: at most {MAX_EXPORT_SLUGS} slugs"
                )));
            }
            Some(slugs)
        }
    };
    Ok(Json(
        Exporter::new(state.db()?.clone())
            .export(slugs.as_ref())
            .await?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportQuery {
    #[serde(default)]
    dry_run: bool,
}

/// Import a catalogue bundle, JSON or gzip.
///
/// Every game is checked on its own with the rules of the games and profiles APIs; invalid
/// games are rejected with their reasons and the others are imported. Games match an existing
/// one by slug or Steam ids. With `dry_run=true` nothing is written and the report shows what
/// would happen. Free-form launch arguments are removed from imported definitions unless the
/// caller holds `settings.manage`. The upload is limited by `catalogue.max_import_bytes`, also after
/// decompression. Needs `game.manage`.
#[utoipa::path(
    post,
    path = "/api/v1/catalogue/import",
    operation_id = "catalogue_import",
    tag = "games",
    security(("session_cookie" = [])),
    params(("dry_run" = Option<bool>, Query, description = "Report only; write nothing")),
    request_body(content = Bundle, content_type = "application/json", description = "A catalogue bundle; gzip data is detected by its header"),
    responses(
        (status = 200, description = "What was or would be imported", body = ImportReport),
        BadRequest,
        Unauthorized,
        Forbidden,
        (status = 413, description = "The bundle is over the size cap (`payload_too_large`)", body = super::openapi::ApiErrorBody),
    ),
)]
async fn import(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::GameManage>,
    Query(params): Query<ImportQuery>,
    body: Bytes,
) -> Result<Json<ImportReport>, ApiError> {
    let settings = state.settings()?;
    let cap = settings
        .get::<i64>(MAX_IMPORT_SETTING)
        .unwrap_or(DEFAULT_MAX_IMPORT_BYTES);
    let bundle = RawBundle::parse(&body, u64::try_from(cap).unwrap_or(0))?;
    let keep_extra_args = authz.authorize(Verb::SettingsManage, None).is_ok();
    let report = Importer::from_settings(state.db()?.clone(), Some(settings), keep_extra_args)
        .import(bundle, params.dry_run)
        .await?;
    if !params.dry_run && (!report.new.is_empty() || !report.updated.is_empty()) {
        state.auth.audit(
            AuditEvent::new("catalogue.import", audit_actor(&authz))
                .ip(ip.addr)
                .summary(format!("imported a catalogue bundle: {}", report.summary())),
        );
        state.game_images.request_run();
    }
    Ok(Json(report))
}
