//! The Woven bundle shipped with this server and the Woven update source, for holders of
//! `system.update`: `GET /api/v1/updates/woven-bundle`.

use std::collections::HashMap;

use axum::Json;
use axum::extract::State;
use gw_db::repo::hosts::{HostRepo, HostTelemetryRepo, SqlHostRepo};
use gw_protocol::inventory::InstallKind;
use serde::Serialize;
use utoipa::{OpenApi, ToSchema};

use super::openapi::{Forbidden, Unauthorized};
use crate::app::AppState;
use crate::error::ApiError;
use crate::rbac::catalog::Verb;
use crate::rbac::{Policy, Routes};
use crate::woven::update_source::{RELEASE, SERVER, WOVEN_RELEASE_FALLBACK, WOVEN_SOURCE};
use crate::woven::update_target::UpdateQuery;

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(bundle_status))]
pub(super) struct Doc;

/// Routes of the bundle status.
pub fn routes() -> Routes {
    Routes::new().get(
        "/v1/updates/woven-bundle",
        bundle_status,
        Policy::Global(Verb::SystemUpdate),
    )
}

/// One file listed in the verified bundle.
#[derive(Debug, Serialize, ToSchema)]
pub struct WovenBundleArtifactView {
    /// Artifact key, such as `woven-deb-x86_64-unknown-linux-musl`, `install-sh` or
    /// `verifier-x86_64-pc-windows-msvc`.
    key: String,
    /// File name in the bundle dir.
    file_name: String,
    /// Size in bytes.
    size: u64,
    /// Lower-case hex SHA-256.
    sha256: String,
}

/// Where the bundle was looked for.
#[derive(Debug, Serialize, ToSchema)]
pub struct WovenBundleLocationView {
    /// `install_kind`, `boot_config` (`updates.woven_bundle_dir`) or `none`.
    source: String,
    /// The server's install kind, such as `tarball` or `unmanaged`.
    install_kind: String,
    /// The bundle dir; null when the install has none.
    #[schema(required = true)]
    path: Option<String>,
}

/// The Woven bundle and the Woven update source.
#[derive(Debug, Serialize, ToSchema)]
pub struct WovenBundleView {
    /// `updates.woven_source`: `server` or `release`.
    source: String,
    /// `updates.woven_release_fallback`; only used with source `server`.
    release_fallback: bool,
    /// `verifying`, `verified`, `missing` or `invalid`.
    status: String,
    /// Why the bundle is missing or invalid.
    #[schema(required = true)]
    reason: Option<String>,
    /// The version the bundle must have: this server's.
    expected_version: String,
    /// The verified bundle's version.
    #[schema(required = true)]
    version: Option<String>,
    /// Listed files of the verified bundle.
    artifacts: Vec<WovenBundleArtifactView>,
    /// Where the bundle was looked for; null until the first check ran.
    #[schema(required = true)]
    location: Option<WovenBundleLocationView>,
    /// When the bundle was verified, RFC 3339.
    #[schema(required = true)]
    verified_at: Option<String>,
    /// Warnings, such as bundle files the service account may be able to change.
    warnings: Vec<String>,
    /// Hosts whose update target comes from the release fallback.
    fallback_hosts: u64,
    /// Why the fallback is in use, when it is.
    #[schema(required = true)]
    fallback_reason: Option<String>,
}

/// The bundle status, the source and fallback settings, and the hosts on a fallback target.
#[utoipa::path(
    get,
    path = "/api/v1/updates/woven-bundle",
    operation_id = "updates_woven_bundle",
    tag = "updates",
    security(("session_cookie" = [])),
    responses((status = 200, description = "The Woven bundle", body = WovenBundleView), Unauthorized, Forbidden),
)]
async fn bundle_status(State(state): State<AppState>) -> Result<Json<WovenBundleView>, ApiError> {
    let woven = state.woven()?;
    let bundle = woven.bundle();
    let setting = |key: &str| {
        state
            .settings
            .as_ref()
            .and_then(|s| s.get::<String>(key).ok())
    };
    let source = match setting(WOVEN_SOURCE).as_deref() {
        Some(RELEASE) => RELEASE,
        _ => SERVER,
    };
    let release_fallback = state
        .settings
        .as_ref()
        .and_then(|s| s.get::<bool>(WOVEN_RELEASE_FALLBACK).ok())
        .unwrap_or(false);
    let status = bundle.status();
    let (fallback_hosts, fallback_reason) = fallback_hosts(&state).await?;
    let verified = status.verified();
    Ok(Json(WovenBundleView {
        source: source.to_owned(),
        release_fallback,
        status: status.name().to_owned(),
        reason: status.reason().map(str::to_owned),
        expected_version: bundle.expected_version().to_string(),
        version: verified.map(|b| b.version.to_string()),
        artifacts: verified.map_or_default(|b| {
            b.entries
                .values()
                .map(|e| WovenBundleArtifactView {
                    key: e.key.to_string(),
                    file_name: e.file_name.clone(),
                    size: e.size,
                    sha256: e.sha256.clone(),
                })
                .collect()
        }),
        location: bundle.location().map(|l| WovenBundleLocationView {
            source: l.source.as_str().to_owned(),
            install_kind: l.install,
            path: l.dir.map(|d| d.display().to_string()),
        }),
        verified_at: verified.map(|b| b.verified_at.to_string()),
        warnings: verified.map_or_default(|b| b.warnings.clone()),
        fallback_hosts,
        fallback_reason,
    }))
}

/// Hosts whose current target is a release fallback, and the reason of the first one.
async fn fallback_hosts(state: &AppState) -> Result<(u64, Option<String>), ApiError> {
    let woven = state.woven()?;
    let repo = SqlHostRepo::new(state.db()?.clone());
    let hosts = repo.list().await.map_err(ApiError::internal)?;
    let telemetry: HashMap<String, _> = repo
        .list_telemetry()
        .await
        .map_err(ApiError::internal)?
        .into_iter()
        .map(|row| (row.id.clone(), row))
        .collect();
    let targets = woven.update_targets();
    let (mut count, mut reason) = (0, None);
    for host in hosts {
        let Some(extra) = telemetry.get(&host.id) else {
            continue;
        };
        let failed: Vec<String> = serde_json::from_str(&extra.failed_versions).unwrap_or_default();
        let status = targets.status(&UpdateQuery {
            woven_version: &host.woven_version,
            install_kind: InstallKind::parse(&extra.install_kind),
            target: &extra.target,
            failed_versions: &failed,
        });
        if status.fallback {
            count += 1;
            if reason.is_none() {
                reason = status.fallback_reason;
            }
        }
    }
    Ok((count, reason))
}
