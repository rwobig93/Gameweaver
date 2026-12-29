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
pub mod catalog_export;
pub mod catalog_link;
pub mod catalog_sync;
pub mod console;
pub mod currency;
pub mod dashboard;
pub mod discovery;
pub mod files;
pub mod game_files;
pub mod game_images;
pub mod games;
pub mod grants;
pub mod health;
pub mod host_allotment;
pub mod hosts;
pub mod hosts_enroll;
pub mod ipfilter;
pub mod jobs;
pub mod jobs_activity;
pub mod list;
pub mod me;
pub mod mfa;
pub mod mods;
pub mod notification_channels;
pub mod notifications;
pub mod oidc;
pub mod openapi;
pub mod permission_summary;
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
pub mod updates;
mod upload;
pub mod users_admin;
pub mod watches;
pub mod woven_auto_rollout;
pub mod woven_bundle;
pub mod woven_installers;
pub mod woven_updates;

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
        .merge(notification_channels::routes())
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
        .merge(host_allotment::routes())
        .merge(watches::routes())
        .merge(jobs_activity::routes())
        .merge(games::routes())
        .merge(game_images::routes())
        .merge(game_files::routes())
        .merge(discovery::routes())
        .merge(profiles::routes())
        .merge(steam::routes())
        .merge(catalog_export::routes())
        .merge(builtins::routes())
        .merge(catalog_link::routes())
        .merge(catalog_sync::routes())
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
        .merge(currency::routes())
        .merge(me::routes())
        .merge(users_admin::routes())
        .merge(ipfilter::routes())
        .merge(updates::routes())
        .merge(woven_auto_rollout::routes())
        .merge(woven_bundle::routes())
        .merge(woven_installers::routes())
        .merge(woven_updates::routes())
        .fallback(|| async { ApiError::not_found("not found") });
    Routes::new().merge(health::routes()).nest("/api", api)
}
