//! gw-update integration tests: downloads, verification, records and swaps.
//!
//! One test binary per crate: each module below is a former test file, so the crate and its
//! dependencies link once. Filter by module path, e.g. `cargo nextest run -p <crate> <module>::`.

mod adversarial;
mod download;
mod fuzz_corpus;
mod prop_manifest;
mod records;
mod swap;
mod verify;
