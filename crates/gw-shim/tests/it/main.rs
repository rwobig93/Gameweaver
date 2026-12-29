//! gw-shim integration tests: the shim binary with the test game, its lifecycle, Woven restarts and
//! systemd.
//!
//! One test binary per crate: each module below is a former test file, so the crate and its
//! dependencies link once. Filter by module path, e.g. `cargo nextest run -p <crate> <module>::`.

#[path = "../support/mod.rs"]
mod support;

mod fuzz_corpus;
mod lifecycle;
mod prop_ipc;
mod restart;
mod shim;
mod systemd;
