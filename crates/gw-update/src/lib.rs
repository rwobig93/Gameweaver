//! Signed update manifests, verification, verified downloads, binary swaps and update records,
//! shared by the server, Woven and the privileged update helper.
//!
//! - [`manifest`]: the manifest schema and kind-aware artifact keys.
//! - [`keys`]: the embedded release keys (current and next) and key statements.
//! - [`mod@verify`]: signature, scope, replay, version, major-jump and floor checks.
//! - [`trust`]: the anti-rollback trust state, authoritative only in the helper.
//! - [`download`]: size- and hash-checked staging of artifacts.
//! - [`swap`]: binary swap and rollback, called only by the helper.
//! - [`records`]: the request, reports, helper state and published status files.

pub mod download;
/// Unsigned parsers for the fuzz targets and property tests; absent from release builds.
#[cfg(feature = "fuzzing")]
pub mod fuzzing;
pub mod keys;
pub mod manifest;
pub mod records;
pub mod swap;
pub mod trust;
pub mod verify;

pub use keys::{KeyId, KeyRing, KeyStatement};
pub use manifest::{Artifact, ArtifactKey, Component, InstallKind, Manifest, Scope, Target};
pub use semver::Version;
pub use trust::{TrustState, rollback_allowed};
pub use verify::{
    Purpose, Verified, VerifyError, signer_of, verify, verify_bundle, verify_for_display,
    verify_key_statement,
};
