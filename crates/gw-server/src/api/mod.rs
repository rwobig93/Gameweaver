//! Router composition root. Each feature adds one `.merge(...)` line to `router`.

use axum::Router;

use crate::app::AppState;
use crate::error::ApiError;

pub mod health;

/// The full application router; handlers get [`AppState`].
pub fn router() -> Router<AppState> {
    let api = Router::new().fallback(|| async { ApiError::not_found("not found") });
    Router::new().merge(health::router()).nest("/api", api)
}
