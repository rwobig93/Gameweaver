//! Game servers as the server manages them.
//!
//! Module list is append-only: a feature adds one `pub mod` line.

pub mod config;
pub mod create;
pub mod desired_state;
pub mod events;
pub mod service;

pub use service::{ServerService, start};
