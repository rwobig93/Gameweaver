//! Server self-update: the opt-out update check, the in-app update and rollback applied by
//! the privileged update helper, maintenance mode, database snapshots and restores, and the
//! `gw-server backup` and `restore` commands.
//!
//! The service account never writes its own binaries. It verifies the signed manifest and
//! artifacts, takes a database snapshot, writes `update-request.json` into its spool and
//! starts the helper through the narrow grant; the helper re-verifies everything and applies
//! it. The helper's published status is the only source of truth for the attempt; the
//! server's `update-state.json` keeps its own phases up to the hand-over and a mirror of that
//! status afterward, and is never authoritative.
//!
//! - [`check`]: the `updates.check` job and the cached verified manifest.
//! - [`self_update`]: pre-check, apply, rollback and what a booting server does.
//! - [`progress`]: `update-state.json`, phases, the live log and the status view.
//! - [`maintenance`]: maintenance mode (503 for mutating requests, paused jobs, closed
//!   Woven ingest).
//! - [`helper_status`]: the helper's published status file.
//! - [`db_snapshot`], [`db_restore`], [`pg_tools`]: snapshots, restores and the PostgreSQL
//!   client tools.
//! - [`backup`]: `gw-server backup` and `gw-server restore`.

pub mod backup;
pub mod check;
pub mod db_restore;
pub mod db_snapshot;
pub mod helper_status;
pub mod maintenance;
pub mod pg_tools;
pub mod progress;
pub mod self_update;

use std::path::{Path, PathBuf};

use gw_common::fs_meta::FileOwner;
use gw_update::{InstallKind, Target, Version};
use gw_update_helper::HelperComponent;
use gw_update_helper::layout::Layout;
use serde_json::json;

use crate::config::ServerConfig;
use crate::rbac::catalog::Verb;
use crate::settings::{SettingDef, SettingKind, SettingsRegistry};

pub use self_update::{UpdateService, start};

/// Setting: whether the server looks for new releases.
pub const CHECK_ENABLED: &str = "updates.check_enabled";
/// Setting: the release channel.
pub const CHANNEL: &str = "updates.channel";
/// Setting: where the signed release manifest is fetched from.
pub const MANIFEST_URL: &str = "updates.manifest_url";
/// Setting: install verified updates without an administrator.
pub const AUTO_INSTALL: &str = "updates.auto_install";
/// Setting: how long a new or restored version has to confirm health.
pub const HEALTH_TIMEOUT_SECS: &str = "updates.health_timeout_secs";
/// Setting: how many database snapshots to keep in the spool.
pub const KEEP_SNAPSHOTS: &str = "updates.keep_snapshots";

/// The only channel releases are published on.
pub const STABLE: &str = "stable";
/// Default health timeout in seconds, the helper's own default for the server.
pub const DEFAULT_HEALTH_TIMEOUT_SECS: i64 = 120;

/// The manifest URL release builds bake in from `GW_UPDATE_MANIFEST_URL`; empty in other
/// builds, which then make no update check until an administrator sets one.
pub fn default_manifest_url() -> &'static str {
    option_env!("GW_UPDATE_MANIFEST_URL").unwrap_or("")
}

/// The address asked when the default one gives no answer, which release builds bake in from
/// `GW_UPDATE_FALLBACK_MANIFEST_URL`; empty in other builds, which then have no fallback.
pub fn fallback_manifest_url() -> &'static str {
    option_env!("GW_UPDATE_FALLBACK_MANIFEST_URL").unwrap_or("")
}

fn check_manifest_url(url: &str) -> Result<(), String> {
    if url.is_empty() {
        return Ok(());
    }
    let Ok(parsed) = gw_common::net::Url::parse(url) else {
        return Err("not a URL".into());
    };
    if parsed.scheme() != "https" {
        return Err("the manifest must be fetched over https".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("the URL must not contain credentials".into());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("the URL must not have a query or fragment".into());
    }
    Ok(())
}

/// The runtime settings of self-update. Every one needs `system.update`; writes also pass
/// step-up for `auth.stepup.updates` and are audited by the settings API.
pub fn register_settings(registry: &mut SettingsRegistry) {
    let defs = [
        SettingDef::boolean(
            CHECK_ENABLED,
            true,
            "Look for new Gameweaver releases every 12 hours; the only request made is the GET of the signed release manifest",
        ),
        SettingDef::new(
            CHANNEL,
            SettingKind::Enum { values: &[STABLE] },
            json!(STABLE),
            "Release channel to follow",
        ),
        SettingDef::new(
            MANIFEST_URL,
            SettingKind::String {
                max_len: gw_update::manifest::MAX_URL_LEN,
                check: Some(check_manifest_url),
            },
            json!(default_manifest_url()),
            "https URL of the signed release manifest; its .minisig2 signature is fetched next to it. An address set here is the only one asked, without the built-in fallback",
        ),
        SettingDef::boolean(
            AUTO_INSTALL,
            false,
            "Install verified updates automatically; never skips the database snapshot and never installs a version that failed before",
        ),
        SettingDef::new(
            HEALTH_TIMEOUT_SECS,
            SettingKind::Int { min: 30, max: 1800 },
            json!(DEFAULT_HEALTH_TIMEOUT_SECS),
            "Seconds a new or restored version has to confirm it is healthy before the update helper rolls back",
        ),
        SettingDef::new(
            KEEP_SNAPSHOTS,
            SettingKind::Int { min: 1, max: 10 },
            json!(1),
            "Pre-update database snapshots to keep; older ones are deleted",
        ),
    ];
    for def in defs {
        registry.add(def.requires(Verb::SystemUpdate));
    }
}

/// How this server was installed, which decides whether it can update itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Install {
    /// A container: updated by pulling a new image, never in place.
    Docker,
    /// Installed by an installer that wrote the root-owned `install-kind` file.
    Managed(InstallKind),
    /// No `install-kind` file: a development run or a hand-copied binary.
    Unmanaged,
    /// An `install-kind` file that failed its checks; self-update stays off.
    Untrusted(String),
}

impl Install {
    /// The kind name shown to admins and used by the Woven bundle lookup.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Docker => "docker",
            Self::Managed(kind) => kind.as_str(),
            Self::Unmanaged => "unmanaged",
            Self::Untrusted(_) => "untrusted",
        }
    }

    /// The managed install kind, if any.
    pub fn managed(&self) -> Option<InstallKind> {
        match self {
            Self::Managed(kind) => Some(*kind),
            _ => None,
        }
    }
}

/// Accounts trusted to own the `install-kind` file and the PostgreSQL client tools: root on
/// Linux; `SYSTEM`, Administrators and `TrustedInstaller` on Windows.
pub fn trusted_owners() -> Vec<FileOwner> {
    gw_update_helper::layout::trusted_owners()
}

/// Every path self-update uses.
#[derive(Debug, Clone)]
pub struct UpdatePaths {
    /// `paths.data_dir`.
    pub data_dir: PathBuf,
    /// The spool the helper reads requests and files from.
    pub spool: PathBuf,
    /// The helper's published status file.
    pub status_file: PathBuf,
    /// Candidate `install-kind` files.
    pub install_kind_files: Vec<PathBuf>,
    /// Whether `/.dockerenv` or `GW_INSTALL_KIND=docker` marks a container.
    pub docker: bool,
}

impl UpdatePaths {
    /// The platform paths for `config`, shared with the helper's own layout.
    pub fn for_config(config: &ServerConfig) -> Self {
        let layout = Layout::platform_default(HelperComponent::Server);
        let docker = Path::new("/.dockerenv").exists()
            || std::env::var("GW_INSTALL_KIND").is_ok_and(|kind| kind == "docker");
        Self {
            data_dir: config.paths.data_dir.clone(),
            spool: layout.spool_dir.clone(),
            status_file: layout.status_file(),
            install_kind_files: layout.install_kind_files,
            docker,
        }
    }

    /// Paths below `root`, for tests.
    pub fn under(root: &Path) -> Self {
        Self {
            data_dir: root.join("data"),
            spool: root.join("spool"),
            status_file: root.join("status").join("server.json"),
            install_kind_files: vec![root.join("install-kind")],
            docker: false,
        }
    }

    /// `update-state.json` in the data dir.
    pub fn state_file(&self) -> PathBuf {
        self.data_dir.join(progress::STATE_FILE)
    }

    /// The cached result of the last update check.
    pub fn check_cache(&self) -> PathBuf {
        self.data_dir.join(check::CACHE_FILE)
    }

    /// Detects the install kind. The kind is read from the root-owned `install-kind` file
    /// with the helper's own checks, never from a request or setting.
    pub fn detect_install(&self) -> Install {
        #[cfg(feature = "demo")]
        if let Some(release) = crate::demo::presented_release() {
            return release.install;
        }
        if self.docker {
            return Install::Docker;
        }
        if !self
            .install_kind_files
            .iter()
            .any(|p| p.symlink_metadata().is_ok())
        {
            return Install::Unmanaged;
        }
        match gw_update_helper::layout::read_install_kind(
            &self.install_kind_files,
            &trusted_owners(),
        ) {
            Ok(kind) => Install::Managed(kind),
            Err(refusal) => Install::Untrusted(refusal.0),
        }
    }
}

/// The version of this binary.
pub fn running_version() -> Version {
    #[cfg(feature = "demo")]
    if let Some(release) = crate::demo::presented_release() {
        return release.version;
    }
    Version::parse(env!("CARGO_PKG_VERSION")).unwrap_or_else(|_| Version::new(0, 0, 0))
}

/// The release target of this binary, used to pick artifacts.
pub fn running_target() -> Option<Target> {
    gw_update_helper::layout::compiled_target()
}

/// Creates `path` as an empty file only the service account (and on Windows, SYSTEM and
/// Administrators) can read: 0600 on Unix, a protected owner-only DACL on Windows.
pub(crate) fn create_private_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).read(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    #[cfg(windows)]
    gw_common::acl::restrict_to_owner_and_admins(path)?;
    Ok(file)
}

/// Creates `dir` (and its parents) and, where this process creates it, restricts it to the
/// service account.
pub(crate) fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(windows)]
    gw_common::acl::restrict_to_owner_and_admins(dir)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_urls_must_be_plain_https() {
        assert!(check_manifest_url("").is_ok());
        assert!(check_manifest_url("https://example.org/m/manifest.json").is_ok());
        for bad in [
            "http://example.org/manifest.json",
            "file:///etc/passwd",
            "https://user:pw@example.org/manifest.json",
            "https://example.org/manifest.json?x=1",
            "not a url",
        ] {
            assert!(check_manifest_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn every_update_setting_requires_system_update() {
        let mut registry = SettingsRegistry::new();
        register_settings(&mut registry);
        let built = registry.build().unwrap();
        for key in [
            CHECK_ENABLED,
            CHANNEL,
            MANIFEST_URL,
            AUTO_INSTALL,
            HEALTH_TIMEOUT_SECS,
            KEEP_SNAPSHOTS,
        ] {
            assert_eq!(
                built.get(key).unwrap().required_verb,
                Some(Verb::SystemUpdate),
                "{key}"
            );
        }
        assert!(built.get("updates.pg_bin_dir").is_none());
    }

    #[test]
    fn no_install_kind_file_means_unmanaged() {
        let dir = tempfile::tempdir().unwrap();
        let paths = UpdatePaths::under(dir.path());
        assert_eq!(paths.detect_install(), Install::Unmanaged);
        let docker = UpdatePaths {
            docker: true,
            ..paths
        };
        assert_eq!(docker.detect_install(), Install::Docker);
    }
}
