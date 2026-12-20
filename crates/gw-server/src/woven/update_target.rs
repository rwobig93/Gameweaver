//! Which Woven version a host should run, and whether the host is behind it.
//!
//! The server holds an [`UpdateTargets`] provider in [`WovenState`](super::WovenState). The
//! default provider, [`ServerVersionTargets`], aims every managed host at the version of this
//! server, which is the Woven version bundled with it. A provider that honors the update
//! source setting, bundle verification and artifact availability replaces it with
//! [`WovenState::set_update_targets`](super::WovenState::set_update_targets).

use std::cmp::Ordering;

use gw_protocol::inventory::InstallKind;
use serde::Serialize;
use utoipa::ToSchema;

use super::hub::semver_cmp;

/// What a provider needs to know about a host.
#[derive(Debug, Clone, Copy)]
pub struct UpdateQuery<'a> {
    /// The Woven version the host reports.
    pub woven_version: &'a str,
    /// How the host's Woven is installed.
    pub install_kind: InstallKind,
    /// Target triple of the host's Woven binary; empty when the host has not reported one.
    pub target: &'a str,
    /// Versions the host's updater rolled back or failed to apply.
    pub failed_versions: &'a [String],
}

/// Where a host stands against its update target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UpdateState {
    /// The target is newer than the host's Woven.
    Available,
    /// The host runs the target.
    UpToDate,
    /// The host runs a newer Woven than the target.
    NewerThanTarget,
    /// No target can be offered: an unmanaged install, an unknown version or no artifact.
    Unavailable,
}

/// The answer of an [`UpdateTargets`] provider for one host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct UpdateStatus {
    /// Where the host stands.
    pub state: UpdateState,
    /// The target version, when there is one.
    #[schema(required = true)]
    pub version: Option<String>,
    /// Where the target comes from, such as `server` for the version bundled with this server.
    #[schema(required = true)]
    pub source: Option<String>,
    /// Why no update is available, when the state is `unavailable`.
    #[schema(required = true)]
    pub reason: Option<String>,
    /// The host's updater already failed or rolled back to this target version.
    pub previously_failed: bool,
    /// The target comes from the opt-in release fallback instead of the primary source.
    pub fallback: bool,
    /// Why the fallback supplied the target.
    #[schema(required = true)]
    pub fallback_reason: Option<String>,
    /// Release notes of the target, from the verified manifest; always an https URL.
    #[schema(required = true)]
    pub notes_url: Option<String>,
}

impl UpdateStatus {
    /// Whether an update is available.
    pub fn update_available(&self) -> bool {
        self.state == UpdateState::Available
    }

    fn unavailable(source: &str, reason: &str) -> Self {
        Self {
            state: UpdateState::Unavailable,
            version: None,
            source: Some(source.to_owned()),
            reason: Some(reason.to_owned()),
            previously_failed: false,
            fallback: false,
            fallback_reason: None,
            notes_url: None,
        }
    }
}

/// Decides the update target of a host.
pub trait UpdateTargets: Send + Sync + std::fmt::Debug {
    /// The target of the host described by `query`. Cheap and non-blocking: it runs once per
    /// host of a list response.
    fn status(&self, query: &UpdateQuery<'_>) -> UpdateStatus;
}

/// Source name of the version bundled with this server.
pub const SERVER_SOURCE: &str = "server";

/// Aims every managed host at the version of this server.
#[derive(Debug, Clone)]
pub struct ServerVersionTargets {
    server_version: String,
}

impl ServerVersionTargets {
    /// Targets for a server that runs `server_version`.
    pub fn new(server_version: impl Into<String>) -> Self {
        Self {
            server_version: server_version.into(),
        }
    }

    /// Targets for the running server.
    pub fn current() -> Self {
        Self::new(env!("CARGO_PKG_VERSION"))
    }
}

impl UpdateTargets for ServerVersionTargets {
    fn status(&self, query: &UpdateQuery<'_>) -> UpdateStatus {
        if query.install_kind == InstallKind::Unmanaged {
            return UpdateStatus::unavailable(
                SERVER_SOURCE,
                "this install is not managed by an installer, so Woven cannot update itself",
            );
        }
        let Some(order) = semver_cmp(query.woven_version, &self.server_version) else {
            return UpdateStatus::unavailable(SERVER_SOURCE, "the host's Woven version is unknown");
        };
        let state = match order {
            Ordering::Less => UpdateState::Available,
            Ordering::Equal => UpdateState::UpToDate,
            Ordering::Greater => UpdateState::NewerThanTarget,
        };
        let previously_failed = query
            .failed_versions
            .iter()
            .any(|v| semver_cmp(v, &self.server_version) == Some(Ordering::Equal));
        UpdateStatus {
            state,
            version: Some(self.server_version.clone()),
            source: Some(SERVER_SOURCE.to_owned()),
            reason: None,
            previously_failed,
            fallback: false,
            fallback_reason: None,
            notes_url: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(host: &str, kind: InstallKind, failed: &[String]) -> UpdateStatus {
        ServerVersionTargets::new("1.2.0").status(&UpdateQuery {
            woven_version: host,
            install_kind: kind,
            target: "x86_64-unknown-linux-gnu",
            failed_versions: failed,
        })
    }

    #[test]
    fn a_host_is_compared_with_the_server_version() {
        let older = status("1.1.0", InstallKind::Deb, &[]);
        assert_eq!(older.state, UpdateState::Available);
        assert!(older.update_available());
        assert_eq!(older.version.as_deref(), Some("1.2.0"));
        assert_eq!(older.source.as_deref(), Some("server"));
        assert!(!older.fallback);
        assert_eq!(
            status("1.2.0+abc", InstallKind::Tarball, &[]).state,
            UpdateState::UpToDate
        );
        assert_eq!(
            status("1.3.0", InstallKind::Zip, &[]).state,
            UpdateState::NewerThanTarget
        );
    }

    #[test]
    fn an_unmanaged_or_unknown_host_has_no_target() {
        let unmanaged = status("1.0.0", InstallKind::Unmanaged, &[]);
        assert_eq!(unmanaged.state, UpdateState::Unavailable);
        assert!(unmanaged.reason.is_some());
        assert!(!unmanaged.update_available());
        assert_eq!(
            status("", InstallKind::Deb, &[]).state,
            UpdateState::Unavailable
        );
    }

    #[test]
    fn a_target_the_host_already_failed_is_flagged() {
        let failed = ["1.2.0".to_owned()];
        let flagged = status("1.1.0", InstallKind::Rpm, &failed);
        assert_eq!(flagged.state, UpdateState::Available);
        assert!(flagged.previously_failed);
        assert!(!status("1.1.0", InstallKind::Rpm, &["1.0.1".to_owned()]).previously_failed);
    }
}
