//! Cross-cutting helpers shared by every crate.
//!
//! On Windows it also holds the FFI-permitted modules: `acl` (owner-only file ACLs) and
//! `service` (Windows service hosting).

#[cfg(windows)]
pub mod acl;
#[cfg(feature = "net")]
pub mod net;
#[cfg(windows)]
pub mod service;
