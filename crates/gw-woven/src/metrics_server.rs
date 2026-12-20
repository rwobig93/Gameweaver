//! Resource metrics of each game server: CPU, resident memory, players and, where the host
//! accounts it, network rates.
//!
//! A server's figures are summed over the process tree below the supervisor Woven recorded
//! for it (the shim: `main_pid` of the Linux unit, the shim process on Windows), so servers
//! that Woven re-attached after a restart keep reporting from their runtime record alone.
//! A server with several launch steps adds the trees below each step's own supervisor (its
//! record in `server_step_runtime`) to the primary's; network rates add up the primary unit and
//! the units of the steps.
//! Processes that detach from their parent leave the tree and are not counted.
//!
//! [`run`] queues one `server_metrics` event per running server every [`REPORT_INTERVAL`]
//! while a session is up. Network figures come from [`NetCounters`]: on Linux the unit's IP
//! accounting (systemd enables it for units with `IPAddressDeny=`, which the game unit has);
//! elsewhere nothing is reported and the server shows the network as unavailable.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use gw_protocol::envelope::Body;
use gw_protocol::event::Event;
use gw_protocol::limits::Validate;
use gw_protocol::metrics::ServerMetrics;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, ThreadKind};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::conn::client::ConnState;
use crate::exec::OutboxWriter;
use crate::metrics::RateTracker;
use crate::runtime::state::Observed;
use crate::state::{OutboxClass, RuntimeRecord, StateStore, unix_now};

/// Time between two reports of a server.
pub const REPORT_INTERVAL: Duration = Duration::from_secs(15);

/// One process as read from the operating system.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProcEntry {
    /// Process id.
    pub pid: u32,
    /// Parent process id, when known.
    pub parent: Option<u32>,
    /// CPU use since the previous refresh, as a percentage of one core.
    pub cpu_percent: f32,
    /// Resident memory in bytes.
    pub memory_bytes: u64,
}

/// What a process tree uses.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct TreeUsage {
    /// CPU use of every process in the tree, as a percentage of one core.
    pub cpu_percent: f32,
    /// Resident memory of every process in the tree, in bytes.
    pub memory_bytes: u64,
    /// Processes in the tree, the root included.
    pub processes: usize,
}

/// Sums the usage of `root` and every process below it; `None` when `root` is not in
/// `entries`. A parent id that points back into the tree cannot loop: each process counts
/// once.
pub fn sum_tree(entries: &[ProcEntry], root: u32) -> Option<TreeUsage> {
    sum_trees(entries, root, &[])
}

/// [`sum_tree`] of `root` plus the trees below `others` (the other launch steps of a server);
/// `None` when `root` is not in `entries`. A missing root in `others` adds nothing, and a
/// process below more than one root counts once.
pub fn sum_trees(entries: &[ProcEntry], root: u32, others: &[u32]) -> Option<TreeUsage> {
    if !entries.iter().any(|e| e.pid == root) {
        return None;
    }
    let mut children: HashMap<u32, Vec<&ProcEntry>> = HashMap::new();
    for entry in entries {
        if let Some(parent) = entry.parent {
            children.entry(parent).or_default().push(entry);
        }
    }
    let mut seen: HashSet<u32> = HashSet::from([root]);
    let mut queue = vec![root];
    for other in others {
        if entries.iter().any(|e| e.pid == *other) && seen.insert(*other) {
            queue.push(*other);
        }
    }
    let mut usage = TreeUsage::default();
    let mut by_pid: HashMap<u32, &ProcEntry> = HashMap::new();
    for entry in entries {
        by_pid.insert(entry.pid, entry);
    }
    while let Some(pid) = queue.pop() {
        if let Some(entry) = by_pid.get(&pid) {
            usage.cpu_percent += entry.cpu_percent;
            usage.memory_bytes = usage.memory_bytes.saturating_add(entry.memory_bytes);
            usage.processes += 1;
        }
        for child in children.get(&pid).into_iter().flatten() {
            if seen.insert(child.pid) {
                queue.push(child.pid);
            }
        }
    }
    Some(usage)
}

/// Reads every process of the host. CPU needs two refreshes, so the first read after
/// [`ProcessTable::new`] is primed by the constructor.
#[derive(Debug)]
pub struct ProcessTable {
    system: Option<System>,
}

impl Default for ProcessTable {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessTable {
    /// A table whose CPU baseline is set now.
    pub fn new() -> Self {
        let mut table = Self {
            system: System::new().ok(),
        };
        table.refresh();
        table
    }

    /// Read the processes now. Blocking.
    pub fn refresh(&mut self) -> Vec<ProcEntry> {
        let Some(system) = self.system.as_mut() else {
            return Vec::new();
        };
        system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing().with_cpu().with_memory(),
        );
        system
            .processes()
            .iter()
            // Linux lists every thread as a process of its own, each reporting the memory of
            // the whole process; only the thread group leaders are processes.
            .filter(|(_, process)| process.thread_kind() != Some(ThreadKind::Userland))
            .map(|(pid, process)| ProcEntry {
                pid: pid.as_u32(),
                parent: process.parent().map(Pid::as_u32),
                cpu_percent: process.cpu_usage(),
                memory_bytes: process.memory(),
            })
            .collect()
    }
}

/// Reads the cumulative network counters of one process unit, where the host keeps them.
pub trait NetCounters: std::fmt::Debug + Send + Sync {
    /// Bytes received and sent by the processes of `unit` since it started, or `None` when the
    /// host does not account them.
    fn read(&self, unit: &str) -> BoxFuture<'_, Option<(u64, u64)>>;
}

/// A host that accounts no per-server network use.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoNetCounters;

impl NetCounters for NoNetCounters {
    fn read(&self, _unit: &str) -> BoxFuture<'_, Option<(u64, u64)>> {
        Box::pin(std::future::ready(None))
    }
}

/// The counters this host offers.
pub fn host_counters() -> std::sync::Arc<dyn NetCounters> {
    #[cfg(unix)]
    {
        std::sync::Arc::new(unit::UnitIpCounters::default())
    }
    #[cfg(not(unix))]
    {
        std::sync::Arc::new(NoNetCounters)
    }
}

/// The two counters in the output of `systemctl show -p IPIngressBytes -p IPEgressBytes`;
/// `None` when either is missing or not a number (systemd prints `[not set]` when IP
/// accounting is off).
pub fn parse_ip_counters(text: &str) -> Option<(u64, u64)> {
    let mut ingress = None;
    let mut egress = None;
    for line in text.lines() {
        match line.split_once('=') {
            Some(("IPIngressBytes", value)) => ingress = value.trim().parse::<u64>().ok(),
            Some(("IPEgressBytes", value)) => egress = value.trim().parse::<u64>().ok(),
            _ => {}
        }
    }
    // systemd reports an unset counter as the largest value of its type.
    match (ingress, egress) {
        (Some(rx), Some(tx)) if rx != u64::MAX && tx != u64::MAX => Some((rx, tx)),
        _ => None,
    }
}

/// Whether `unit` is a game unit name Woven made (`gw-game@<instance>.service`): the only
/// names handed to `systemctl`.
pub fn is_game_unit(unit: &str) -> bool {
    unit.strip_prefix("gw-game@")
        .and_then(|rest| rest.strip_suffix(".service"))
        .is_some_and(|instance| {
            !instance.is_empty()
                && instance.len() <= 128
                && instance
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
        })
}

#[cfg(unix)]
mod unit {
    use std::path::PathBuf;
    use std::process::Stdio;

    use futures_util::future::BoxFuture;

    use super::{NetCounters, is_game_unit, parse_ip_counters};

    /// Reads the IP accounting of a `gw-game@<instance>.service` unit through `systemctl show`.
    #[derive(Debug, Clone)]
    pub struct UnitIpCounters {
        program: PathBuf,
    }

    impl Default for UnitIpCounters {
        fn default() -> Self {
            Self {
                program: PathBuf::from("/usr/bin/systemctl"),
            }
        }
    }

    impl NetCounters for UnitIpCounters {
        fn read(&self, unit: &str) -> BoxFuture<'_, Option<(u64, u64)>> {
            let unit = unit.to_owned();
            Box::pin(async move {
                if !is_game_unit(&unit) {
                    return None;
                }
                let output = tokio::process::Command::new(&self.program)
                    .args([
                        "show",
                        "--property=IPIngressBytes",
                        "--property=IPEgressBytes",
                    ])
                    .arg(&unit)
                    .env_clear()
                    .env("SYSTEMD_PAGER", "")
                    .stdin(Stdio::null())
                    .kill_on_drop(true)
                    .output()
                    .await
                    .ok()?;
                if !output.status.success() {
                    return None;
                }
                parse_ip_counters(&String::from_utf8_lossy(&output.stdout))
            })
        }
    }
}

/// The process the server's tree hangs from: the unit's main process on Linux, the shim on
/// Windows.
pub fn root_pid(record: &RuntimeRecord) -> Option<u32> {
    let pid = record.main_pid.or(record.shim_pid)?;
    u32::try_from(pid).ok().filter(|pid| *pid != 0)
}

/// Turns what was read into a `server_metrics` message.
pub fn build_metrics(
    server_id: Uuid,
    usage: TreeUsage,
    uptime_secs: u64,
    players: Option<(u32, u32)>,
    net: Option<(u64, u64)>,
) -> ServerMetrics {
    ServerMetrics {
        server_id,
        cpu_percent: usage.cpu_percent.max(0.0),
        memory_bytes: usage.memory_bytes,
        uptime_secs,
        players: players.map(|(online, _)| online),
        max_players: players.map(|(_, max)| max),
        net_rx_bytes_per_sec: net.map(|(rx, _)| rx),
        net_tx_bytes_per_sec: net.map(|(_, tx)| tx),
    }
}

/// Samples the servers of a host: the process table, the network counters and the rate
/// baselines of each server.
#[derive(Debug)]
pub struct ServerSampler {
    table: Option<ProcessTable>,
    counters: std::sync::Arc<dyn NetCounters>,
    rates: HashMap<Uuid, RateTracker>,
}

impl ServerSampler {
    /// A sampler reading network use through `counters`.
    pub fn new(counters: std::sync::Arc<dyn NetCounters>) -> Self {
        Self {
            table: Some(ProcessTable::new()),
            counters,
            rates: HashMap::new(),
        }
    }

    /// Read every process once, off the async threads.
    async fn processes(&mut self) -> Vec<ProcEntry> {
        let Some(mut table) = self.table.take() else {
            return Vec::new();
        };
        match tokio::task::spawn_blocking(move || {
            let entries = table.refresh();
            (table, entries)
        })
        .await
        {
            Ok((table, entries)) => {
                self.table = Some(table);
                entries
            }
            Err(error) => {
                tracing::error!(%error, "reading the process table failed");
                Vec::new()
            }
        }
    }

    /// The metrics of every server in `records` whose primary process tree exists, summed
    /// with the trees of its other launch steps in `records`. `players` gives the last probe
    /// result of a server.
    pub async fn sample(
        &mut self,
        records: &[RuntimeRecord],
        now_unix: i64,
        players: impl Fn(Uuid) -> Option<(u32, u32)>,
    ) -> Vec<ServerMetrics> {
        let entries = self.processes().await;
        let mut step_roots: HashMap<&str, Vec<u32>> = HashMap::new();
        let mut step_units: HashMap<&str, Vec<&str>> = HashMap::new();
        for record in records.iter().filter(|r| r.step.is_some()) {
            if let Some(root) = root_pid(record) {
                step_roots
                    .entry(record.server_id.as_str())
                    .or_default()
                    .push(root);
            }
            if let Some(unit) = record.unit_name.as_deref() {
                step_units
                    .entry(record.server_id.as_str())
                    .or_default()
                    .push(unit);
            }
        }
        let mut out = Vec::new();
        let mut live = HashSet::new();
        for record in records.iter().filter(|r| r.step.is_none()) {
            let (Ok(server_id), Some(root)) =
                (Uuid::parse_str(&record.server_id), root_pid(record))
            else {
                continue;
            };
            let others = step_roots
                .get(record.server_id.as_str())
                .map_or(&[][..], Vec::as_slice);
            let Some(usage) = sum_trees(&entries, root, others) else {
                continue;
            };
            live.insert(server_id);
            // The primary unit and the units of the helper steps each keep their own
            // counters; the server's rate is the sum of their rates.
            let units = record
                .unit_name
                .as_deref()
                .into_iter()
                .chain(
                    step_units
                        .get(record.server_id.as_str())
                        .into_iter()
                        .flatten()
                        .copied(),
                )
                .collect::<BTreeSet<_>>();
            let mut readings = Vec::new();
            for unit in units {
                if let Some((rx, tx)) = self.counters.read(unit).await {
                    readings.push((unit.to_owned(), rx, tx));
                }
            }
            let net = (!readings.is_empty()).then(|| {
                self.rates
                    .entry(server_id)
                    .or_default()
                    .observe(Instant::now(), readings)
            });
            let uptime = u64::try_from(now_unix.saturating_sub(record.launched_at)).unwrap_or(0);
            out.push(build_metrics(
                server_id,
                usage,
                uptime,
                players(server_id),
                net,
            ));
        }
        self.rates.retain(|id, _| live.contains(id));
        out
    }
}

/// The session number of a connected state.
fn is_connected(state: &ConnState) -> bool {
    matches!(state, ConnState::Connected { .. })
}

/// Queue the metrics of every running server each `interval` while a session is up, until
/// `stop` is cancelled. Nothing is read or queued while the server is unreachable.
pub async fn run(
    outbox: OutboxWriter,
    state: StateStore,
    observed: Observed,
    counters: std::sync::Arc<dyn NetCounters>,
    mut connection: watch::Receiver<ConnState>,
    interval: Duration,
    stop: CancellationToken,
) {
    let mut sampler = ServerSampler::new(counters);
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = stop.cancelled() => return,
            _ = ticker.tick() => {}
        }
        if !is_connected(&connection.borrow_and_update()) {
            continue;
        }
        let records = match state.runtime.list().await {
            Ok(mut records) => match state.runtime.list_steps().await {
                Ok(steps) => {
                    records.extend(steps);
                    records
                }
                Err(error) => {
                    tracing::warn!(%error, "cannot list the launch steps for metrics");
                    records
                }
            },
            Err(error) => {
                tracing::warn!(%error, "cannot list the running servers for metrics");
                continue;
            }
        };
        let batch = sampler
            .sample(&records, unix_now(), |id| observed.players(id))
            .await;
        for metrics in batch {
            if let Err(error) = metrics.validate() {
                tracing::warn!(%error, "dropping invalid server metrics");
                continue;
            }
            if let Err(error) = outbox
                .push(
                    OutboxClass::Metric,
                    &Body::Event(Event::ServerMetrics(metrics)),
                )
                .await
            {
                tracing::warn!(%error, "cannot queue server metrics");
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::process::{Child, Command, Stdio};
    use std::sync::Arc;

    use super::*;

    const ROLE: &str = "GW_TREE_HELPER";

    fn entry(pid: u32, parent: Option<u32>, cpu: f32, memory: u64) -> ProcEntry {
        ProcEntry {
            pid,
            parent,
            cpu_percent: cpu,
            memory_bytes: memory,
        }
    }

    #[test]
    fn a_tree_with_two_children_and_a_grandchild_sums_every_member() {
        let entries = [
            entry(1, None, 0.0, 10),
            entry(10, Some(1), 5.0, 100),
            entry(11, Some(10), 2.5, 50),
            entry(12, Some(10), 1.5, 25),
            entry(13, Some(12), 1.0, 5),
            entry(20, Some(1), 90.0, 9_999),
        ];
        let usage = sum_tree(&entries, 10).unwrap();
        assert_eq!(usage.processes, 4);
        assert_eq!(usage.memory_bytes, 100 + 50 + 25 + 5);
        assert!((usage.cpu_percent - 10.0).abs() < f32::EPSILON);
        assert_eq!(sum_tree(&entries, 99), None);
    }

    #[test]
    fn launch_step_trees_add_to_the_primary_tree_and_count_each_process_once() {
        let entries = [
            entry(10, Some(1), 5.0, 100),
            entry(11, Some(10), 1.0, 10),
            entry(20, Some(1), 2.0, 200),
            entry(21, Some(20), 1.0, 20),
            entry(30, Some(1), 50.0, 9_999),
        ];
        let usage = sum_trees(&entries, 10, &[20, 99, 11]).unwrap();
        assert_eq!(usage.processes, 4);
        assert_eq!(usage.memory_bytes, 100 + 10 + 200 + 20);
        assert!((usage.cpu_percent - 9.0).abs() < f32::EPSILON);
        // Without its primary a server reports nothing, whatever its other steps use.
        assert_eq!(sum_trees(&entries, 99, &[20]), None);
    }

    #[test]
    fn a_parent_cycle_counts_each_process_once() {
        let entries = [entry(1, Some(2), 1.0, 1), entry(2, Some(1), 1.0, 1)];
        assert_eq!(sum_tree(&entries, 1).unwrap().processes, 2);
    }

    #[test]
    fn unit_ip_counters_are_parsed_or_refused() {
        assert_eq!(
            parse_ip_counters("IPIngressBytes=1200\nIPEgressBytes=34\n"),
            Some((1200, 34))
        );
        assert_eq!(
            parse_ip_counters("IPIngressBytes=[not set]\nIPEgressBytes=[not set]\n"),
            None
        );
        assert_eq!(
            parse_ip_counters("IPIngressBytes=18446744073709551615\nIPEgressBytes=1\n"),
            None
        );
        assert_eq!(parse_ip_counters("IPIngressBytes=5\n"), None);
        assert_eq!(parse_ip_counters(""), None);
    }

    #[test]
    fn metrics_carry_players_and_network_only_when_known() {
        let id = Uuid::new_v4();
        let usage = TreeUsage {
            cpu_percent: 12.5,
            memory_bytes: 2048,
            processes: 3,
        };
        let known = build_metrics(id, usage, 60, Some((3, 16)), Some((100, 200)));
        assert_eq!((known.players, known.max_players), (Some(3), Some(16)));
        assert_eq!(
            (known.net_rx_bytes_per_sec, known.net_tx_bytes_per_sec),
            (Some(100), Some(200))
        );
        let bare = build_metrics(id, usage, 60, None, None);
        assert_eq!(bare.players, None);
        assert_eq!(bare.net_rx_bytes_per_sec, None);
        assert!(known.validate().is_ok());
    }

    #[test]
    fn root_pid_prefers_the_unit_main_process_and_ignores_zero() {
        let mut record = RuntimeRecord::new(
            Uuid::new_v4().to_string(),
            Uuid::new_v4().to_string(),
            crate::state::RuntimeKind::Systemd,
            0,
        );
        assert_eq!(root_pid(&record), None);
        record.shim_pid = Some(42);
        assert_eq!(root_pid(&record), Some(42));
        record.main_pid = Some(7);
        assert_eq!(root_pid(&record), Some(7));
        record.main_pid = Some(0);
        record.shim_pid = None;
        assert_eq!(root_pid(&record), None);
    }

    /// Re-runs this test binary as a process tree: the `parent` role starts two `sleeper`
    /// children and waits; a `sleeper` waits. Without a role this test does nothing.
    #[test]
    fn tree_helper() {
        let Ok(role) = std::env::var(ROLE) else {
            return;
        };
        let exe = std::env::current_exe().unwrap();
        let mut children = Vec::new();
        if role == "parent" {
            for _ in 0..2 {
                children.push(spawn_helper(&exe, "sleeper"));
            }
        }
        std::thread::sleep(Duration::from_secs(60));
        for mut child in children {
            let _ = child.kill();
        }
    }

    fn spawn_helper(exe: &std::path::Path, role: &str) -> Child {
        Command::new(exe)
            .args([
                "--exact",
                "metrics_server::tests::tree_helper",
                "--nocapture",
            ])
            .env(ROLE, role)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    fn kill_all(pids: &[u32]) {
        let mut system = System::new().unwrap();
        system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing(),
        );
        for pid in pids {
            if let Some(process) = system.process(Pid::from_u32(*pid)) {
                process.kill();
            }
        }
    }

    #[tokio::test]
    async fn a_real_process_tree_with_two_children_is_summed() {
        let exe = std::env::current_exe().unwrap();
        let mut parent = spawn_helper(&exe, "parent");
        let root = parent.id();
        let mut sampler = ServerSampler::new(Arc::new(NoNetCounters));
        let mut found = None;
        let mut descendants = vec![root];
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while tokio::time::Instant::now() < deadline {
            let entries = sampler.processes().await;
            if let Some(usage) = sum_tree(&entries, root)
                && usage.processes == 3
            {
                descendants.extend(
                    entries
                        .iter()
                        .filter(|e| e.parent == Some(root))
                        .map(|e| e.pid),
                );
                found = Some(usage);
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        kill_all(&descendants);
        let _ = parent.wait();
        let usage = found.expect("the parent and its two children are in the tree");
        assert!(usage.memory_bytes > 0);
    }

    #[tokio::test]
    async fn a_server_sample_sums_the_process_trees_of_every_launch_step() {
        let exe = std::env::current_exe().unwrap();
        let mut primary = spawn_helper(&exe, "sleeper");
        let mut helper = spawn_helper(&exe, "sleeper");
        let server = Uuid::new_v4();
        let record = |pid: u32, step: Option<&str>| {
            let mut record = RuntimeRecord::new(
                server.to_string(),
                Uuid::new_v4().to_string(),
                crate::state::RuntimeKind::Systemd,
                0,
            );
            record.main_pid = Some(i64::from(pid));
            record.step = step.map(|key| crate::state::StepRef {
                key: key.to_owned(),
                index: 1,
                channel_id: gw_protocol::launch::step_channel(server, key).to_string(),
            });
            record
        };
        let alone = [record(primary.id(), None)];
        let both = [record(primary.id(), None), record(helper.id(), Some("db"))];
        let steps_only = [record(helper.id(), Some("db"))];
        let mut sampler = ServerSampler::new(Arc::new(NoNetCounters));
        let mut seen = None;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while tokio::time::Instant::now() < deadline {
            let one = sampler.sample(&alone, 0, |_| None).await;
            let summed = sampler.sample(&both, 0, |_| None).await;
            let orphaned = sampler.sample(&steps_only, 0, |_| None).await;
            if let ([one], [summed]) = (one.as_slice(), summed.as_slice())
                && one.memory_bytes > 0
            {
                seen = Some((one.memory_bytes, summed.clone(), orphaned));
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let _ = primary.kill();
        let _ = helper.kill();
        let _ = primary.wait();
        let _ = helper.wait();
        let (one, summed, orphaned) = seen.expect("both helpers were sampled");
        assert_eq!(summed.server_id, server);
        assert!(
            summed.memory_bytes > one,
            "{} <= {one}",
            summed.memory_bytes
        );
        assert!(orphaned.is_empty(), "{orphaned:?}");
    }

    /// Counters that grow on every read and remember which units were asked.
    #[derive(Debug, Default)]
    struct GrowingCounters {
        asked: std::sync::Mutex<Vec<String>>,
    }

    impl NetCounters for GrowingCounters {
        fn read(&self, unit: &str) -> BoxFuture<'_, Option<(u64, u64)>> {
            let mut asked = self.asked.lock().unwrap();
            asked.push(unit.to_owned());
            let reads = asked.iter().filter(|u| *u == unit).count() as u64;
            Box::pin(std::future::ready(Some((reads * 1000, reads * 10))))
        }
    }

    #[tokio::test]
    async fn helper_step_units_add_their_network_rates_to_the_servers() {
        let exe = std::env::current_exe().unwrap();
        let mut primary = spawn_helper(&exe, "sleeper");
        let mut helper = spawn_helper(&exe, "sleeper");
        let server = Uuid::new_v4();
        let record = |pid: u32, unit: &str, step: Option<&str>| {
            let mut record = RuntimeRecord::new(
                server.to_string(),
                Uuid::new_v4().to_string(),
                crate::state::RuntimeKind::Systemd,
                0,
            );
            record.main_pid = Some(i64::from(pid));
            record.unit_name = Some(unit.to_owned());
            record.step = step.map(|key| crate::state::StepRef {
                key: key.to_owned(),
                index: 1,
                channel_id: gw_protocol::launch::step_channel(server, key).to_string(),
            });
            record
        };
        let records = [
            record(primary.id(), "gw-game@main.service", None),
            record(helper.id(), "gw-game@helper.service", Some("db")),
        ];
        let counters = Arc::new(GrowingCounters::default());
        let mut sampler = ServerSampler::new(counters.clone());
        let mut observed = None;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while tokio::time::Instant::now() < deadline {
            let rates = sampler.sample(&records, 0, |_| None).await;
            if let [metrics] = rates.as_slice()
                && metrics.net_rx_bytes_per_sec.is_some_and(|rate| rate > 0)
            {
                observed = Some(metrics.clone());
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let _ = primary.kill();
        let _ = helper.kill();
        let _ = primary.wait();
        let _ = helper.wait();
        assert!(observed.is_some(), "a rate was reported");
        let asked = counters.asked.lock().unwrap().clone();
        for unit in ["gw-game@main.service", "gw-game@helper.service"] {
            assert!(asked.iter().any(|u| u == unit), "{unit} was not read");
        }
    }

    #[test]
    fn only_game_units_reach_systemctl() {
        assert!(is_game_unit(
            "gw-game@0190a000-0000-7000-8000-000000000001.service"
        ));
        assert!(is_game_unit("gw-game@srv-1_db.service"));
        for bad in [
            "",
            "--user",
            "gw-game@.service",
            "gw-game@a b.service",
            "gw-game@a.service --now",
            "ssh.service",
            "gw-game@a/b.service",
        ] {
            assert!(!is_game_unit(bad), "{bad}");
        }
    }

    #[test]
    fn no_counters_means_the_network_is_unavailable() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        assert_eq!(rt.block_on(NoNetCounters.read("gw-game@a.service")), None);
    }
}
