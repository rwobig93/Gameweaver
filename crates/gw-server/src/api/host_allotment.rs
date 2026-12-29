//! `GET` and `PUT /api/v1/hosts/{id}/allotment`: who may create servers on a host and how
//! many fit.
//!
//! Reading needs `host.view` on the host, changing needs `host.manage`. Switching a host to
//! public needs `confirm_public: true`: servers of other accounts then run inside the host
//! owner's trust boundary, where they can read and change each other's files.

use axum::Json;
use axum::extract::{Path, State};
use gw_db::repo::host_allotment::{
    AllotmentRow, HostAllotmentRepo, SqlHostAllotmentRepo, VISIBILITY_PUBLIC,
};
use serde::{Deserialize, Serialize};
use utoipa::{OpenApi, ToSchema};

use super::auth::JsonBody;
use super::openapi::{BadRequest, Forbidden, NotFound, Unauthorized};
use crate::app::AppState;
use crate::audit::AuditEvent;
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::hosts::allotment::validate;
use crate::rbac::manage::audit_actor;
use crate::rbac::{Authz, Policy, Routes, Verb};
use crate::woven::hosts::Hosts;

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(get_allotment, put_allotment))]
pub(super) struct Doc;

/// Routes of the host allotment.
pub fn routes() -> Routes {
    Routes::new()
        .get(
            "/v1/hosts/{id}/allotment",
            get_allotment,
            Policy::Scoped(&[Verb::HostView]),
        )
        .put(
            "/v1/hosts/{id}/allotment",
            put_allotment,
            Policy::Scoped(&[Verb::HostManage]),
        )
}

/// What the host holds now.
#[derive(Debug, Serialize, ToSchema)]
struct Usage {
    /// Servers on the host.
    servers: i64,
    /// Accounts that own those servers.
    users: i64,
}

/// A host's allotment and what is in use.
#[derive(Debug, Serialize, ToSchema)]
struct AllotmentView {
    /// `public` (every signed-in account may create servers here) or `private` (only
    /// accounts with a grant on the host).
    visibility: String,
    /// Most servers on the host; null for no limit.
    #[schema(required = true)]
    max_servers: Option<i64>,
    /// Most servers of one account on the host; null for no limit.
    #[schema(required = true)]
    max_servers_per_user: Option<i64>,
    /// Percent of CPU kept free, 0 to 100.
    reserve_cpu_pct: i64,
    /// Memory kept free, in MB.
    reserve_ram_mb: i64,
    /// Disk space kept free, in GB.
    reserve_disk_gb: i64,
    /// Servers and owners now.
    usage: Usage,
}

/// The whole allotment; every field replaces the stored value.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct PutAllotment {
    /// `public` or `private`.
    visibility: String,
    /// Most servers on the host, 1 to 100000; null or absent for no limit.
    #[serde(default)]
    max_servers: Option<i64>,
    /// Most servers of one account on the host, 1 to 100000; null or absent for no limit.
    #[serde(default)]
    max_servers_per_user: Option<i64>,
    /// Percent of CPU kept free, 0 to 100.
    #[serde(default)]
    reserve_cpu_pct: i64,
    /// Memory kept free, 0 to 16777216 MB.
    #[serde(default)]
    reserve_ram_mb: i64,
    /// Disk space kept free, 0 to 1048576 GB.
    #[serde(default)]
    reserve_disk_gb: i64,
    /// Required as `true` when the host changes from private to public: the caller
    /// acknowledges that other accounts' servers then share the host owner's trust boundary.
    #[serde(default)]
    confirm_public: bool,
}

async fn view(state: &AppState, row: AllotmentRow) -> Result<AllotmentView, ApiError> {
    let usage = SqlHostAllotmentRepo::new(state.db()?.clone())
        .usage_all()
        .await
        .map_err(ApiError::internal)?
        .into_iter()
        .find(|u| u.host_id == row.id);
    Ok(AllotmentView {
        visibility: row.visibility,
        max_servers: row.max_servers,
        max_servers_per_user: row.max_servers_per_user,
        reserve_cpu_pct: row.reserve_cpu_pct,
        reserve_ram_mb: row.reserve_ram_mb,
        reserve_disk_gb: row.reserve_disk_gb,
        usage: Usage {
            servers: usage.as_ref().map_or(0, |u| u.servers),
            users: usage.as_ref().map_or(0, |u| u.users),
        },
    })
}

/// A host's visibility, server limits, resource reserves and current usage. Needs
/// `host.view` on the host.
#[utoipa::path(
    get,
    path = "/api/v1/hosts/{id}/allotment",
    operation_id = "hosts_allotment_get",
    tag = "hosts",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Host id")),
    responses(
        (status = 200, description = "The allotment", body = AllotmentView),
        Unauthorized,
        NotFound,
    ),
)]
async fn get_allotment(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Json<AllotmentView>, ApiError> {
    let host = Hosts::new(&state)?
        .authorized(&authz, &id, Verb::HostView)
        .await?;
    let row = SqlHostAllotmentRepo::new(state.db()?.clone())
        .get(&host.id)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(view(&state, row).await?))
}

/// Replace a host's visibility, server limits and resource reserves. Needs `host.manage`
/// on the host. Making a private host public needs `confirm_public: true`; the change is
/// audited.
#[utoipa::path(
    put,
    path = "/api/v1/hosts/{id}/allotment",
    operation_id = "hosts_allotment_put",
    tag = "hosts",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Host id")),
    request_body = PutAllotment,
    responses(
        (status = 200, description = "The allotment after the change", body = AllotmentView),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn put_allotment(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
    JsonBody(body): JsonBody<PutAllotment>,
) -> Result<Json<AllotmentView>, ApiError> {
    let host = Hosts::new(&state)?
        .authorized(&authz, &id, Verb::HostManage)
        .await?;
    let db = state.db()?.clone();
    let repo = SqlHostAllotmentRepo::new(db.clone());
    let before = repo.get(&host.id).await.map_err(ApiError::internal)?;
    let row = AllotmentRow {
        id: host.id.clone(),
        visibility: body.visibility,
        max_servers: body.max_servers,
        max_servers_per_user: body.max_servers_per_user,
        reserve_cpu_pct: body.reserve_cpu_pct,
        reserve_ram_mb: body.reserve_ram_mb,
        reserve_disk_gb: body.reserve_disk_gb,
    };
    validate(&row)?;
    if row.visibility == VISIBILITY_PUBLIC
        && before.visibility != VISIBILITY_PUBLIC
        && !body.confirm_public
    {
        return Err(ApiError::Validation(
            "confirm_public: must be true to make a host public; servers of other accounts \
             then share this host's trust boundary"
                .into(),
        ));
    }
    let (write, stored) = (repo.clone(), row.clone());
    db.tx(move |tx| Box::pin(async move { write.set_in(tx, &stored).await }))
        .await
        .map_err(ApiError::internal)?;
    state.auth.audit(
        AuditEvent::new("host.allotment_update", audit_actor(&authz))
            .target("host", &host.id)
            .ip(ip.addr)
            .summary(format!(
                "changed the allotment of host {}: visibility {} to {}, max servers {:?}, per user {:?}, reserves {}% cpu {} MB ram {} GB disk",
                crate::audit::summary::label(&host.name),
                before.visibility,
                row.visibility,
                row.max_servers,
                row.max_servers_per_user,
                row.reserve_cpu_pct,
                row.reserve_ram_mb,
                row.reserve_disk_gb
            )),
    );
    Ok(Json(view(&state, row).await?))
}
