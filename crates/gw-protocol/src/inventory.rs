//! What a host has: hardware and the game servers installed on it.

use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

use crate::limits::{self, MAX_LIST_ITEMS, Validate, ValidationResult};
use crate::metrics::DiskUsage;

/// Hardware and installed game servers of one host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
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
}

/// A game server installation found on the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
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
}

impl Validate for Inventory {
    fn validate(&self) -> ValidationResult {
        limits::max_len("cpu_model", &self.cpu_model, limits::MAX_NAME_BYTES)?;
        limits::count("disks", self.disks.len(), MAX_LIST_ITEMS)?;
        self.disks.iter().try_for_each(Validate::validate)?;
        limits::count("servers", self.servers.len(), MAX_LIST_ITEMS)?;
        self.servers.iter().try_for_each(Validate::validate)
    }
}

impl Validate for InstalledServer {
    fn validate(&self) -> ValidationResult {
        limits::name("game_id", &self.game_id)?;
        limits::opt_name("version", self.version.as_ref())
    }
}
