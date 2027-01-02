//! Game servers as the server manages them.
//!
//! Module list is append-only: a feature adds one `pub mod` line.

pub mod backups;
pub mod config;
pub mod console;
pub mod create;
pub mod desired_state;
pub mod events;
pub mod files;
pub mod host_profile;
pub mod idempotency;
pub mod install_plan;
pub mod install_wait;
pub mod launch_drift;
pub mod launch_values;
pub mod license;
pub mod limits;
pub mod logs;
pub mod metrics;
pub mod ownership;
pub mod ports;
pub mod required_values;
pub mod schedules;
pub mod service;
pub mod steam_accounts;
pub mod unusable;

pub use service::{ServerService, start};
