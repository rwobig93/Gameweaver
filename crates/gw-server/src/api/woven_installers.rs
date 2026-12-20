//! Signed-in downloads of the Woven installers bundled with this server, for the Add host
//! dialog: `GET /api/v1/hosts/woven-installers` and `.../{name}`. Needs `host.enroll`, the
//! verb that creates enrollment tokens, so it adds no capability; the files are public signed
//! artifacts, so there is no step-up. Downloads share the first-install download slots.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use gw_update::manifest::{ArtifactKey, Component};
use serde::Serialize;
use utoipa::{OpenApi, ToSchema};

use super::openapi::{Conflict, Forbidden, NotFound, Unauthorized};
use crate::app::AppState;
use crate::audit::AuditEvent;
use crate::error::ApiError;
use crate::rbac::catalog::Verb;
use crate::rbac::manage::audit_actor;
use crate::rbac::{Authorized, Policy, Routes, verb};
use crate::woven::bundle::{MANIFEST_FILE, SIGNATURE_FILE};
use crate::woven::install::{BUNDLE_UNAVAILABLE, BundleItem, serve, with_retry};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(list_installers, download_installer))]
pub(super) struct Doc;

/// Routes of the installer downloads.
pub fn routes() -> Routes {
    Routes::new()
        .get(
            "/v1/hosts/woven-installers",
            list_installers,
            Policy::Global(Verb::HostEnroll),
        )
        .get(
            "/v1/hosts/woven-installers/{name}",
            download_installer,
            Policy::Global(Verb::HostEnroll),
        )
}

/// One downloadable file of the bundle.
#[derive(Debug, Serialize, ToSchema)]
pub struct WovenInstallerFile {
    /// Artifact key; the name to download it by.
    key: String,
    /// `woven`, `update_helper`, `install_script` or `verifier`.
    role: String,
    /// `linux` or `windows`.
    os: String,
    /// Install kind (`tarball`, `deb`, `rpm`, `zip`, `nsis`); null for scripts and checkers.
    #[schema(required = true)]
    kind: Option<String>,
    /// Target triple; null for the scripts.
    #[schema(required = true)]
    target: Option<String>,
    /// File name it is saved as.
    file_name: String,
    /// Size in bytes.
    size: u64,
    /// Lower-case hex SHA-256.
    sha256: String,
}

/// The installers this server can hand out.
#[derive(Debug, Serialize, ToSchema)]
pub struct WovenInstallersView {
    /// `verifying`, `verified`, `missing` or `invalid`.
    status: String,
    /// Why the bundle cannot be used.
    #[schema(required = true)]
    reason: Option<String>,
    /// The bundle's Woven version; null unless verified.
    #[schema(required = true)]
    version: Option<String>,
    /// File name of the signed bundle manifest.
    manifest_file: String,
    /// File name of its signature.
    signature_file: String,
    /// Every listed file; empty unless verified.
    files: Vec<WovenInstallerFile>,
}

fn os_of(windows: bool) -> String {
    if windows { "windows" } else { "linux" }.to_owned()
}

fn describe(key: ArtifactKey, file_name: &str, size: u64, sha256: &str) -> WovenInstallerFile {
    let (role, os, kind, target) = match key {
        ArtifactKey::Package {
            component,
            kind,
            target,
        } => (
            if component == Component::UpdateHelper {
                "update_helper"
            } else {
                "woven"
            },
            os_of(target.triple().contains("windows")),
            Some(kind.as_str().to_owned()),
            Some(target.triple().to_owned()),
        ),
        ArtifactKey::InstallSh => ("install_script", os_of(false), None, None),
        ArtifactKey::InstallPs1 => ("install_script", os_of(true), None, None),
        ArtifactKey::Verifier(target) => (
            "verifier",
            os_of(target.triple().contains("windows")),
            None,
            Some(target.triple().to_owned()),
        ),
    };
    WovenInstallerFile {
        key: key.to_string(),
        role: role.to_owned(),
        os,
        kind,
        target,
        file_name: file_name.to_owned(),
        size,
        sha256: sha256.to_owned(),
    }
}

/// The bundle state and its files with sizes and SHA-256 values.
#[utoipa::path(
    get,
    path = "/api/v1/hosts/woven-installers",
    operation_id = "hosts_woven_installers",
    tag = "hosts",
    security(("session_cookie" = [])),
    responses((status = 200, description = "The bundled installers", body = WovenInstallersView), Unauthorized, Forbidden),
)]
async fn list_installers(
    State(state): State<AppState>,
) -> Result<Json<WovenInstallersView>, ApiError> {
    let status = state.woven()?.bundle().status();
    let verified = status.verified();
    Ok(Json(WovenInstallersView {
        status: status.name().to_owned(),
        reason: status.reason().map(str::to_owned),
        version: verified.map(|b| b.version.to_string()),
        manifest_file: MANIFEST_FILE.to_owned(),
        signature_file: SIGNATURE_FILE.to_owned(),
        files: verified.map_or_default(|b| {
            b.entries
                .values()
                .map(|e| describe(e.key, &e.file_name, e.size, &e.sha256))
                .collect()
        }),
    }))
}

/// Download `woven-bundle.json`, its signature or a listed file as an attachment. 409
/// `bundle_unavailable` when the bundle is not verified, 503 `install_busy` with
/// `Retry-After` when too many downloads run.
#[utoipa::path(
    get,
    path = "/api/v1/hosts/woven-installers/{name}",
    operation_id = "hosts_woven_installer_download",
    tag = "hosts",
    security(("session_cookie" = [])),
    params(("name" = String, Path, description = "`woven-bundle.json`, `woven-bundle.json.minisig2` or an artifact key")),
    responses(
        (status = 200, description = "The file", content_type = "application/octet-stream", body = Vec<u8>),
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
        (status = 503, description = "Too many downloads are running (`install_busy`)", body = super::openapi::ApiErrorBody),
    ),
)]
async fn download_installer(
    State(state): State<AppState>,
    Authorized(authz, _): Authorized<verb::HostEnroll>,
    Path(name): Path<String>,
) -> Response {
    let result = async {
        let woven = state.woven()?;
        let bundled = woven.bundle();
        let Some(bundle) = bundled.verified() else {
            return Err(ApiError::Coded {
                status: StatusCode::CONFLICT,
                code: BUNDLE_UNAVAILABLE,
                message: "the Woven bundle of this server is not available".into(),
            });
        };
        let item =
            BundleItem::resolve(&bundle, &name).ok_or_else(|| ApiError::not_found("not found"))?;
        let response = serve(bundled, &bundle, &item, true).await?;
        if let Some(key) = item.key() {
            state.auth.audit(
                AuditEvent::new("host.installer_download", audit_actor(&authz))
                    .summary(format!("{key} of Woven {} downloaded", bundle.version)),
            );
        }
        Ok(response)
    }
    .await;
    match result {
        Ok(response) => response,
        Err(error) => with_retry(error.into_response()),
    }
}
