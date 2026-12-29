//! gw-protocol integration tests: wire round trips, console and launch messages.
//!
//! One test binary per crate: each module below is a former test file, so the crate and its
//! dependencies link once. Filter by module path, e.g. `cargo nextest run -p <crate> <module>::`.

mod console;
mod fuzz_corpus;
mod launch;
mod roundtrip;
