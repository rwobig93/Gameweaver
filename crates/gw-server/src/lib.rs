//! The Gameweaver server: HTTP API, web UI hosting, authentication and orchestration of Woven hosts.

pub mod api;
pub mod app;
pub mod audit;
pub mod auth;
pub mod catalogue;
pub mod cli;
pub mod cli_admin;
pub mod client_ip;
pub mod config;
pub mod crypto;
pub mod database;
pub mod email;
pub mod error;
pub mod events;
pub mod http;
pub mod jobs;
pub mod mods;
pub mod notifications;
pub mod rbac;
pub mod servers;
pub mod settings;
pub mod telemetry;
pub mod woven;
pub mod ws;
