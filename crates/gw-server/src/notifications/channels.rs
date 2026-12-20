//! Administrator-defined outbound channels: generic webhooks and Discord webhooks.
//!
//! The destination URL and the webhook signing secret are sealed together in the secret
//! store; only the host name is kept readable. A URL is checked when it is saved against the
//! outbound policy (https only unless the host is on `net.allowed_private_hosts`, no
//! credentials, no private or reserved address) and again on every delivery, where host
//! names are vetted as they resolve.

use std::sync::Arc;

use gw_common::net::{HostAllowlist, Url, check_url};
use gw_db::repo::notification_channels::{ChannelRow, SqlNotificationChannelRepo};
use gw_db::{Db, DbError, new_id};
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::NotifyError;
use super::event::EventKind;
use super::webhook::Destination;
use crate::app::AppState;
use crate::auth::oidc::OidcState;
use crate::auth::{now, timestamp};
use crate::crypto::{SecretBinding, SecretStore, SecretStoreError};
use crate::error::ApiError;
use crate::settings::Settings;

/// Most instance-wide channels an installation keeps.
pub const MAX_CHANNELS: usize = 50;
/// Most channels one account owns.
pub const MAX_OWNER_CHANNELS: usize = 10;
const MAX_NAME: usize = 64;
const MAX_URL: usize = 2048;
const MIN_SECRET: usize = 16;
const MAX_SECRET: usize = 256;

/// The kind of destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NotificationChannelKind {
    /// A JSON POST signed with HMAC-SHA-256.
    Webhook,
    /// A Discord webhook.
    Discord,
}

impl NotificationChannelKind {
    /// The stored id.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Webhook => "webhook",
            Self::Discord => "discord",
        }
    }

    /// The kind stored as `id`.
    pub fn parse(id: &str) -> Option<Self> {
        match id {
            "webhook" => Some(Self::Webhook),
            "discord" => Some(Self::Discord),
            _ => None,
        }
    }
}

/// Failure of a channel operation.
#[derive(Debug, thiserror::Error)]
pub enum ChannelError {
    /// The input is invalid.
    #[error("{0}")]
    Invalid(String),
    /// No such channel.
    #[error("not found")]
    NotFound,
    /// Another channel has the name.
    #[error("a channel with this name exists")]
    NameTaken,
    /// The installation keeps [`MAX_CHANNELS`] channels already.
    #[error("at most {MAX_CHANNELS} channels are allowed")]
    TooMany,
    /// The owner keeps [`MAX_OWNER_CHANNELS`] channels already.
    #[error("at most {MAX_OWNER_CHANNELS} channels per account are allowed")]
    TooManyOwned,
    /// The account owns no server or host, so it has nothing to be notified about.
    #[error("you need to own a server or a host to add a channel")]
    NothingOwned,
    /// The change is not allowed for this channel.
    #[error("{0}")]
    Refused(String),
    /// The database failed.
    #[error(transparent)]
    Db(#[from] DbError),
    /// A secret could not be sealed or opened.
    #[error("the channel secret cannot be read or stored")]
    Secret(#[source] anyhow::Error),
    /// A stored destination is unreadable.
    #[error("the stored destination is unreadable")]
    Stored(#[from] serde_json::Error),
}

impl From<ChannelError> for ApiError {
    fn from(error: ChannelError) -> Self {
        match error {
            ChannelError::Invalid(message) => Self::Validation(message),
            ChannelError::NotFound => Self::not_found("not found"),
            ChannelError::NameTaken | ChannelError::TooMany | ChannelError::TooManyOwned => {
                Self::Conflict(error.to_string())
            }
            ChannelError::NothingOwned | ChannelError::Refused(_) => {
                Self::Forbidden(error.to_string())
            }
            other => Self::internal(other),
        }
    }
}

impl From<SecretStoreError> for ChannelError {
    fn from(error: SecretStoreError) -> Self {
        Self::Secret(error.into())
    }
}

impl From<NotifyError> for ChannelError {
    fn from(error: NotifyError) -> Self {
        match error {
            NotifyError::Db(error) => Self::Db(error),
            other => Self::Invalid(other.to_string()),
        }
    }
}

/// What a channel accepted when it is created.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewNotificationChannel {
    /// Webhook or Discord.
    pub kind: NotificationChannelKind,
    /// Unique name, 1 to 64 characters.
    pub name: String,
    /// The destination URL.
    pub url: String,
    /// Webhook only: the secret that signs each request, 16 to 256 characters.
    pub secret: Option<String>,
    /// Event type ids the channel receives.
    pub events: Vec<String>,
    /// Defaults to enabled.
    pub enabled: Option<bool>,
}

/// The fields of a channel to change; absent fields stay as they are.
#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NotificationChannelPatch {
    /// New name.
    pub name: Option<String>,
    /// New destination URL; the signing secret stays unless `secret` is sent too.
    pub url: Option<String>,
    /// New signing secret, webhooks only.
    pub secret: Option<String>,
    /// New event types.
    pub events: Option<Vec<String>>,
    /// Enable or disable.
    pub enabled: Option<bool>,
}

/// How deliveries to a channel are going.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct NotificationChannelStatus {
    /// `ok` or `failed` after the latest attempt; absent before the first.
    pub last_status: Option<String>,
    /// A short reason for the latest failure; never the URL.
    pub last_error: Option<String>,
    /// Time of the latest attempt.
    pub last_attempt_at: Option<String>,
    /// Time of the latest success.
    pub last_success_at: Option<String>,
    /// Deliveries waiting for an attempt or a retry.
    pub queued: u64,
    /// Deliveries given up on and still kept.
    pub failed: u64,
}

/// A channel as administrators see it; the URL and secret are never returned.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct NotificationChannelView {
    /// The channel id.
    pub id: String,
    /// Webhook or Discord.
    pub kind: NotificationChannelKind,
    /// Name.
    pub name: String,
    /// Host name of the destination.
    pub host: String,
    /// Event type ids the channel receives.
    pub events: Vec<String>,
    /// The account that owns the channel; absent for an instance-wide channel.
    pub owner_id: Option<String>,
    /// Whether the channel receives anything.
    pub enabled: bool,
    /// Creation time.
    pub created_at: String,
    /// Delivery status.
    pub status: NotificationChannelStatus,
}

fn view(
    row: ChannelRow,
    counts: gw_db::repo::notification_channels::DeliveryCounts,
) -> NotificationChannelView {
    NotificationChannelView {
        kind: NotificationChannelKind::parse(&row.kind).unwrap_or(NotificationChannelKind::Webhook),
        events: serde_json::from_str(&row.events).unwrap_or_default(),
        status: NotificationChannelStatus {
            last_status: row.last_status,
            last_error: row.last_error,
            last_attempt_at: row.last_attempt_at,
            last_success_at: row.last_success_at,
            queued: counts.queued,
            failed: counts.failed,
        },
        id: row.id,
        name: row.name,
        host: row.host,
        enabled: row.enabled,
        owner_id: row.owner_id,
        created_at: row.created_at,
    }
}

fn clean_name(name: &str) -> Result<String, ChannelError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME || name.chars().any(char::is_control) {
        return Err(ChannelError::Invalid(
            "the name must be 1 to 64 characters without control characters".into(),
        ));
    }
    Ok(name.to_owned())
}

fn clean_events(ids: &[String], owned: bool) -> Result<Vec<String>, ChannelError> {
    let mut events: Vec<String> = Vec::new();
    for id in ids {
        let kind = EventKind::parse(id)
            .ok_or_else(|| ChannelError::Invalid(format!("unknown event type {id:?}")))?;
        if owned && !kind.has_entity_owner() {
            return Err(ChannelError::Invalid(format!(
                "{} is not about a server or host, so a personal channel cannot receive it",
                kind.label()
            )));
        }
        if !events.iter().any(|e| e == kind.id()) {
            events.push(kind.id().to_owned());
        }
    }
    if events.is_empty() {
        return Err(ChannelError::Invalid(
            "choose at least one event type".into(),
        ));
    }
    Ok(events)
}

fn clean_secret(
    kind: NotificationChannelKind,
    secret: Option<&str>,
) -> Result<Option<String>, ChannelError> {
    match (kind, secret) {
        (NotificationChannelKind::Webhook, Some(secret)) => {
            let length = secret.chars().count();
            if !(MIN_SECRET..=MAX_SECRET).contains(&length) || secret.chars().any(char::is_control)
            {
                return Err(ChannelError::Invalid(format!(
                    "the secret must be {MIN_SECRET} to {MAX_SECRET} characters"
                )));
            }
            Ok(Some(secret.to_owned()))
        }
        (NotificationChannelKind::Webhook | NotificationChannelKind::Discord, None) => Ok(None),
        (NotificationChannelKind::Discord, Some(_)) => Err(ChannelError::Invalid(
            "a Discord channel takes no secret".into(),
        )),
    }
}

/// Check `url` for `kind` against `allow` and return the host to show.
pub fn check_destination(
    kind: NotificationChannelKind,
    url: &str,
    allow: &HostAllowlist,
) -> Result<String, ChannelError> {
    let invalid = |message: String| Err(ChannelError::Invalid(message));
    if url.chars().count() > MAX_URL || url.chars().any(char::is_control) {
        return invalid("the URL is too long or contains control characters".into());
    }
    let parsed =
        Url::parse(url.trim()).map_err(|_| ChannelError::Invalid("the URL is not valid".into()))?;
    check_url(&parsed, allow, None)
        .map_err(|blocked| ChannelError::Invalid(blocked.to_string()))?;
    let host = parsed.host_str().unwrap_or_default().to_owned();
    if kind == NotificationChannelKind::Discord {
        let known = matches!(
            host.as_str(),
            "discord.com" | "discordapp.com" | "canary.discord.com" | "ptb.discord.com"
        );
        let listed = allow.host_listed(&host);
        if !(known || listed) || !parsed.path().starts_with("/api/webhooks/") {
            return invalid(
                "a Discord URL looks like https://discord.com/api/webhooks/<id>/<token>".into(),
            );
        }
    }
    Ok(host)
}

/// Creates, changes, lists and deletes channels.
pub struct ChannelService {
    db: Db,
    repo: SqlNotificationChannelRepo,
    secrets: Arc<SecretStore>,
    oidc: Arc<OidcState>,
    settings: Option<Arc<Settings>>,
}

impl std::fmt::Debug for ChannelService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChannelService").finish_non_exhaustive()
    }
}

fn binding(id: &str) -> SecretBinding<'_> {
    SecretBinding::new("notification_channels", id, "secret_id")
}

impl ChannelService {
    /// The service over `db`; `oidc` supplies the outbound client and its allowlist.
    pub fn new(
        db: Db,
        secrets: Arc<SecretStore>,
        oidc: Arc<OidcState>,
        settings: Option<Arc<Settings>>,
    ) -> Self {
        Self {
            repo: SqlNotificationChannelRepo::new(db.clone()),
            db,
            secrets,
            oidc,
            settings,
        }
    }

    fn allowlist(&self) -> Result<Arc<HostAllowlist>, ChannelError> {
        self.oidc
            .client(self.settings.as_deref())
            .map_err(|e| ChannelError::Secret(anyhow::anyhow!("{e}")))?;
        Ok(self.oidc.allowlist())
    }

    /// Open the destination sealed for `row`.
    pub async fn destination(&self, row: &ChannelRow) -> Result<Destination, ChannelError> {
        let text = self.secrets.open(&row.secret_id, &binding(&row.id)).await?;
        Ok(serde_json::from_str(text.expose_secret())?)
    }

    /// Every channel with its delivery status.
    pub async fn list(&self) -> Result<Vec<NotificationChannelView>, ChannelError> {
        let counts = self.repo.delivery_counts().await?;
        Ok(self
            .repo
            .list_channels()
            .await?
            .into_iter()
            .map(|row| {
                let counts = counts.get(&row.id).copied().unwrap_or_default();
                view(row, counts)
            })
            .collect())
    }

    /// The channels owned by `owner` with their delivery status.
    pub async fn list_owned(
        &self,
        owner: &str,
    ) -> Result<Vec<NotificationChannelView>, ChannelError> {
        let counts = self.repo.delivery_counts().await?;
        Ok(self
            .repo
            .list_owned_channels(owner)
            .await?
            .into_iter()
            .map(|row| {
                let counts = counts.get(&row.id).copied().unwrap_or_default();
                view(row, counts)
            })
            .collect())
    }

    /// The row of channel `id` when `owner` owns it; any other channel is [`ChannelError::NotFound`]
    /// so another account's channels cannot be told apart from missing ones.
    pub async fn row_owned(&self, id: &str, owner: &str) -> Result<ChannelRow, ChannelError> {
        let row = self.row(id).await?;
        if row.owner_id.as_deref() == Some(owner) {
            Ok(row)
        } else {
            Err(ChannelError::NotFound)
        }
    }

    /// One channel's row.
    pub async fn row(&self, id: &str) -> Result<ChannelRow, ChannelError> {
        self.repo
            .get_channel(id)
            .await?
            .ok_or(ChannelError::NotFound)
    }

    /// The view of channel `id`.
    pub async fn get(&self, id: &str) -> Result<NotificationChannelView, ChannelError> {
        let row = self.row(id).await?;
        let counts = self
            .repo
            .delivery_counts()
            .await?
            .remove(&row.id)
            .unwrap_or_default();
        Ok(view(row, counts))
    }

    /// Create a channel; `owner` makes it a personal channel of that account.
    pub async fn create(
        &self,
        new: NewNotificationChannel,
        created_by: Option<&str>,
        owner: Option<&str>,
    ) -> Result<NotificationChannelView, ChannelError> {
        let name = clean_name(&new.name)?;
        let events = clean_events(&new.events, owner.is_some())?;
        let secret = clean_secret(new.kind, new.secret.as_deref())?;
        if new.kind == NotificationChannelKind::Webhook && secret.is_none() {
            return Err(ChannelError::Invalid("a webhook needs a secret".into()));
        }
        let url = new.url.trim().to_owned();
        let host = check_destination(new.kind, &url, self.allowlist()?.as_ref())?;
        if let Some(owner) = owner {
            if !self.repo.owns_entities(owner).await? {
                return Err(ChannelError::NothingOwned);
            }
            if self.repo.list_owned_channels(owner).await?.len() >= MAX_OWNER_CHANNELS {
                return Err(ChannelError::TooManyOwned);
            }
        } else {
            let kept = self.repo.count_unowned_channels().await?;
            if usize::try_from(kept).unwrap_or(usize::MAX) >= MAX_CHANNELS {
                return Err(ChannelError::TooMany);
            }
        }
        let id = new_id();
        let sealed = self
            .secrets
            .seal_row(
                &binding(&id),
                &serde_json::to_string(&Destination { url, secret })?,
            )
            .map_err(|e| ChannelError::Secret(e.into()))?;
        let at = timestamp(now());
        let row = ChannelRow {
            id,
            kind: new.kind.id().to_owned(),
            name,
            host,
            secret_id: sealed.id.clone(),
            events: serde_json::to_string(&events)?,
            enabled: new.enabled.unwrap_or(true),
            owner_id: owner.map(str::to_owned),
            created_by: created_by.map(str::to_owned),
            created_at: at.clone(),
            updated_at: at,
            last_status: None,
            last_error: None,
            last_attempt_at: None,
            last_success_at: None,
        };
        let (repo, secrets, stored) = (self.repo.clone(), Arc::clone(&self.secrets), row.clone());
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    secrets.insert_in(tx, &sealed).await?;
                    repo.insert_channel_in(tx, &stored).await
                })
            })
            .await
            .map_err(|error| match error {
                DbError::Conflict => ChannelError::NameTaken,
                other => other.into(),
            })?;
        self.get(&row.id).await
    }

    /// Change a channel.
    pub async fn update(
        &self,
        id: &str,
        patch: NotificationChannelPatch,
    ) -> Result<NotificationChannelView, ChannelError> {
        let mut row = self.row(id).await?;
        let kind =
            NotificationChannelKind::parse(&row.kind).unwrap_or(NotificationChannelKind::Webhook);
        if let Some(name) = &patch.name {
            row.name = clean_name(name)?;
        }
        if let Some(events) = &patch.events {
            row.events = serde_json::to_string(&clean_events(events, row.owner_id.is_some())?)?;
        }
        if let Some(enabled) = patch.enabled {
            row.enabled = enabled;
        }
        let old_secret = row.secret_id.clone();
        let mut sealed = None;
        if patch.url.is_some() || patch.secret.is_some() {
            let mut destination = self.destination(&row).await?;
            if let Some(secret) = clean_secret(kind, patch.secret.as_deref())? {
                destination.secret = Some(secret);
            }
            if let Some(url) = &patch.url {
                url.trim().clone_into(&mut destination.url);
            }
            row.host = check_destination(kind, &destination.url, self.allowlist()?.as_ref())?;
            let fresh = self
                .secrets
                .seal_row(&binding(&row.id), &serde_json::to_string(&destination)?)
                .map_err(|e| ChannelError::Secret(e.into()))?;
            row.secret_id.clone_from(&fresh.id);
            sealed = Some(fresh);
        }
        row.updated_at = timestamp(now());
        let (repo, secrets, stored) = (self.repo.clone(), Arc::clone(&self.secrets), row.clone());
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    if let Some(sealed) = &sealed {
                        secrets.insert_in(tx, sealed).await?;
                    }
                    repo.update_channel_in(tx, &stored).await?;
                    if sealed.is_some() {
                        secrets.delete_in(tx, &old_secret).await?;
                    }
                    Ok(())
                })
            })
            .await
            .map_err(|error| match error {
                DbError::Conflict => ChannelError::NameTaken,
                DbError::NotFound => ChannelError::NotFound,
                other => other.into(),
            })?;
        self.get(&row.id).await
    }

    /// Delete a channel with its queued deliveries and sealed destination.
    pub async fn delete(&self, id: &str) -> Result<(), ChannelError> {
        let row = self.row(id).await?;
        let (repo, secrets) = (self.repo.clone(), Arc::clone(&self.secrets));
        let (id, secret_id) = (row.id, row.secret_id);
        let removed = self
            .db
            .tx(move |tx| {
                Box::pin(async move {
                    let removed = repo.delete_channel_in(tx, &id).await?;
                    if removed {
                        secrets.delete_in(tx, &secret_id).await?;
                    }
                    Ok(removed)
                })
            })
            .await?;
        if removed {
            Ok(())
        } else {
            Err(ChannelError::NotFound)
        }
    }
}

impl AppState {
    /// The channel service over this state's database, secret store and outbound policy.
    pub fn channels(&self) -> Result<ChannelService, ApiError> {
        Ok(ChannelService::new(
            self.db()?.clone(),
            self.secrets.clone().ok_or_else(|| {
                ApiError::internal(anyhow::anyhow!("no secret store is attached"))
            })?,
            Arc::clone(&self.oidc),
            self.settings.clone(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allow(entries: &[&str]) -> HostAllowlist {
        HostAllowlist::parse(entries).0
    }

    #[test]
    fn private_and_plain_destinations_are_refused() {
        let none = allow(&[]);
        for url in [
            "https://10.0.0.5/api/webhooks/1/x",
            "https://127.0.0.1/api/webhooks/1/x",
            "https://169.254.169.254/api/webhooks/1/x",
            "http://discord.com/api/webhooks/1/x",
            "https://user@discord.com/api/webhooks/1/x",
            "ftp://discord.com/api/webhooks/1/x",
        ] {
            assert!(
                check_destination(NotificationChannelKind::Discord, url, &none).is_err(),
                "{url}"
            );
        }
        assert_eq!(
            check_destination(
                NotificationChannelKind::Discord,
                "https://discord.com/api/webhooks/1/x",
                &none
            )
            .unwrap(),
            "discord.com"
        );
    }

    #[test]
    fn discord_urls_must_look_like_discord() {
        let none = allow(&[]);
        assert!(
            check_destination(
                NotificationChannelKind::Discord,
                "https://example.com/hook",
                &none
            )
            .is_err()
        );
        assert!(
            check_destination(
                NotificationChannelKind::Discord,
                "https://discord.com/other",
                &none
            )
            .is_err()
        );
        assert!(
            check_destination(
                NotificationChannelKind::Webhook,
                "https://example.com/hook",
                &none
            )
            .is_ok()
        );
    }

    #[test]
    fn listed_private_hosts_may_use_plain_http() {
        let listed = allow(&["127.0.0.1"]);
        assert!(
            check_destination(
                NotificationChannelKind::Webhook,
                "http://127.0.0.1:9/h",
                &listed
            )
            .is_ok()
        );
        assert!(
            check_destination(
                NotificationChannelKind::Webhook,
                "http://127.0.0.1:9/h",
                &allow(&[])
            )
            .is_err()
        );
    }

    #[test]
    fn webhooks_need_a_long_enough_secret_and_discord_none() {
        assert!(clean_secret(NotificationChannelKind::Webhook, Some("short")).is_err());
        assert!(clean_secret(NotificationChannelKind::Webhook, Some(&"x".repeat(16))).is_ok());
        assert!(clean_secret(NotificationChannelKind::Discord, Some(&"x".repeat(16))).is_err());
        assert_eq!(
            clean_secret(NotificationChannelKind::Discord, None).unwrap(),
            None
        );
    }

    #[test]
    fn events_are_known_unique_and_not_empty() {
        let ids = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert!(clean_events(&ids(&[]), false).is_err());
        assert!(clean_events(&ids(&["nope"]), false).is_err());
        assert_eq!(
            clean_events(&ids(&["backup_failed", "backup_failed"]), false).unwrap(),
            ["backup_failed"]
        );
    }
}
