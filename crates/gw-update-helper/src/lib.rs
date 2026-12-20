//! The privileged update helper.
//!
//! A small root (Linux) or SYSTEM (Windows) program that applies server and Woven updates and
//! rollbacks for every non-Docker install kind, so the service accounts never need write
//! access to binary directories. The service only asks, through a narrow grant (a polkit
//! rule for one template unit instance, or a service DACL); the helper reads its request from
//! the component's spool without following links, re-verifies the signed manifest and
//! artifact with its own embedded keys against its own anti-rollback state, applies per
//! install kind, watches health, rolls back automatically and recovers interrupted attempts.
//!
//! - [`request`]: components, the spool request and apply verification.
//! - [`spool`]: no-follow, read-only spool access.
//! - [`state`]: the work dir, `state.json` and the published status file.
//! - [`layout`]: paths and the `install-kind` file.
//! - [`launch`]: starting the helper from the component, through the narrow grant.
//! - [`apply`]: per-kind apply, previous-version cache and restore.
//! - [`health`]: waiting for health and restore reports.
//! - `rollback` and `recover`: rollback paths and recover mode.
//! - [`seed`]: verifying and caching the installed package outside an update.
//! - [`platform`]: the privileged effects behind a trait.
//! - [`service_windows`]: the Windows helper service, its DACL and version dirs.

pub mod accounts;
pub mod apply;
pub mod health;
pub mod helper;
pub mod launch;
pub mod layout;
pub mod platform;
mod recover;
pub mod request;
mod rollback;
pub mod seed;
pub mod service_windows;
pub mod spool;
pub mod state;

#[cfg(test)]
mod flow_tests;

pub use helper::{Config, Helper, HelperError, PlatformFactory, RunOutcome};
pub use request::HelperComponent;
