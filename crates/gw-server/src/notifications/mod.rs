//! In-app notifications: stored per recipient, pushed live to the recipient's open sockets
//! on the `notifications:{user}` topic, and purged after [`RETENTION_DAYS`].
//!
//! Features notify through [`Notifier`] (`state.notifier()`); only the recipient can list or
//! mark their notifications, through the REST API in [`crate::api::notifications`].

pub mod audience;
pub mod channels;
pub mod delivery;
pub mod dispatch;
pub mod email_channel;
pub mod event;
pub mod preferences;
pub mod retention;
pub mod templates;
pub mod webhook;

use std::sync::Arc;

use gw_db::repo::notifications::{NotificationRepo, NotificationRow, SqlNotificationRepo};
use gw_db::{Db, DbError, new_id};
use gw_protocol::browser::{EventPayload, NotificationLevel, NotificationList, NotificationView};

use crate::app::AppState;
use crate::auth::{now, timestamp};
use crate::error::ApiError;
use crate::events::{EventBus, Topic};

/// Notifications older than this are deleted.
pub const RETENTION_DAYS: u32 = 90;
/// Most notifications a page returns.
pub const MAX_PAGE: u32 = 200;
/// Notifications a page returns unless asked for fewer or more.
pub const DEFAULT_PAGE: u32 = 50;
const MAX_TITLE: usize = 200;
const MAX_BODY: usize = 2000;
const MAX_LINK: usize = 512;
const MAX_CURSOR: usize = 64;

/// Failure of a notification operation.
#[derive(Debug, thiserror::Error)]
pub enum NotifyError {
    /// The notification or query is invalid.
    #[error("{0}")]
    Invalid(String),
    /// The recipient does not exist.
    #[error("unknown recipient")]
    UnknownRecipient,
    /// The database failed.
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<NotifyError> for ApiError {
    fn from(error: NotifyError) -> Self {
        match error {
            NotifyError::Invalid(message) => Self::Validation(message),
            NotifyError::UnknownRecipient => Self::not_found("not found"),
            NotifyError::Db(error) => Self::internal(error),
        }
    }
}

/// A notification to create.
#[derive(Debug, Clone)]
pub struct NewNotification {
    /// The recipient's account id.
    pub user_id: String,
    /// Severity.
    pub level: NotificationLevel,
    /// One-line summary, at most 200 characters.
    pub title: String,
    /// Longer text, at most 2000 characters; may be empty.
    pub body: String,
    /// In-app path to open, such as `/servers/<id>`; must start with a single `/`.
    pub link: Option<String>,
}

impl NewNotification {
    /// A notification without body or link.
    pub fn new(
        user_id: impl Into<String>,
        level: NotificationLevel,
        title: impl Into<String>,
    ) -> Self {
        Self {
            user_id: user_id.into(),
            level,
            title: title.into(),
            body: String::new(),
            link: None,
        }
    }

    /// Set the body.
    #[must_use]
    pub fn body(mut self, body: impl Into<String>) -> Self {
        self.body = body.into();
        self
    }

    /// Set the link.
    #[must_use]
    pub fn link(mut self, link: impl Into<String>) -> Self {
        self.link = Some(link.into());
        self
    }

    fn validate(&self) -> Result<(), NotifyError> {
        let invalid = |message: &str| Err(NotifyError::Invalid(message.to_owned()));
        let title = self.title.trim();
        if title.is_empty() || self.title.chars().count() > MAX_TITLE {
            return invalid("the title must be 1 to 200 characters");
        }
        if self.title.chars().any(char::is_control) {
            return invalid("the title must not contain control characters");
        }
        if self.body.chars().count() > MAX_BODY {
            return invalid("the body must be at most 2000 characters");
        }
        if self
            .body
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        {
            return invalid("the body must not contain control characters");
        }
        if let Some(link) = &self.link
            && !valid_link(link)
        {
            return invalid("the link must be an in-app path starting with a single /");
        }
        Ok(())
    }
}

/// An in-app path: starts with one `/`, is short and has no scheme tricks, backslashes,
/// whitespace or control characters, so clicking it cannot leave the application.
fn valid_link(link: &str) -> bool {
    link.starts_with('/')
        && !link.starts_with("//")
        && link.chars().count() <= MAX_LINK
        && !link
            .chars()
            .any(|c| c == '\\' || c.is_control() || c.is_whitespace())
}

fn view(row: NotificationRow) -> NotificationView {
    NotificationView {
        id: row.id,
        level: NotificationLevel::parse(&row.level).unwrap_or(NotificationLevel::Info),
        title: row.title,
        body: row.body,
        link: row.link,
        created_at: row.created_at,
        read_at: row.read_at,
    }
}

/// Creates, lists and marks notifications, and publishes the changes to the recipient's
/// sockets.
#[derive(Debug, Clone)]
pub struct Notifier {
    repo: SqlNotificationRepo,
    events: Arc<EventBus>,
}

impl Notifier {
    /// A notifier over `db` publishing on `events`.
    pub fn new(db: Db, events: Arc<EventBus>) -> Self {
        Self {
            repo: SqlNotificationRepo::new(db),
            events,
        }
    }

    fn publish(&self, user_id: &str, payload: EventPayload) {
        if let Err(error) = self.events.publish(&Topic::notifications(user_id), payload) {
            tracing::warn!(%error, "cannot publish a notification event");
        }
    }

    /// Store `new` and push it to the recipient's open sockets.
    pub async fn notify(&self, new: NewNotification) -> Result<NotificationView, NotifyError> {
        new.validate()?;
        let row = NotificationRow {
            id: new_id(),
            user_id: new.user_id,
            level: new.level.as_str().to_owned(),
            title: new.title.trim().to_owned(),
            body: new.body,
            link: new.link,
            created_at: timestamp(now()),
            read_at: None,
        };
        match self.repo.insert(&row).await {
            Ok(()) => {}
            Err(DbError::Conflict) => return Err(NotifyError::UnknownRecipient),
            Err(error) => return Err(error.into()),
        }
        let user_id = row.user_id.clone();
        let created = view(row);
        self.publish(
            &user_id,
            EventPayload::Notification {
                notification: created.clone(),
            },
        );
        Ok(created)
    }

    /// A page of `user_id`'s notifications, newest first.
    ///
    /// `limit` defaults to [`DEFAULT_PAGE`] and is capped at [`MAX_PAGE`]; `before` is the
    /// `next_before` of the previous page.
    pub async fn list(
        &self,
        user_id: &str,
        unread_only: bool,
        before: Option<&str>,
        limit: Option<u32>,
    ) -> Result<NotificationList, NotifyError> {
        if before.is_some_and(|b| b.is_empty() || b.len() > MAX_CURSOR) {
            return Err(NotifyError::Invalid("invalid cursor".into()));
        }
        let limit = limit.unwrap_or(DEFAULT_PAGE).clamp(1, MAX_PAGE);
        let mut rows = self
            .repo
            .list_for_user(user_id, unread_only, before, limit + 1)
            .await?;
        let more = rows.len() > limit as usize;
        rows.truncate(limit as usize);
        let next_before = more.then(|| rows.last().map(|r| r.id.clone())).flatten();
        Ok(NotificationList {
            items: rows.into_iter().map(view).collect(),
            next_before,
            unread: self.repo.count_unread(user_id).await?,
        })
    }

    /// Mark one notification of `user_id` read; `false` when they have no such notification.
    pub async fn mark_read(&self, user_id: &str, id: &str) -> Result<bool, NotifyError> {
        let found = self.repo.mark_read(user_id, id, &timestamp(now())).await?;
        if found {
            self.publish(
                user_id,
                EventPayload::NotificationRead { id: id.to_owned() },
            );
        }
        Ok(found)
    }

    /// Mark every unread notification of `user_id` read; returns how many changed.
    pub async fn mark_all_read(&self, user_id: &str) -> Result<u64, NotifyError> {
        let at = timestamp(now());
        let changed = self.repo.mark_all_read(user_id, &at).await?;
        if changed > 0 {
            self.publish(user_id, EventPayload::NotificationsReadAll { read_at: at });
        }
        Ok(changed)
    }

    /// Delete notifications created before `cutoff`; returns how many.
    pub async fn purge_before(&self, cutoff: &str) -> Result<u64, NotifyError> {
        Ok(self.repo.delete_created_before(cutoff).await?)
    }
}

impl AppState {
    /// The notifier over this state's database and event bus.
    pub fn notifier(&self) -> Result<Notifier, ApiError> {
        Ok(Notifier::new(self.db()?.clone(), Arc::clone(&self.events)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new(title: &str) -> NewNotification {
        NewNotification::new("u", NotificationLevel::Info, title)
    }

    #[test]
    fn titles_and_bodies_are_validated() {
        assert!(new("ok").validate().is_ok());
        assert!(new("").validate().is_err());
        assert!(new("   ").validate().is_err());
        assert!(new(&"x".repeat(201)).validate().is_err());
        assert!(new("two\nlines").validate().is_err());
        assert!(new("ok").body("a\nb\tc").validate().is_ok());
        assert!(new("ok").body("bell\u{7}").validate().is_err());
        assert!(new("ok").body("x".repeat(2001)).validate().is_err());
    }

    #[test]
    fn links_stay_inside_the_application() {
        for good in ["/", "/servers/abc", "/servers/abc?tab=console#log"] {
            assert!(new("t").link(good).validate().is_ok(), "{good}");
        }
        for bad in [
            "https://example.com",
            "//example.com",
            "javascript:alert(1)",
            "servers/abc",
            "/a b",
            "/a\\b",
            "/a\nb",
            "",
        ] {
            assert!(new("t").link(bad).validate().is_err(), "{bad:?}");
        }
        assert!(
            new("t")
                .link(format!("/{}", "a".repeat(512)))
                .validate()
                .is_err()
        );
    }
}
