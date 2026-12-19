//! Game servers as the server manages them.
//!
//! Module list is append-only: a feature adds one `pub mod` line.

pub mod config;
pub mod console;
pub mod create;
pub mod desired_state;
pub mod events;
pub mod install_plan;
pub mod launch_values;
pub mod ports;
pub mod service;
pub mod steam_accounts;

pub use service::{ServerService, start};
