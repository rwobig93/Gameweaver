//! Maintenance mode, from the pre-update snapshot until the new (or restored) binary is
//! confirmed: mutating API requests get 503 `maintenance`, scheduled jobs are skipped and the
//! Woven ingest answers busy, so no write and no Woven result lands in a database that is
//! about to be replaced. Reads keep working, so the progress page and sign-in state stay
//! visible.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::app::AppState;
use crate::error::ApiError;
use crate::jobs::JobScheduler;
use crate::woven::commands::CommandService;

/// Error code of a mutating request refused during maintenance.
pub const MAINTENANCE: &str = "maintenance";

/// The maintenance switch and what it holds still.
#[derive(Default)]
pub struct Maintenance {
    on: AtomicBool,
    reason: Mutex<String>,
    jobs: OnceLock<Arc<JobScheduler>>,
    commands: OnceLock<Arc<CommandService>>,
}

impl std::fmt::Debug for Maintenance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Maintenance")
            .field("on", &self.is_on())
            .finish_non_exhaustive()
    }
}

impl Maintenance {
    /// Whether maintenance is on.
    pub fn is_on(&self) -> bool {
        self.on.load(Ordering::SeqCst)
    }

    /// Why maintenance is on; empty when it is off.
    pub fn reason(&self) -> String {
        self.reason
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Hold `scheduler` still during maintenance, including maintenance already on.
    pub fn attach_jobs(&self, scheduler: Arc<JobScheduler>) {
        scheduler.set_paused(self.is_on());
        let _ = self.jobs.set(scheduler);
    }

    /// Close the Woven ingest of `commands` during maintenance, including maintenance already
    /// on.
    pub async fn attach_commands(&self, commands: Arc<CommandService>) {
        if self.is_on()
            && let Err(error) = commands.set_ingest_open(false).await
        {
            tracing::warn!(%error, "cannot close the Woven ingest");
        }
        let _ = self.commands.set(commands);
    }

    /// Turn maintenance on for `reason`.
    pub async fn enter(&self, reason: impl Into<String>) {
        *self.reason.lock().unwrap_or_else(PoisonError::into_inner) = reason.into();
        self.on.store(true, Ordering::SeqCst);
        if let Some(jobs) = self.jobs.get() {
            jobs.set_paused(true);
        }
        if let Some(commands) = self.commands.get()
            && let Err(error) = commands.set_ingest_open(false).await
        {
            tracing::warn!(%error, "cannot close the Woven ingest");
        }
        tracing::warn!(reason = %self.reason(), "maintenance mode on");
    }

    /// Turn maintenance off and reopen what it held.
    pub async fn leave(&self) {
        if !self.on.swap(false, Ordering::SeqCst) {
            return;
        }
        self.reason
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        if let Some(jobs) = self.jobs.get() {
            jobs.set_paused(false);
        }
        if let Some(commands) = self.commands.get()
            && let Err(error) = commands.set_ingest_open(true).await
        {
            tracing::warn!(%error, "cannot reopen the Woven ingest");
        }
        tracing::info!("maintenance mode off");
    }
}

/// The 503 `maintenance` refusal.
pub fn refusal() -> ApiError {
    ApiError::Coded {
        status: StatusCode::SERVICE_UNAVAILABLE,
        code: MAINTENANCE,
        message: "the server is being updated; try again in a few minutes".into(),
    }
}

fn mutates(method: &Method) -> bool {
    !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
}

/// Refuses mutating API requests with 503 `maintenance` while maintenance is on. Reads and
/// the web UI keep working; sign-out stays possible.
pub async fn enforce(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let on = state
        .updates
        .as_ref()
        .is_some_and(|updates| updates.maintenance().is_on());
    let path = request.uri().path();
    if on && mutates(request.method()) && path.starts_with("/api/") && path != "/api/v1/auth/logout"
    {
        return refusal().into_response();
    }
    next.run(request).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_mutating_methods_are_held() {
        for method in [Method::GET, Method::HEAD, Method::OPTIONS] {
            assert!(!mutates(&method), "{method}");
        }
        for method in [Method::POST, Method::PUT, Method::PATCH, Method::DELETE] {
            assert!(mutates(&method), "{method}");
        }
    }

    #[tokio::test]
    async fn enter_and_leave_toggle_the_switch() {
        let maintenance = Maintenance::default();
        assert!(!maintenance.is_on());
        maintenance.enter("updating to 1.3.0").await;
        assert!(maintenance.is_on());
        assert_eq!(maintenance.reason(), "updating to 1.3.0");
        maintenance.leave().await;
        assert!(!maintenance.is_on());
        assert_eq!(maintenance.reason(), "");
    }
}
