//! Cross-cutting helpers shared by every crate.
//!
//! On Windows it also holds the FFI-permitted modules: `dpapi` (DPAPI and owner-only file
//! ACLs) and `service` (Windows service hosting).

#[cfg(windows)]
pub mod dpapi;
#[cfg(windows)]
pub mod service;
