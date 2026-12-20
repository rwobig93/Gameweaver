//! Email as a notification channel: a message for each user who subscribed to the event and
//! has a verified address, queued in the shared email outbox.
//!
//! Only the address stored on the account is ever used, and the link in the message is built
//! from `http.public_url` by the template.

use gw_db::Db;
use gw_db::repo::notification_channels::SqlNotificationChannelRepo;

use super::NotifyError;
use super::event::NotifyEvent;
use crate::email::{EmailService, Outgoing, Template};

/// Queue `event` by email for every user in `recipients` who asked for it. Does nothing
/// until the SMTP settings are verified. Returns how many messages were queued; a failure
/// for one recipient is logged and does not stop the others.
pub async fn queue(
    db: &Db,
    email: &EmailService,
    event: &NotifyEvent,
    recipients: &[String],
) -> Result<u32, NotifyError> {
    if recipients.is_empty() || !email.is_ready().await {
        return Ok(0);
    }
    let subscribers = SqlNotificationChannelRepo::new(db.clone())
        .email_subscribers(event.kind.id(), recipients)
        .await?;
    let mut queued = 0;
    for subscriber in subscribers {
        let mut message = Outgoing::new(Template::Notification, subscriber.email)
            .var("title", event.title.clone())
            .var("body", event.body.clone());
        if let Some(link) = &event.link {
            message = message.var("path", link.clone());
        }
        match email.enqueue(message).await {
            Ok(_) => queued += 1,
            Err(error) => tracing::warn!(%error, "cannot queue a notification email"),
        }
    }
    Ok(queued)
}
