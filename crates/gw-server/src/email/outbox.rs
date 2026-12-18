//! The worker that sends queued messages, and the job that prunes old queue entries.
//!
//! A due message is claimed with a short lease before it is sent, so two server processes
//! never send the same message, and a process that dies mid-send leaves it to be retried once
//! the lease ends. A failed attempt schedules the next with a delay that doubles; after the
//! last attempt, or on a refusal by the server that retrying cannot change, the message is
//! marked failed and stays visible to administrators.

use std::sync::Arc;
use std::time::Duration;

use gw_db::Db;
use gw_db::repo::email_outbox::{EmailOutboxRepo, EmailOutboxRow, SqlEmailOutboxRepo};
use lettre::Address;
use secrecy::ExposeSecret;
use time::OffsetDateTime;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::templates::{self, Template};
use super::transport::{Mail, SendFailure, SmtpConfig, sanitize_line};
use super::{EmailError, EmailService};
use crate::auth::{now, timestamp};
use crate::crypto::SecretBinding;
use crate::jobs::registry::JobDeps;
use crate::jobs::{Job, JobContext, JobFuture, JobReport, Schedule};

/// Pace and limits of the worker.
#[derive(Debug, Clone, Copy)]
pub struct OutboxOptions {
    /// How often the queue is looked at when nothing wakes the worker.
    pub poll: Duration,
    /// Delay after the first failed attempt; each further failure doubles it.
    pub base_backoff: Duration,
    /// Attempts before a message is marked failed.
    pub max_attempts: i64,
    /// How long a claimed message is held before another worker may take it.
    pub lease: Duration,
    /// Most messages handled per pass.
    pub batch: u32,
}

impl Default for OutboxOptions {
    fn default() -> Self {
        Self {
            poll: Duration::from_secs(5),
            base_backoff: Duration::from_mins(1),
            max_attempts: 5,
            lease: Duration::from_mins(5),
            batch: 20,
        }
    }
}

impl OutboxOptions {
    /// The delay before the attempt that follows `attempts` failed ones.
    pub fn backoff(&self, attempts: i64) -> Duration {
        let doublings = u32::try_from(attempts.saturating_sub(1).clamp(0, 20)).unwrap_or(20);
        self.base_backoff.saturating_mul(1_u32 << doublings)
    }
}

/// What one pass over the queue did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProcessReport {
    /// Messages delivered.
    pub sent: u32,
    /// Messages that failed and wait for another attempt.
    pub retried: u32,
    /// Messages given up on.
    pub failed: u32,
}

/// Handle of the running worker.
#[derive(Debug)]
pub struct EmailWorker {
    handle: JoinHandle<()>,
}

impl EmailWorker {
    /// Run the worker until `cancel` fires.
    pub fn spawn(
        service: Arc<EmailService>,
        options: OutboxOptions,
        cancel: CancellationToken,
    ) -> Self {
        let handle = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(options.poll.max(Duration::from_millis(10)));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    () = cancel.cancelled() => return,
                    _ = ticker.tick() => {}
                    () = service.woken() => {}
                }
                if let Err(error) = service.process_due(now(), &options, &cancel).await {
                    tracing::warn!(%error, "cannot process the email queue");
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

fn payload_vars(
    row: &EmailOutboxRow,
) -> Result<std::collections::BTreeMap<String, String>, EmailError> {
    Ok(serde_json::from_str(&row.payload_json)?)
}

impl EmailService {
    /// Send the messages that are due at `at`, within the per-minute limit.
    ///
    /// Messages stay queued while the SMTP settings are incomplete. Stops early when
    /// `cancel` fires; a message cut short is retried after its lease.
    pub async fn process_due(
        &self,
        at: OffsetDateTime,
        options: &OutboxOptions,
        cancel: &CancellationToken,
    ) -> Result<ProcessReport, EmailError> {
        let mut report = ProcessReport::default();
        let Ok(config) = self.config() else {
            return Ok(report);
        };
        if config.check().is_err() {
            return Ok(report);
        }
        let per_minute = self
            .settings
            .get::<i64>(super::settings::MAX_PER_MINUTE)
            .unwrap_or(30)
            .max(1);
        let minute_ago = timestamp(at - time::Duration::minutes(1));
        let sent_recently = self.outbox.count_sent_since(&minute_ago).await?;
        let room = u64::try_from(per_minute)
            .unwrap_or(1)
            .saturating_sub(sent_recently);
        if room == 0 {
            return Ok(report);
        }
        let limit = u32::try_from(room).unwrap_or(u32::MAX).min(options.batch);
        let due = self.outbox.list_due(&timestamp(at), limit).await?;
        let lease_until = timestamp(
            at + time::Duration::try_from(options.lease).unwrap_or(time::Duration::minutes(5)),
        );
        for row in due {
            if cancel.is_cancelled() {
                break;
            }
            if !self
                .outbox
                .claim(&row.id, &timestamp(at), &lease_until)
                .await?
            {
                continue;
            }
            match self.deliver(&config, &row, at, options, cancel).await? {
                Some(Outcome::Sent) => report.sent += 1,
                Some(Outcome::Retry) => report.retried += 1,
                Some(Outcome::Failed) => report.failed += 1,
                None => break,
            }
        }
        Ok(report)
    }

    /// Render and send one claimed message; `None` when shutdown interrupted the send.
    async fn deliver(
        &self,
        config: &SmtpConfig,
        row: &EmailOutboxRow,
        at: OffsetDateTime,
        options: &OutboxOptions,
        cancel: &CancellationToken,
    ) -> Result<Option<Outcome>, EmailError> {
        let mail = match self.compose(row).await {
            Ok(mail) => mail,
            Err(reason) => {
                self.give_up(row, &reason).await?;
                return Ok(Some(Outcome::Failed));
            }
        };
        let sent = tokio::select! {
            () = cancel.cancelled() => return Ok(None),
            result = config.send(&mail) => result,
        };
        match sent {
            Ok(_) => {
                self.finish_sent(row, at).await?;
                Ok(Some(Outcome::Sent))
            }
            Err(SendFailure { permanent, message }) => {
                let attempts = row.attempts + 1;
                if permanent || attempts >= options.max_attempts {
                    self.give_up(row, &message).await?;
                    Ok(Some(Outcome::Failed))
                } else {
                    let next = at
                        + time::Duration::try_from(options.backoff(attempts))
                            .unwrap_or(time::Duration::hours(1));
                    self.outbox
                        .mark_retry(&row.id, &timestamp(next), &sanitize_line(&message))
                        .await?;
                    Ok(Some(Outcome::Retry))
                }
            }
        }
    }

    /// Build the message of `row`; the error is a short reason a retry cannot fix.
    async fn compose(&self, row: &EmailOutboxRow) -> Result<Mail, String> {
        let template = Template::parse(&row.template).ok_or("the template is unknown")?;
        let mut vars = payload_vars(row).map_err(|_| "the payload cannot be read")?;
        if let Some(secret_id) = &row.secret_id {
            let binding = SecretBinding::new("email_outbox", &row.id, "secret_id");
            let opened = self
                .secrets
                .open(secret_id, &binding)
                .await
                .map_err(|_| "the sealed values cannot be opened")?;
            let sealed: std::collections::BTreeMap<String, String> =
                serde_json::from_str(opened.expose_secret())
                    .map_err(|_| "the sealed values cannot be read")?;
            vars.extend(sealed);
        }
        let rendered = templates::render(template, self.public_url.as_deref(), &vars)
            .map_err(|error| error.to_string())?;
        let to: Address = row
            .to_address
            .parse()
            .map_err(|_| "the recipient address is invalid")?;
        Ok(Mail {
            to,
            subject: rendered.subject,
            text: rendered.text,
            html: rendered.html,
        })
    }

    async fn finish_sent(
        &self,
        row: &EmailOutboxRow,
        at: OffsetDateTime,
    ) -> Result<(), EmailError> {
        let (outbox, secrets, id, secret) = (
            self.outbox.clone(),
            Arc::clone(&self.secrets),
            row.id.clone(),
            row.secret_id.clone(),
        );
        let stamp = timestamp(at);
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    outbox.mark_sent_in(tx, &id, &stamp).await?;
                    if let Some(secret) = secret {
                        secrets.delete_in(tx, &secret).await?;
                    }
                    Ok(())
                })
            })
            .await?;
        Ok(())
    }

    async fn give_up(&self, row: &EmailOutboxRow, reason: &str) -> Result<(), EmailError> {
        let (outbox, secrets, id, secret) = (
            self.outbox.clone(),
            Arc::clone(&self.secrets),
            row.id.clone(),
            row.secret_id.clone(),
        );
        let reason = sanitize_line(reason);
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    outbox.mark_failed_in(tx, &id, &reason).await?;
                    if let Some(secret) = secret {
                        secrets.delete_in(tx, &secret).await?;
                    }
                    Ok(())
                })
            })
            .await?;
        Ok(())
    }
}

enum Outcome {
    Sent,
    Retry,
    Failed,
}

/// How long delivered messages are kept.
const SENT_RETENTION: time::Duration = time::Duration::days(14);
/// How long failed messages stay visible to administrators.
const FAILED_RETENTION: time::Duration = time::Duration::days(90);

/// Deletes delivered messages after two weeks and failed ones after 90 days.
pub struct EmailRetention {
    db: Db,
}

impl EmailRetention {
    /// The job over the database in `deps`.
    pub fn new(deps: &JobDeps) -> Self {
        Self {
            db: deps.db.clone(),
        }
    }
}

impl Job for EmailRetention {
    fn name(&self) -> &'static str {
        "email.retention"
    }

    fn description(&self) -> &'static str {
        "Delete delivered emails after 14 days and failed ones after 90 days"
    }

    fn schedule(&self) -> Schedule {
        Schedule::Interval(Duration::from_hours(6))
    }

    fn run<'a>(&'a self, _ctx: &'a JobContext) -> JobFuture<'a> {
        Box::pin(async move {
            let at = now();
            let removed = SqlEmailOutboxRepo::new(self.db.clone())
                .delete_finished_before(
                    &timestamp(at - SENT_RETENTION),
                    &timestamp(at - FAILED_RETENTION),
                )
                .await?;
            Ok(JobReport::new(format!("{removed} emails removed")))
        })
    }
}
