//! Liveness and readiness endpoints. They expose no version or internals.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::app::AppState;
use crate::rbac::{Policy, Routes};

/// Routes for `/healthz` and `/readyz`; both are public and reveal nothing.
pub fn routes() -> Routes {
    Routes::new()
        .get("/healthz", healthz, Policy::Public)
        .get("/readyz", readyz, Policy::Public)
}

async fn healthz() -> Json<Value> {
    Json(json!({ "status": "ok" }))
}

async fn readyz(State(state): State<AppState>) -> (StatusCode, Json<Value>) {
    for probe in state.probes.iter() {
        if let Err(reason) = probe.check().await {
            tracing::warn!(probe = probe.name(), %reason, "readiness probe failed");
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "status": "unavailable" })),
            );
        }
    }
    (StatusCode::OK, Json(json!({ "status": "ready" })))
}
