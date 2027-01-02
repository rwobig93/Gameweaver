//! Repository traits, one module per aggregate.
//!
//! Each trait has an implementation per backend and a `RepoSuite` conformance test in
//! `tests/` that runs on every backend the harness provides. Items add one `pub mod` line
//! per repository below; neighboring lines are left untouched.

pub mod api_tokens;
pub mod audit;
pub mod backups;
pub mod catalog;
pub mod catalog_dismissed;
pub mod commands;
pub mod currency;
pub mod discovery_reports;
pub mod email_outbox;
pub mod email_tokens;
pub mod enroll_token_downloads;
pub mod enroll_tokens;
pub mod favorites;
pub mod game_files;
pub mod game_images;
pub mod game_servers;
pub mod game_steam_details;
pub mod games;
pub mod grants;
pub mod host_allotment;
pub mod host_metrics;
pub mod hosts;
pub mod idempotency_keys;
pub mod identity_links;
pub mod identity_providers;
pub mod install_waits;
pub mod invitations;
pub mod ip_rules;
pub mod job_run_log;
pub mod job_runs;
pub mod licenses;
pub mod mfa;
pub mod mods;
pub mod notification_channels;
pub mod notifications;
pub mod port_allocations;
pub mod preferences;
pub mod profiles;
pub mod roles;
pub mod secrets;
pub mod server_metrics;
pub mod server_schedules;
pub mod sessions;
pub mod settings;
pub mod steam_accounts;
pub mod steam_branches;
pub mod steam_import_failures;
pub mod updates;
pub mod user_directory;
pub mod users;
pub mod watches;
pub mod woven_auto_rollouts;
pub mod woven_certs;
