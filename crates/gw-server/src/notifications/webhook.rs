//! Sending one message to a webhook or Discord through the SSRF-guarded client.

use std::time::Duration;

use axum::http::{HeaderName, HeaderValue};
use gw_common::net::{NetClient, NetError};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};

use super::channels::NotificationChannelKind;
use super::event::StoredEvent;
use super::templates::{self, DELIVERY_HEADER, EVENT_HEADER, SIGNATURE_HEADER, TIMESTAMP_HEADER};

/// Most bytes read from a destination's reply; the body is never used.
const REPLY_CAP: usize = 16 * 1024;

/// Where a channel sends, as sealed in the secret store.
#[derive(Serialize, Deserialize)]
pub struct Destination {
    /// The destination URL; a Discord URL carries its token, so it is a secret too.
    pub url: String,
    /// The webhook signing secret.
    pub secret: Option<String>,
}

impl std::fmt::Debug for Destination {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Destination").finish_non_exhaustive()
    }
}

/// Why a delivery failed; never carries the URL, a header or a reply body.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SendError {
    /// The destination is refused by the outbound policy.
    #[error("the destination is blocked by the outbound policy")]
    Blocked,
    /// The destination did not answer in time.
    #[error("the destination did not answer in time")]
    Timeout,
    /// The connection or TLS handshake failed.
    #[error("could not connect to the destination")]
    Connect,
    /// The destination answered with an error status.
    #[error("the destination answered HTTP {0}")]
    Status(u16),
}

impl SendError {
    /// Whether trying again later can help.
    pub fn retryable(&self) -> bool {
        match self {
            Self::Blocked => false,
            Self::Status(code) => matches!(code, 408 | 425 | 429) || *code >= 500,
            Self::Timeout | Self::Connect => true,
        }
    }
}

impl From<NetError> for SendError {
    fn from(error: NetError) -> Self {
        match error {
            NetError::Blocked(_) | NetError::InvalidUrl => Self::Blocked,
            NetError::Timeout => Self::Timeout,
            _ => Self::Connect,
        }
    }
}

/// Everything one send needs.
#[derive(Debug)]
pub struct Message<'a> {
    /// Webhook or Discord.
    pub kind: NotificationChannelKind,
    /// Id that stays the same across retries.
    pub delivery_id: &'a str,
    /// The event.
    pub event: &'a StoredEvent,
    /// When the event was queued.
    pub created_at: &'a str,
    /// Base of the links in the message.
    pub public_url: Option<&'a str>,
    /// The Unix time in seconds to sign with.
    pub unix_seconds: i64,
}

/// Send `message` to `destination`; a success is any 2xx reply.
pub async fn send(
    client: &NetClient,
    destination: &Destination,
    message: &Message<'_>,
) -> Result<(), SendError> {
    let body = match message.kind {
        NotificationChannelKind::Webhook => templates::webhook_body(
            message.delivery_id,
            message.event,
            message.created_at,
            message.public_url,
        ),
        NotificationChannelKind::Discord => {
            templates::discord_body(message.event, message.public_url)
        }
    };
    let mut request = client.post(&destination.url)?;
    if message.kind == NotificationChannelKind::Webhook {
        let timestamp = message.unix_seconds.to_string();
        let secret = SecretString::from(destination.secret.clone().unwrap_or_default());
        let signed = templates::signature(secret.expose_secret(), &timestamp, &body);
        for (name, value) in [
            (SIGNATURE_HEADER, signed.as_str()),
            (TIMESTAMP_HEADER, timestamp.as_str()),
            (EVENT_HEADER, message.event.kind.as_str()),
            (DELIVERY_HEADER, message.delivery_id),
        ] {
            if let Ok(value) = HeaderValue::from_str(value) {
                request = request.header(HeaderName::from_static(name), value);
            }
        }
    }
    let reply = request
        .body("application/json", body)
        .send(REPLY_CAP)
        .await?;
    if reply.status.is_success() {
        Ok(())
    } else {
        Err(SendError::Status(reply.status.as_u16()))
    }
}

/// The delay before the attempt that follows `attempts` failed ones: `base`, then doubled
/// each time.
pub fn backoff(base: Duration, attempts: i64) -> Duration {
    let doublings = u32::try_from(attempts.saturating_sub(1).clamp(0, 16)).unwrap_or(16);
    base.saturating_mul(1_u32 << doublings)
}
