//! gw-woven integration tests: the connection against a real server listener, execution, backups,
//! telemetry and the lifecycle security guards.
//!
//! One test binary per crate: each module below is a former test file, so the crate and its
//! dependencies link once. Filter by module path, e.g. `cargo nextest run -p <crate> <module>::`.

#[path = "../../../gw-server/tests/support/auth.rs"]
mod auth_support;
#[path = "../../../gw-server/tests/support/authz.rs"]
mod authz;
#[path = "../../../gw-db/tests/support/harness.rs"]
mod harness;
#[path = "../support/mod.rs"]
mod support;
#[path = "../../../gw-server/tests/support/woven.rs"]
mod woven_support;

mod backup;
mod conn;
mod docs_sync;
mod exec;
mod lifecycle_security_files;
mod lifecycle_security_ipc;
mod lifecycle_security_packaging;
mod lifecycle_security_secrets;
mod server_trust;
mod static_guards;
mod telemetry;
