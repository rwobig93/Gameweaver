//! Pieces shared by the account email flows: password reset requests, email confirmation
//! and change, and invitations.
//!
//! Every link in these emails carries a one-time token from the operating system's random
//! generator. Only its SHA-256 is stored, it is used up when redeemed, it expires, and it
//! reaches the outbound queue only as a sealed secret variable.

use std::sync::Arc;
use std::time::Duration;

use aws_lc_rs::constant_time::verify_slices_are_equal;
use axum::http::StatusCode;

use super::{OpaqueToken, hex, sha256};
use crate::app::AppState;
use crate::email::limiter::RateWindow;
use crate::email::{EmailError, EmailService, TemplateError};
use crate::error::ApiError;

/// How long an email confirmation or email change link works.
pub const VERIFY_TTL: Duration = Duration::from_hours(24);
/// How long an invitation link works.
pub const INVITATION_TTL: Duration = Duration::from_hours(24 * 7);
/// Error code of a request that needs working email while the SMTP settings are not verified.
pub const SMTP_NOT_READY: &str = "smtp_not_ready";

/// Emails one address or account may be sent per [`MAIL_WINDOW`].
pub const MAIL_LIMIT: usize = 3;
/// Window of [`MAIL_LIMIT`].
pub const MAIL_WINDOW: Duration = Duration::from_mins(30);

/// The 409 refusal while SMTP is not verified.
pub fn smtp_not_ready() -> ApiError {
    ApiError::Coded {
        status: StatusCode::CONFLICT,
        code: SMTP_NOT_READY,
        message: "email is not set up: verify the SMTP settings first".into(),
    }
}

/// The email service when SMTP is verified; otherwise 409 `smtp_not_ready`.
pub async fn require_ready(state: &AppState) -> Result<&EmailService, ApiError> {
    let email = state.email()?;
    if email.is_ready().await {
        Ok(email)
    } else {
        Err(smtp_not_ready())
    }
}

/// The email service as a shared handle, for transactions that outlive the borrow of `state`.
pub fn email_handle(state: &AppState) -> Result<Arc<EmailService>, ApiError> {
    state
        .email
        .clone()
        .ok_or_else(|| ApiError::internal(anyhow::anyhow!("no email service is attached")))
}

/// The API error for a message that cannot be queued.
pub fn mail_error(error: EmailError) -> ApiError {
    match error {
        EmailError::Template(TemplateError::NoPublicUrl) => ApiError::Conflict(
            "the server has no public URL (http.public_url), so an email cannot hold a link".into(),
        ),
        other => ApiError::internal(other),
    }
}

/// Limits on how often an email goes to one address or account. The caller never learns
/// that a limit applied, except for the signed-in account's own requests.
#[derive(Debug)]
pub struct MailLimits {
    /// Password reset emails per address.
    pub reset: RateWindow,
    /// Confirmation emails per address.
    pub verify: RateWindow,
    /// Email change confirmations per account.
    pub change: RateWindow,
    /// Registration requests per address.
    pub register: RateWindow,
}

impl MailLimits {
    /// The default limits.
    pub fn new() -> Self {
        Self {
            reset: RateWindow::new(MAIL_LIMIT, MAIL_WINDOW),
            verify: RateWindow::new(MAIL_LIMIT, MAIL_WINDOW),
            change: RateWindow::new(MAIL_LIMIT, MAIL_WINDOW),
            register: RateWindow::new(MAIL_LIMIT, MAIL_WINDOW),
        }
    }
}

impl Default for MailLimits {
    fn default() -> Self {
        Self::new()
    }
}

/// The key of `value` in a [`RateWindow`]: its hash, so the limiter keeps neither the
/// address nor a key of unbounded length.
pub fn limit_key(value: &str) -> String {
    hex(&sha256(value.as_bytes()))
}

/// Whether the stored hash is that of `presented`, compared in constant time.
pub fn token_matches(stored: &[u8], presented: &OpaqueToken) -> bool {
    verify_slices_are_equal(stored, &presented.hash()).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stored_hash_matches_only_its_token() {
        let (a, b) = (
            OpaqueToken::generate().unwrap(),
            OpaqueToken::generate().unwrap(),
        );
        assert!(token_matches(&a.hash(), &a));
        assert!(!token_matches(&a.hash(), &b));
        assert!(!token_matches(&a.hash()[..16], &a));
    }

    #[test]
    fn limit_keys_do_not_hold_the_address() {
        let key = limit_key("alice@example.com");
        assert_eq!(key.len(), 64);
        assert!(!key.contains("alice"));
        assert_eq!(key, limit_key("alice@example.com"));
        assert_ne!(key, limit_key("bob@example.com"));
    }
}
