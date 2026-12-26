//! Email address confirmation and email change.
//!
//! A new address counts only after its owner opens the link sent to it. A change takes
//! effect only then: until the new address confirms, the account keeps the old one, and
//! the old address is told once the change happens. Confirming a change ends the account's
//! other sessions, as any change of the means of recovering the account does.
//!
//! The request routes answer before they look anything up, like the password reset request,
//! so they do not reveal which addresses have accounts.

use std::net::IpAddr;
use std::sync::Arc;

use gw_db::DbError;
use gw_db::repo::email_tokens::{
    CHANGE_EMAIL, EmailTokenRepo, EmailTokenRow, SqlEmailTokenRepo, VERIFY,
};
use gw_db::repo::sessions::{SessionRepo, SqlSessionRepo};
use gw_db::repo::users::{SqlUserRepo, UserKind, UserRepo};
use secrecy::SecretString;

use super::accounts::{actor, normalize_email};
use super::email_tokens::{
    VERIFY_TTL, email_handle, limit_key, mail_error, require_ready, token_matches,
};
use super::session::{ClientInfo, CurrentSession, Sessions};
use super::throttle::Scope;
use super::{AuthError, OpaqueToken, now, timestamp};
use crate::app::AppState;
use crate::audit::diff::diff;
use crate::audit::{AuditActor, AuditEvent, AuditOutcome};
use crate::email::{Outgoing, Template};
use crate::error::ApiError;

/// What a confirmation link did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Confirmed {
    /// `verify` or `change_email`.
    pub purpose: &'static str,
}

/// Email confirmation requests and redemption.
#[derive(Debug)]
pub struct EmailVerification<'a> {
    state: &'a AppState,
}

impl<'a> EmailVerification<'a> {
    /// Operations on `state`.
    pub fn new(state: &'a AppState) -> Self {
        Self { state }
    }

    /// Accept a request to send the confirmation link of the account with the address
    /// `raw_email` again. The answer never depends on whether such an account exists.
    pub fn request_resend(&self, raw_email: &str, ip: IpAddr) -> Result<(), ApiError> {
        let auth = &self.state.auth;
        auth.throttle
            .hit_ip(Scope::Mail, ip)
            .map_err(|retry_after| AuthError::Throttled { retry_after })?;
        let email = normalize_email(raw_email)?;
        if auth.mail_limits.verify.hit(&limit_key(&email)).is_err() {
            return Ok(());
        }
        let state = self.state.clone();
        auth.mail_tasks.spawn(async move {
            if let Err(error) = EmailVerification::new(&state)
                .deliver_resend(&email, ip)
                .await
            {
                tracing::warn!(%error, "cannot queue a confirmation email");
            }
        });
        Ok(())
    }

    async fn deliver_resend(&self, email: &str, ip: IpAddr) -> anyhow::Result<()> {
        let state = self.state;
        let service = state.email()?;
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
            && user.email_verified_at.is_none()
            && user.email.as_deref() == Some(email);
        if !eligible {
            return Ok(());
        }
        self.queue(&user.id, &user.display_name, VERIFY, email)
            .await?;
        state.auth.audit(
            AuditEvent::new("auth.verification_resend", AuditActor::Anonymous)
                .target("user", &user.id)
                .ip(ip)
                .summary("confirmation email queued"),
        );
        Ok(())
    }

    /// Store a token of `purpose` for `address` (replacing the account's earlier ones of that
    /// purpose) and queue the email that carries it.
    async fn queue(
        &self,
        user_id: &str,
        name: &str,
        purpose: &'static str,
        address: &str,
    ) -> anyhow::Result<()> {
        let state = self.state;
        let service = email_handle(state)?;
        let token = OpaqueToken::generate()?;
        let issued = now();
        let row = EmailTokenRow {
            id: gw_db::new_id(),
            user_id: user_id.to_owned(),
            purpose: purpose.to_owned(),
            token_hash: token.hash().to_vec(),
            target_email: address.to_owned(),
            created_by: user_id.to_owned(),
            created_at: timestamp(issued),
            expires_at: timestamp(issued + VERIFY_TTL),
        };
        let prepared = service
            .prepare(
                Outgoing::new(Template::VerifyEmail, address)
                    .var("name", name)
                    .secret("token", token.to_hex().as_str()),
            )
            .map_err(mail_error)?;
        let db = state.db()?;
        let (tokens, outbox) = (SqlEmailTokenRepo::new(db.clone()), Arc::clone(&service));
        let user = user_id.to_owned();
        db.tx(move |tx| {
            Box::pin(async move {
                tokens.delete_for_user_in(tx, &user, Some(purpose)).await?;
                tokens.insert_in(tx, &row).await?;
                outbox.enqueue_in(tx, &prepared).await?;
                Ok(())
            })
        })
        .await?;
        service.wake();
        Ok(())
    }

    /// Accept a request from the signed-in account to change its address to `raw_new`. The
    /// current password is needed, SMTP must be verified, and nothing changes until the new
    /// address confirms. The answer does not depend on whether another account has the
    /// address.
    pub async fn request_change(
        &self,
        current: &CurrentSession,
        raw_new: &str,
        password: &SecretString,
        ip: IpAddr,
    ) -> Result<(), ApiError> {
        let state = self.state;
        require_ready(state).await?;
        let new = normalize_email(raw_new)?;
        let user = &current.user;
        if user.email.as_deref() == Some(new.as_str()) {
            return Err(ApiError::Validation("that is already your address".into()));
        }
        let attempt = state
            .auth
            .throttle
            .reserve_account(Scope::PasswordChange, &user.id)
            .map_err(|retry_after| AuthError::Throttled { retry_after })?;
        let verified = match state
            .auth
            .passwords
            .verify(password, user.password_hash.as_deref())
            .await
        {
            Ok(verified) => verified,
            Err(error) => {
                attempt.release();
                return Err(error.into());
            }
        };
        if !verified.ok {
            attempt.fail();
            state.auth.audit(
                AuditEvent::new("user.email_change_request", actor(user))
                    .target("user", &user.id)
                    .outcome(AuditOutcome::Denied)
                    .ip(ip)
                    .summary("current password incorrect"),
            );
            return Err(ApiError::Validation(
                "the current password is incorrect".into(),
            ));
        }
        attempt.succeed();
        if let Err(retry_after) = state.auth.mail_limits.change.hit(&user.id) {
            return Err(AuthError::Throttled { retry_after }.into());
        }
        let (auth, state, user, current_actor) = (
            Arc::clone(&state.auth),
            state.clone(),
            user.clone(),
            actor(user),
        );
        auth.mail_tasks.spawn(async move {
            let this = EmailVerification::new(&state);
            if let Err(error) = this
                .deliver_change(&user.id, &user.display_name, &new)
                .await
            {
                tracing::warn!(%error, "cannot queue an email change confirmation");
                return;
            }
            state.auth.audit(
                AuditEvent::new("user.email_change_request", current_actor)
                    .target("user", &user.id)
                    .ip(ip)
                    .summary("confirmation requested for a new address"),
            );
        });
        Ok(())
    }

    async fn deliver_change(&self, user_id: &str, name: &str, new: &str) -> anyhow::Result<()> {
        let db = self.state.db()?;
        let taken = SqlUserRepo::new(db.clone()).find_by_login(new).await?;
        if taken.is_some() {
            return Ok(());
        }
        self.queue(user_id, name, CHANGE_EMAIL, new).await
    }

    /// Redeem a confirmation or change link.
    ///
    /// A confirmed address is marked as such. A confirmed change replaces the address, ends
    /// the account's sessions except `session` when it is the account's own, drops its other
    /// tokens, and queues a notice to the old address.
    pub async fn confirm(
        &self,
        token: &str,
        session: Option<&CurrentSession>,
        client: &ClientInfo,
    ) -> Result<Confirmed, ApiError> {
        let state = self.state;
        state
            .auth
            .throttle
            .hit_ip(Scope::Reset, client.ip)
            .map_err(|retry_after| AuthError::Throttled { retry_after })?;
        let invalid = || ApiError::Validation("the link is invalid or has expired".into());
        let token = OpaqueToken::parse(token.trim()).ok_or_else(invalid)?;
        let hash = token.hash();
        let db = state.db()?;
        let service = state.email.clone();
        let (tokens, users, sessions) = (
            SqlEmailTokenRepo::new(db.clone()),
            SqlUserRepo::new(db.clone()),
            SqlSessionRepo::new(db.clone()),
        );
        let at = timestamp(now());
        let keep_account = session.map(|s| (s.user.id.clone(), s.key));
        let done = db
            .tx(move |tx| {
                Box::pin(async move {
                    let Some(row) = tokens.take_in(tx, &hash, &at).await? else {
                        return Ok(None);
                    };
                    if !token_matches(&row.token_hash, &token) {
                        return Ok(None);
                    }
                    let user = users.get_in(tx, &row.user_id).await?;
                    if user.disabled || user.kind != UserKind::User {
                        return Ok(None);
                    }
                    if row.purpose == VERIFY {
                        if !users
                            .verify_email_in(tx, &user.id, &row.target_email, &at)
                            .await?
                        {
                            return Ok(None);
                        }
                        // Confirming the address also lets a self-registered account sign in.
                        users.clear_pending_registration_in(tx, &user.id).await?;
                        return Ok(Some((user, row, None)));
                    }
                    users
                        .change_email_in(tx, &user.id, &row.target_email, &at)
                        .await?;
                    tokens.delete_for_user_in(tx, &user.id, None).await?;
                    users.delete_reset_tokens_in(tx, &user.id).await?;
                    let keep = keep_account
                        .as_ref()
                        .filter(|(id, _)| *id == user.id)
                        .map(|(_, key)| *key);
                    sessions
                        .delete_for_user_in(tx, &user.id, keep.as_ref().map(|k| k.0.as_slice()))
                        .await?;
                    if let (Some(service), Some(old)) = (&service, &user.email) {
                        let notice = Outgoing::new(Template::EmailChangedNotice, old.as_str())
                            .var("name", user.display_name.as_str())
                            .var("new_address", row.target_email.as_str());
                        match service.prepare(notice) {
                            Ok(prepared) => {
                                service.enqueue_in(tx, &prepared).await?;
                            }
                            Err(error) => {
                                tracing::warn!(%error, "cannot queue the email change notice");
                            }
                        }
                    }
                    Ok(Some((user, row, keep)))
                })
            })
            .await
            .map_err(|error| match error {
                // The address was taken in the meantime.
                DbError::Conflict => invalid(),
                other => ApiError::from(AuthError::from(other)),
            })?;
        let Some((user, row, keep)) = done else {
            return Err(invalid());
        };
        if row.purpose == CHANGE_EMAIL {
            Sessions::new(db, &state.auth).published_user_revocation(&user.id, keep);
            if let Ok(service) = state.email() {
                service.wake();
            }
            state.auth.audit(
                AuditEvent::new("user.email_change", actor(&user))
                    .target("user", &user.id)
                    .ip(client.ip)
                    .changes(diff(
                        "user",
                        &serde_json::json!({ "email": user.email }),
                        &serde_json::json!({ "email": row.target_email }),
                    ))
                    .summary("address changed; other sessions revoked"),
            );
            return Ok(Confirmed {
                purpose: CHANGE_EMAIL,
            });
        }
        state.auth.audit(
            AuditEvent::new("user.email_verify", actor(&user))
                .target("user", &user.id)
                .ip(client.ip)
                .summary("address confirmed"),
        );
        Ok(Confirmed { purpose: VERIFY })
    }
}
