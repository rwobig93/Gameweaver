//! gw-gamedef integration tests: definition validation, resolution, placeholders, launch steps and
//! the config formats.
//!
//! One test binary per crate: each module below is a former test file, so the crate and its
//! dependencies link once. Filter by module path, e.g. `cargo nextest run -p <crate> <module>::`.

mod formats;
mod fuzz_corpus;
mod hostile_definitions;
mod launch_steps;
mod minecraft;
mod omit_when_empty;
mod placeholders;
mod prop_definitions;
mod prop_formats;
mod prop_layers;
mod resolve;
mod user_choices;
mod validate;
