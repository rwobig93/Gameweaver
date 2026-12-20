//! What a host has: hardware and the game servers installed on it.

use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

use crate::limits::{self, MAX_LIST_ITEMS, Validate, ValidationResult};
use crate::metrics::DiskUsage;

/// Hardware and installed game servers of one host.
///
/// Fields after `servers` are optional so an older Woven's inventory still parses.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "woven/")]
pub struct Inventory {
    /// Logical CPU cores.
    pub cpu_cores: u32,
    /// CPU model name.
    pub cpu_model: String,
    /// Total memory in bytes.
    #[ts(type = "number")]
    pub memory_total_bytes: u64,
    /// Disks and their capacity.
    pub disks: Vec<DiskUsage>,
    /// Game servers installed on the host.
    pub servers: Vec<InstalledServer>,
    /// Operating system and kernel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub os: Option<OsInfo>,
    /// Network interfaces with their addresses; MAC addresses are never reported.
    #[serde(default)]
    pub nics: Vec<Nic>,
    /// How this Woven was built and installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub woven_build: Option<WovenBuild>,
    /// Standing warnings about the host, such as weakened game isolation.
    #[serde(default)]
    pub warnings: Vec<HostWarning>,
}

/// Kind of a standing host warning: game isolation is off.
pub const WARNING_ISOLATION_NONE: &str = "isolation_none";
/// Kind of a standing host warning: a game folder has the wrong owner or permissions.
pub const WARNING_OWNERSHIP_DRIFT: &str = "ownership_drift";

/// A standing warning about a host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "woven/")]
pub struct HostWarning {
    /// What the warning is about, such as `isolation_none` or `ownership_drift`; a newer Woven
    /// may send other kinds.
    pub kind: String,
    /// The warning as text.
    pub message: String,
}

/// Operating system of a host.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "woven/")]
pub struct OsInfo {
    /// Distribution or product name.
    pub name: String,
    /// Release or build version.
    pub version: String,
    /// Kernel version.
    pub kernel: String,
    /// CPU architecture.
    pub arch: String,
    /// Host name.
    pub hostname: String,
}

/// A network interface.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "woven/")]
pub struct Nic {
    /// Interface name.
    pub name: String,
    /// Addresses with their prefix length, such as `192.0.2.10/24`.
    pub addresses: Vec<String>,
}

/// How a Woven binary was installed; selects the update artifact the server offers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "woven/")]
pub enum InstallKind {
    /// Linux tarball install under `/opt/gameweaver`.
    Tarball,
    /// Debian package.
    Deb,
    /// RPM package.
    Rpm,
    /// Windows zip install.
    Zip,
    /// Windows NSIS installer.
    Nsis,
    /// No install marker, or one this server does not know; Woven cannot be updated
    /// automatically.
    #[default]
    #[serde(other)]
    Unmanaged,
}

impl InstallKind {
    /// The wire and storage name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tarball => "tarball",
            Self::Deb => "deb",
            Self::Rpm => "rpm",
            Self::Zip => "zip",
            Self::Nsis => "nsis",
            Self::Unmanaged => "unmanaged",
        }
    }

    /// The kind named `text`; anything unknown is [`InstallKind::Unmanaged`].
    pub fn parse(text: &str) -> Self {
        match text.trim() {
            "tarball" => Self::Tarball,
            "deb" => Self::Deb,
            "rpm" => Self::Rpm,
            "zip" => Self::Zip,
            "nsis" => Self::Nsis,
            _ => Self::Unmanaged,
        }
    }
}

/// The Woven build and how it is installed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "woven/")]
pub struct WovenBuild {
    /// Commit the build was made from, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub sha: Option<String>,
    /// Rust target triple the binary was compiled for, such as `x86_64-unknown-linux-gnu`.
    pub target: String,
    /// How the binary was installed.
    pub install_kind: InstallKind,
}

/// A game server installation found on the host.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "woven/")]
pub struct InstalledServer {
    /// The server's id.
    #[ts(type = "string")]
    pub server_id: Uuid,
    /// Game definition the server was installed from.
    pub game_id: String,
    /// Installed game build, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub version: Option<String>,
    /// Disk space the installation uses, in bytes.
    #[ts(type = "number")]
    pub size_bytes: u64,
    /// SHA-256 of the launch values Woven holds for the server (see
    /// [`crate::launch::launch_values_hash`]), lowercase hex; absent when it holds none. The
    /// server compares it with its own set and never stores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub launch_values_hash: Option<String>,
}

impl std::fmt::Debug for InstalledServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InstalledServer")
            .field("server_id", &self.server_id)
            .field("game_id", &self.game_id)
            .field("version", &self.version)
            .field("size_bytes", &self.size_bytes)
            .field("has_launch_values_hash", &self.launch_values_hash.is_some())
            .finish()
    }
}

impl Validate for Inventory {
    fn validate(&self) -> ValidationResult {
        limits::max_len("cpu_model", &self.cpu_model, limits::MAX_NAME_BYTES)?;
        limits::count("disks", self.disks.len(), MAX_LIST_ITEMS)?;
        self.disks.iter().try_for_each(Validate::validate)?;
        limits::count("servers", self.servers.len(), MAX_LIST_ITEMS)?;
        self.servers.iter().try_for_each(Validate::validate)?;
        if let Some(os) = &self.os {
            os.validate()?;
        }
        limits::count("nics", self.nics.len(), MAX_LIST_ITEMS)?;
        self.nics.iter().try_for_each(Validate::validate)?;
        if let Some(build) = &self.woven_build {
            build.validate()?;
        }
        limits::count("warnings", self.warnings.len(), MAX_LIST_ITEMS)?;
        for warning in &self.warnings {
            limits::name("warnings.kind", &warning.kind)?;
            limits::max_len(
                "warnings.message",
                &warning.message,
                limits::MAX_MESSAGE_BYTES,
            )?;
        }
        Ok(())
    }
}

impl Validate for OsInfo {
    fn validate(&self) -> ValidationResult {
        for (field, value) in [
            ("os.name", &self.name),
            ("os.version", &self.version),
            ("os.kernel", &self.kernel),
            ("os.arch", &self.arch),
            ("os.hostname", &self.hostname),
        ] {
            limits::max_len(field, value, limits::MAX_NAME_BYTES)?;
        }
        Ok(())
    }
}

impl Validate for Nic {
    fn validate(&self) -> ValidationResult {
        limits::max_len("nics.name", &self.name, limits::MAX_NAME_BYTES)?;
        limits::count("nics.addresses", self.addresses.len(), MAX_LIST_ITEMS)?;
        self.addresses
            .iter()
            .try_for_each(|a| limits::max_len("nics.addresses", a, limits::MAX_NAME_BYTES))
    }
}

impl Validate for WovenBuild {
    fn validate(&self) -> ValidationResult {
        limits::opt_name("woven_build.sha", self.sha.as_ref())?;
        limits::name("woven_build.target", &self.target)
    }
}

impl Validate for InstalledServer {
    fn validate(&self) -> ValidationResult {
        limits::name("game_id", &self.game_id)?;
        limits::opt_name("version", self.version.as_ref())?;
        match &self.launch_values_hash {
            Some(hash) if !crate::launch::is_hash(hash) => {
                Err(crate::limits::ValidationError::new(
                    "launch_values_hash",
                    "not a SHA-256 hex digest",
                ))
            }
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn an_inventory_without_the_newer_fields_parses() {
        let old = r#"{"cpu_cores":4,"cpu_model":"x","memory_total_bytes":1,"disks":[{"mount":"/","total_bytes":2,"free_bytes":1}],"servers":[]}"#;
        let inventory: Inventory = serde_json::from_str(old).unwrap();
        assert_eq!(inventory.woven_build, None);
        assert_eq!(inventory.nics, Vec::new());
        assert_eq!(inventory.disks[0].fs, None);
        inventory.validate().unwrap();
    }

    #[test]
    fn warnings_round_trip_and_are_limited() {
        let warning = HostWarning {
            kind: WARNING_ISOLATION_NONE.into(),
            message: "Game isolation is off".into(),
        };
        let inventory = Inventory {
            warnings: vec![warning.clone()],
            ..Inventory::default()
        };
        let json = serde_json::to_string(&inventory).unwrap();
        assert_eq!(serde_json::from_str::<Inventory>(&json).unwrap(), inventory);
        inventory.validate().unwrap();

        let unknown = Inventory {
            warnings: vec![HostWarning {
                kind: "bad\nkind".into(),
                ..warning.clone()
            }],
            ..Inventory::default()
        };
        assert!(
            unknown.validate().is_err(),
            "kinds are short names without control characters"
        );
        let long = Inventory {
            warnings: vec![HostWarning {
                message: "x".repeat(limits::MAX_MESSAGE_BYTES + 1),
                ..warning.clone()
            }],
            ..Inventory::default()
        };
        assert!(long.validate().is_err());
        let many = Inventory {
            warnings: vec![warning; MAX_LIST_ITEMS + 1],
            ..Inventory::default()
        };
        assert!(many.validate().is_err());
    }

    #[test]
    fn the_build_round_trips_and_unknown_install_kinds_are_unmanaged() {
        let inventory = Inventory {
            woven_build: Some(WovenBuild {
                sha: Some("abc123".into()),
                target: "x86_64-unknown-linux-gnu".into(),
                install_kind: InstallKind::Deb,
            }),
            ..Inventory::default()
        };
        let json = serde_json::to_string(&inventory).unwrap();
        assert_eq!(serde_json::from_str::<Inventory>(&json).unwrap(), inventory);
        let future = json.replace("\"deb\"", "\"snap\"");
        let parsed: Inventory = serde_json::from_str(&future).unwrap();
        assert_eq!(
            parsed.woven_build.unwrap().install_kind,
            InstallKind::Unmanaged
        );
        assert_eq!(InstallKind::parse("rpm"), InstallKind::Rpm);
        assert_eq!(InstallKind::parse("bogus"), InstallKind::Unmanaged);
    }
}
