//! Guard for tests that need a process of their own.
//!
//! Declared once in `tests/it/main.rs` as `process`.
#![allow(dead_code, unreachable_pub)]

/// Fail unless the test runs alone in its process.
///
/// Tests that capture the log install the process-wide tracing subscriber, or a thread-local
/// one that the global callsite interest cache makes unreliable once other tests log in the same
/// process. nextest runs every test in a process of its own and says so in
/// `NEXTEST_EXECUTION_MODE`; `cargo test` runs the whole binary in one process, where such a
/// capture could miss lines and let a leak pass, so the test fails instead.
pub fn require_own_process() {
    let mode = std::env::var("NEXTEST_EXECUTION_MODE").unwrap_or_default();
    assert!(
        mode == "process-per-test",
        "this test captures the process-wide log and needs a process of its own: run it with \
         `cargo nextest run`, not `cargo test`"
    );
}
