//! Host and game server resource metrics reported by Woven.

use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

use crate::limits::{self, MAX_LIST_ITEMS, Validate, ValidationResult};

/// Capacity of one disk or mount.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "woven/")]
pub struct DiskUsage {
    /// Mount point or drive letter.
    pub mount: String,
    /// File system name, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub fs: Option<String>,
    /// Total capacity in bytes.
    #[ts(type = "number")]
    pub total_bytes: u64,
    /// Free space in bytes.
    #[ts(type = "number")]
    pub free_bytes: u64,
}

/// Resource use of the whole host.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "woven/")]
pub struct HostMetrics {
    /// CPU use across all cores, 0 to 100.
    pub cpu_percent: f32,
    /// Memory in use, in bytes.
    #[ts(type = "number")]
    pub memory_used_bytes: u64,
    /// Total memory, in bytes.
    #[ts(type = "number")]
    pub memory_total_bytes: u64,
    /// Capacity per disk.
    pub disks: Vec<DiskUsage>,
    /// Network receive rate, in bytes per second.
    #[ts(type = "number")]
    pub net_rx_bytes_per_sec: u64,
    /// Network send rate, in bytes per second.
    #[ts(type = "number")]
    pub net_tx_bytes_per_sec: u64,
    /// Seconds since the host booted.
    #[ts(type = "number")]
    pub uptime_secs: u64,
    /// Load average of the last 1, 5 and 15 minutes, on hosts that have one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub load_average: Option<[f32; 3]>,
}

/// Resource use of one game server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "woven/")]
pub struct ServerMetrics {
    /// The server these figures belong to.
    #[ts(type = "string")]
    pub server_id: Uuid,
    /// CPU use of the server's processes, as a percentage of one core.
    pub cpu_percent: f32,
    /// Resident memory in bytes.
    #[ts(type = "number")]
    pub memory_bytes: u64,
    /// Seconds since the server process started.
    #[ts(type = "number")]
    pub uptime_secs: u64,
    /// Players online, when the game's query protocol reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub players: Option<u32>,
    /// Player capacity, when the game's query protocol reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub max_players: Option<u32>,
    /// Network receive rate of the server in bytes per second; absent where the host cannot
    /// account network use per server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub net_rx_bytes_per_sec: Option<u64>,
    /// Network send rate of the server in bytes per second; absent with the receive rate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub net_tx_bytes_per_sec: Option<u64>,
}

impl Validate for DiskUsage {
    fn validate(&self) -> ValidationResult {
        limits::path("mount", &self.mount)?;
        limits::opt_name("fs", self.fs.as_ref())
    }
}

impl Validate for HostMetrics {
    fn validate(&self) -> ValidationResult {
        limits::non_negative("cpu_percent", self.cpu_percent)?;
        for load in self.load_average.iter().flatten() {
            limits::non_negative("load_average", *load)?;
        }
        limits::count("disks", self.disks.len(), MAX_LIST_ITEMS)?;
        self.disks.iter().try_for_each(Validate::validate)
    }
}

impl Validate for ServerMetrics {
    fn validate(&self) -> ValidationResult {
        limits::non_negative("cpu_percent", self.cpu_percent)
    }
}
