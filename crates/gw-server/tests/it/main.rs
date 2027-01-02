//! gw-server integration tests: the HTTP API, authorization, Woven sessions, the browser socket and
//! the server binary.
//!
//! One test binary per crate: each module below is a former test file, so the crate and its
//! dependencies link once. Filter by module path, e.g. `cargo nextest run -p <crate> <module>::`.

#[path = "../support/auth.rs"]
mod auth_support;
#[path = "../support/authz.rs"]
mod authz;
#[path = "../support/catalog_source.rs"]
mod catalog_source;
#[path = "../support/fake_idp.rs"]
mod fake_idp;
#[path = "../../../gw-db/tests/support/harness.rs"]
mod harness;
#[path = "../support/process.rs"]
mod process;
#[path = "../support/smtp.rs"]
mod smtp;
#[path = "../support/woven_session.rs"]
mod woven_session;
#[path = "../support/woven.rs"]
mod woven_support;
#[path = "../support/ws.rs"]
mod ws_support;

mod account_email;
mod api_tokens;
mod archive_layout;
mod audit;
mod audit_summaries;
mod auth;
mod auth_authz;
mod auth_cli;
mod authz_matrix;
mod authz_routes;
mod authz_woven;
mod backups_api;
mod bootstrap;
mod builtin_catalog;
mod builtins_api;
mod catalog_add;
mod catalog_export_api;
mod catalog_repository;
mod catalog_security;
mod catalog_sync;
mod catalog_updates;
mod currency;
mod dashboard_api;
mod database;
mod discovery_api;
mod docs_sync;
mod email_smtp;
mod fuzz_corpus;
mod game_details;
mod game_files_api;
mod game_images;
mod games_api;
mod host_allotment;
mod host_profile_api;
mod hosts;
mod hosts_enroll;
mod hosts_enroll_logs;
mod ip_rules;
mod ip_rules_local_proxy;
mod jobs_api;
mod lifecycle_security_access;
mod log_redaction;
mod me_api;
mod mfa_api;
mod mods_api;
mod notification_channels;
mod notification_producers;
mod notifications_api;
mod oidc_api;
mod older_woven;
mod portable_api;
mod profile_layers_api;
mod profiles_api;
mod prop_client_ip;
mod prop_csr;
mod rbac_api;
mod registration;
mod secrets;
mod secrets_logging;
mod server_schedules_api;
mod server_ui_api;
mod servers_api;
mod servers_config;
mod servers_console;
mod servers_console_steps;
mod servers_desired_state;
mod servers_files;
mod servers_install_wait;
mod servers_launch_values;
mod servers_launch_values_capture;
mod servers_manual_install;
mod servers_metrics_logs;
mod servers_ports;
mod servers_required_values;
mod settings_api;
mod setup_race;
mod steam_accounts_api;
mod steam_api;
mod steam_catalog;
mod tls;
mod unusable_servers;
mod update_security;
mod update_sources;
mod updates;
mod users_admin;
mod version_check_https;
mod version_check_templates;
mod web;
mod woven_auto_rollout;
mod woven_bundle;
mod woven_commands;
mod woven_install;
mod woven_install_logs;
mod woven_listener;
mod woven_listener_idle;
mod woven_listener_limits;
mod woven_security;
mod woven_updates;
mod ws_browser;
