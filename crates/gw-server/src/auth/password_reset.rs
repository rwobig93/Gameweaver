//! Self-service password reset by email.
//!
//! `POST /api/v1/auth/forgot` answers before it looks anything up, so neither the response
//! nor its timing depends on whether the address belongs to an account. The lookup, the
//! token and the email run afterwards in the background and happen only for an existing,
//! enabled account with a confirmed address while SMTP is verified. The link redeems through
//! the existing `POST /api/v1/auth/reset`, which sets the password and ends every session.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use gw_db::repo::users::{ResetTokenRow, SqlUserRepo, UserKind, UserRepo};

use super::accounts::normalise_email;
use super::email_tokens::{email_handle, limit_key, mail_error};
use super::throttle::Scope;
use super::{AuthError, OpaqueToken, now, timestamp};
use crate::app::AppState;
use crate::audit::{AuditActor, AuditEvent};
use crate::email::{Outgoing, Template};
use crate::error::ApiError;

/// How long a reset link sent by email works. Links an admin or the recovery CLI hands over
/// live longer ([`super::accounts::RESET_LINK_TTL`]) because a person has to deliver them.
pub const EMAILED_RESET_TTL: Duration = Duration::from_mins(30);

/// Marks reset tokens that the account asked for itself.
const REQUESTED_BY_SELF: &str = "self-service";

/// Password reset requests.
#[derive(Debug)]
pub struct PasswordResets<'a> {
    state: &'a AppState,
}

impl<'a> PasswordResets<'a> {
    /// Requests on `state`.
    pub fn new(state: &'a AppState) -> Self {
        Self { state }
    }

    /// Accept a request for the address `raw_email`. Fails only for a malformed address or
    /// when `ip` asks too often; a request for an address that already got its share of
    /// emails is dropped without a trace in the answer.
    pub fn request(&self, raw_email: &str, ip: IpAddr) -> Result<(), ApiError> {
        let auth = &self.state.auth;
        auth.throttle
            .hit_ip(Scope::Mail, ip)
            .map_err(|retry_after| AuthError::Throttled { retry_after })?;
        let email = normalise_email(raw_email)?;
        if auth.mail_limits.reset.hit(&limit_key(&email)).is_err() {
            return Ok(());
        }
        let state = self.state.clone();
        auth.mail_tasks.spawn(async move {
            if let Err(error) = PasswordResets::new(&state).deliver(&email, ip).await {
                tracing::warn!(%error, "cannot queue a password reset email");
            }
        });
        Ok(())
    }

    async fn deliver(&self, email: &str, ip: IpAddr) -> anyhow::Result<()> {
        let state = self.state;
        let service = email_handle(state)?;
        if !service.is_ready().await {
            return Ok(());
        }
        let db = state.db()?;
        let users = SqlUserRepo::new(db.clone());
        let Some(user) = users.find_by_login(email).await? else {
            return Ok(());
        };
        let eligible = user.kind == UserKind::User
            && !user.disabled
            && user.email_verified_at.is_some()
            && user.email.as_deref() == Some(email);
        if !eligible {
            return Ok(());
        }

        let token = OpaqueToken::generate()?;
        let issued = now();
        let row = ResetTokenRow {
            token_hash: token.hash().to_vec(),
            user_id: user.id.clone(),
            created_by: REQUESTED_BY_SELF.to_owned(),
            created_at: timestamp(issued),
            expires_at: timestamp(issued + EMAILED_RESET_TTL),
        };
        let prepared = service
            .prepare(
                Outgoing::new(Template::PasswordReset, email)
                    .var("name", user.display_name.as_str())
                    .secret("token", token.to_hex().as_str()),
            )
            .map_err(mail_error)?;
        let (outbox, repo) = (Arc::clone(&service), users.clone());
        db.tx(move |tx| {
            Box::pin(async move {
                repo.insert_reset_token_in(tx, &row).await?;
                outbox.enqueue_in(tx, &prepared).await?;
                Ok(())
            })
        })
        .await?;
        service.wake();
        state.auth.audit(
            AuditEvent::new("auth.password_forgot", AuditActor::Anonymous)
                .target("user", &user.id)
                .ip(ip)
                .summary("reset email queued"),
        );
        Ok(())
    }
}
