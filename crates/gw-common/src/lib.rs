//! Cross-cutting helpers shared by every crate.
//!
//! On Windows it also holds the FFI-permitted modules: `acl` (owner-only file ACLs),
//! `service` (Windows service hosting) and `fs_meta_windows` (file identity, owner, and
//! handle-based delete and rename behind the `fs` feature).

#[cfg(windows)]
pub mod acl;
#[cfg(feature = "fs")]
pub mod archive;
#[cfg(feature = "fs")]
pub mod atomic;
#[cfg(feature = "fs")]
pub mod fs_meta;
#[cfg(all(feature = "fs", windows))]
mod fs_meta_windows;
#[cfg(feature = "fs")]
pub mod hash;
#[cfg(feature = "net")]
pub mod net;
pub mod paths;
#[cfg(windows)]
pub mod service;
pub mod text;
