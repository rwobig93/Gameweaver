//! gw-common integration tests: path confinement and archive extraction.
//!
//! One test binary per crate: each module below is a former test file, so the crate and its
//! dependencies link once. Filter by module path, e.g. `cargo nextest run -p <crate> <module>::`.

mod archive;
mod fuzz_corpus;
mod paths;
mod prop_archive;
mod prop_paths;
