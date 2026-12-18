//! Cross-cutting helpers shared by every crate, including the FFI-permitted Windows service hosting module.

#[cfg(windows)]
pub mod dpapi;
#[cfg(windows)]
pub mod service;
