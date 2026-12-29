//! gw-query integration tests: A2S and Minecraft queries against local responders.
//!
//! One test binary per crate: each module below is a former test file, so the crate and its
//! dependencies link once. Filter by module path, e.g. `cargo nextest run -p <crate> <module>::`.

mod a2s;
mod fuzz_corpus;
mod minecraft;
mod prop_parsers;
