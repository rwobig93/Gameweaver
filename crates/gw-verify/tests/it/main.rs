//! gw-verify integration tests: the CLI, agreement with gw-update and the dependency guard.
//!
//! One test binary per crate: each module below is a former test file, so the crate and its
//! dependencies link once. Filter by module path, e.g. `cargo nextest run -p <crate> <module>::`.

mod agree;
mod cli;
mod deps;
mod prop_signature;
