//! `gw-shim`, the per-server supervisor between Woven and a game server
//! (docs/dev/adr/0003-persistent-game-processes.md).
//!
//! The OS service manager owns the shim, not Woven, so the game keeps running while Woven
//! stops, restarts or updates. The shim holds the game's stdin, stdout and stderr, writes the
//! sequence-numbered console log, runs the stop spec, records the exit in `last-exit.json`
//! and dials Woven's local runtime endpoint.
//!
//! Woven depends on this crate without the `shim` feature for the parts both sides share:
//! the IPC messages, framing and handshake ([`protocol`]), the launch spec ([`spec`]), the
//! exit record ([`last_exit`]) and the shim binary placement ([`placement`]).

pub mod last_exit;
pub mod placement;
pub mod protocol;
pub mod spec;

#[cfg(feature = "shim")]
pub mod console_log;
#[cfg(all(feature = "shim", windows))]
pub mod ffi_windows;
#[cfg(feature = "shim")]
pub mod ipc_client;
#[cfg(feature = "shim")]
pub mod platform;
#[cfg(feature = "shim")]
pub mod secret;
#[cfg(feature = "shim")]
pub mod stdio;
#[cfg(feature = "shim")]
pub mod stop;
#[cfg(feature = "shim")]
pub mod supervisor;

/// Build version of this shim, sent in `Hello`.
pub const SHIM_VERSION: &str = env!("CARGO_PKG_VERSION");
