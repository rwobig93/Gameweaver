//! Mods of game servers.
//!
//! Listing needs `server.view`; installing, updating, removing and changing a mod need
//! `server.files.write`. Callers who cannot see the server get 404. Installs, updates and
//! removals are activities on the server's host: it stops the server first and starts it
//! again when it should run.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use utoipa::{OpenApi, ToSchema};

use super::auth::JsonBody;
use super::openapi::{BadRequest, Conflict, Forbidden, NotFound, Unauthorized};
use crate::app::AppState;
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::mods::{ModRequest, Mods, ServerMod};
use crate::rbac::catalog::Verb;
use crate::rbac::{Authz, Policy, Routes};

const VIEW: &[Verb] = &[Verb::ServerView];
const FILES_WRITE: &[Verb] = &[Verb::ServerFilesWrite];

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(list, install, update_all, patch_mod, uninstall))]
pub(super) struct Doc;

/// Routes of server mods.
pub fn routes() -> Routes {
    Routes::new()
        .get("/v1/servers/{id}/mods", list, Policy::Scoped(VIEW))
        .post(
            "/v1/servers/{id}/mods",
            install,
            Policy::Scoped(FILES_WRITE),
        )
        .post(
            "/v1/servers/{id}/mods/update",
            update_all,
            Policy::Scoped(FILES_WRITE),
        )
        .patch(
            "/v1/servers/{id}/mods/{mod_id}",
            patch_mod,
            Policy::Scoped(FILES_WRITE),
        )
        .delete(
            "/v1/servers/{id}/mods/{mod_id}",
            uninstall,
            Policy::Scoped(FILES_WRITE),
        )
}

/// A mod of a server.
#[derive(Debug, Serialize, ToSchema)]
struct ModView {
    /// Mod id.
    id: String,
    /// `workshop` or `manual`.
    source: String,
    /// Workshop item id, or the file name of a manual mod.
    external_id: String,
    /// Display name.
    name: String,
    /// `installing`, `installed`, `failed` or `uninstalling`.
    state: String,
    /// The version installed: the workshop item's update time (Unix seconds) or the file's
    /// version. Empty before the first install finishes.
    installed_version: String,
    /// The newest version known.
    latest_version: String,
    /// When the newest version was last checked.
    latest_checked_at: Option<String>,
    /// A newer version than the installed one is known.
    update_available: bool,
    /// Whether the mod should be loaded.
    enabled: bool,
    /// Position among the server's mods, lowest first.
    load_order: i64,
    /// The last activity of this mod.
    activity_id: Option<String>,
    /// Why the last activity failed; empty otherwise.
    last_error: String,
}

impl From<ServerMod> for ModView {
    fn from(m: ServerMod) -> Self {
        let row = m.view.server_mod;
        Self {
            id: row.mod_id,
            source: m.view.source,
            external_id: m.view.external_id,
            name: m.view.name,
            state: row.state,
            installed_version: row.installed_version,
            latest_version: m.view.latest_version,
            latest_checked_at: m.view.latest_checked_at,
            update_available: m.update_available,
            enabled: row.enabled,
            load_order: row.load_order,
            activity_id: row.command_id,
            last_error: row.last_error,
        }
    }
}

/// The mods of a server.
#[derive(Debug, Serialize, ToSchema)]
struct ModList {
    /// By load order.
    mods: Vec<ModView>,
}

/// A mod to install: exactly one of `workshop` and `file_id`.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct InstallMod {
    /// A workshop item id or its `steamcommunity.com` link.
    #[serde(default)]
    workshop: Option<String>,
    /// A file of the server's game (`/api/v1/games/{id}/files`).
    #[serde(default)]
    file_id: Option<String>,
}

/// A queued mod install.
#[derive(Debug, Serialize, ToSchema)]
struct InstallAccepted {
    /// The activity that installs it.
    activity_id: String,
    /// The mod.
    mod_id: String,
}

/// Queued mod updates.
#[derive(Debug, Serialize, ToSchema)]
struct UpdateAccepted {
    /// One activity per mod with a newer version; empty when every mod is current.
    activity_ids: Vec<String>,
}

/// A queued mod removal.
#[derive(Debug, Serialize, ToSchema)]
struct UninstallAccepted {
    /// The activity that removes it.
    activity_id: String,
}

/// Mod settings to change; a field left out keeps its value.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct PatchMod {
    /// Whether the mod should be loaded.
    #[serde(default)]
    enabled: Option<bool>,
    /// Position among the server's mods, -10000 to 10000.
    #[serde(default)]
    load_order: Option<i64>,
}

const MAX_INPUT: usize = 512;

impl InstallMod {
    fn request(self) -> Result<ModRequest, ApiError> {
        match (self.workshop, self.file_id) {
            (Some(input), None) if !input.trim().is_empty() && input.len() <= MAX_INPUT => {
                Ok(ModRequest::Workshop(input))
            }
            (None, Some(id)) if !id.is_empty() && id.len() <= 64 => Ok(ModRequest::File(id)),
            _ => Err(ApiError::Validation(
                "send exactly one of workshop (an item id or link) and file_id".into(),
            )),
        }
    }
}

/// List a server's mods with their state and whether an update is available. Needs
/// `server.view`.
#[utoipa::path(
    get,
    path = "/api/v1/servers/{id}/mods",
    operation_id = "servers_mods_list",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    responses(
        (status = 200, description = "The server's mods", body = ModList),
        Unauthorized,
        NotFound,
    ),
)]
async fn list(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Json<ModList>, ApiError> {
    let row = state.servers()?.authorized(&authz, &id, VIEW).await?;
    let mods = Mods::of(&state)?.list(&row).await?;
    Ok(Json(ModList {
        mods: mods.into_iter().map(ModView::from).collect(),
    }))
}

/// Install a mod: a Steam Workshop item (games whose definition names a workshop app) or a
/// file of the game's file store. The host stops the server, places the mod's files in its
/// own folder below the game's mod directory and starts the server again when it should
/// run. Files the mod did not place are never overwritten. Needs `server.files.write`.
#[utoipa::path(
    post,
    path = "/api/v1/servers/{id}/mods",
    operation_id = "servers_mods_install",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    request_body = InstallMod,
    responses(
        (status = 202, description = "The install activity", body = InstallAccepted),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
        (status = 502, description = "The Steam Web API cannot be reached (`workshop_unreachable`)", body = super::openapi::ApiErrorBody),
    ),
)]
async fn install(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
    JsonBody(body): JsonBody<InstallMod>,
) -> Result<Response, ApiError> {
    let row = state
        .servers()?
        .authorized(&authz, &id, FILES_WRITE)
        .await?;
    let request = body.request()?;
    let (activity_id, mod_id) = Mods::of(&state)?
        .install(&authz, &row, &request, ip.addr)
        .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(InstallAccepted {
            activity_id,
            mod_id,
        }),
    )
        .into_response())
}

/// Install the newest version of every mod that has one. Nothing updates by itself; this is
/// the only way updates are installed. Needs `server.files.write`.
#[utoipa::path(
    post,
    path = "/api/v1/servers/{id}/mods/update",
    operation_id = "servers_mods_update",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    responses(
        (status = 202, description = "The update activities", body = UpdateAccepted),
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn update_all(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let row = state
        .servers()?
        .authorized(&authz, &id, FILES_WRITE)
        .await?;
    let activity_ids = Mods::of(&state)?.update_all(&authz, &row, ip.addr).await?;
    Ok((StatusCode::ACCEPTED, Json(UpdateAccepted { activity_ids })).into_response())
}

/// Enable or disable a mod or change its load order. Needs `server.files.write`.
#[utoipa::path(
    patch,
    path = "/api/v1/servers/{id}/mods/{mod_id}",
    operation_id = "servers_mods_patch",
    tag = "servers",
    security(("session_cookie" = [])),
    params(
        ("id" = String, Path, description = "Server id"),
        ("mod_id" = String, Path, description = "Mod id"),
    ),
    request_body = PatchMod,
    responses(
        (status = 200, description = "The mod after the change", body = ModView),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn patch_mod(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path((id, mod_id)): Path<(String, String)>,
    JsonBody(body): JsonBody<PatchMod>,
) -> Result<Json<ModView>, ApiError> {
    let row = state
        .servers()?
        .authorized(&authz, &id, FILES_WRITE)
        .await?;
    let changed = Mods::of(&state)?
        .set_options(
            &authz,
            &row,
            &mod_id,
            body.enabled,
            body.load_order,
            ip.addr,
        )
        .await?;
    Ok(Json(changed.into()))
}

/// Remove a mod: the host stops the server and deletes exactly the files the mod's installs
/// placed, then the folders they created when empty. Files the game wrote there stay. Needs
/// `server.files.write`.
#[utoipa::path(
    delete,
    path = "/api/v1/servers/{id}/mods/{mod_id}",
    operation_id = "servers_mods_uninstall",
    tag = "servers",
    security(("session_cookie" = [])),
    params(
        ("id" = String, Path, description = "Server id"),
        ("mod_id" = String, Path, description = "Mod id"),
    ),
    responses(
        (status = 202, description = "The removal activity", body = UninstallAccepted),
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn uninstall(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path((id, mod_id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let row = state
        .servers()?
        .authorized(&authz, &id, FILES_WRITE)
        .await?;
    let activity_id = Mods::of(&state)?
        .uninstall(&authz, &row, &mod_id, ip.addr)
        .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(UninstallAccepted { activity_id }),
    )
        .into_response())
}
