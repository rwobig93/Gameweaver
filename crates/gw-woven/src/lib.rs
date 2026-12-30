//! Woven, the Gameweaver host service that runs on each game host and executes commands from the server.
//!
//! The library holds every module so integration tests can drive them; `main.rs` is the
//! command-line entry point.

pub mod backup;
pub mod cli;
pub mod config;
pub mod conn;
pub mod console;
pub mod exec;
pub mod files;
pub mod install;
pub mod inventory;
pub mod keystore;
#[cfg(windows)]
mod keystore_windows_ffi;
pub mod logging;
pub mod metrics;
pub mod metrics_server;
pub mod mods;
pub mod paths;
pub mod reconcile;
pub mod runtime;
pub mod service;
pub mod state;
pub mod steamcmd;
#[cfg(test)]
mod test_support;
pub mod update;
