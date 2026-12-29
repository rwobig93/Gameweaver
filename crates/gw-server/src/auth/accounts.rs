//! Account operations: sign-in, password changes and resets, enabling and disabling.
//!
//! Every operation that changes credentials or access revokes the affected sessions in the
//! same transaction and publishes the revocation after commit.

use std::net::IpAddr;
use std::time::Duration;

use gw_db::Db;
use gw_db::repo::api_tokens::{ApiTokenRepo, SqlApiTokenRepo};
use gw_db::repo::roles::SqlRoleRepo;
use gw_db::repo::sessions::{SessionRepo, SqlSessionRepo};
use gw_db::repo::users::{ResetTokenRow, SqlUserRepo, UserKind, UserRepo, UserRow};
use secrecy::{ExposeSecret, SecretString};
use zeroize::Zeroizing;

use super::mfa::MfaState;
use super::password::{MAX_PASSWORD_CHARS, check_policy};
use super::session::{ClientInfo, CurrentSession, IssuedSession, SessionKey, Sessions};
use super::throttle::Scope;
use super::{AuthError, AuthState, OpaqueToken, now, timestamp};
use crate::audit::diff::{self, secret_changed};
use crate::audit::{AuditActor, AuditEvent, AuditOutcome};

/// Lifetime of a reset link issued by an admin or the recovery CLI.
pub const RESET_LINK_TTL: Duration = Duration::from_hours(1);
/// Path of the web UI page that redeems a reset token passed in the URL fragment.
pub const RESET_PAGE: &str = "/reset-password";

const MAX_USERNAME: usize = 64;
const MAX_EMAIL: usize = 254;

/// Case-fold and validate a username: 2 to 64 of `a-z 0-9 . _ -`, starting with a letter or
/// digit. ASCII only, so look-alike characters cannot imitate another account.
pub fn normalize_username(raw: &str) -> Result<String, AuthError> {
    let name = raw.trim().to_ascii_lowercase();
    let valid = (2..=MAX_USERNAME).contains(&name.len())
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if valid {
        Ok(name)
    } else {
        Err(AuthError::Invalid(
            "the username must be 2 to 64 letters, digits, dots, dashes or underscores, starting with a letter or digit".into(),
        ))
    }
}

/// Case-fold and validate an email address: one `@`, a dotted domain, no spaces or controls.
pub fn normalize_email(raw: &str) -> Result<String, AuthError> {
    let email = raw.trim().to_lowercase();
    let valid = email.len() <= MAX_EMAIL
        && !email.chars().any(|c| c.is_whitespace() || c.is_control())
        && email.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty()
                && !domain.contains('@')
                && domain.contains('.')
                && !domain.starts_with('.')
                && !domain.ends_with('.')
        });
    if valid {
        Ok(email)
    } else {
        Err(AuthError::Invalid("the email address is not valid".into()))
    }
}

/// Fold a sign-in name for lookup without validating it.
fn fold_login(raw: &str) -> String {
    raw.trim().to_lowercase()
}

/// Audit actor for a signed-in account.
pub fn actor(user: &UserRow) -> AuditActor {
    AuditActor::User {
        id: user.id.clone(),
        username: user.username.clone(),
    }
}

/// A one-time password reset link.
#[derive(Debug)]
pub struct ResetLink {
    /// The token, shown once.
    pub token: Zeroizing<String>,
    /// Full link when `http.public_url` is set; the token travels in the fragment so it never
    /// reaches server logs or `Referer` headers.
    pub url: Option<Zeroizing<String>>,
    /// The token is refused from this time.
    pub expires_at: String,
}

/// Account operations over one database.
#[derive(Debug)]
pub struct Accounts<'a> {
    db: &'a Db,
    auth: &'a AuthState,
}

impl<'a> Accounts<'a> {
    /// Operations on `db`.
    pub fn new(db: &'a Db, auth: &'a AuthState) -> Self {
        Self { db, auth }
    }

    fn users(&self) -> SqlUserRepo {
        SqlUserRepo::new(self.db.clone())
    }

    fn sessions(&self) -> Sessions<'_> {
        Sessions::new(self.db, self.auth)
    }

    /// The account with `username` (case-insensitive).
    pub async fn by_username(&self, username: &str) -> Result<UserRow, AuthError> {
        self.users()
            .find_by_username(&fold_login(username))
            .await?
            .ok_or(AuthError::NotFound)
    }

    /// Sign in with a username or email address and a password.
    ///
    /// Unknown accounts are verified against a dummy hash, and every refusal returns the same
    /// error, so neither timing nor responses reveal which accounts exist. A session the
    /// client already held is replaced.
    pub async fn login(
        &self,
        login: &str,
        password: &SecretString,
        client: &ClientInfo,
        previous: Option<&CurrentSession>,
    ) -> Result<(UserRow, IssuedSession), AuthError> {
        let throttle = &self.auth.throttle;
        throttle
            .hit_ip(Scope::Login, client.ip)
            .map_err(|retry_after| AuthError::Throttled { retry_after })?;
        let folded = fold_login(login);
        let attempt = throttle
            .reserve_account(Scope::Login, &folded)
            .map_err(|retry_after| AuthError::Throttled { retry_after })?;
        if password.expose_secret().chars().count() > MAX_PASSWORD_CHARS || folded.len() > MAX_EMAIL
        {
            attempt.fail();
            return Err(AuthError::InvalidCredentials);
        }

        let checked = async {
            let user = if folded.is_empty() {
                None
            } else {
                self.users().find_by_login(&folded).await?
            };
            let stored = user
                .as_ref()
                .filter(|u| u.kind == UserKind::User)
                .and_then(|u| u.password_hash.as_deref());
            let verified = self.auth.passwords.verify(password, stored).await?;
            // A self-registered account whose address is unconfirmed is refused like a wrong
            // password, after the same hash work. The lookup also runs for unknown accounts,
            // with an id no account has, so both paths make the same database round trips.
            let pending_id = user.as_ref().map_or("", |u| u.id.as_str());
            let unconfirmed = self.users().is_pending_registration(pending_id).await?;
            Ok::<_, AuthError>((user, verified, unconfirmed))
        }
        .await;
        let (user, verified, unconfirmed) = match checked {
            Ok(checked) => checked,
            Err(error) => {
                attempt.release();
                return Err(error);
            }
        };
        let user = match user {
            Some(user) if verified.ok && !user.disabled && !unconfirmed => user,
            other => {
                attempt.fail();
                let mut event = AuditEvent::new("auth.login", AuditActor::Anonymous)
                    .outcome(AuditOutcome::Denied)
                    .ip(client.ip)
                    .summary("invalid credentials");
                if let Some(user) = other {
                    event = event.target("user", user.id);
                }
                self.auth.audit(event);
                return Err(AuthError::InvalidCredentials);
            }
        };
        attempt.succeed();
        if verified.needs_rehash {
            self.rehash(&user, password).await;
        }
        if let Some(previous) = previous {
            self.sessions()
                .revoke(&previous.user.id, previous.key)
                .await?;
        }
        let session = self.sessions().create(&user, client).await?;
        let summary = match session.mfa {
            MfaState::Satisfied => "",
            MfaState::VerificationRequired => "password accepted; second factor pending",
            MfaState::EnrollmentRequired => "password accepted; second factor enrollment required",
        };
        self.auth.audit(
            AuditEvent::new("auth.login", actor(&user))
                .target("user", &user.id)
                .ip(client.ip)
                .summary(summary),
        );
        Ok((user, session))
    }

    async fn rehash(&self, user: &UserRow, password: &SecretString) {
        let result = async {
            let hash = self.auth.passwords.hash(password).await?;
            let (repo, id, at) = (self.users(), user.id.clone(), timestamp(now()));
            self.db
                .tx(move |tx| {
                    Box::pin(async move { repo.set_password_hash_in(tx, &id, &hash, &at).await })
                })
                .await?;
            Ok::<_, AuthError>(())
        }
        .await;
        if let Err(error) = result {
            tracing::warn!(user_id = %user.id, %error, "cannot upgrade the password hash");
        }
    }

    /// Change the signed-in account's password: verify the current one, end every other
    /// session and give the current session a new id.
    pub async fn change_password(
        &self,
        current: &CurrentSession,
        current_password: &SecretString,
        new_password: &SecretString,
        ip: IpAddr,
    ) -> Result<IssuedSession, AuthError> {
        let user = &current.user;
        let attempt = self
            .auth
            .throttle
            .reserve_account(Scope::PasswordChange, &user.id)
            .map_err(|retry_after| AuthError::Throttled { retry_after })?;
        let verified = match self
            .auth
            .passwords
            .verify(current_password, user.password_hash.as_deref())
            .await
        {
            Ok(verified) => verified,
            Err(error) => {
                attempt.release();
                return Err(error);
            }
        };
        if !verified.ok {
            attempt.fail();
            self.auth.audit(
                AuditEvent::new("user.password_change", actor(user))
                    .target("user", &user.id)
                    .outcome(AuditOutcome::Denied)
                    .ip(ip)
                    .summary("current password incorrect"),
            );
            return Err(AuthError::Invalid(
                "the current password is incorrect".into(),
            ));
        }
        attempt.succeed();
        check_policy(new_password)?;
        self.store_password(&user.id, new_password, Some(current.key))
            .await?;
        let rotated = self.sessions().rotate(current).await?;
        self.auth.audit(
            AuditEvent::new("user.password_change", actor(user))
                .target("user", &user.id)
                .changes(secret_changed("password_hash"))
                .ip(ip)
                .summary("changed their password"),
        );
        Ok(rotated)
    }

    /// Set the password of `user_id`, ending all of its sessions; used by the recovery CLI.
    pub async fn set_password(
        &self,
        user_id: &str,
        password: &SecretString,
        by: AuditActor,
    ) -> Result<(), AuthError> {
        check_policy(password)?;
        self.store_password(user_id, password, None).await?;
        let name = self.account_label(user_id).await;
        self.auth.audit(
            AuditEvent::new("user.password_set", by)
                .target("user", user_id)
                .changes(secret_changed("password_hash"))
                .summary(format!(
                    "set the password of account {name}; sessions revoked"
                )),
        );
        Ok(())
    }

    /// Hash and store a password, delete the account's reset tokens and every session except
    /// `keep`, in one transaction.
    async fn store_password(
        &self,
        user_id: &str,
        password: &SecretString,
        keep: Option<SessionKey>,
    ) -> Result<(), AuthError> {
        let hash = self.auth.passwords.hash(password).await?;
        let (users, sessions) = (self.users(), SqlSessionRepo::new(self.db.clone()));
        let (id, at) = (user_id.to_owned(), timestamp(now()));
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    users.set_password_hash_in(tx, &id, &hash, &at).await?;
                    users.delete_reset_tokens_in(tx, &id).await?;
                    sessions
                        .delete_for_user_in(tx, &id, keep.as_ref().map(|k| k.0.as_slice()))
                        .await
                })
            })
            .await
            .map_err(|e| match e {
                gw_db::DbError::NotFound => AuthError::NotFound,
                other => other.into(),
            })?;
        self.sessions().published_user_revocation(user_id, keep);
        Ok(())
    }

    /// The name of account `user_id` for an audit summary; its id when it cannot be read.
    async fn account_label(&self, user_id: &str) -> String {
        match self.users().get(user_id).await {
            Ok(user) => crate::audit::summary::label(&user.username),
            Err(_) => user_id.to_owned(),
        }
    }

    /// Enable or disable `user_id`. Disabling ends every session and revokes every API token
    /// at once, and is refused with
    /// [`AuthError::LastAdmin`] when the account is the only enabled Admin.
    ///
    /// Callers acting for a signed-in user check the grant ceiling first; the recovery CLI
    /// acts with host access and needs no check.
    pub async fn set_disabled(
        &self,
        user_id: &str,
        disabled: bool,
        by: AuditActor,
    ) -> Result<(), AuthError> {
        let (users, sessions) = (self.users(), SqlSessionRepo::new(self.db.clone()));
        let roles = SqlRoleRepo::new(self.db.clone());
        let api_tokens = SqlApiTokenRepo::new(self.db.clone());
        let (id, at) = (user_id.to_owned(), timestamp(now()));
        let changed = self
            .db
            .tx(move |tx| {
                Box::pin(async move {
                    if disabled && crate::rbac::sole_enabled_admin_in(tx, &roles, &id).await? {
                        return Ok(false);
                    }
                    users.set_disabled_in(tx, &id, disabled, &at).await?;
                    sessions.delete_for_user_in(tx, &id, None).await?;
                    // Re-enabling does not bring revoked API tokens back.
                    if disabled {
                        api_tokens.revoke_for_user_in(tx, &id, &at).await?;
                    }
                    Ok(true)
                })
            })
            .await
            .map_err(|e| match e {
                gw_db::DbError::NotFound => AuthError::NotFound,
                other => other.into(),
            })?;
        if !changed {
            self.auth.audit(
                AuditEvent::new("user.disable", by)
                    .target("user", user_id)
                    .outcome(AuditOutcome::Denied)
                    .summary("refused to disable the last enabled Admin"),
            );
            return Err(AuthError::LastAdmin);
        }
        self.sessions().published_user_revocation(user_id, None);
        let name = self.account_label(user_id).await;
        self.auth.audit(
            AuditEvent::new(
                if disabled {
                    "user.disable"
                } else {
                    "user.enable"
                },
                by,
            )
            .target("user", user_id)
            .changes(diff::diff(
                "user",
                &serde_json::json!({ "disabled": !disabled }),
                &serde_json::json!({ "disabled": disabled }),
            ))
            .summary(format!(
                "{} account {name}",
                if disabled { "disabled" } else { "enabled" }
            )),
        );
        Ok(())
    }

    /// Issue a one-time reset link for `target` and end its sessions.
    pub async fn issue_reset(
        &self,
        target: &UserRow,
        by: AuditActor,
        ip: Option<IpAddr>,
    ) -> Result<ResetLink, AuthError> {
        if target.kind != UserKind::User {
            return Err(AuthError::Invalid(
                "service accounts have no password".into(),
            ));
        }
        let token = OpaqueToken::generate()?;
        let issued = now();
        let expires_at = timestamp(issued + RESET_LINK_TTL);
        let row = ResetTokenRow {
            token_hash: token.hash().to_vec(),
            user_id: target.id.clone(),
            created_by: match &by {
                AuditActor::User { id, .. } => id.clone(),
                other => other.kind().to_owned(),
            },
            created_at: timestamp(issued),
            expires_at: expires_at.clone(),
        };
        let (users, sessions, id) = (
            self.users(),
            SqlSessionRepo::new(self.db.clone()),
            target.id.clone(),
        );
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    users.insert_reset_token_in(tx, &row).await?;
                    sessions.delete_for_user_in(tx, &id, None).await
                })
            })
            .await?;
        self.sessions().published_user_revocation(&target.id, None);
        let mut event = AuditEvent::new("user.password_reset_issued", by)
            .target("user", &target.id)
            .summary(format!(
                "issued a password reset link for account {}; sessions revoked",
                crate::audit::summary::label(&target.username)
            ));
        if let Some(ip) = ip {
            event = event.ip(ip);
        }
        self.auth.audit(event);
        let hex = token.to_hex();
        let url = self.auth.public_url.as_deref().map(|base| {
            Zeroizing::new(format!(
                "{}{RESET_PAGE}#token={}",
                base.trim_end_matches('/'),
                hex.as_str()
            ))
        });
        Ok(ResetLink {
            token: hex,
            url,
            expires_at,
        })
    }

    /// Redeem a reset token: set the new password and end every session of the account.
    pub async fn redeem_reset(
        &self,
        token: &str,
        password: &SecretString,
        client: &ClientInfo,
    ) -> Result<(), AuthError> {
        self.auth
            .throttle
            .hit_ip(Scope::Reset, client.ip)
            .map_err(|retry_after| AuthError::Throttled { retry_after })?;
        check_policy(password)?;
        let invalid = || AuthError::Invalid("the reset link is invalid or has expired".into());
        let token = OpaqueToken::parse(token.trim()).ok_or_else(invalid)?;
        let hash = self.auth.passwords.hash(password).await?;
        let (users, sessions) = (self.users(), SqlSessionRepo::new(self.db.clone()));
        let (token_hash, at) = (token.hash(), timestamp(now()));
        let user_id = self
            .db
            .tx(move |tx| {
                Box::pin(async move {
                    let Some(user_id) = users.take_reset_token_in(tx, &token_hash, &at).await?
                    else {
                        return Ok(None);
                    };
                    users.set_password_hash_in(tx, &user_id, &hash, &at).await?;
                    users.delete_reset_tokens_in(tx, &user_id).await?;
                    sessions.delete_for_user_in(tx, &user_id, None).await?;
                    Ok(Some(user_id))
                })
            })
            .await?
            .ok_or_else(invalid)?;
        self.sessions().published_user_revocation(&user_id, None);
        self.auth.audit(
            AuditEvent::new("user.password_reset", AuditActor::Anonymous)
                .target("user", &user_id)
                .ip(client.ip)
                .changes(secret_changed("password_hash"))
                .summary("password reset with a one-time link"),
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usernames_are_folded_and_restricted() {
        assert_eq!(normalize_username("  Alice.B ").unwrap(), "alice.b");
        for bad in ["a", "-lead", "has space", "ünicode", "a@b", &"x".repeat(65)] {
            assert!(normalize_username(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn emails_are_folded_and_checked() {
        assert_eq!(
            normalize_email(" Alice@Example.COM ").unwrap(),
            "alice@example.com"
        );
        for bad in [
            "alice",
            "@example.com",
            "a@b",
            "a@b@c.d",
            "a b@c.d",
            "a@.com",
            "a@com.",
        ] {
            assert!(normalize_email(bad).is_err(), "{bad}");
        }
    }
}
