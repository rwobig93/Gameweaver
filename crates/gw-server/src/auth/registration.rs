//! Self-registration: with `auth.registration_enabled` on, anyone can ask for an account.
//!
//! `POST /api/v1/auth/register` answers 202 before it looks anything up, so neither the
//! response nor its timing depends on whether the username or the address is taken. The
//! account is created afterwards in the background, only while SMTP is verified and only when
//! both are free. It starts without roles and cannot sign in until its address is confirmed
//! through the link in the email, which the existing `POST /api/v1/auth/verify-email` redeems.
//! An unconfirmed account is removed after [`PENDING_TTL`] by the `sessions.cleanup` job.
//! Nothing is sent to an address that already has an account.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use gw_db::DbError;
use gw_db::repo::email_tokens::{EmailTokenRepo, EmailTokenRow, SqlEmailTokenRepo, VERIFY};
use gw_db::repo::users::{SqlUserRepo, UserKind, UserRepo, UserRow};
use secrecy::{ExposeSecret, SecretString};

use super::accounts::{normalise_email, normalise_username};
use super::email_tokens::{VERIFY_TTL, email_handle, limit_key, mail_error};
use super::password::check_policy;
use super::throttle::Scope;
use super::{AuthError, OpaqueToken, now, timestamp};
use crate::app::AppState;
use crate::audit::{AuditActor, AuditEvent};
use crate::email::{Outgoing, Template};
use crate::error::ApiError;

/// The setting that lets people create their own accounts.
pub const REGISTRATION_ENABLED: &str = "auth.registration_enabled";

/// How long a self-registered account may wait for its address to be confirmed.
pub const PENDING_TTL: Duration = VERIFY_TTL;

/// Whether registration is open: the setting is on and SSO-only mode is not.
pub fn enabled(state: &AppState) -> bool {
    state
        .settings
        .as_deref()
        .is_some_and(|s| s.get::<bool>(REGISTRATION_ENABLED).unwrap_or(false))
        && !super::oidc::sso_only(state.settings.as_deref())
}

/// Registration requests.
#[derive(Debug)]
pub struct Registrations<'a> {
    state: &'a AppState,
}

impl<'a> Registrations<'a> {
    /// Requests on `state`.
    pub fn new(state: &'a AppState) -> Self {
        Self { state }
    }

    /// 404 while registration is closed.
    pub fn ensure_open(&self) -> Result<(), ApiError> {
        if enabled(self.state) {
            Ok(())
        } else {
            Err(ApiError::not_found("not found"))
        }
    }

    /// Accept a registration request. Fails with 404 while registration is closed, with 400
    /// for a malformed name, address or password, and with 429 when `ip` asks too often;
    /// otherwise the answer is the same whether or not the name or address is taken, and a
    /// request for an address that already got its share of emails is dropped silently.
    pub fn request(
        &self,
        raw_username: &str,
        raw_email: &str,
        password: &SecretString,
        ip: IpAddr,
    ) -> Result<(), ApiError> {
        self.ensure_open()?;
        let auth = &self.state.auth;
        auth.throttle
            .hit_ip(Scope::Mail, ip)
            .map_err(|retry_after| AuthError::Throttled { retry_after })?;
        let username = normalise_username(raw_username)?;
        let email = normalise_email(raw_email)?;
        check_policy(password)?;
        if auth.mail_limits.register.hit(&limit_key(&email)).is_err() {
            return Ok(());
        }
        let name = raw_username.trim().to_owned();
        let password = SecretString::from(password.expose_secret());
        let state = self.state.clone();
        auth.mail_tasks.spawn(async move {
            if let Err(error) = Registrations::new(&state)
                .create(&username, &name, &email, &password, ip)
                .await
            {
                tracing::warn!(%error, "cannot register an account");
            }
        });
        Ok(())
    }

    async fn create(
        &self,
        username: &str,
        name: &str,
        email: &str,
        password: &SecretString,
        ip: IpAddr,
    ) -> anyhow::Result<()> {
        let state = self.state;
        let service = email_handle(state)?;
        if !service.is_ready().await {
            return Ok(());
        }
        let db = state.db()?;
        let users = SqlUserRepo::new(db.clone());
        if users.find_by_login(email).await?.is_some()
            || users.find_by_login(username).await?.is_some()
        {
            return Ok(());
        }

        let password_hash = state.auth.passwords.hash(password).await?;
        let token = OpaqueToken::generate()?;
        let issued = now();
        let at = timestamp(issued);
        let user = UserRow {
            id: gw_db::new_id(),
            username: username.to_owned(),
            email: Some(email.to_owned()),
            email_verified_at: None,
            display_name: name.to_owned(),
            kind: UserKind::User,
            disabled: false,
            password_hash: Some(password_hash),
            created_at: at.clone(),
            updated_at: at.clone(),
        };
        let row = EmailTokenRow {
            id: gw_db::new_id(),
            user_id: user.id.clone(),
            purpose: VERIFY.to_owned(),
            token_hash: token.hash().to_vec(),
            target_email: email.to_owned(),
            created_by: user.id.clone(),
            created_at: at.clone(),
            expires_at: timestamp(issued + VERIFY_TTL),
        };
        let prepared = service
            .prepare(
                Outgoing::new(Template::VerifyEmail, email)
                    .var("name", name)
                    .secret("token", token.to_hex().as_str()),
            )
            .map_err(mail_error)?;
        let (tokens, outbox, insert) = (
            SqlEmailTokenRepo::new(db.clone()),
            Arc::clone(&service),
            user.clone(),
        );
        let created = db
            .tx(move |tx| {
                Box::pin(async move {
                    users.create_in(tx, &insert).await?;
                    users
                        .mark_pending_registration_in(tx, &insert.id, &insert.created_at)
                        .await?;
                    tokens.insert_in(tx, &row).await?;
                    outbox.enqueue_in(tx, &prepared).await?;
                    Ok(())
                })
            })
            .await;
        match created {
            Ok(()) => {}
            // Another request took the name or address in the meantime.
            Err(DbError::Conflict) => return Ok(()),
            Err(other) => return Err(other.into()),
        }
        service.wake();
        state.auth.audit(
            AuditEvent::new("auth.register", AuditActor::Anonymous)
                .target("user", &user.id)
                .ip(ip)
                .summary("account registered; confirmation email queued"),
        );
        Ok(())
    }
}
