//! First installs from the server: `GET /woven/v1/install/files/{name}` on the Woven listener
//! serves the bundled installers to the install scripts, gated by an enrollment token that
//! the download does not use up.
//!
//! The Woven listener is used, not the public one: hosts must reach it to enroll anyway, and
//! its certificate chains to the CA whose fingerprint the admin is shown with the token, so a
//! script pins the server before it sends the token. No client certificate is needed; one
//! that is presented is ignored.
//!
//! Order per request: the per-address install window (before anything else), the token from
//! `Authorization: Bearer` only (never the query string), admitted without being consumed
//! and counted against [`DOWNLOAD_CAP`]; every refusal answers exactly like a refused
//! enrollment. Only then the bundle state (503 `bundle_unavailable`), the name (404 unless it
//! is the bundle manifest, its signature or a listed key) and the shared download slots (503
//! `install_busy`). The token, its hash and the header are never logged or audited.
//!
//! The two install scripts are also served without a token, at [`INSTALL_SH_PATH`] and
//! [`INSTALL_PS1_PATH`]: the command an admin copies downloads the script before anything asks
//! for the token, and checks its hash itself. These are two literal routes, so no part of the
//! request names a file. The bytes come from the verified bundle in memory, never from disk,
//! and neither count against the window of the token-gated route nor hold a download slot, so
//! callers without a token cannot block an install. Without a verified bundle the answer is
//! the same 503 whatever the reason.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::header::{
    AUTHORIZATION, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE, RETRY_AFTER,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use gw_db::repo::enroll_token_downloads::{EnrollTokenDownloadRepo, SqlEnrollTokenDownloadRepo};
use gw_protocol::listener::{INSTALL_PS1_PATH, INSTALL_SH_PATH};
use gw_update::manifest::ArtifactKey;

use super::bundle::{
    BundleEntry, BundledWoven, InstallScript, InstallScripts, MANIFEST_FILE, OpenError,
    SIGNATURE_FILE, VerifiedBundle,
};
use super::enroll::PeerAddr;
use super::hosts::audit_refused;
use crate::app::AppState;
use crate::audit::{AuditActor, AuditEvent};
use crate::auth::{OpaqueToken, now, timestamp};
use crate::error::ApiError;

/// Path of the first-install download route.
pub const INSTALL_FILES_PATH: &str = "/woven/v1/install/files/{name}";
/// Install downloads accepted per client address and [`INSTALL_WINDOW`], separate from the
/// enrollment throttle.
pub const INSTALL_LIMIT: usize = 30;
/// Window of [`INSTALL_LIMIT`].
pub const INSTALL_WINDOW: Duration = Duration::from_mins(1);
/// Install scripts served without a token per client address and [`SCRIPT_WINDOW`], separate
/// from [`INSTALL_LIMIT`].
pub const SCRIPT_LIMIT: usize = 30;
/// Window of [`SCRIPT_LIMIT`].
pub const SCRIPT_WINDOW: Duration = Duration::from_mins(1);
/// Admitted download requests per enrollment token. A full script run makes four to six.
pub const DOWNLOAD_CAP: i64 = 32;
/// Error code when the bundle is not verified.
pub const BUNDLE_UNAVAILABLE: &str = "bundle_unavailable";
/// Error code when every download slot is in use.
pub const INSTALL_BUSY: &str = "install_busy";
/// Seconds a client waits before retrying a busy download.
const BUSY_RETRY_SECS: u64 = 5;
/// Message of every refused token; the same as a refused enrollment.
const REFUSED: &str = "enrollment refused";
/// Audit action of the token-gated downloads.
const ACTION: &str = "host.install_download";

/// The first-install routes, for the Woven listener.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route(INSTALL_FILES_PATH, get(download))
        .route(INSTALL_SH_PATH, get(install_sh))
        .route(INSTALL_PS1_PATH, get(install_ps1))
}

/// What a requested name resolves to in the verified bundle.
#[derive(Debug, Clone)]
pub enum BundleItem {
    /// `woven-bundle.json`.
    Manifest,
    /// `woven-bundle.json.minisig2`.
    Signature,
    /// A listed file.
    Artifact(BundleEntry),
}

impl BundleItem {
    /// The bundle manifest, its signature or the file listed under the key `name`.
    pub fn resolve(bundle: &VerifiedBundle, name: &str) -> Option<Self> {
        match name {
            MANIFEST_FILE => Some(Self::Manifest),
            SIGNATURE_FILE => Some(Self::Signature),
            _ => bundle.entry_named(name).cloned().map(Self::Artifact),
        }
    }

    /// The file name it has in the bundle dir.
    pub fn file_name(&self) -> &str {
        match self {
            Self::Manifest => MANIFEST_FILE,
            Self::Signature => SIGNATURE_FILE,
            Self::Artifact(entry) => &entry.file_name,
        }
    }

    /// The listed key, for an artifact.
    pub fn key(&self) -> Option<ArtifactKey> {
        match self {
            Self::Artifact(entry) => Some(entry.key),
            Self::Manifest | Self::Signature => None,
        }
    }
}

/// Stream `item` of `bundle` in one of the shared download slots, as an attachment when
/// `attachment` is set.
pub(crate) async fn serve(
    woven: &BundledWoven,
    bundle: &VerifiedBundle,
    item: &BundleItem,
    attachment: bool,
) -> Result<Response, ApiError> {
    let Some(slot) = woven.try_download_slot() else {
        return Err(ApiError::Coded {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: INSTALL_BUSY,
            message: "too many installer downloads are running; retry shortly".into(),
        });
    };
    let (body, size) = match item {
        BundleItem::Manifest => (
            Body::from(bundle.manifest.clone()),
            bundle.manifest.len() as u64,
        ),
        BundleItem::Signature => (
            Body::from(bundle.signature.clone()),
            bundle.signature.len() as u64,
        ),
        BundleItem::Artifact(entry) => {
            let file = woven
                .open(&bundle.version, &entry.key)
                .await
                .map_err(|e| match e {
                    OpenError::Io(_) => ApiError::internal(anyhow::anyhow!("{e}")),
                    _ => unavailable(),
                })?;
            let size = file.size;
            (file.into_body(slot), size)
        }
    };
    let mut response = file_response(body, size);
    if attachment {
        // Bundle file names are plain `[A-Za-z0-9._+-]` names, so they need no escaping.
        let value = format!("attachment; filename=\"{}\"", item.file_name());
        if let Ok(value) = HeaderValue::from_str(&value) {
            response.headers_mut().insert(CONTENT_DISPOSITION, value);
        }
    }
    Ok(response)
}

/// 200 with `body` of `size` bytes as an opaque file that is not cached.
fn file_response(body: Body, size: u64) -> Response {
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert(CONTENT_LENGTH, HeaderValue::from(size));
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// 503 `bundle_unavailable`.
pub(crate) fn unavailable() -> ApiError {
    ApiError::Coded {
        status: StatusCode::SERVICE_UNAVAILABLE,
        code: BUNDLE_UNAVAILABLE,
        message: "the Woven bundle of this server is not available".into(),
    }
}

fn refused() -> ApiError {
    ApiError::Unauthorized(REFUSED.into())
}

/// Adds `Retry-After` to a busy answer, which [`ApiError`] does not set.
pub(crate) fn with_retry(response: Response) -> Response {
    let mut response = response;
    if response.status() == StatusCode::SERVICE_UNAVAILABLE
        && response
            .extensions()
            .get::<crate::error::ErrorContent>()
            .is_some_and(|c| c.code == INSTALL_BUSY)
    {
        response
            .headers_mut()
            .insert(RETRY_AFTER, HeaderValue::from(BUSY_RETRY_SECS));
    }
    response
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
}

async fn install_sh(
    State(state): State<AppState>,
    PeerAddr(ip): PeerAddr,
) -> Result<Response, ApiError> {
    script(&state, ip, |scripts| scripts.sh.as_ref())
}

async fn install_ps1(
    State(state): State<AppState>,
    PeerAddr(ip): PeerAddr,
) -> Result<Response, ApiError> {
    script(&state, ip, |scripts| scripts.ps1.as_ref())
}

/// Serve one install script to anyone. The clone of its bytes shares them, so many slow
/// readers cost no memory for the script.
fn script(
    state: &AppState,
    ip: IpAddr,
    pick: fn(&InstallScripts) -> Option<&InstallScript>,
) -> Result<Response, ApiError> {
    let woven = state.woven()?;
    woven
        .script_limit
        .hit(&ip.to_string())
        .map_err(|wait| ApiError::RateLimited {
            retry_after_secs: Some(wait.as_secs().max(1)),
        })?;
    let bundle = woven.bundle().verified().ok_or_else(unavailable)?;
    let bytes = pick(&bundle.scripts).ok_or_else(unavailable)?.bytes.clone();
    let size = bytes.len() as u64;
    Ok(file_response(Body::from(bytes), size))
}

async fn download(
    State(state): State<AppState>,
    PeerAddr(ip): PeerAddr,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Response {
    match download_inner(&state, ip, &name, &headers).await {
        Ok(response) => response,
        Err(error) => with_retry(error.into_response()),
    }
}

async fn download_inner(
    state: &AppState,
    ip: IpAddr,
    name: &str,
    headers: &HeaderMap,
) -> Result<Response, ApiError> {
    let woven = state.woven()?;
    woven
        .install_limit
        .hit(&ip.to_string())
        .map_err(|wait| ApiError::RateLimited {
            retry_after_secs: Some(wait.as_secs().max(1)),
        })?;
    let Some(text) = bearer(headers) else {
        audit_refused(state, ACTION, ip, "missing enrollment token");
        return Err(refused());
    };
    let Some(token) = OpaqueToken::parse(text) else {
        audit_refused(state, ACTION, ip, "malformed enrollment token");
        return Err(refused());
    };
    let db = state.db()?;
    let repo = SqlEnrollTokenDownloadRepo::new(db.clone());
    let (hash, at) = (token.hash(), timestamp(now()));
    drop(token);
    let admission = db
        .tx(move |tx| Box::pin(async move { repo.admit_in(tx, &hash, &at, DOWNLOAD_CAP).await }))
        .await
        .map_err(ApiError::internal)?;
    let admitted = match admission {
        Ok(admitted) => admitted,
        Err(refusal) => {
            audit_refused(state, ACTION, ip, refusal.as_str());
            return Err(refused());
        }
    };
    let actor = AuditActor::User {
        id: admitted.created_by.clone(),
        username: admitted.creator_username.clone(),
    };
    if admitted.attempts == DOWNLOAD_CAP {
        state.auth.audit(
            AuditEvent::new(ACTION, actor.clone())
                .target("enroll_token", &admitted.token_id)
                .ip(ip)
                .summary(format!(
                    "enrollment token {} reached its cap of {DOWNLOAD_CAP} install downloads",
                    admitted.token_id
                )),
        );
    }
    let bundled = Arc::clone(woven.bundle());
    let Some(bundle) = bundled.verified() else {
        return Err(unavailable());
    };
    let Some(item) = BundleItem::resolve(&bundle, name) else {
        return Err(ApiError::not_found("not found"));
    };
    let response = serve(&bundled, &bundle, &item, false).await?;
    if let Some(key) = item.key() {
        state.auth.audit(
            AuditEvent::new(ACTION, actor)
                .target("enroll_token", &admitted.token_id)
                .ip(ip)
                .summary(format!(
                    "{key} of Woven {} downloaded with enrollment token {} of account {}",
                    bundle.version, admitted.token_id, admitted.created_by
                )),
        );
    }
    Ok(response)
}
