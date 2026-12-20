//! What this host has: operating system, CPU, memory, disks, network interfaces, the Woven
//! build and the game servers installed here.
//!
//! The inventory goes to the server when a session starts and whenever it asks for a
//! refresh (`inventory_refresh`). It leaves out serial numbers and MAC addresses. GPUs are not
//! reported: sysinfo has no GPU support.

use std::io::Read;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use futures_util::future::BoxFuture;
use gw_protocol::command::CommandKind;
use gw_protocol::envelope::Body;
use gw_protocol::event::Event;
use gw_protocol::inventory::{
    HostWarning, InstallKind, InstalledServer, Inventory, Nic, OsInfo, WovenBuild,
};
use gw_protocol::limits::{MAX_NAME_BYTES, Validate};
use gw_protocol::metrics::DiskUsage;
use sysinfo::{CpuRefreshKind, Disks, MemoryRefreshKind, Networks, System};
use uuid::Uuid;

use crate::exec::{CommandContext, CommandError, Handler, HandlerResult, OutboxWriter, codes};
use crate::runtime::launch_values::LaunchValueStore;
use crate::state::{OutboxClass, StateError, StateStore};

/// Standing warnings about this host, reported with every inventory: weakened isolation and
/// ownership drift found at start.
static STANDING_WARNINGS: Mutex<Vec<HostWarning>> = Mutex::new(Vec::new());

/// Replace the standing host warnings the inventory reports.
pub fn set_standing_warnings(warnings: Vec<HostWarning>) {
    *STANDING_WARNINGS
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = warnings;
}

fn standing_warnings() -> Vec<HostWarning> {
    let mut warnings = STANDING_WARNINGS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    warnings.truncate(MAX_WARNINGS);
    for warning in &mut warnings {
        warning.message = clean_to(&warning.message, WARNING_BYTES);
    }
    warnings
}

/// Longest warning text reported.
const WARNING_BYTES: usize = 512;
/// Warnings reported at most.
const MAX_WARNINGS: usize = 32;
/// Disks reported at most; a host with more lists the first ones.
const MAX_DISKS: usize = 64;
/// Interfaces reported at most.
const MAX_NICS: usize = 64;
/// Addresses reported per interface at most.
const MAX_ADDRESSES: usize = 32;
/// Largest `install-kind` file read.
const MAX_INSTALL_KIND_BYTES: u64 = 64;
/// Name of the file the installers write next to the Woven install.
pub const INSTALL_KIND_FILE: &str = "install-kind";

/// File systems that hold no game data and are left out of disk lists.
const PSEUDO_FILE_SYSTEMS: &[&str] = &[
    "tmpfs",
    "devtmpfs",
    "ramfs",
    "squashfs",
    "overlay",
    "proc",
    "sysfs",
    "cgroup",
    "cgroup2",
    "devpts",
    "efivarfs",
    "autofs",
    "fuse.lxcfs",
    "fuse.gvfsd-fuse",
    "fuse.portal",
];

/// Where the installers record how Woven was installed.
pub fn install_kind_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if cfg!(windows) {
        if let Some(dir) = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf))
        {
            paths.push(dir.join(INSTALL_KIND_FILE));
        }
    } else {
        paths.push(PathBuf::from("/opt/gameweaver").join(INSTALL_KIND_FILE));
        paths.push(PathBuf::from("/usr/lib/gameweaver").join(INSTALL_KIND_FILE));
    }
    paths
}

/// The install kind named by the first readable file in `paths`; `unmanaged` when none can
/// be read or names a kind this Woven does not know.
pub fn read_install_kind(paths: &[PathBuf]) -> InstallKind {
    for path in paths {
        let Ok(file) = std::fs::File::open(path) else {
            continue;
        };
        if !file.metadata().is_ok_and(|m| m.is_file()) {
            continue;
        }
        let mut text = String::new();
        if file
            .take(MAX_INSTALL_KIND_BYTES)
            .read_to_string(&mut text)
            .is_ok()
        {
            return InstallKind::parse(&text);
        }
    }
    InstallKind::Unmanaged
}

/// Reads this host's inventory.
#[derive(Debug, Clone)]
pub struct InventoryCollector {
    install_kind_paths: Vec<PathBuf>,
}

impl Default for InventoryCollector {
    fn default() -> Self {
        Self::new()
    }
}

impl InventoryCollector {
    /// A collector that finds the install kind at the standard locations.
    pub fn new() -> Self {
        Self {
            install_kind_paths: install_kind_paths(),
        }
    }

    /// A collector that reads the install kind from `paths`.
    #[must_use]
    pub fn with_install_kind_paths(mut self, paths: Vec<PathBuf>) -> Self {
        self.install_kind_paths = paths;
        self
    }

    /// Read the host. Blocking: call it from `spawn_blocking`.
    pub fn collect(&self, servers: Vec<InstalledServer>) -> Inventory {
        let mut system = System::new().ok();
        if let Some(system) = system.as_mut() {
            system.refresh_cpu_list(CpuRefreshKind::nothing());
            system.refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram());
        }
        let (cpu_cores, cpu_model, memory_total_bytes) = system.as_ref().map_or_else(
            || (0, String::new(), 0),
            |s| {
                let cpus = s.cpus();
                (
                    u32::try_from(cpus.len()).unwrap_or(u32::MAX),
                    cpus.first()
                        .map_or_else(String::new, |c| c.brand().to_owned()),
                    s.total_memory(),
                )
            },
        );
        let disks =
            Disks::new_with_refreshed_list().map_or_else(|_| Vec::new(), |d| disk_usage(&d));
        let nics = Networks::new_with_refreshed_list().map_or_else(|_| Vec::new(), |n| nics(&n));
        let mut inventory = Inventory {
            cpu_cores,
            cpu_model: clean(&cpu_model),
            memory_total_bytes,
            disks,
            servers,
            os: Some(os_info()),
            nics,
            woven_build: Some(WovenBuild {
                sha: build_sha(),
                target: env!("GW_TARGET").to_owned(),
                install_kind: read_install_kind(&self.install_kind_paths),
            }),
            warnings: standing_warnings(),
        };
        inventory
            .servers
            .truncate(gw_protocol::limits::MAX_LIST_ITEMS);
        inventory
    }
}

fn os_info() -> OsInfo {
    OsInfo {
        name: clean(&System::name().unwrap_or_default()),
        version: clean(&System::os_version().unwrap_or_default()),
        kernel: clean(&System::kernel_version().unwrap_or_default()),
        arch: clean(&System::cpu_arch()),
        hostname: clean(&System::host_name().unwrap_or_default()),
    }
}

/// The commit the build was made from, as the build stamped it.
fn build_sha() -> Option<String> {
    let sha: String = option_env!("GW_GIT_SHA")
        .unwrap_or_default()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(40)
        .collect();
    (!sha.is_empty()).then_some(sha)
}

/// `text` without control characters, cut to the protocol's name limit on a character
/// boundary.
fn clean(text: &str) -> String {
    clean_to(text, MAX_NAME_BYTES)
}

fn clean_to(text: &str, max: usize) -> String {
    let mut out: String = text.chars().filter(|c| !c.is_control()).collect();
    let mut end = out.len().min(max);
    while !out.is_char_boundary(end) {
        end -= 1;
    }
    out.truncate(end);
    out.trim().to_owned()
}

/// Capacity of the disks that can hold game data.
pub(crate) fn disk_usage(disks: &Disks) -> Vec<DiskUsage> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for disk in disks {
        let fs = disk.file_system().to_string_lossy().to_lowercase();
        let mount = disk.mount_point().to_string_lossy().into_owned();
        if disk.total_space() == 0
            || PSEUDO_FILE_SYSTEMS.contains(&fs.as_str())
            || mount.is_empty()
            || mount.chars().any(char::is_control)
            || !seen.insert(mount.clone())
        {
            continue;
        }
        out.push(DiskUsage {
            mount,
            fs: Some(clean(&fs)).filter(|f| !f.is_empty()),
            total_bytes: disk.total_space(),
            free_bytes: disk.available_space(),
        });
        if out.len() == MAX_DISKS {
            break;
        }
    }
    out
}

/// Whether an interface is a loopback by name or by its addresses.
pub(crate) fn is_loopback(name: &str, addresses: &[IpAddr]) -> bool {
    let lower = name.to_lowercase();
    lower == "lo"
        || lower.starts_with("lo0")
        || lower.contains("loopback")
        || (!addresses.is_empty() && addresses.iter().all(IpAddr::is_loopback))
}

fn nics(networks: &Networks) -> Vec<Nic> {
    let mut out: Vec<Nic> = networks
        .iter()
        .filter_map(|(name, data)| {
            let name = name.to_string_lossy();
            let nets = data.ip_networks();
            let ips: Vec<IpAddr> = nets.iter().map(|n| n.addr).collect();
            if is_loopback(&name, &ips) {
                return None;
            }
            Some(Nic {
                name: clean(&name),
                addresses: nets
                    .iter()
                    .take(MAX_ADDRESSES)
                    .map(|n| format!("{}/{}", n.addr, n.prefix))
                    .collect(),
            })
        })
        .filter(|n| !n.name.is_empty())
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out.truncate(MAX_NICS);
    out
}

/// The game servers Woven manages, as the inventory lists them. Sizes are not measured.
async fn installed_servers(state: &StateStore) -> Result<Vec<InstalledServer>, StateError> {
    let values = LaunchValueStore::new(state);
    let mut out = Vec::new();
    for record in state.servers.list().await? {
        let Ok(server_id) = Uuid::parse_str(&record.server_id) else {
            continue;
        };
        // Values that cannot be read count as none: the server then pushes them again.
        let launch_values_hash = values
            .get(&record.server_id)
            .await
            .ok()
            .flatten()
            .map(|stored| stored.hash());
        out.push(InstalledServer {
            server_id,
            game_id: record.game_id,
            version: record.build_version.filter(|v| !v.is_empty()),
            size_bytes: 0,
            launch_values_hash,
        });
    }
    Ok(out)
}

/// Why an inventory was not queued.
#[derive(Debug, thiserror::Error)]
pub enum ReportError {
    /// Local state could not be read or written.
    #[error(transparent)]
    State(#[from] StateError),
    /// The collected inventory broke a protocol limit.
    #[error("the inventory is invalid: {0}")]
    Invalid(String),
    /// The collection task failed.
    #[error("the inventory could not be collected")]
    Task,
}

/// Collect the inventory and queue it for the server.
pub async fn report(
    collector: &InventoryCollector,
    state: &StateStore,
    outbox: &OutboxWriter,
) -> Result<(), ReportError> {
    let servers = installed_servers(state).await?;
    let collector = collector.clone();
    let inventory = tokio::task::spawn_blocking(move || collector.collect(servers))
        .await
        .map_err(|_| ReportError::Task)?;
    inventory
        .validate()
        .map_err(|e| ReportError::Invalid(e.to_string()))?;
    outbox
        .push(
            OutboxClass::Event,
            &Body::Event(Event::Inventory(inventory)),
        )
        .await?;
    Ok(())
}

/// Answers `inventory_refresh` by reporting the inventory again.
#[derive(Debug, Clone, Default)]
pub struct RefreshHandler {
    collector: Arc<InventoryCollector>,
}

impl RefreshHandler {
    /// A handler that reads the host with `collector`.
    pub fn new(collector: InventoryCollector) -> Self {
        Self {
            collector: Arc::new(collector),
        }
    }
}

impl Handler for RefreshHandler {
    fn run(&self, ctx: CommandContext, _kind: CommandKind) -> BoxFuture<'static, HandlerResult> {
        let collector = Arc::clone(&self.collector);
        Box::pin(async move {
            ctx.touch();
            report(&collector, ctx.state(), ctx.outbox())
                .await
                .map_err(|error| match error {
                    ReportError::State(e) => CommandError::state(&e),
                    other => CommandError::new(codes::INVALID_RESULT, other.to_string()),
                })?;
            Ok(None)
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn write(dir: &Path, name: &str, text: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn standing_warnings_are_cleaned_and_limited() {
        let warning = |kind: &str, message: String| HostWarning {
            kind: kind.into(),
            message,
        };
        let mut many: Vec<HostWarning> = (0..MAX_WARNINGS + 5)
            .map(|i| warning("ownership_drift", format!("finding {i}")))
            .collect();
        many[0] = warning(
            "isolation_none",
            format!("off\n{}", "x".repeat(2 * WARNING_BYTES)),
        );
        set_standing_warnings(many);
        let reported = standing_warnings();
        assert_eq!(reported.len(), MAX_WARNINGS);
        assert_eq!(reported[0].kind, "isolation_none");
        assert!(reported[0].message.len() <= WARNING_BYTES);
        assert!(!reported[0].message.contains('\n'));
        set_standing_warnings(Vec::new());
        assert_eq!(standing_warnings(), Vec::new());
    }

    #[test]
    fn the_install_kind_comes_from_the_first_readable_file() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        let deb = write(dir.path(), "a", "deb\n");
        let rpm = write(dir.path(), "b", "rpm\n");
        assert_eq!(read_install_kind(&[missing, deb, rpm]), InstallKind::Deb);
    }

    #[test]
    fn a_missing_unknown_or_unreadable_install_kind_is_unmanaged() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_install_kind(&[]), InstallKind::Unmanaged);
        assert_eq!(
            read_install_kind(&[dir.path().join("none")]),
            InstallKind::Unmanaged
        );
        let odd = write(dir.path(), "odd", "snap");
        assert_eq!(read_install_kind(&[odd]), InstallKind::Unmanaged);
        // A directory is not a marker file.
        assert_eq!(
            read_install_kind(&[dir.path().to_path_buf()]),
            InstallKind::Unmanaged
        );
    }

    #[test]
    fn an_oversized_marker_is_read_only_in_part() {
        let dir = tempfile::tempdir().unwrap();
        let big = write(dir.path(), "big", &"x".repeat(100_000));
        assert_eq!(read_install_kind(&[big]), InstallKind::Unmanaged);
    }

    #[test]
    fn loopback_interfaces_are_recognized() {
        let v4: IpAddr = "127.0.0.1".parse().unwrap();
        let lan: IpAddr = "192.0.2.5".parse().unwrap();
        assert!(is_loopback("lo", &[]));
        assert!(is_loopback("Loopback Pseudo-Interface 1", &[lan]));
        assert!(is_loopback("weird0", &[v4]));
        assert!(!is_loopback("eth0", &[lan]));
        assert!(!is_loopback("eth0", &[]));
    }

    #[test]
    fn the_collected_inventory_is_valid_and_has_no_mac_addresses() {
        let dir = tempfile::tempdir().unwrap();
        let kind = write(dir.path(), INSTALL_KIND_FILE, "tarball");
        let inventory = InventoryCollector::new()
            .with_install_kind_paths(vec![kind])
            .collect(Vec::new());
        inventory.validate().unwrap();
        let build = inventory.woven_build.as_ref().unwrap();
        assert_eq!(build.install_kind, InstallKind::Tarball);
        assert_ne!(build.target, "");
        assert!(inventory.memory_total_bytes > 0);
        let json = serde_json::to_string(&inventory).unwrap();
        assert!(!json.to_lowercase().contains("mac"));
    }

    #[test]
    fn names_are_cut_on_character_boundaries() {
        let long = "é".repeat(200);
        let cut = clean(&long);
        assert!(cut.len() <= MAX_NAME_BYTES);
        assert!(cut.chars().all(|c| c == 'é'));
        assert_eq!(clean("a\u{7}b"), "ab");
    }
}
