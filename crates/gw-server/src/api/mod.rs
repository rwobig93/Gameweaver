//! Router composition root. Each feature adds one `.merge(...)` line to `router`.
//!
//! Features register routes through [`Routes`], which records each route's authorization
//! policy; `app::build_router` puts the guard that enforces the table in front of them.

use crate::error::ApiError;
use crate::rbac::Routes;

pub mod account_email;
pub mod audit;
pub mod auth;
pub mod backups;
pub mod builtins;
pub mod catalogue_export;
pub mod console;
pub mod dashboard;
pub mod files;
pub mod game_files;
pub mod games;
pub mod grants;
pub mod health;
pub mod hosts;
pub mod hosts_enroll;
pub mod jobs;
pub mod jobs_activity;
pub mod list;
pub mod mfa;
pub mod mods;
pub mod notifications;
pub mod oidc;
pub mod openapi;
pub mod portable;
pub mod ports;
pub mod profiles;
pub mod roles;
pub mod schedules;
pub mod server_create_options;
pub mod server_logs;
pub mod server_metrics;
pub mod servers;
pub mod service_accounts;
pub mod settings;
pub mod smtp;
pub mod steam;
pub mod steam_accounts;
pub mod tokens;

/// Every route with its policy; handlers get `AppState`.
pub fn router() -> Routes {
    let api = Routes::new()
        .merge(auth::routes())
        .merge(mfa::routes())
        .merge(roles::routes())
        .merge(grants::routes())
        .merge(jobs::routes())
        .merge(audit::routes())
        .merge(notifications::routes())
        .merge(openapi::routes())
        .merge(settings::routes())
        .merge(smtp::routes())
        .merge(tokens::routes())
        .merge(service_accounts::routes())
        .merge(oidc::routes())
        .merge(account_email::routes())
        .merge(crate::ws::routes())
        .merge(hosts_enroll::routes())
        .merge(hosts::routes())
        .merge(jobs_activity::routes())
        .merge(games::routes())
        .merge(game_files::routes())
        .merge(profiles::routes())
        .merge(steam::routes())
        .merge(catalogue_export::routes())
        .merge(builtins::routes())
        .merge(portable::routes())
        .merge(servers::routes())
        .merge(server_create_options::routes())
        .merge(console::routes())
        .merge(ports::routes())
        .merge(steam_accounts::routes())
        .merge(dashboard::routes())
        .merge(server_logs::routes())
        .merge(server_metrics::routes())
        .merge(backups::routes())
        .merge(mods::routes())
        .merge(files::routes())
        .merge(schedules::routes())
        .fallback(|| async { ApiError::not_found("not found") });
    Routes::new().merge(health::routes()).nest("/api", api)
}
