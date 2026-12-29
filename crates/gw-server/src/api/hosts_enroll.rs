//! Host enrollment tokens, disabling and removal under `/api/v1/hosts`.
//!
//! Creating a token needs `host.enroll`; disabling or removing a host needs `host.manage` on
//! it. Creating a token and removing a host ask for a fresh second factor
//! (`auth.stepup.hosts`). The Woven side of enrollment is served on the Woven listener
//! (`woven::enroll`).

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::http::header::CACHE_CONTROL;
use axum::response::{IntoResponse, Response};
use gw_db::repo::hosts::HostRow;
use serde::{Deserialize, Serialize};
use utoipa::{OpenApi, ToSchema};

use super::auth::JsonBody;
use super::openapi::{BadRequest, Forbidden, NotFound, Unauthorized};
use crate::app::AppState;
use crate::auth::stepup::{OperationGroup, require_fresh_mfa};
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::catalog::Verb;
use crate::rbac::{Authorized, Authz, Policy, Routes, verb};
use crate::woven::hosts::{CreatedEnrollment, DEFAULT_TOKEN_TTL_MINUTES, Hosts, clean_label};
use crate::woven::install_commands::HostInstall;

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(create_enrollment, disable_host, delete_host))]
pub(super) struct Doc;

const MANAGE: &[Verb] = &[Verb::HostManage];

/// Routes for enrollment tokens and host removal.
pub fn routes() -> Routes {
    Routes::new()
        .post(
            "/v1/hosts/enrollments",
            create_enrollment,
            Policy::Global(Verb::HostEnroll),
        )
        .post(
            "/v1/hosts/{id}/disable",
            disable_host,
            Policy::Scoped(MANAGE),
        )
        .delete("/v1/hosts/{id}", delete_host, Policy::Scoped(MANAGE))
}

/// Body of `POST /api/v1/hosts/enrollments`.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct NewEnrollment {
    /// Up to 64 characters; becomes the host's name. The host's own name is used when empty.
    #[serde(default)]
    label: Option<String>,
    /// Minutes the token stays valid, 1 to 1440; 30 when omitted.
    #[serde(default)]
    ttl_minutes: Option<u32>,
}

/// Commands that enroll a host with Woven already installed, ready to copy. They ask for the
/// token, so it stays out of the shell history and the process list.
#[derive(Debug, Serialize, ToSchema)]
struct InstallCommands {
    /// For a Linux shell, after a tarball or `install.sh` install (`/opt/gameweaver`).
    linux: String,
    /// For a Linux shell, after a deb or rpm package install (`/usr/bin`).
    linux_package: String,
    /// For PowerShell on Windows.
    windows: String,
}

/// A new enrollment token. The token is in this response only and works once.
#[derive(Debug, Serialize, ToSchema)]
struct HostEnrollmentView {
    /// Token id, as recorded in the audit log.
    id: String,
    /// The token, 64 hex characters.
    token: String,
    /// Label of the token.
    label: String,
    /// The token is refused at or after this time.
    expires_at: String,
    /// Where Woven reaches this server.
    server_url: String,
    /// Lowercase hex SHA-256 of the CA's public key; Woven trusts the server only when its
    /// certificate chains to this key.
    ca_sha256: String,
    /// Enrollment commands for a host that has Woven installed.
    commands: InstallCommands,
    /// Commands that download, check, install and enroll Woven, per source.
    install: HostInstall,
}

impl From<CreatedEnrollment> for HostEnrollmentView {
    fn from(created: CreatedEnrollment) -> Self {
        // The address holds only letters, digits, `.`, `-` and `:` (`WovenEndpoint`), and
        // brackets around an IPv6 address, which are a file name pattern in a shell.
        let server = if created.server_url.contains('[') {
            format!("'{}'", created.server_url)
        } else {
            created.server_url.clone()
        };
        let args = format!("enroll --server {server} --ca-sha256 {}", created.ca_sha256);
        Self {
            commands: InstallCommands {
                linux: format!("/opt/gameweaver/bin/gw-woven {args}"),
                linux_package: format!("/usr/bin/gw-woven {args}"),
                windows: format!("& \"$env:ProgramFiles\\Gameweaver\\Woven\\gw-woven.exe\" {args}"),
            },
            install: created.install,
            id: created.id,
            token: created.token.to_string(),
            label: created.label,
            expires_at: created.expires_at,
            server_url: created.server_url,
            ca_sha256: created.ca_sha256,
        }
    }
}

/// A host.
#[derive(Debug, Serialize, ToSchema)]
pub struct HostView {
    /// Host id.
    id: String,
    /// Name shown in the UI.
    name: String,
    /// The account that enrolled it; null once that account is gone.
    #[schema(required = true)]
    owner_id: Option<String>,
    /// Disabled hosts cannot connect.
    enabled: bool,
    /// Operating system reported at enrollment.
    os: String,
    /// CPU architecture reported at enrollment.
    arch: String,
    /// Woven version last reported.
    woven_version: String,
    /// Last time the host was connected.
    #[schema(required = true)]
    last_seen_at: Option<String>,
    /// Enrollment time.
    created_at: String,
}

impl From<HostRow> for HostView {
    fn from(row: HostRow) -> Self {
        Self {
            id: row.id,
            name: row.name,
            owner_id: row.owner_id,
            enabled: row.enabled,
            os: row.os,
            arch: row.arch,
            woven_version: row.woven_version,
            last_seen_at: row.last_seen_at,
            created_at: row.created_at,
        }
    }
}

/// Create a one-time enrollment token. The token and the enrollment commands are in this
/// response only. Asks for a fresh second factor (`auth.stepup.hosts`).
#[utoipa::path(
    post,
    path = "/api/v1/hosts/enrollments",
    operation_id = "hosts_create_enrollment",
    tag = "hosts",
    security(("session_cookie" = [])),
    request_body = NewEnrollment,
    responses(
        (status = 201, description = "The token, shown once", body = HostEnrollmentView),
        BadRequest,
        Unauthorized,
        Forbidden,
        (status = 409, description = "No public host for Woven is configured (`woven_public_host_unset`), or too many tokens are pending (`enroll_token_limit`)", body = super::openapi::ApiErrorBody),
    ),
)]
async fn create_enrollment(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::HostEnroll>,
    JsonBody(request): JsonBody<NewEnrollment>,
) -> Result<Response, ApiError> {
    require_fresh_mfa(&state, &authz, OperationGroup::Hosts).await?;
    let label = clean_label(request.label.as_deref())?;
    let ttl = request.ttl_minutes.unwrap_or(DEFAULT_TOKEN_TTL_MINUTES);
    let created = Hosts::new(&state)?
        .create_enrollment(&authz, label, ttl, ip.addr)
        .await?;
    Ok((
        StatusCode::CREATED,
        [(CACHE_CONTROL, "no-store")],
        Json(HostEnrollmentView::from(created)),
    )
        .into_response())
}

/// Disable a host: its certificates are revoked and its connection is closed. It must be
/// enrolled again to reconnect.
#[utoipa::path(
    post,
    path = "/api/v1/hosts/{id}/disable",
    operation_id = "hosts_disable",
    tag = "hosts",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Host id")),
    responses(
        (status = 200, description = "The disabled host", body = HostView),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn disable_host(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Json<HostView>, ApiError> {
    let hosts = Hosts::new(&state)?;
    let host = hosts.authorized(&authz, &id, Verb::HostManage).await?;
    let row = hosts.disable(&authz, host, ip.addr).await?;
    Ok(Json(row.into()))
}

/// Remove a host: its certificates are revoked, its connection is closed and the grants on
/// it are deleted. Asks for a fresh second factor (`auth.stepup.hosts`).
#[utoipa::path(
    delete,
    path = "/api/v1/hosts/{id}",
    operation_id = "hosts_delete",
    tag = "hosts",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Host id")),
    responses(
        (status = 204, description = "The host was removed"),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn delete_host(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let hosts = Hosts::new(&state)?;
    let host = hosts.authorized(&authz, &id, Verb::HostManage).await?;
    require_fresh_mfa(&state, &authz, OperationGroup::Hosts).await?;
    hosts.delete(&authz, host, ip.addr).await?;
    Ok(StatusCode::NO_CONTENT)
}
