//! A user's email subscriptions. In-app delivery is always on and has no setting.

use gw_db::Db;
use gw_db::repo::notification_channels::SqlNotificationChannelRepo;

use super::NotifyError;
use super::event::EventKind;

/// The event types `user_id` also wants by email, in listing order.
pub async fn email_events(db: &Db, user_id: &str) -> Result<Vec<EventKind>, NotifyError> {
    let stored = SqlNotificationChannelRepo::new(db.clone())
        .subscriptions(user_id)
        .await?;
    Ok(EventKind::ALL
        .into_iter()
        .filter(|kind| stored.iter().any(|id| id == kind.id()))
        .collect())
}

/// Replace the email subscriptions of `user_id`; an unknown event type is refused.
pub async fn set_email_events(
    db: &Db,
    user_id: &str,
    ids: &[String],
) -> Result<Vec<EventKind>, NotifyError> {
    let mut kinds = Vec::new();
    for id in ids {
        let kind = EventKind::parse(id)
            .ok_or_else(|| NotifyError::Invalid(format!("unknown event type {id:?}")))?;
        if !kinds.contains(&kind) {
            kinds.push(kind);
        }
    }
    let stored: Vec<String> = kinds.iter().map(|kind| kind.id().to_owned()).collect();
    SqlNotificationChannelRepo::new(db.clone())
        .replace_subscriptions(user_id, &stored)
        .await?;
    Ok(kinds)
}
