//! Announcing an event: an in-app notification for each recipient, an email for those who
//! subscribed, and a queued delivery for every enabled channel that wants the event type.

use std::sync::Arc;

use gw_db::repo::notification_channels::{DeliveryRow, QUEUED, SqlNotificationChannelRepo};
use gw_db::{Db, new_id};

use super::event::{NotifyEvent, StoredEvent};
use super::{NewNotification, Notifier, NotifyError, email_channel};
use crate::app::AppState;
use crate::auth::{now, timestamp};
use crate::email::EmailService;
use crate::error::ApiError;

/// Deliveries that may wait at once; further events are dropped (and logged) until the
/// worker catches up, so a dead destination cannot grow the queue without bound.
pub const MAX_QUEUED: u64 = 1000;

/// What [`Dispatcher::dispatch`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DispatchReport {
    /// In-app notifications stored.
    pub in_app: u32,
    /// Emails queued in the outbox.
    pub emails: u32,
    /// Deliveries queued for channels.
    pub channels: u32,
}

/// Fans an event out to every notification channel.
#[derive(Debug, Clone)]
pub struct Dispatcher {
    db: Db,
    notifier: Notifier,
    repo: SqlNotificationChannelRepo,
    email: Option<Arc<EmailService>>,
}

impl Dispatcher {
    /// The dispatcher over `db`; `email` is absent when the server runs without it.
    pub fn new(db: Db, notifier: Notifier, email: Option<Arc<EmailService>>) -> Self {
        Self {
            repo: SqlNotificationChannelRepo::new(db.clone()),
            db,
            notifier,
            email,
        }
    }

    /// Announce `event` to `recipients` (account ids) and to the instance-wide channels. Every
    /// part is best effort: a failure is logged and the other parts still run.
    pub async fn dispatch(&self, event: &NotifyEvent, recipients: &[String]) -> DispatchReport {
        self.dispatch_owned(event, recipients, &[]).await
    }

    /// Like [`dispatch`](Self::dispatch), and also to the personal channels of `owners`, the
    /// accounts that own the entity the event is about right now.
    pub async fn dispatch_owned(
        &self,
        event: &NotifyEvent,
        recipients: &[String],
        owners: &[String],
    ) -> DispatchReport {
        let mut report = DispatchReport::default();
        for user in recipients {
            let mut note = NewNotification::new(user.clone(), event.level, event.title.clone())
                .body(event.body.clone());
            if let Some(link) = &event.link {
                note = note.link(link.clone());
            }
            match self.notifier.notify(note).await {
                Ok(_) => report.in_app += 1,
                Err(error) => tracing::warn!(%error, "cannot store a notification"),
            }
        }
        if let Some(email) = &self.email {
            match email_channel::queue(&self.db, email, event, recipients).await {
                Ok(queued) => report.emails = queued,
                Err(error) => tracing::warn!(%error, "cannot queue notification emails"),
            }
        }
        match self.queue_channels(event, owners).await {
            Ok(queued) => report.channels = queued,
            Err(error) => tracing::warn!(%error, "cannot queue channel deliveries"),
        }
        report
    }

    async fn queue_channels(
        &self,
        event: &NotifyEvent,
        owners: &[String],
    ) -> Result<u32, NotifyError> {
        let channels = self.repo.list_enabled_channels().await?;
        let wanted: Vec<_> = channels
            .into_iter()
            .filter(|channel| {
                let reaches = match &channel.owner_id {
                    None => true,
                    Some(owner) => event.kind.has_entity_owner() && owners.contains(owner),
                };
                reaches
                    && serde_json::from_str::<Vec<String>>(&channel.events)
                        .is_ok_and(|events| events.iter().any(|e| e == event.kind.id()))
            })
            .collect();
        if wanted.is_empty() {
            return Ok(0);
        }
        let payload = serde_json::to_string(&StoredEvent::from(event))
            .map_err(|e| NotifyError::Invalid(e.to_string()))?;
        let mut queued = 0;
        for channel in wanted {
            if self.repo.count_queued().await? >= MAX_QUEUED {
                tracing::warn!("the channel delivery queue is full; dropping an event");
                break;
            }
            let at = timestamp(now());
            self.repo
                .insert_delivery(&DeliveryRow {
                    id: new_id(),
                    channel_id: channel.id,
                    event_type: event.kind.id().to_owned(),
                    payload_json: payload.clone(),
                    status: QUEUED.to_owned(),
                    attempts: 0,
                    next_attempt_at: at.clone(),
                    last_error: None,
                    created_at: at,
                    sent_at: None,
                })
                .await?;
            queued += 1;
        }
        Ok(queued)
    }
}

impl AppState {
    /// The dispatcher over this state's database, event bus and email service.
    pub fn dispatcher(&self) -> Result<Dispatcher, ApiError> {
        Ok(Dispatcher::new(
            self.db()?.clone(),
            self.notifier()?,
            self.email.clone(),
        ))
    }
}
