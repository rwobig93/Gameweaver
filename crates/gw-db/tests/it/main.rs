//! gw-db integration tests: the repository conformance suites and the database core on every
//! backend.
//!
//! One test binary per crate: each module below is a former test file, so the crate and its
//! dependencies link once. Filter by module path, e.g. `cargo nextest run -p <crate> <module>::`.

#[macro_use]
#[path = "../support/harness.rs"]
mod harness;
#[path = "../support/migrations.rs"]
mod migrations;

mod activity_privacy;
mod api_tokens_repo;
mod audit_repo;
mod catalog_dismissed_repo;
mod catalog_repo;
mod commands_repo;
mod currency_repo;
mod db_core;
mod discovery_reports_repo;
mod email_outbox_repo;
mod email_tokens_repo;
mod enroll_token_downloads_repo;
mod game_files_repo;
mod game_images_repo;
mod game_servers_repo;
mod game_steam_details_repo;
mod games_repo;
mod grants_repo;
mod host_metrics_repo;
mod hosts_enroll_repo;
mod identity_links_repo;
mod install_waits_repo;
mod invitations_repo;
mod ip_rules_repo;
mod job_run_log_repo;
mod job_runs_repo;
mod licenses_repo;
mod mfa_repo;
mod mods_repo;
mod notifications_repo;
mod port_allocations_repo;
mod preferences_repo;
mod profile_layers;
mod profiles_repo;
mod recorded_owners;
mod roles_repo;
mod secrets_repo;
mod server_metrics_repo;
mod server_schedules_repo;
mod sessions_repo;
mod settings_repo;
mod steam_accounts_repo;
mod steam_branches_repo;
mod steam_import_failures_repo;
mod updates_repo;
mod users_repo;
