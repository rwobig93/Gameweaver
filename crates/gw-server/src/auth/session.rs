//! Server-side sessions behind an opaque cookie.
//!
//! The browser holds a 256-bit random id; the database holds its SHA-256 only. Sessions end
//! after an idle period or at an absolute expiry, whichever comes first, and are revoked
//! server-side. Revocations are published on [`SessionHub`] so live connections can be
//! closed.

use std::fmt;
use std::net::IpAddr;
use std::time::Duration;

use axum::extract::FromRequestParts;
use axum::http::header::{COOKIE, USER_AGENT};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue};
use gw_db::Db;
use gw_db::repo::sessions::{SessionRepo, SessionRow, SqlSessionRepo};
use gw_db::repo::users::{SqlUserRepo, UserRepo, UserRow};
use time::OffsetDateTime;
use tokio::sync::broadcast;

use super::mfa::{self, MfaState, SignIn};
use super::{AuthError, AuthState, OpaqueToken, now, parse_timestamp, timestamp};
use crate::app::AppState;
use crate::client_ip::ClientIp;
use crate::config::ServerConfig;
use crate::error::ApiError;

/// Cookie name when the server is reached over HTTPS; the prefix makes browsers refuse it
/// unless it is `Secure`, host-only and `Path=/`.
pub const SECURE_COOKIE: &str = "__Host-gw_session";
/// Cookie name on plain HTTP, where `Secure` cookies would not be sent back.
pub const PLAIN_COOKIE: &str = "gw_session";

/// `last_seen_at` is rewritten at most this often per session.
const TOUCH_INTERVAL: Duration = Duration::from_secs(60);
const MAX_USER_AGENT: usize = 256;
const HUB_CAPACITY: usize = 1024;

/// Name and attributes of the session cookie.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CookiePolicy {
    secure: bool,
}

impl CookiePolicy {
    /// HTTPS when `http.public_url` is `https://`; plain when it is `http://`; when it is
    /// unset, `security.cookie_secure` decides.
    pub fn from_config(config: &ServerConfig) -> Self {
        let secure = match config.http.public_url.as_deref() {
            Some(url) => url.starts_with("https://"),
            None => config.security.cookie_secure,
        };
        Self { secure }
    }

    /// Whether the cookie is `Secure` with the `__Host-` prefix.
    pub fn secure(self) -> bool {
        self.secure
    }

    /// The cookie name.
    pub fn name(self) -> &'static str {
        if self.secure {
            SECURE_COOKIE
        } else {
            PLAIN_COOKIE
        }
    }

    /// `Set-Cookie` value carrying `token` for `max_age`.
    pub fn issue(self, token: &OpaqueToken, max_age: Duration) -> HeaderValue {
        self.header(&token.to_hex(), max_age.as_secs())
    }

    /// `Set-Cookie` value that removes the cookie.
    pub fn clear(self) -> HeaderValue {
        self.header("", 0)
    }

    fn header(self, value: &str, max_age: u64) -> HeaderValue {
        let secure = if self.secure { "; Secure" } else { "" };
        let text = format!(
            "{}={value}; Path=/; Max-Age={max_age}; HttpOnly; SameSite=Lax{secure}",
            self.name()
        );
        let mut header = HeaderValue::from_str(&text)
            .unwrap_or_else(|_| HeaderValue::from_static("gw_session=; Max-Age=0"));
        header.set_sensitive(true);
        header
    }

    /// The session cookie value sent by the client, if any. The first occurrence wins.
    pub fn read(self, headers: &HeaderMap) -> Option<String> {
        let name = self.name();
        headers
            .get_all(COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(';'))
            .filter_map(|pair| pair.trim().split_once('='))
            .find(|(k, _)| *k == name)
            .map(|(_, v)| v.trim().to_owned())
    }
}

/// Session lifetimes and cookie.
#[derive(Debug, Clone, Copy)]
pub struct SessionPolicy {
    /// A session unused for this long ends.
    pub idle: Duration,
    /// A session ends this long after sign-in regardless of use.
    pub absolute: Duration,
    /// The cookie.
    pub cookie: CookiePolicy,
}

/// Identifies a session by the SHA-256 of its id. `Debug` does not print it.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct SessionKey(pub [u8; 32]);

impl fmt::Debug for SessionKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SessionKey([redacted])")
    }
}

/// A revocation published on [`SessionHub`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionRevoked {
    /// One session ended (sign-out, expiry).
    Session {
        /// Owner of the session.
        user_id: String,
        /// The session.
        key: SessionKey,
    },
    /// Every session of a user ended, except `keep` when set.
    User {
        /// The account.
        user_id: String,
        /// A session that stays valid, such as the one that changed the password.
        keep: Option<SessionKey>,
    },
    /// A session continues under a new id; connections bound to `from` move to `to`.
    Rotated {
        /// Owner of the session.
        user_id: String,
        /// The old key, no longer valid.
        from: SessionKey,
        /// The new key.
        to: SessionKey,
    },
}

/// Broadcasts [`SessionRevoked`] within this process. Revocations made by the recovery CLI
/// in another process reach the database only, so long-lived connections must also re-check
/// their session.
#[derive(Debug)]
pub struct SessionHub {
    sender: broadcast::Sender<SessionRevoked>,
}

impl SessionHub {
    /// A hub without subscribers.
    pub fn new() -> Self {
        let (sender, _) = broadcast::channel(HUB_CAPACITY);
        Self { sender }
    }

    /// Receive every revocation published from now on.
    pub fn subscribe(&self) -> broadcast::Receiver<SessionRevoked> {
        self.sender.subscribe()
    }

    /// Publish `event`; having no subscribers is not an error.
    pub fn publish(&self, event: SessionRevoked) {
        let _ = self.sender.send(event);
    }
}

impl Default for SessionHub {
    fn default() -> Self {
        Self::new()
    }
}

/// Client details recorded on a new session.
#[derive(Debug, Clone)]
pub struct ClientInfo {
    /// Resolved client address.
    pub ip: IpAddr,
    /// `User-Agent`, truncated and stripped of control characters.
    pub user_agent: Option<String>,
}

impl ClientInfo {
    /// Client details from the resolved address and the request headers.
    pub fn new(ip: ClientIp, headers: &HeaderMap) -> Self {
        let user_agent = headers
            .get(USER_AGENT)
            .and_then(|v| v.to_str().ok())
            .map(|ua| {
                ua.chars()
                    .filter(|c| !c.is_control())
                    .take(MAX_USER_AGENT)
                    .collect::<String>()
            })
            .filter(|ua| !ua.is_empty());
        Self {
            ip: ip.addr,
            user_agent,
        }
    }
}

/// A session just created or rotated; the token is shown to the client once.
#[derive(Debug)]
pub struct IssuedSession {
    /// The id for the cookie.
    pub token: OpaqueToken,
    /// Its key.
    pub key: SessionKey,
    /// When it ends regardless of use.
    pub absolute_expiry: OffsetDateTime,
    /// What the session still needs before it can use the API.
    pub mfa: MfaState,
}

impl IssuedSession {
    /// `Set-Cookie` value for this session.
    pub fn cookie(&self, policy: CookiePolicy) -> HeaderValue {
        let remaining = (self.absolute_expiry - now()).max(time::Duration::ZERO);
        let max_age = Duration::try_from(remaining).unwrap_or(Duration::ZERO);
        policy.issue(&self.token, max_age)
    }
}

/// The authenticated session of a request.
#[derive(Debug, Clone)]
pub struct CurrentSession {
    /// The signed-in account.
    pub user: UserRow,
    /// The stored session.
    pub session: SessionRow,
    /// Its key.
    pub key: SessionKey,
}

/// Session operations over one database.
#[derive(Debug)]
pub struct Sessions<'a> {
    db: &'a Db,
    auth: &'a AuthState,
}

impl<'a> Sessions<'a> {
    /// Operations on `db` with the policy in `auth`.
    pub fn new(db: &'a Db, auth: &'a AuthState) -> Self {
        Self { db, auth }
    }

    fn repo(&self) -> SqlSessionRepo {
        SqlSessionRepo::new(self.db.clone())
    }

    /// Start a session for `user` after a password sign-in.
    pub async fn create(
        &self,
        user: &UserRow,
        client: &ClientInfo,
    ) -> Result<IssuedSession, AuthError> {
        self.create_with(user, client, SignIn::Password).await
    }

    /// Start a session for `user` signed in by `sign_in`. An account with an authenticator
    /// starts unsatisfied; an identity provider's MFA assertion counts as a verification.
    pub async fn create_with(
        &self,
        user: &UserRow,
        client: &ClientInfo,
        sign_in: SignIn,
    ) -> Result<IssuedSession, AuthError> {
        let token = OpaqueToken::generate()?;
        let key = SessionKey(token.hash());
        let started = now();
        let absolute_expiry = started
            + time::Duration::try_from(self.auth.sessions.absolute)
                .map_err(|e| anyhow::anyhow!("session lifetime out of range: {e}"))?;
        let (columns, state) =
            mfa::initial_state(self.db, user, sign_in, &timestamp(started)).await?;
        let row = SessionRow {
            id_hash: key.0.to_vec(),
            user_id: user.id.clone(),
            created_at: timestamp(started),
            last_seen_at: timestamp(started),
            absolute_expiry: timestamp(absolute_expiry),
            ip: Some(client.ip.to_string()),
            user_agent: client.user_agent.clone(),
            mfa_satisfied: columns.satisfied,
            mfa_enrollment_required: columns.enrollment_required,
            mfa_verified_at: columns.verified_at,
            // A fresh provider sign-in is itself a re-authentication at the provider, which
            // matters for providers that cannot be asked to re-authenticate later.
            reauthenticated_at: matches!(sign_in, SignIn::IdentityProvider { .. })
                .then(|| timestamp(started)),
        };
        self.repo().insert(&row).await?;
        Ok(IssuedSession {
            token,
            key,
            absolute_expiry,
            mfa: state,
        })
    }

    /// Resolve the cookie value to a live session of an enabled account.
    ///
    /// Expired sessions are deleted; a disabled account loses every session.
    pub async fn authenticate(&self, cookie: &str) -> Result<CurrentSession, AuthError> {
        let token = OpaqueToken::parse(cookie).ok_or(AuthError::Unauthenticated)?;
        self.resolve(SessionKey(token.hash()), true).await
    }

    /// Like [`Self::authenticate`] for the session `key`, without recording activity.
    /// Long-lived connections use this to notice revocations made in another process; the
    /// session still ends at its idle timeout because the check does not count as use.
    pub async fn check(&self, key: SessionKey) -> Result<CurrentSession, AuthError> {
        self.resolve(key, false).await
    }

    async fn resolve(&self, key: SessionKey, active: bool) -> Result<CurrentSession, AuthError> {
        let repo = self.repo();
        let session = repo.get(&key.0).await?.ok_or(AuthError::Unauthenticated)?;
        let at = now();
        let now_text = timestamp(at);
        let idle_cutoff = timestamp(at - self.auth.sessions.idle);
        if session.absolute_expiry <= now_text || session.last_seen_at < idle_cutoff {
            repo.delete(&key.0).await?;
            self.auth.hub.publish(SessionRevoked::Session {
                user_id: session.user_id,
                key,
            });
            return Err(AuthError::Unauthenticated);
        }
        let user = match SqlUserRepo::new(self.db.clone())
            .get(&session.user_id)
            .await
        {
            Ok(user) => user,
            Err(gw_db::DbError::NotFound) => return Err(AuthError::Unauthenticated),
            Err(e) => return Err(e.into()),
        };
        if user.disabled {
            self.revoke_user(&user.id, None).await?;
            return Err(AuthError::Unauthenticated);
        }
        let stale_before = timestamp(at - TOUCH_INTERVAL);
        if active
            && session.last_seen_at < stale_before
            && let Err(error) = repo.touch(&key.0, &now_text, &stale_before).await
        {
            tracing::warn!(%error, "cannot record session activity");
        }
        Ok(CurrentSession { user, session, key })
    }

    /// Give `current` a new id, keeping its lifetimes; the old id stops working.
    pub async fn rotate(&self, current: &CurrentSession) -> Result<IssuedSession, AuthError> {
        let token = OpaqueToken::generate()?;
        let key = SessionKey(token.hash());
        let (repo, from, to, at) = (self.repo(), current.key.0, key.0, timestamp(now()));
        self.db
            .tx(move |tx| Box::pin(async move { repo.rotate_in(tx, &from, &to, &at).await }))
            .await
            .map_err(|e| match e {
                gw_db::DbError::NotFound => AuthError::Unauthenticated,
                other => other.into(),
            })?;
        self.auth.hub.publish(SessionRevoked::Rotated {
            user_id: current.user.id.clone(),
            from: current.key,
            to: key,
        });
        let absolute_expiry = parse_timestamp(&current.session.absolute_expiry)
            .unwrap_or_else(|| now() + self.auth.sessions.absolute);
        Ok(IssuedSession {
            token,
            key,
            absolute_expiry,
            mfa: MfaState::Satisfied,
        })
    }

    /// Record a second-factor verification at `at` on `current` and give it a new id,
    /// in one transaction; the old id stops working.
    pub async fn mark_mfa_verified(
        &self,
        current: &CurrentSession,
        at: &str,
    ) -> Result<IssuedSession, AuthError> {
        self.mark_verified(current, at, false).await
    }

    /// Like [`Self::mark_mfa_verified`] for a confirmation at the identity provider, which
    /// also records the session as recently re-authenticated.
    pub async fn mark_provider_reauth(
        &self,
        current: &CurrentSession,
        at: &str,
    ) -> Result<IssuedSession, AuthError> {
        self.mark_verified(current, at, true).await
    }

    async fn mark_verified(
        &self,
        current: &CurrentSession,
        at: &str,
        provider: bool,
    ) -> Result<IssuedSession, AuthError> {
        let token = OpaqueToken::generate()?;
        let key = SessionKey(token.hash());
        let (repo, from, to, at) = (self.repo(), current.key.0, key.0, at.to_owned());
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    repo.set_mfa_in(tx, &from, &mfa::verified(&at)).await?;
                    if provider {
                        repo.set_reauthenticated_in(tx, &from, &at).await?;
                    }
                    repo.rotate_in(tx, &from, &to, &at).await
                })
            })
            .await
            .map_err(|e| match e {
                gw_db::DbError::NotFound => AuthError::Unauthenticated,
                other => other.into(),
            })?;
        self.auth.hub.publish(SessionRevoked::Rotated {
            user_id: current.user.id.clone(),
            from: current.key,
            to: key,
        });
        let absolute_expiry = parse_timestamp(&current.session.absolute_expiry)
            .unwrap_or_else(|| now() + self.auth.sessions.absolute);
        Ok(IssuedSession {
            token,
            key,
            absolute_expiry,
            mfa: MfaState::Satisfied,
        })
    }

    /// End one session.
    pub async fn revoke(&self, user_id: &str, key: SessionKey) -> Result<(), AuthError> {
        if self.repo().delete(&key.0).await? {
            self.auth.hub.publish(SessionRevoked::Session {
                user_id: user_id.to_owned(),
                key,
            });
        }
        Ok(())
    }

    /// End every session of `user_id` except `keep`; returns how many ended.
    pub async fn revoke_user(
        &self,
        user_id: &str,
        keep: Option<SessionKey>,
    ) -> Result<u64, AuthError> {
        let (repo, id) = (self.repo(), user_id.to_owned());
        let count = self
            .db
            .tx(move |tx| {
                Box::pin(async move {
                    repo.delete_for_user_in(tx, &id, keep.as_ref().map(|k| k.0.as_slice()))
                        .await
                })
            })
            .await?;
        self.published_user_revocation(user_id, keep);
        Ok(count)
    }

    /// Publish that every session of `user_id` except `keep` ended, after a transaction
    /// that deleted them through [`SessionRepo::delete_for_user_in`] committed.
    pub fn published_user_revocation(&self, user_id: &str, keep: Option<SessionKey>) {
        self.auth.hub.publish(SessionRevoked::User {
            user_id: user_id.to_owned(),
            keep,
        });
    }

    /// Delete expired sessions; returns how many.
    pub async fn sweep_expired(&self) -> Result<u64, AuthError> {
        let at = now();
        Ok(self
            .repo()
            .delete_expired(&timestamp(at), &timestamp(at - self.auth.sessions.idle))
            .await?)
    }
}

/// The session of the request, or 401; 403 `session_required` for a bearer-token request,
/// which never uses the cookie.
impl FromRequestParts<AppState> for CurrentSession {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        if let Some(current) = parts.extensions.get::<Self>() {
            return Ok(current.clone());
        }
        if super::tokens::has_bearer(&parts.headers) {
            return Err(super::tokens::session_required_error());
        }
        let cookie = state
            .auth
            .sessions
            .cookie
            .read(&parts.headers)
            .ok_or(AuthError::Unauthenticated)?;
        let current = Sessions::new(state.db()?, &state.auth)
            .authenticate(&cookie)
            .await?;
        parts.extensions.insert(current.clone());
        Ok(current)
    }
}

/// The session of the request when there is a valid one.
///
/// Only for `Policy::Public` routes that act on the presented session alone (sign-in
/// replaces it, sign-out ends it). It grants nothing: every other route declares a policy
/// that requires a principal, and the router's guard refuses anonymous callers with 401.
#[derive(Debug, Clone)]
pub struct MaybeSession(pub Option<CurrentSession>);

impl FromRequestParts<AppState> for MaybeSession {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        if super::tokens::has_bearer(&parts.headers) {
            return Ok(Self(None));
        }
        match CurrentSession::from_request_parts(parts, state).await {
            Ok(current) => Ok(Self(Some(current))),
            Err(ApiError::Unauthorized(_)) => Ok(Self(None)),
            Err(other) => Err(other),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(public_url: Option<&str>, cookie_secure: bool) -> CookiePolicy {
        let mut config = ServerConfig::default();
        config.http.public_url = public_url.map(str::to_owned);
        config.security.cookie_secure = cookie_secure;
        CookiePolicy::from_config(&config)
    }

    #[test]
    fn https_public_url_uses_the_host_prefix() {
        let p = policy(Some("https://gw.example.com"), false);
        assert!(p.secure());
        let token = OpaqueToken::generate().unwrap();
        let header = p.issue(&token, Duration::from_secs(60));
        let text = header.to_str().unwrap();
        assert!(text.starts_with("__Host-gw_session="), "{text}");
        assert!(text.contains("; Path=/;") && text.contains("HttpOnly"));
        assert!(text.contains("SameSite=Lax") && text.ends_with("; Secure"));
        assert!(!text.contains("Domain"));
        assert!(header.is_sensitive());
    }

    #[test]
    fn plain_http_public_url_drops_secure() {
        let p = policy(Some("http://127.0.0.1:8080"), true);
        assert!(!p.secure());
        let text = p.clear().to_str().unwrap().to_owned();
        assert!(text.starts_with("gw_session=;") && !text.contains("Secure"));
        assert!(text.contains("Max-Age=0"));
        assert!(policy(None, true).secure());
        assert!(!policy(None, false).secure());
    }

    #[test]
    fn reads_only_the_configured_cookie() {
        let p = policy(Some("https://gw.example.com"), true);
        let mut headers = HeaderMap::new();
        headers.insert(
            COOKIE,
            HeaderValue::from_static("gw_session=plain; __Host-gw_session=abc ; other=1"),
        );
        assert_eq!(p.read(&headers).as_deref(), Some("abc"));
        assert_eq!(
            policy(Some("http://x"), true).read(&headers).as_deref(),
            Some("plain")
        );
    }
}
