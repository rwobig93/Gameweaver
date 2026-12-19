//! What game servers report about their resource use: CPU, memory, players and, where the
//! host accounts it, network rates.
//!
//! [`ServerTelemetry`] takes `server_metrics` frames from the hub:
//!
//! - Only the host a server is assigned to may report for it; other frames are dropped.
//! - The latest sample is kept in memory only and published on `server:{id}`.
//! - Samples are averaged per server and minute and written once per minute to
//!   `server_metrics_1m`; [`ServerMetricsRetention`] deletes rollups past
//!   `metrics.server_retention_days`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use gw_db::repo::server_metrics::{ServerMetricsRepo, ServerMetricsRow, SqlServerMetricsRepo};
use gw_db::{Db, DbError};
use gw_protocol::browser::EventPayload;
use gw_protocol::envelope::Body;
use gw_protocol::event::Event;
use gw_protocol::metrics::ServerMetrics;
use serde_json::json;
use time::OffsetDateTime;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::service::ServerService;
use crate::auth::{now, timestamp};
use crate::events::{EventBus, Topic};
use crate::jobs::clock::stamp;
use crate::jobs::registry::JobDeps;
use crate::jobs::{Job, JobContext, JobFuture, JobReport, Schedule};
use crate::settings::{SettingDef, SettingKind, Settings, SettingsRegistry};
use crate::woven::hub::{Inbound, InboundKind};
use crate::woven::telemetry::minute_of;

/// Setting: days server metric rollups are kept.
pub const RETENTION_SETTING: &str = "metrics.server_retention_days";
/// Days rollups are kept unless the setting says otherwise.
pub const DEFAULT_RETENTION_DAYS: i64 = 14;
/// How often finished minutes of quiet servers are written.
const FLUSH_INTERVAL: Duration = Duration::from_secs(15);
/// A live sample older than this is dropped from memory.
const LIVE_TTL: Duration = Duration::from_hours(1);

/// Register the server telemetry settings.
pub fn register_settings(registry: &mut SettingsRegistry) {
    registry.add(SettingDef::new(
        RETENTION_SETTING,
        SettingKind::Int { min: 1, max: 365 },
        json!(DEFAULT_RETENTION_DAYS),
        "Days to keep one-minute game server metric history",
    ));
}

/// The latest sample of a server.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveSample {
    /// When the server received it, RFC 3339 UTC.
    pub at: String,
    /// What the host reported.
    pub metrics: ServerMetrics,
}

#[derive(Debug)]
struct Minute {
    start: String,
    count: u64,
    cpu: f64,
    ram: u128,
    players: f64,
    players_count: u64,
    rx: u128,
    tx: u128,
    net_count: u64,
}

impl Minute {
    fn new(start: String) -> Self {
        Self {
            start,
            count: 0,
            cpu: 0.0,
            ram: 0,
            players: 0.0,
            players_count: 0,
            rx: 0,
            tx: 0,
            net_count: 0,
        }
    }

    fn add(&mut self, metrics: &ServerMetrics) {
        self.count += 1;
        self.cpu += f64::from(metrics.cpu_percent);
        self.ram += u128::from(metrics.memory_bytes);
        if let Some(players) = metrics.players {
            self.players += f64::from(players);
            self.players_count += 1;
        }
        if let (Some(rx), Some(tx)) = (metrics.net_rx_bytes_per_sec, metrics.net_tx_bytes_per_sec) {
            self.rx += u128::from(rx);
            self.tx += u128::from(tx);
            self.net_count += 1;
        }
    }

    #[allow(clippy::cast_precision_loss)]
    fn row(&self, server_id: &str) -> ServerMetricsRow {
        let count = u128::from(self.count.max(1));
        let mean = |total: u128, n: u128| i64::try_from(total / n.max(1)).unwrap_or(i64::MAX);
        let net = u128::from(self.net_count);
        ServerMetricsRow {
            server_id: server_id.to_owned(),
            minute: self.start.clone(),
            cpu_avg: self.cpu / count as f64,
            ram_avg: mean(self.ram, count),
            players_avg: (self.players_count > 0).then(|| self.players / self.players_count as f64),
            rx_avg: (self.net_count > 0).then(|| mean(self.rx, net)),
            tx_avg: (self.net_count > 0).then(|| mean(self.tx, net)),
        }
    }
}

/// Averages samples per server and minute in memory; a rollup row is produced once its
/// minute is over.
#[derive(Debug, Default)]
pub struct Rollups {
    open: HashMap<String, Minute>,
}

impl Rollups {
    /// Add a sample received in `minute`; returns the row of the server's previous minute
    /// when this sample starts a later one.
    pub fn add(
        &mut self,
        server_id: &str,
        minute: &str,
        metrics: &ServerMetrics,
    ) -> Option<ServerMetricsRow> {
        let finished = match self.open.get(server_id) {
            Some(open) if open.start.as_str() < minute => {
                let row = open.row(server_id);
                self.open.remove(server_id);
                Some(row)
            }
            _ => None,
        };
        self.open
            .entry(server_id.to_owned())
            .or_insert_with(|| Minute::new(minute.to_owned()))
            .add(metrics);
        finished
    }

    /// Rows of every minute that ended before `minute`; those servers have no open minute
    /// afterwards.
    pub fn drain_before(&mut self, minute: &str) -> Vec<ServerMetricsRow> {
        let ended: Vec<String> = self
            .open
            .iter()
            .filter(|(_, open)| open.start.as_str() < minute)
            .map(|(server, _)| server.clone())
            .collect();
        ended
            .into_iter()
            .filter_map(|server| self.open.remove(&server).map(|open| open.row(&server)))
            .collect()
    }

    /// Rows of every open minute, ended or not.
    pub fn drain_all(&mut self) -> Vec<ServerMetricsRow> {
        self.open
            .drain()
            .map(|(server, open)| open.row(&server))
            .collect()
    }

    /// The row of the server's minute that is still open.
    pub fn pending(&self, server_id: &str) -> Option<ServerMetricsRow> {
        self.open.get(server_id).map(|open| open.row(server_id))
    }
}

/// Ingests `server_metrics` frames and answers questions about them.
#[derive(Debug)]
pub struct ServerTelemetry {
    db: Db,
    events: Arc<EventBus>,
    live: Mutex<HashMap<String, (OffsetDateTime, LiveSample)>>,
    rollups: Mutex<Rollups>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ServerTelemetry {
    /// Telemetry over `db`, publishing on `events`.
    pub fn new(db: Db, events: Arc<EventBus>) -> Self {
        Self {
            db,
            events,
            live: Mutex::default(),
            rollups: Mutex::default(),
        }
    }

    /// The latest sample of `server_id`, if its host reported one recently.
    pub fn live(&self, server_id: &str) -> Option<LiveSample> {
        lock(&self.live).get(server_id).map(|(_, s)| s.clone())
    }

    /// The server's rollup row for the minute that is still open.
    pub fn pending(&self, server_id: &str) -> Option<ServerMetricsRow> {
        lock(&self.rollups).pending(server_id)
    }

    /// Forget everything held in memory for a removed server.
    pub fn forget(&self, server_id: &str) {
        lock(&self.live).remove(server_id);
        lock(&self.rollups).open.remove(server_id);
    }

    /// Take a sample received at `at`: keep it as the live sample, publish it and fold it
    /// into its minute. Returns how many finished minutes were written.
    pub async fn record(
        &self,
        server_id: &str,
        metrics: &ServerMetrics,
        at: OffsetDateTime,
    ) -> Result<usize, DbError> {
        let sample = LiveSample {
            at: timestamp(at),
            metrics: metrics.clone(),
        };
        self.publish(server_id, &sample);
        lock(&self.live).insert(server_id.to_owned(), (at, sample));
        let finished = lock(&self.rollups).add(server_id, &minute_of(at), metrics);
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

    async fn write(&self, rows: Vec<ServerMetricsRow>) -> Result<usize, DbError> {
        let repo = SqlServerMetricsRepo::new(self.db.clone());
        let mut written = 0;
        for row in rows {
            match repo.upsert(std::slice::from_ref(&row)).await {
                Ok(()) => written += 1,
                // The server was removed while its minute was open.
                Err(DbError::Conflict | DbError::NotFound) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(written)
    }

    fn publish(&self, server_id: &str, sample: &LiveSample) {
        let m = &sample.metrics;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let cpu_tenths = (m.cpu_percent * 10.0).round().clamp(0.0, 100_000.0) as u32;
        let payload = EventPayload::ServerMetrics {
            at: sample.at.clone(),
            cpu_tenths,
            memory_bytes: m.memory_bytes,
            players: m.players,
            net_rx_bytes_per_sec: m.net_rx_bytes_per_sec,
            net_tx_bytes_per_sec: m.net_tx_bytes_per_sec,
        };
        if let Err(error) = self.events.publish(&Topic::server(server_id), payload) {
            tracing::debug!(%error, server = %server_id, "cannot publish server metrics");
        }
    }
}

/// Takes server metric frames from Woven until `shutdown`, then writes the open minutes.
pub fn start(service: Arc<ServerService>, shutdown: CancellationToken) -> JoinHandle<()> {
    let mut frames = service
        .woven
        .hub()
        .subscribe_inbound(InboundKind::ServerMetrics);
    tokio::spawn(async move {
        let mut flush = tokio::time::interval(FLUSH_INTERVAL);
        flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                frame = frames.recv() => {
                    let Some(frame) = frame else { break };
                    on_frame(&service, &frame).await;
                }
                _ = flush.tick() => {
                    if let Err(error) = service.metrics.flush(now()).await {
                        tracing::warn!(%error, "cannot write server metric rollups");
                    }
                }
            }
        }
        if let Err(error) = service.metrics.flush_all().await {
            tracing::debug!(%error, "cannot write the last server metric rollups");
        }
    })
}

async fn on_frame(service: &ServerService, inbound: &Inbound) {
    let Body::Event(Event::ServerMetrics(metrics)) = &inbound.envelope.body else {
        return;
    };
    let server_id = metrics.server_id.to_string();
    match service
        .woven
        .commands()
        .server_on_host(&server_id, &inbound.host_id)
        .await
    {
        Ok(true) => match service.metrics.record(&server_id, metrics, now()).await {
            Ok(_) | Err(DbError::NotFound) => {}
            Err(error) => {
                inbound.withhold();
                tracing::warn!(%error, host = %inbound.host_id, "cannot store server metrics");
            }
        },
        Ok(false) => {
            tracing::warn!(host = %inbound.host_id, "dropping metrics for a server not assigned to the host");
        }
        Err(error) => {
            inbound.withhold();
            tracing::warn!(%error, host = %inbound.host_id, "cannot check the host of server metrics");
        }
    }
}

/// Deletes server metric rollups older than `metrics.server_retention_days`.
pub struct ServerMetricsRetention {
    db: Db,
    settings: Option<Arc<Settings>>,
    schedule: Schedule,
}

impl ServerMetricsRetention {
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

impl Job for ServerMetricsRetention {
    fn name(&self) -> &'static str {
        "servers.metrics_retention"
    }

    fn description(&self) -> &'static str {
        "Delete game server metric history older than metrics.server_retention_days"
    }

    fn schedule(&self) -> Schedule {
        self.schedule.clone()
    }

    fn run<'a>(&'a self, ctx: &'a JobContext) -> JobFuture<'a> {
        Box::pin(async move {
            let keep = jiff::SignedDuration::from_hours(24 * self.days());
            let cutoff = ctx.clock.now().checked_sub(keep)?;
            let removed = SqlServerMetricsRepo::new(self.db.clone())
                .delete_before(&stamp(cutoff))
                .await?;
            Ok(JobReport::new(format!(
                "{removed} server metric rows removed"
            )))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(
        server: uuid::Uuid,
        cpu: f32,
        players: Option<u32>,
        net: Option<u64>,
    ) -> ServerMetrics {
        ServerMetrics {
            server_id: server,
            cpu_percent: cpu,
            memory_bytes: 1000,
            uptime_secs: 1,
            players,
            max_players: players.map(|_| 10),
            net_rx_bytes_per_sec: net,
            net_tx_bytes_per_sec: net.map(|n| n * 2),
        }
    }

    #[test]
    fn a_minute_is_averaged_and_written_once_the_next_one_starts() {
        let id = uuid::Uuid::new_v4();
        let key = id.to_string();
        let mut rollups = Rollups::default();
        let m0 = "2026-01-01T00:00:00.000Z";
        let m1 = "2026-01-01T00:01:00.000Z";
        assert!(
            rollups
                .add(&key, m0, &sample(id, 10.0, Some(2), Some(100)))
                .is_none()
        );
        assert!(
            rollups
                .add(&key, m0, &sample(id, 30.0, Some(4), Some(300)))
                .is_none()
        );
        let row = rollups
            .add(&key, m1, &sample(id, 1.0, None, None))
            .expect("finished minute");
        assert_eq!(row.minute, m0);
        assert!((row.cpu_avg - 20.0).abs() < 1e-9);
        assert_eq!(row.players_avg, Some(3.0));
        assert_eq!(row.rx_avg, Some(200));
        assert_eq!(row.tx_avg, Some(400));
        let open = rollups.pending(&key).expect("open minute");
        assert_eq!(open.minute, m1);
        assert_eq!(open.players_avg, None);
        assert_eq!(open.rx_avg, None);
        assert_eq!(rollups.drain_before(m1).len(), 0);
        assert_eq!(rollups.drain_before("2026-01-01T00:02:00.000Z").len(), 1);
        assert!(rollups.pending(&key).is_none());
    }
}
