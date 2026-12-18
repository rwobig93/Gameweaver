//! Liveness and readiness endpoints. They expose no version or internals.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::Serialize;
use utoipa::{OpenApi, ToSchema};

use crate::app::AppState;
use crate::rbac::{Policy, Routes};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(healthz, readyz))]
pub(super) struct Doc;

/// Routes for `/healthz` and `/readyz`; both are public and reveal nothing.
pub fn routes() -> Routes {
    Routes::new()
        .get("/healthz", healthz, Policy::Public)
        .get("/readyz", readyz, Policy::Public)
}

/// The state reported by a probe.
#[derive(Debug, Serialize, ToSchema)]
struct Status {
    /// `ok`, `ready` or `unavailable`.
    status: &'static str,
}

/// The process is running.
#[utoipa::path(
    get,
    path = "/healthz",
    operation_id = "system_healthz",
    tag = "system",
    responses((status = 200, description = "Alive", body = Status)),
)]
async fn healthz() -> Json<Status> {
    Json(Status { status: "ok" })
}

/// The server can serve requests: its dependencies are reachable.
#[utoipa::path(
    get,
    path = "/readyz",
    operation_id = "system_readyz",
    tag = "system",
    responses(
        (status = 200, description = "Ready", body = Status),
        (status = 503, description = "A dependency is unavailable", body = Status),
    ),
)]
async fn readyz(State(state): State<AppState>) -> (StatusCode, Json<Status>) {
    for probe in state.probes.iter() {
        if let Err(reason) = probe.check().await {
            tracing::warn!(probe = probe.name(), %reason, "readiness probe failed");
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(Status {
                    status: "unavailable",
                }),
            );
        }
    }
    (StatusCode::OK, Json(Status { status: "ready" }))
}
