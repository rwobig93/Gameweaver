//! Portable profiles and games: export one profile or game as a versioned JSON document,
//! import a profile, game, catalogue bundle or original `GameWeaver` export with a dry run, and
//! export the game list as CSV.
//!
//! Export of a profile needs `profile.view` on it; the game routes need `game.view`. Import
//! needs `game.manage` for games, default profiles, bundles and original exports, and
//! `profile.edit` for shared profiles; free-form launch arguments and new resources are kept
//! only when the caller also holds `settings.manage`.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::handler::Handler;
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use gw_db::DbError;
use gw_db::repo::profiles::{ProfileRepo, SqlProfileRepo};
use serde::{Deserialize, Serialize};
use utoipa::OpenApi;

use super::openapi::{BadRequest, Conflict, Forbidden, NotFound, Unauthorized};
use crate::app::AppState;
use crate::audit::AuditEvent;
use crate::catalogue::portable::{
    Caller, GameExport, Portable, PortableDoc, PortableReport, ProfileExport,
};
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::manage::audit_actor;
use crate::rbac::{Authz, Invalidation, Policy, Routes, Scope, Verb};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(export_profile, export_game, games_csv, import))]
pub(super) struct Doc;

const VIEW: &[Verb] = &[Verb::ProfileView];

/// Routes of the portable documents.
pub fn routes() -> Routes {
    Routes::new()
        .get(
            "/v1/profiles/{id}/export",
            export_profile,
            Policy::Scoped(VIEW),
        )
        .get(
            "/v1/games/{id}/export",
            export_game,
            Policy::Global(Verb::GameView),
        )
        .get(
            "/v1/games/export.csv",
            games_csv,
            Policy::Global(Verb::GameView),
        )
        .post(
            "/v1/portable/import",
            import.layer(DefaultBodyLimit::disable()),
            Policy::AnyGlobal(&[Verb::GameManage, Verb::ProfileEdit]),
        )
}

fn attachment(filename: &str, content_type: &'static str, body: impl IntoResponse) -> Response {
    let mut response = body.into_response();
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    if let Ok(value) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
        headers.insert(CONTENT_DISPOSITION, value);
    }
    response
}

/// Export one profile as a `gameweaver-profile` document.
///
/// A `default` profile holds a full definition, a `shared` profile an overlay. The document
/// names the game by slug and Steam ids and holds placeholders only, never values. Server
/// profiles cannot be exported. Needs `profile.view` on the profile.
#[utoipa::path(
    get,
    path = "/api/v1/profiles/{id}/export",
    operation_id = "profiles_export",
    tag = "profiles",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Profile id")),
    responses(
        (status = 200, description = "The profile document, sent as a download", body = ProfileExport),
        BadRequest,
        Unauthorized,
        NotFound,
    ),
)]
async fn export_profile(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let row = match SqlProfileRepo::new(state.db()?.clone()).get(&id).await {
        Ok(row) => row,
        Err(DbError::NotFound) => return Err(ApiError::not_found("no such profile")),
        Err(other) => return Err(ApiError::internal(other)),
    };
    authz.authorize(Verb::ProfileView, Some(&Scope::profile(row.id.clone())))?;
    let document = Portable::from_settings(state.db()?.clone(), state.settings.as_deref())
        .export_profile(&row)
        .await?;
    let filename = format!(
        "{}-{}.gameweaver-profile.json",
        document.game.slug, row.kind
    );
    Ok(attachment(&filename, "application/json", Json(document)))
}

/// Export one game with its metadata and default profile as a `gameweaver-game` document.
/// Needs `game.view`.
#[utoipa::path(
    get,
    path = "/api/v1/games/{id}/export",
    operation_id = "games_export",
    tag = "games",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Game id")),
    responses(
        (status = 200, description = "The game document, sent as a download", body = GameExport),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn export_game(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let document = Portable::from_settings(state.db()?.clone(), state.settings.as_deref())
        .export_game(&id)
        .await?
        .ok_or_else(|| ApiError::not_found("no such game"))?;
    let filename = format!("{}.gameweaver-game.json", document.game.slug);
    Ok(attachment(&filename, "application/json", Json(document)))
}

/// The game list as CSV, replacing the spreadsheet export of the original `GameWeaver`.
///
/// Columns: name, slug, source, Steam app ids, supported systems, latest version, genres,
/// developers, publishers, store URL and last change. Cells that start with `=`, `+`, `-`,
/// `@`, a tab or a carriage return get a leading `'` so a spreadsheet shows them as text.
/// Needs `game.view`.
#[utoipa::path(
    get,
    path = "/api/v1/games/export.csv",
    operation_id = "games_export_csv",
    tag = "games",
    security(("session_cookie" = [])),
    responses(
        (status = 200, description = "The games as CSV", body = String, content_type = "text/csv"),
        Unauthorized,
        Forbidden,
    ),
)]
async fn games_csv(State(state): State<AppState>) -> Result<Response, ApiError> {
    let csv = Portable::from_settings(state.db()?.clone(), state.settings.as_deref())
        .games_csv()
        .await?;
    Ok(attachment(
        "games.csv",
        "text/csv; charset=utf-8",
        (StatusCode::OK, csv),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportQuery {
    #[serde(default)]
    dry_run: bool,
}

/// The body of an import: any of the documents `import` accepts.
#[derive(Serialize, utoipa::ToSchema)]
#[allow(dead_code)]
struct PortableDocumentSchema {
    /// `gameweaver-profile` or `gameweaver-game`; a catalogue bundle uses `format`
    /// `gameweaver-catalogue` instead and an original export has neither.
    kind: String,
}

/// Import a profile, a game, a catalogue bundle or an original `GameWeaver` game export.
///
/// The document is JSON or gzip, told apart by its `kind` (`gameweaver-profile`,
/// `gameweaver-game`), its `format` (`gameweaver-catalogue`) or the property names of the
/// original export. Everything is validated with the rules of the games and profiles APIs;
/// the report lists what is new, changed, unchanged or turned down (with the reasons), the
/// diff of the default profile and, for an original export, what the conversion dropped.
/// Original exports are marked `origin: legacy` and need a review. With `dry_run=true`
/// nothing is written. Games and default profiles need `game.manage`, shared profiles
/// `profile.edit`; free-form launch arguments and new resources are removed or refused unless
/// the caller holds `settings.manage`. The size cap is `catalogue.max_import_bytes` after
/// decompression, and `profiles.max_file_bytes` applies to every profile document.
#[utoipa::path(
    post,
    path = "/api/v1/portable/import",
    operation_id = "portable_import",
    tag = "games",
    security(("session_cookie" = [])),
    params(("dry_run" = Option<bool>, Query, description = "Report only; write nothing")),
    request_body(content = PortableDocumentSchema, content_type = "application/json", description = "A profile, game or catalogue document, or an original GameWeaver game export; gzip data is detected by its header"),
    responses(
        (status = 200, description = "What was or would be imported", body = PortableReport),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
        (status = 413, description = "The document is over the size cap (`payload_too_large`)", body = super::openapi::ApiErrorBody),
    ),
)]
async fn import(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Query(params): Query<ImportQuery>,
    body: Bytes,
) -> Result<Json<PortableReport>, ApiError> {
    let settings = state.settings()?;
    let doc = PortableDoc::parse(&body, Portable::import_cap(settings))?;
    let allowed = |verb| authz.authorize(verb, None).is_ok();
    let caller = Caller {
        manage_games: allowed(Verb::GameManage),
        edit_profiles: allowed(Verb::ProfileEdit),
        manage_settings: allowed(Verb::SettingsManage),
        account_id: authz.account_id().map(str::to_owned),
    };
    let report = Portable::from_settings(state.db()?.clone(), Some(settings))
        .import(doc, &caller, params.dry_run)
        .await?;
    if report.wrote() {
        state.game_images.request_run();
        if report.shared_profile.is_some() {
            state.rbac.cache.invalidate(&Invalidation::All);
        }
        state.auth.audit(
            AuditEvent::new("portable.import", audit_actor(&authz))
                .ip(ip.addr)
                .summary(format!(
                    "imported a {} document: {}",
                    report.kind,
                    report.summary()
                )),
        );
    }
    Ok(Json(report))
}
