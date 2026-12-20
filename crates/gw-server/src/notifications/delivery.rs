//! The worker that sends queued channel deliveries.
//!
//! A due delivery is claimed with a short lease, so two server processes never send the same
//! one. A failure that can pass (timeout, connection, 408/425/429/5xx) is retried up to
//! [`DeliveryOptions::max_attempts`] attempts in total with a doubling delay; a refusal that
//! retrying cannot change fails the delivery at once. Each channel is also limited to
//! [`DeliveryOptions::rate_limit`] sends per [`DeliveryOptions::rate_window`]; a delivery
//! over the limit waits without using up an attempt. The outcome of every attempt is kept on
//! the channel for administrators.

use std::sync::Arc;
use std::time::Duration;

use gw_common::net::NetClient;
use gw_db::Db;
use gw_db::repo::notification_channels::{DeliveryRow, SqlNotificationChannelRepo};
use time::OffsetDateTime;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::NotifyError;
use super::channels::{ChannelService, NotificationChannelKind};
use super::event::StoredEvent;
use super::webhook::{self, Message, SendError};
use crate::app::AppState;
use crate::auth::oidc::OidcState;
use crate::auth::{now, timestamp};
use crate::crypto::SecretStore;
use crate::email::limiter::RateWindow;
use crate::settings::Settings;

/// Pace and limits of the worker.
#[derive(Debug, Clone, Copy)]
pub struct DeliveryOptions {
    /// How often the queue is looked at.
    pub poll: Duration,
    /// Delay after the first failed attempt; each further failure doubles it.
    pub base_backoff: Duration,
    /// Attempts in total, the first included, before a delivery is marked failed.
    pub max_attempts: i64,
    /// How long a claimed delivery is held before another worker may take it.
    pub lease: Duration,
    /// Most deliveries handled per pass.
    pub batch: u32,
    /// Sends per channel within `rate_window`.
    pub rate_limit: usize,
    /// Window of `rate_limit`.
    pub rate_window: Duration,
}

impl Default for DeliveryOptions {
    fn default() -> Self {
        Self {
            poll: Duration::from_secs(5),
            base_backoff: Duration::from_secs(30),
            max_attempts: 4,
            lease: Duration::from_mins(2),
            batch: 20,
            rate_limit: 30,
            rate_window: Duration::from_mins(1),
        }
    }
}

/// What one pass over the queue did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProcessReport {
    /// Deliveries sent.
    pub sent: u32,
    /// Deliveries that failed and wait for another attempt.
    pub retried: u32,
    /// Deliveries given up on.
    pub failed: u32,
    /// Deliveries held back by a channel's rate limit.
    pub limited: u32,
}

fn after(at: OffsetDateTime, delay: Duration) -> String {
    let delay = time::Duration::try_from(delay).unwrap_or(time::Duration::MINUTE);
    timestamp(at.saturating_add(delay))
}

/// Sends the queued deliveries.
pub struct DeliveryService {
    repo: SqlNotificationChannelRepo,
    channels: ChannelService,
    oidc: Arc<OidcState>,
    settings: Option<Arc<Settings>>,
    public_url: Option<String>,
    limiter: RateWindow,
}

impl std::fmt::Debug for DeliveryService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeliveryService").finish_non_exhaustive()
    }
}

impl DeliveryService {
    /// The service over `db`, vetting destinations through `oidc`'s outbound client.
    pub fn new(
        db: Db,
        secrets: Arc<SecretStore>,
        oidc: Arc<OidcState>,
        settings: Option<Arc<Settings>>,
        public_url: Option<String>,
        options: &DeliveryOptions,
    ) -> Arc<Self> {
        Arc::new(Self {
            repo: SqlNotificationChannelRepo::new(db.clone()),
            channels: ChannelService::new(db, secrets, Arc::clone(&oidc), settings.clone()),
            oidc,
            settings,
            public_url,
            limiter: RateWindow::new(options.rate_limit, options.rate_window),
        })
    }

    fn client(&self) -> Result<NetClient, SendError> {
        self.oidc
            .client(self.settings.as_deref())
            .map_err(|_| SendError::Connect)
    }

    /// Send the deliveries due at `at`.
    pub async fn process_due(
        &self,
        at: OffsetDateTime,
        options: &DeliveryOptions,
        cancel: &CancellationToken,
    ) -> Result<ProcessReport, NotifyError> {
        let mut report = ProcessReport::default();
        let stamp = timestamp(at);
        for row in self.repo.list_due(&stamp, options.batch).await? {
            if cancel.is_cancelled() {
                break;
            }
            if !self
                .repo
                .claim(&row.id, &stamp, &after(at, options.lease))
                .await?
            {
                continue;
            }
            self.handle(&row, at, options, &mut report).await?;
        }
        Ok(report)
    }

    async fn handle(
        &self,
        row: &DeliveryRow,
        at: OffsetDateTime,
        options: &DeliveryOptions,
        report: &mut ProcessReport,
    ) -> Result<(), NotifyError> {
        let channel = match self.channels.row(&row.channel_id).await {
            Ok(channel) if channel.enabled => channel,
            // A channel that is gone or switched off since the event was queued gets nothing.
            _ => {
                self.repo
                    .mark_failed(&row.id, "the channel is unavailable")
                    .await?;
                report.failed += 1;
                return Ok(());
            }
        };
        if let Err(wait) = self.limiter.hit(&channel.id) {
            self.repo
                .defer(&row.id, &after(at, wait.max(Duration::from_secs(1))))
                .await?;
            report.limited += 1;
            return Ok(());
        }
        let outcome = self.send(row, &channel).await;
        let stamp = timestamp(at);
        match outcome {
            Ok(()) => {
                self.repo.mark_sent(&row.id, &stamp).await?;
                self.repo.record_attempt(&channel.id, None, &stamp).await?;
                report.sent += 1;
            }
            Err(error) => {
                let text = error.to_string();
                let attempts = row.attempts + 1;
                if error.retryable() && attempts < options.max_attempts {
                    let next = after(at, webhook::backoff(options.base_backoff, attempts));
                    self.repo.mark_retry(&row.id, &next, &text).await?;
                    report.retried += 1;
                } else {
                    self.repo.mark_failed(&row.id, &text).await?;
                    report.failed += 1;
                }
                self.repo
                    .record_attempt(&channel.id, Some(&text), &stamp)
                    .await?;
            }
        }
        Ok(())
    }

    async fn send(
        &self,
        row: &DeliveryRow,
        channel: &gw_db::repo::notification_channels::ChannelRow,
    ) -> Result<(), SendError> {
        let destination = self
            .channels
            .destination(channel)
            .await
            .map_err(|_| SendError::Connect)?;
        let event: StoredEvent =
            serde_json::from_str(&row.payload_json).map_err(|_| SendError::Blocked)?;
        let kind = NotificationChannelKind::parse(&channel.kind).ok_or(SendError::Blocked)?;
        webhook::send(
            &self.client()?,
            &destination,
            &Message {
                kind,
                delivery_id: &row.id,
                event: &event,
                created_at: &row.created_at,
                public_url: self.public_url.as_deref(),
                unix_seconds: now().unix_timestamp(),
            },
        )
        .await
    }

    /// Send a fixed test message to channel `id` at once and record the outcome.
    pub async fn send_test(&self, id: &str) -> Result<(), super::channels::ChannelError> {
        let channel = self.channels.row(id).await?;
        let kind = NotificationChannelKind::parse(&channel.kind)
            .ok_or_else(|| super::channels::ChannelError::Invalid("unknown channel kind".into()))?;
        let destination = self.channels.destination(&channel).await?;
        let event = StoredEvent {
            kind: "test".into(),
            level: "info".into(),
            title: "Test notification".into(),
            body: "This is a test message from Gameweaver.".into(),
            link: None,
        };
        let at = now();
        let result = match self.client() {
            Ok(client) => {
                webhook::send(
                    &client,
                    &destination,
                    &Message {
                        kind,
                        delivery_id: &gw_db::new_id(),
                        event: &event,
                        created_at: &timestamp(at),
                        public_url: self.public_url.as_deref(),
                        unix_seconds: at.unix_timestamp(),
                    },
                )
                .await
            }
            Err(error) => Err(error),
        };
        let text = result.as_ref().err().map(ToString::to_string);
        self.repo
            .record_attempt(&channel.id, text.as_deref(), &timestamp(at))
            .await?;
        result.map_err(|error| super::channels::ChannelError::Invalid(error.to_string()))
    }
}

/// Handle of the running worker.
#[derive(Debug)]
pub struct DeliveryWorker {
    handle: JoinHandle<()>,
}

impl DeliveryWorker {
    /// Run the worker until `cancel` fires.
    pub fn spawn(
        service: Arc<DeliveryService>,
        options: DeliveryOptions,
        cancel: CancellationToken,
    ) -> Self {
        let handle = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(options.poll.max(Duration::from_millis(10)));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    () = cancel.cancelled() => return,
                    _ = ticker.tick() => {}
                }
                let at = now();
                if let Err(error) = service.process_due(at, &options, &cancel).await {
                    tracing::warn!(%error, "cannot process the channel delivery queue");
                }
            }
        });
        Self { handle }
    }

    /// Wait for the worker to stop; it stops after the shutdown token fired.
    pub async fn join(self) {
        let _ = self.handle.await;
    }
}

/// Start the delivery worker of `state`. Needs the database and secret store; await
/// [`DeliveryWorker::join`] after the shutdown token fired and before closing the database.
pub fn start(state: &AppState) -> Result<DeliveryWorker, NotifyError> {
    let (Some(db), Some(secrets)) = (state.db.clone(), state.secrets.clone()) else {
        return Err(NotifyError::Invalid(
            "the database and secret store must be attached first".into(),
        ));
    };
    let options = DeliveryOptions::default();
    let service = DeliveryService::new(
        db,
        secrets,
        Arc::clone(&state.oidc),
        state.settings.clone(),
        state.config.http.public_url.clone(),
        &options,
    );
    Ok(DeliveryWorker::spawn(
        service,
        options,
        state.shutdown.clone(),
    ))
}

impl AppState {
    /// A delivery service over this state, for sending a test message.
    pub fn deliveries(&self) -> Result<Arc<DeliveryService>, crate::error::ApiError> {
        let internal =
            |what: &str| crate::error::ApiError::internal(anyhow::anyhow!("no {what} is attached"));
        Ok(DeliveryService::new(
            self.db()?.clone(),
            self.secrets
                .clone()
                .ok_or_else(|| internal("secret store"))?,
            Arc::clone(&self.oidc),
            self.settings.clone(),
            self.config.http.public_url.clone(),
            &DeliveryOptions::default(),
        ))
    }
}
