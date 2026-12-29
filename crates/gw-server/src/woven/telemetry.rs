//! What hosts report about themselves: inventory and live metrics.
//!
//! [`Telemetry`] listens for `inventory` and `host_metrics` frames on the hub and for hosts
//! coming online:
//!
//! - `hello` details (OS, architecture, Woven version, failed update versions) and the latest
//!   inventory are written to the host's row.
//! - The latest metrics sample is kept in memory only and published on `host:{id}`.
//! - Samples are averaged per host and minute and written once per minute to
//!   `host_metrics_1m`; [`HostMetricsRetention`] deletes rollups past
//!   `metrics.host_retention_days`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use gw_db::Db;
use gw_db::DbError;
use gw_db::repo::host_metrics::{HostMetricsRepo, HostMetricsRow, SqlHostMetricsRepo};
use gw_db::repo::hosts::{HostHello, HostInventory, HostTelemetryRepo, SqlHostRepo};
use gw_protocol::browser::EventPayload;
use gw_protocol::envelope::Body;
use gw_protocol::event::Event;
use gw_protocol::inventory::Inventory;
use gw_protocol::metrics::HostMetrics;
use serde_json::json;
use time::OffsetDateTime;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::hub::{Inbound, InboundKind, WovenHub};
use crate::auth::{now, timestamp};
use crate::events::{EventBus, Topic};
use crate::jobs::clock::stamp;
use crate::jobs::registry::JobDeps;
use crate::jobs::{Job, JobContext, JobFuture, JobReport, Schedule};
use crate::settings::{SettingDef, SettingKind, Settings, SettingsRegistry};

/// Setting: days host metric rollups are kept.
pub const RETENTION_SETTING: &str = "metrics.host_retention_days";
/// Days rollups are kept unless the setting says otherwise.
pub const DEFAULT_RETENTION_DAYS: i64 = 14;
/// How often finished minutes of quiet hosts are written.
const FLUSH_INTERVAL: Duration = Duration::from_secs(15);
/// A live sample older than this is dropped from memory.
const LIVE_TTL: Duration = Duration::from_hours(1);
/// Longest stored values, matching the `hosts` column checks.
const MAX_OS: usize = 32;
const MAX_VERSION: usize = 64;
const MAX_TARGET: usize = 128;

/// Register the telemetry settings.
pub fn register_settings(registry: &mut SettingsRegistry) {
    registry.add(SettingDef::new(
        RETENTION_SETTING,
        SettingKind::Int { min: 1, max: 365 },
        json!(DEFAULT_RETENTION_DAYS),
        "Days to keep one-minute host metric history",
    ));
}

/// The latest sample of a host.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveSample {
    /// When the server received it, RFC 3339 UTC.
    pub at: String,
    /// What the host reported.
    pub metrics: HostMetrics,
}

#[derive(Debug)]
struct Minute {
    start: String,
    count: u64,
    cpu: f64,
    ram: u128,
    rx: u128,
    tx: u128,
}

impl Minute {
    fn new(start: String) -> Self {
        Self {
            start,
            count: 0,
            cpu: 0.0,
            ram: 0,
            rx: 0,
            tx: 0,
        }
    }

    fn add(&mut self, metrics: &HostMetrics) {
        self.count += 1;
        self.cpu += f64::from(metrics.cpu_percent);
        self.ram += u128::from(metrics.memory_used_bytes);
        self.rx += u128::from(metrics.net_rx_bytes_per_sec);
        self.tx += u128::from(metrics.net_tx_bytes_per_sec);
    }

    #[allow(clippy::cast_precision_loss)]
    fn row(&self, host_id: &str) -> HostMetricsRow {
        let count = u128::from(self.count.max(1));
        let mean = |total: u128| i64::try_from(total / count).unwrap_or(i64::MAX);
        HostMetricsRow {
            host_id: host_id.to_owned(),
            minute: self.start.clone(),
            cpu_avg: self.cpu / count as f64,
            ram_avg: mean(self.ram),
            rx_avg: mean(self.rx),
            tx_avg: mean(self.tx),
        }
    }
}

/// Averages samples per host and minute in memory; a rollup row is produced once its minute
/// is over.
#[derive(Debug, Default)]
pub struct Rollups {
    open: HashMap<String, Minute>,
}

/// The start of the minute `at` falls in, as stored in `host_metrics_1m.minute`.
pub fn minute_of(at: OffsetDateTime) -> String {
    let start = at
        .replace_second(0)
        .and_then(|t| t.replace_nanosecond(0))
        .unwrap_or(at);
    timestamp(start)
}

impl Rollups {
    /// Add a sample received in `minute`; returns the row of the host's previous minute when
    /// this sample starts a later one.
    pub fn add(
        &mut self,
        host_id: &str,
        minute: &str,
        metrics: &HostMetrics,
    ) -> Option<HostMetricsRow> {
        let finished = match self.open.get(host_id) {
            Some(open) if open.start.as_str() < minute => {
                let row = open.row(host_id);
                self.open.remove(host_id);
                Some(row)
            }
            _ => None,
        };
        self.open
            .entry(host_id.to_owned())
            .or_insert_with(|| Minute::new(minute.to_owned()))
            .add(metrics);
        finished
    }

    /// Rows of every minute that ended before `minute`; those hosts have no open minute
    /// afterward.
    pub fn drain_before(&mut self, minute: &str) -> Vec<HostMetricsRow> {
        let ended: Vec<String> = self
            .open
            .iter()
            .filter(|(_, open)| open.start.as_str() < minute)
            .map(|(host, _)| host.clone())
            .collect();
        ended
            .into_iter()
            .filter_map(|host| self.open.remove(&host).map(|open| open.row(&host)))
            .collect()
    }

    /// Rows of every open minute, ended or not.
    pub fn drain_all(&mut self) -> Vec<HostMetricsRow> {
        self.open
            .drain()
            .map(|(host, open)| open.row(&host))
            .collect()
    }

    /// The row of the host's minute that is still open.
    pub fn pending(&self, host_id: &str) -> Option<HostMetricsRow> {
        self.open.get(host_id).map(|open| open.row(host_id))
    }
}

/// Ingests inventory and metrics frames and answers questions about them.
#[derive(Debug)]
pub struct Telemetry {
    db: Db,
    hub: Arc<WovenHub>,
    events: Arc<EventBus>,
    live: Mutex<HashMap<String, (OffsetDateTime, LiveSample)>>,
    rollups: Mutex<Rollups>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn clip(text: &str, max: usize) -> &str {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

impl Telemetry {
    /// Telemetry over `db`, listening to `hub` and publishing on `events`.
    pub fn new(db: Db, hub: Arc<WovenHub>, events: Arc<EventBus>) -> Self {
        Self {
            db,
            hub,
            events,
            live: Mutex::default(),
            rollups: Mutex::default(),
        }
    }

    /// The latest sample of `host_id`, if it reported one recently.
    pub fn live(&self, host_id: &str) -> Option<LiveSample> {
        lock(&self.live).get(host_id).map(|(_, s)| s.clone())
    }

    /// The host's rollup row for the minute that is still open.
    pub fn pending(&self, host_id: &str) -> Option<HostMetricsRow> {
        lock(&self.rollups).pending(host_id)
    }

    /// Take a metrics sample received at `at`: keep it as the live sample, publish it and
    /// fold it into its minute. Returns how many finished minutes were written.
    pub async fn record_metrics(
        &self,
        host_id: &str,
        metrics: &HostMetrics,
        at: OffsetDateTime,
    ) -> Result<usize, DbError> {
        let sample = LiveSample {
            at: timestamp(at),
            metrics: metrics.clone(),
        };
        self.publish(host_id, &sample);
        lock(&self.live).insert(host_id.to_owned(), (at, sample));
        let finished = lock(&self.rollups).add(host_id, &minute_of(at), metrics);
        self.write(finished.into_iter().collect()).await
    }

    /// Write every minute that ended before `at`, and forget stale live samples.
    pub async fn flush(&self, at: OffsetDateTime) -> Result<usize, DbError> {
        let rows = lock(&self.rollups).drain_before(&minute_of(at));
        lock(&self.live).retain(|_, (seen, _)| at - *seen < LIVE_TTL);
        self.write(rows).await
    }

    /// Write every open minute, for shutdown.
    pub async fn flush_all(&self) -> Result<usize, DbError> {
        let rows = lock(&self.rollups).drain_all();
        self.write(rows).await
    }

    async fn write(&self, rows: Vec<HostMetricsRow>) -> Result<usize, DbError> {
        let repo = SqlHostMetricsRepo::new(self.db.clone());
        let mut written = 0;
        for row in rows {
            match repo.upsert(std::slice::from_ref(&row)).await {
                Ok(()) => written += 1,
                // The host was removed while its minute was open.
                Err(DbError::Conflict | DbError::NotFound) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(written)
    }

    fn publish(&self, host_id: &str, sample: &LiveSample) {
        let m = &sample.metrics;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let cpu_tenths = (m.cpu_percent * 10.0).round().clamp(0.0, 1000.0) as u16;
        let payload = EventPayload::HostMetrics {
            at: sample.at.clone(),
            cpu_tenths,
            memory_used_bytes: m.memory_used_bytes,
            memory_total_bytes: m.memory_total_bytes,
            net_rx_bytes_per_sec: m.net_rx_bytes_per_sec,
            net_tx_bytes_per_sec: m.net_tx_bytes_per_sec,
        };
        if let Err(error) = self.events.publish(&Topic::host(host_id), payload) {
            tracing::debug!(%error, host = %host_id, "cannot publish host metrics");
        }
    }

    /// Store the latest inventory of `host_id`.
    pub async fn record_inventory(
        &self,
        host_id: &str,
        inventory: &Inventory,
        at: OffsetDateTime,
    ) -> Result<(), DbError> {
        // The launch value hashes are derived from passwords; they are compared on arrival and
        // never stored.
        let mut stored = inventory.clone();
        for server in &mut stored.servers {
            server.launch_values_hash = None;
        }
        let Ok(json) = serde_json::to_string(&stored) else {
            return Ok(());
        };
        let (kind, target) = inventory.woven_build.as_ref().map_or(("", ""), |build| {
            (build.install_kind.as_str(), clip(&build.target, MAX_TARGET))
        });
        let stamp = timestamp(at);
        SqlHostRepo::new(self.db.clone())
            .set_inventory(
                host_id,
                &HostInventory {
                    json: &json,
                    at: &stamp,
                    install_kind: kind,
                    target,
                },
            )
            .await
    }

    /// Store what the live session's `hello` reported.
    pub async fn record_hello(&self, host_id: &str) -> Result<(), DbError> {
        let Some(presence) = self.hub.presence(host_id) else {
            return Ok(());
        };
        let hello = &presence.hello;
        let failed =
            serde_json::to_string(&hello.failed_versions).unwrap_or_else(|_| "[]".to_owned());
        let capabilities =
            serde_json::to_string(&hello.capabilities).unwrap_or_else(|_| "[]".to_owned());
        SqlHostRepo::new(self.db.clone())
            .set_hello(
                host_id,
                &HostHello {
                    os: clip(&hello.os, MAX_OS),
                    arch: clip(&hello.arch, MAX_OS),
                    woven_version: clip(&hello.woven_version, MAX_VERSION),
                    failed_versions: &failed,
                    capabilities: &capabilities,
                },
            )
            .await
    }

    async fn on_frame(&self, frame: &Inbound) {
        let Body::Event(event) = &frame.envelope.body else {
            return;
        };
        let result = match event {
            Event::HostMetrics(metrics) => self
                .record_metrics(&frame.host_id, metrics, now())
                .await
                .map(|_| ()),
            Event::Inventory(inventory) => {
                self.record_inventory(&frame.host_id, inventory, now())
                    .await
            }
            _ => Ok(()),
        };
        match result {
            Ok(()) | Err(DbError::NotFound) => {}
            Err(error) => {
                tracing::warn!(%error, host = %frame.host_id, "cannot store host telemetry");
            }
        }
    }

    async fn on_online(&self, host_id: &str) {
        match self.record_hello(host_id).await {
            Ok(()) | Err(DbError::NotFound) => {}
            Err(error) => {
                tracing::warn!(%error, host = %host_id, "cannot store what a host reported");
            }
        }
    }

    /// Handle telemetry frames and presence until `shutdown` fires, then write the open
    /// minutes.
    pub fn start(self: Arc<Self>, shutdown: CancellationToken) -> JoinHandle<()> {
        let mut metrics = self.hub.subscribe_inbound(InboundKind::HostMetrics);
        let mut inventories = self.hub.subscribe_inbound(InboundKind::Inventory);
        let mut presence = self.hub.subscribe_presence();
        tokio::spawn(async move {
            let mut flush = tokio::time::interval(FLUSH_INTERVAL);
            flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            for host in self.hub.online_hosts() {
                self.on_online(&host).await;
            }
            loop {
                tokio::select! {
                    biased;
                    () = shutdown.cancelled() => break,
                    Some(frame) = metrics.recv() => self.on_frame(&frame).await,
                    Some(frame) = inventories.recv() => self.on_frame(&frame).await,
                    change = presence.recv() => match change {
                        Ok(change) if change.online => self.on_online(&change.host_id).await,
                        Ok(_) => {}
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            for host in self.hub.online_hosts() {
                                self.on_online(&host).await;
                            }
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    },
                    _ = flush.tick() => {
                        if let Err(error) = self.flush(now()).await {
                            tracing::warn!(%error, "cannot write host metric rollups");
                        }
                    }
                }
            }
            if let Err(error) = self.flush_all().await {
                tracing::debug!(%error, "cannot write the last host metric rollups");
            }
        })
    }
}

/// Deletes host metric rollups older than `metrics.host_retention_days`.
pub struct HostMetricsRetention {
    db: Db,
    settings: Option<Arc<Settings>>,
    schedule: Schedule,
}

impl HostMetricsRetention {
    /// The job, running at the configured daily time.
    pub fn new(deps: &JobDeps) -> Self {
        Self {
            db: deps.db.clone(),
            settings: deps.settings.clone(),
            schedule: deps.daily.clone(),
        }
    }

    fn days(&self) -> i64 {
        self.settings
            .as_ref()
            .and_then(|s| s.get::<i64>(RETENTION_SETTING).ok())
            .unwrap_or(DEFAULT_RETENTION_DAYS)
    }
}

impl Job for HostMetricsRetention {
    fn name(&self) -> &'static str {
        "hosts.metrics_retention"
    }

    fn description(&self) -> &'static str {
        "Delete host metric history older than metrics.host_retention_days"
    }

    fn schedule(&self) -> Schedule {
        self.schedule.clone()
    }

    fn run<'a>(&'a self, ctx: &'a JobContext) -> JobFuture<'a> {
        Box::pin(async move {
            let keep = jiff::SignedDuration::from_hours(24 * self.days());
            let cutoff = ctx.clock.now().checked_sub(keep)?;
            let removed = SqlHostMetricsRepo::new(self.db.clone())
                .delete_before(&stamp(cutoff))
                .await?;
            Ok(JobReport::new(format!(
                "{removed} host metric rows removed"
            )))
        })
    }
}
