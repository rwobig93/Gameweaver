//! Host resource metrics: CPU, memory, disk and network use of this host.
//!
//! [`HostSampler`] reads the host every [`SAMPLE_INTERVAL`]; [`Window`] averages three
//! samples into one [`HostMetrics`] message every 15 seconds, which [`run`] queues for the
//! server while a session is up. Network figures are rates in bytes per second over the
//! non-loopback interfaces, never cumulative counters.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use gw_protocol::envelope::Body;
use gw_protocol::event::Event;
use gw_protocol::limits::Validate;
use gw_protocol::metrics::HostMetrics;
use sysinfo::{CpuRefreshKind, Disks, MemoryRefreshKind, Networks, System};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::conn::client::ConnState;
use crate::exec::OutboxWriter;
use crate::inventory::{self, InventoryCollector, disk_usage};
use crate::state::{OutboxClass, StateStore};

/// Time between two reads of the host.
pub const SAMPLE_INTERVAL: Duration = Duration::from_secs(5);
/// Samples averaged into one message.
pub const SAMPLES_PER_REPORT: usize = 3;

/// How often the host is read and how many readings make one report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    /// Time between two reads of the host.
    pub sample_interval: Duration,
    /// Readings averaged into one message.
    pub samples_per_report: usize,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            sample_interval: SAMPLE_INTERVAL,
            samples_per_report: SAMPLES_PER_REPORT,
        }
    }
}

/// Turns cumulative interface counters into rates.
///
/// An interface seen for the first time contributes nothing (its counter holds everything
/// since boot). A counter that went down was reset by an interface restart, so the new value
/// counts as the bytes since the reset.
#[derive(Debug, Default)]
pub struct RateTracker {
    last: HashMap<String, (u64, u64)>,
    at: Option<Instant>,
}

impl RateTracker {
    /// A tracker that has seen nothing.
    pub fn new() -> Self {
        Self::default()
    }

    /// Forget the previous reading; the next one yields zero rates.
    pub fn reset(&mut self) {
        self.last.clear();
        self.at = None;
    }

    /// Record the counters `(name, received, transmitted)` read at `now` and return the
    /// receive and send rates in bytes per second since the previous reading.
    pub fn observe<I>(&mut self, now: Instant, counters: I) -> (u64, u64)
    where
        I: IntoIterator<Item = (String, u64, u64)>,
    {
        let elapsed = self
            .at
            .map_or(0.0, |at| now.saturating_duration_since(at).as_secs_f64());
        let mut next = HashMap::new();
        let (mut rx, mut tx) = (0u64, 0u64);
        for (name, received, transmitted) in counters {
            if let Some((prev_rx, prev_tx)) = self.last.get(&name) {
                rx = rx.saturating_add(delta(*prev_rx, received));
                tx = tx.saturating_add(delta(*prev_tx, transmitted));
            }
            next.insert(name, (received, transmitted));
        }
        self.last = next;
        self.at = Some(now);
        if elapsed <= 0.0 {
            return (0, 0);
        }
        (per_second(rx, elapsed), per_second(tx, elapsed))
    }
}

fn delta(previous: u64, current: u64) -> u64 {
    if current >= previous {
        current - previous
    } else {
        current
    }
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn per_second(bytes: u64, seconds: f64) -> u64 {
    (bytes as f64 / seconds).round().max(0.0) as u64
}

/// One reading of the host.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Sample {
    /// CPU use across all cores, 0 to 100.
    pub cpu_percent: f32,
    /// Memory in use, in bytes.
    pub memory_used_bytes: u64,
    /// Total memory, in bytes.
    pub memory_total_bytes: u64,
    /// Receive rate, in bytes per second.
    pub net_rx_bytes_per_sec: u64,
    /// Send rate, in bytes per second.
    pub net_tx_bytes_per_sec: u64,
}

/// Averages the samples of one reporting interval.
#[derive(Debug, Default)]
pub struct Window {
    samples: Vec<Sample>,
}

impl Window {
    /// An empty window.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a sample.
    pub fn push(&mut self, sample: Sample) {
        self.samples.push(sample);
    }

    /// Samples held.
    pub fn len(&self) -> usize {
        self.samples.len()
    }

    /// Whether the window holds no sample.
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// The average of the samples (memory is the latest reading) and an empty window; `None`
    /// when no sample was pushed. Disks, uptime and load are filled in by the caller.
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    pub fn finish(&mut self) -> Option<HostMetrics> {
        let latest = *self.samples.last()?;
        let count = self.samples.len() as f64;
        let cpu = self
            .samples
            .iter()
            .map(|s| f64::from(s.cpu_percent))
            .sum::<f64>()
            / count;
        let mean = |pick: fn(&Sample) -> u64| {
            let total: u128 = self.samples.iter().map(|s| u128::from(pick(s))).sum();
            u64::try_from(total / self.samples.len() as u128).unwrap_or(u64::MAX)
        };
        let metrics = HostMetrics {
            cpu_percent: (cpu as f32).clamp(0.0, 100.0),
            memory_used_bytes: latest.memory_used_bytes,
            memory_total_bytes: latest.memory_total_bytes,
            net_rx_bytes_per_sec: mean(|s| s.net_rx_bytes_per_sec),
            net_tx_bytes_per_sec: mean(|s| s.net_tx_bytes_per_sec),
            ..HostMetrics::default()
        };
        self.samples.clear();
        Some(metrics)
    }
}

/// Reads CPU, memory, network, disks, uptime and load from the operating system.
#[derive(Debug)]
pub struct HostSampler {
    system: Option<System>,
    networks: Option<Networks>,
    rates: RateTracker,
}

impl Default for HostSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl HostSampler {
    /// A sampler primed with a first reading, so the next [`HostSampler::sample`] has a
    /// previous one to compare with.
    pub fn new() -> Self {
        let mut sampler = Self {
            system: System::new().ok(),
            networks: Networks::new_with_refreshed_list().ok(),
            rates: RateTracker::new(),
        };
        sampler.prime();
        sampler
    }

    /// Take a reading whose result is discarded, restarting the rate and CPU baselines after
    /// a pause.
    pub fn prime(&mut self) {
        self.rates.reset();
        self.sample();
    }

    /// Read the host now. Blocking.
    pub fn sample(&mut self) -> Sample {
        let mut sample = Sample::default();
        if let Some(system) = self.system.as_mut() {
            system.refresh_cpu_specifics(CpuRefreshKind::nothing().with_usage());
            system.refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram());
            sample.cpu_percent = system.global_cpu_usage().clamp(0.0, 100.0);
            sample.memory_total_bytes = system.total_memory();
            sample.memory_used_bytes = system.used_memory();
        }
        if let Some(networks) = self.networks.as_mut() {
            networks.refresh(true);
            let counters = networks
                .iter()
                .filter(|(name, data)| {
                    let name = name.to_string_lossy();
                    let ips: Vec<_> = data.ip_networks().iter().map(|n| n.addr).collect();
                    !inventory::is_loopback(&name, &ips)
                })
                .map(|(name, data)| {
                    (
                        name.to_string_lossy().into_owned(),
                        data.total_received(),
                        data.total_transmitted(),
                    )
                })
                .collect::<Vec<_>>();
            let (rx, tx) = self.rates.observe(Instant::now(), counters);
            sample.net_rx_bytes_per_sec = rx;
            sample.net_tx_bytes_per_sec = tx;
        }
        sample
    }

    /// Fill the figures that are read once per report: disks, uptime and load average.
    pub fn complete(&self, mut metrics: HostMetrics) -> HostMetrics {
        metrics.disks =
            Disks::new_with_refreshed_list().map_or_else(|_| Vec::new(), |d| disk_usage(&d));
        metrics.uptime_secs = System::uptime().unwrap_or_default();
        if cfg!(unix)
            && let Ok(load) = System::load_average()
        {
            #[allow(clippy::cast_possible_truncation)]
            let narrow = |v: f64| v.max(0.0) as f32;
            metrics.load_average =
                Some([narrow(load.one), narrow(load.five), narrow(load.fifteen)]);
        }
        metrics
    }
}

/// The session number of a connected state.
fn connected_session(state: &ConnState) -> Option<u64> {
    match state {
        ConnState::Connected { session, .. } => Some(*session),
        _ => None,
    }
}

/// Report the inventory when a session starts, and the averaged host metrics every
/// 15 seconds while one is up, until `stop` is cancelled. Nothing is sampled or queued
/// while the server is unreachable, so the outbox never fills with stale readings.
pub async fn run(
    outbox: OutboxWriter,
    state: StateStore,
    collector: InventoryCollector,
    mut connection: watch::Receiver<ConnState>,
    timing: Timing,
    stop: CancellationToken,
) {
    let mut sampler = Some(HostSampler::new());
    let mut window = Window::new();
    let mut reported_session = None;
    let mut ticker = tokio::time::interval(timing.sample_interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = stop.cancelled() => return,
            changed = connection.changed() => {
                if changed.is_err() {
                    return;
                }
            }
            _ = ticker.tick() => {}
        }
        let session = connected_session(&connection.borrow_and_update());
        let Some(session) = session else {
            reported_session = None;
            window = Window::new();
            continue;
        };
        if reported_session != Some(session) {
            reported_session = Some(session);
            window = Window::new();
            if let Err(error) = inventory::report(&collector, &state, &outbox).await {
                tracing::warn!(%error, "cannot report the host inventory");
            }
            sampler = match sampler.take() {
                Some(s) => tokio::task::spawn_blocking(move || {
                    let mut s = s;
                    s.prime();
                    s
                })
                .await
                .ok(),
                None => None,
            };
            continue;
        }
        let Some(current) = sampler.take() else {
            return;
        };
        let (current, sample) = match tokio::task::spawn_blocking(move || {
            let mut current = current;
            let sample = current.sample();
            (current, sample)
        })
        .await
        {
            Ok(pair) => pair,
            Err(error) => {
                tracing::error!(%error, "host sampling failed");
                return;
            }
        };
        window.push(sample);
        if window.len() < timing.samples_per_report {
            sampler = Some(current);
            continue;
        }
        let Some(averaged) = window.finish() else {
            sampler = Some(current);
            continue;
        };
        let (current, metrics) = match tokio::task::spawn_blocking(move || {
            let metrics = current.complete(averaged);
            (current, metrics)
        })
        .await
        {
            Ok(pair) => pair,
            Err(error) => {
                tracing::error!(%error, "host sampling failed");
                return;
            }
        };
        sampler = Some(current);
        if let Err(error) = metrics.validate() {
            tracing::warn!(%error, "dropping invalid host metrics");
            continue;
        }
        if let Err(error) = outbox
            .push(
                OutboxClass::Metric,
                &Body::Event(Event::HostMetrics(metrics)),
            )
            .await
        {
            tracing::warn!(%error, "cannot queue host metrics");
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn counters(rx: u64, tx: u64) -> Vec<(String, u64, u64)> {
        vec![("eth0".to_owned(), rx, tx)]
    }

    #[test]
    fn rates_are_bytes_per_second_between_two_readings() {
        let mut tracker = RateTracker::new();
        let start = Instant::now();
        assert_eq!(tracker.observe(start, counters(1_000, 500)), (0, 0));
        let later = start + Duration::from_secs(5);
        assert_eq!(tracker.observe(later, counters(6_000, 1_500)), (1_000, 200));
    }

    #[test]
    fn a_counter_reset_counts_the_new_value_not_a_huge_wrap() {
        let mut tracker = RateTracker::new();
        let start = Instant::now();
        tracker.observe(start, counters(1_000_000, 1_000_000));
        let later = start + Duration::from_secs(5);
        assert_eq!(tracker.observe(later, counters(500, 0)), (100, 0));
    }

    #[test]
    fn a_new_interface_adds_nothing_until_it_is_seen_twice() {
        let mut tracker = RateTracker::new();
        let start = Instant::now();
        tracker.observe(start, counters(100, 100));
        let mut both = counters(200, 100);
        both.push(("eth1".into(), 9_000_000, 9_000_000));
        let later = start + Duration::from_secs(1);
        assert_eq!(tracker.observe(later, both), (100, 0));
    }

    #[test]
    fn a_repeated_instant_yields_zero_not_a_division_by_zero() {
        let mut tracker = RateTracker::new();
        let start = Instant::now();
        tracker.observe(start, counters(0, 0));
        assert_eq!(tracker.observe(start, counters(100, 100)), (0, 0));
    }

    #[test]
    fn samples_average_into_one_message_and_clear_the_window() {
        let mut window = Window::new();
        assert_eq!(window.finish(), None);
        for (cpu, rx) in [(10.0, 100), (20.0, 200), (30.0, 300)] {
            window.push(Sample {
                cpu_percent: cpu,
                memory_used_bytes: 7,
                memory_total_bytes: 16,
                net_rx_bytes_per_sec: rx,
                net_tx_bytes_per_sec: 0,
            });
        }
        let metrics = window.finish().unwrap();
        assert!((metrics.cpu_percent - 20.0).abs() < 0.01);
        assert_eq!(metrics.net_rx_bytes_per_sec, 200);
        assert_eq!(metrics.memory_total_bytes, 16);
        assert!(window.is_empty());
    }

    #[test]
    fn a_real_reading_is_sane() {
        let mut sampler = HostSampler::new();
        std::thread::sleep(Duration::from_millis(250));
        let sample = sampler.sample();
        assert!(sample.memory_total_bytes > 0);
        assert!(sample.memory_used_bytes <= sample.memory_total_bytes);
        assert!((0.0..=100.0).contains(&sample.cpu_percent));
        let metrics = sampler.complete(HostMetrics::default());
        metrics.validate().unwrap();
        assert!(metrics.uptime_secs > 0);
    }
}
