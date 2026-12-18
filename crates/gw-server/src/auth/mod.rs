//! Local accounts, sessions, CSRF protection, sign-in throttling and first-run setup.
//!
//! [`AuthState`] holds the process-wide pieces (hasher, throttle, cookie and CSRF policy,
//! revocation hub, audit sink). Operations that touch the database are short-lived services
//! built per call over a [`Db`]: [`accounts::Accounts`], [`session::Sessions`] and
//! [`setup::Setup`].

pub mod accounts;
pub mod csrf;
pub mod password;
pub mod session;
pub mod setup;
pub mod throttle;

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use aws_lc_rs::digest;
use gw_db::{Db, DbError};
use time::OffsetDateTime;
use zeroize::Zeroizing;

use crate::audit::{AuditEvent, AuditSink, LogAuditSink};
use crate::config::ServerConfig;
use crate::error::ApiError;

use csrf::CsrfPolicy;
use password::{PasswordParams, Passwords};
use session::{CookiePolicy, SessionHub, SessionPolicy};
use setup::SetupToken;
use throttle::Throttle;

/// How often expired sessions are swept from the database.
const SESSION_SWEEP_INTERVAL: Duration = Duration::from_mins(15);

/// Failure of an authentication operation. Converts to the API error with the matching status.
#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    /// Wrong username or password. Deliberately says nothing about which.
    #[error("invalid username or password")]
    InvalidCredentials,
    /// No valid session.
    #[error("authentication required")]
    Unauthenticated,
    /// Authenticated but not allowed.
    #[error("{0}")]
    Forbidden(&'static str),
    /// Too many attempts; retry after the given time.
    #[error("too many attempts")]
    Throttled {
        /// Time until the next attempt is accepted.
        retry_after: Duration,
    },
    /// Input fails validation.
    #[error("{0}")]
    Invalid(String),
    /// The addressed account does not exist.
    #[error("not found")]
    NotFound,
    /// The request conflicts with the current state.
    #[error("{0}")]
    Conflict(&'static str),
    /// The change would leave no enabled Admin.
    #[error("this would leave no enabled Admin")]
    LastAdmin,
    /// The database failed.
    #[error(transparent)]
    Db(#[from] DbError),
    /// Any other failure, such as a hashing task that panicked.
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

impl From<AuthError> for ApiError {
    fn from(error: AuthError) -> Self {
        match error {
            AuthError::InvalidCredentials | AuthError::Unauthenticated => {
                Self::Unauthorized(error.to_string())
            }
            AuthError::Forbidden(msg) => Self::Forbidden(msg.to_owned()),
            AuthError::Throttled { retry_after } => Self::RateLimited {
                retry_after_secs: Some(retry_after.as_secs().max(1)),
            },
            AuthError::Invalid(msg) => Self::Validation(msg),
            AuthError::NotFound => Self::not_found("not found"),
            AuthError::Conflict(msg) => Self::Conflict(msg.to_owned()),
            AuthError::LastAdmin => crate::rbac::last_admin_error(),
            AuthError::Db(e) => Self::internal(e),
            AuthError::Internal(e) => Self::Internal(e),
        }
    }
}

/// Process-wide authentication state, shared by every request through `AppState`.
#[derive(Debug)]
pub struct AuthState {
    /// Argon2id hashing with bounded concurrency.
    pub passwords: Passwords,
    /// Per-IP and per-account attempt limits.
    pub throttle: Throttle,
    /// Session lifetimes and the cookie.
    pub sessions: SessionPolicy,
    /// Session revocation notifications.
    pub hub: SessionHub,
    /// Rules for state-changing requests.
    pub csrf: CsrfPolicy,
    /// Location of the first-run setup token.
    pub setup: SetupToken,
    /// Where audit events go.
    pub audit: Arc<dyn AuditSink>,
    /// `http.public_url`, for links.
    pub public_url: Option<String>,
}

impl AuthState {
    /// Build the state for `config`, recording audit events to the server log.
    pub fn new(config: &ServerConfig) -> Self {
        Self::with_audit(config, Arc::new(LogAuditSink))
    }

    /// Build the state for `config` with a specific audit sink.
    pub fn with_audit(config: &ServerConfig, audit: Arc<dyn AuditSink>) -> Self {
        let security = &config.security;
        let cookie = CookiePolicy::from_config(config);
        Self {
            passwords: Passwords::new(
                PasswordParams {
                    memory_kib: security.password_memory_kib,
                    iterations: security.password_iterations,
                    parallelism: security.password_parallelism,
                },
                security.password_hash_concurrency,
            ),
            throttle: Throttle::default(),
            sessions: SessionPolicy {
                idle: Duration::from_secs(u64::from(security.session_idle_minutes) * 60),
                absolute: Duration::from_secs(u64::from(security.session_absolute_hours) * 3600),
                cookie,
            },
            hub: SessionHub::new(),
            csrf: CsrfPolicy::new(config.http.public_url.as_deref()),
            setup: SetupToken::new(&config.paths.data_dir),
            audit,
            public_url: config.http.public_url.clone(),
        }
    }

    /// Record an audit event.
    pub fn audit(&self, event: AuditEvent) {
        self.audit.record(event);
    }

    /// Start-up work: issue the setup token when no admin was set up yet and precompute the
    /// hash used for unknown accounts.
    pub async fn start(&self, db: &Db) -> anyhow::Result<()> {
        setup::Setup::new(db, self).on_startup().await?;
        self.passwords.warm_up().await;
        Ok(())
    }

    /// Sweep expired sessions periodically until `shutdown` fires.
    pub fn spawn_session_sweeper(
        self: &Arc<Self>,
        db: Db,
        shutdown: tokio_util::sync::CancellationToken,
    ) {
        let auth = Arc::clone(self);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(SESSION_SWEEP_INTERVAL);
            loop {
                tokio::select! {
                    () = shutdown.cancelled() => break,
                    _ = tick.tick() => {
                        match session::Sessions::new(&db, &auth).sweep_expired().await {
                            Ok(0) => {}
                            Ok(n) => tracing::debug!(count = n, "expired sessions removed"),
                            Err(error) => tracing::warn!(%error, "session sweep failed"),
                        }
                    }
                }
            }
        });
    }
}

/// Fixed-width UTC timestamp text (`YYYY-MM-DDTHH:MM:SS.mmmZ`), matching the database
/// defaults so stored values compare correctly as strings.
pub fn timestamp(at: OffsetDateTime) -> String {
    let at = at.to_offset(time::UtcOffset::UTC);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        at.year(),
        u8::from(at.month()),
        at.day(),
        at.hour(),
        at.minute(),
        at.second(),
        at.millisecond()
    )
}

/// Parse a value written by [`timestamp`].
pub fn parse_timestamp(text: &str) -> Option<OffsetDateTime> {
    let b = text.as_bytes();
    if b.len() != 24 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[23] != b'Z' {
        return None;
    }
    let num = |range: std::ops::Range<usize>| text.get(range)?.parse::<u16>().ok();
    let month = time::Month::try_from(u8::try_from(num(5..7)?).ok()?).ok()?;
    let date = time::Date::from_calendar_date(
        i32::from(num(0..4)?),
        month,
        u8::try_from(num(8..10)?).ok()?,
    )
    .ok()?;
    let clock = time::Time::from_hms_milli(
        u8::try_from(num(11..13)?).ok()?,
        u8::try_from(num(14..16)?).ok()?,
        u8::try_from(num(17..19)?).ok()?,
        num(20..23)?,
    )
    .ok()?;
    Some(time::PrimitiveDateTime::new(date, clock).assume_utc())
}

/// The current time.
pub fn now() -> OffsetDateTime {
    OffsetDateTime::now_utc()
}

/// Fill `dest` from the operating system's CSPRNG.
///
/// Tokens and salts come from the OS rather than `aws_lc_rs::rand`: AWS-LC keeps a DRBG per
/// thread, and on Windows (aws-lc-sys 0.48.0) many threads that used it exiting at once can
/// terminate the process with `STATUS_STACK_BUFFER_OVERRUN`. Hashing runs on the blocking
/// pool, whose threads exit when idle, so it must not leave that per-thread state behind.
pub fn fill_random(dest: &mut [u8]) -> Result<(), AuthError> {
    getrandom::fill(dest)
        .map_err(|e| AuthError::Internal(anyhow::anyhow!("random generator failed: {e}")))
}

/// A 256-bit random secret handed to a client (session id, setup or reset token). Only its
/// SHA-256 is stored; the value is zeroed on drop and never printed by `Debug`.
pub struct OpaqueToken(Zeroizing<[u8; 32]>);

impl OpaqueToken {
    /// A new random token.
    pub fn generate() -> Result<Self, AuthError> {
        let mut bytes = Zeroizing::new([0_u8; 32]);
        fill_random(bytes.as_mut_slice())?;
        Ok(Self(bytes))
    }

    /// Parse the 64-character lowercase or uppercase hex form; `None` for anything else.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.as_bytes();
        if text.len() != 64 {
            return None;
        }
        let mut bytes = Zeroizing::new([0_u8; 32]);
        let (pairs, _) = text.as_chunks::<2>();
        for (out, [high, low]) in bytes.iter_mut().zip(pairs) {
            *out = (hex_digit(*high)? << 4) | hex_digit(*low)?;
        }
        Some(Self(bytes))
    }

    /// The hex form given to the client.
    pub fn to_hex(&self) -> Zeroizing<String> {
        Zeroizing::new(hex(self.0.as_slice()))
    }

    /// SHA-256 of the raw bytes, the only form that is stored.
    pub fn hash(&self) -> [u8; 32] {
        sha256(self.0.as_slice())
    }
}

impl fmt::Debug for OpaqueToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OpaqueToken([redacted])")
    }
}

/// SHA-256 of `data`.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut out = [0_u8; 32];
    out.copy_from_slice(digest::digest(&digest::SHA256, data).as_ref());
    out
}

/// Lowercase hex of `bytes`.
pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 0x0f)]));
    }
    out
}

fn hex_digit(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_is_fixed_width_and_ordered() {
        let a = OffsetDateTime::from_unix_timestamp(1_767_225_600).unwrap();
        let b = a + time::Duration::milliseconds(5);
        assert_eq!(timestamp(a), "2026-01-01T00:00:00.000Z");
        assert_eq!(timestamp(b), "2026-01-01T00:00:00.005Z");
        assert!(timestamp(a) < timestamp(b));
        assert_eq!(parse_timestamp(&timestamp(b)), Some(b));
        assert_eq!(parse_timestamp("2026-13-01T00:00:00.000Z"), None);
        assert_eq!(parse_timestamp("2026-01-01 00:00:00"), None);
    }

    #[test]
    fn token_round_trips_and_rejects_bad_text() {
        let token = OpaqueToken::generate().unwrap();
        let text = token.to_hex();
        let parsed = OpaqueToken::parse(&text).unwrap();
        assert_eq!(parsed.hash(), token.hash());
        assert_ne!(token.hash().as_slice(), &*token.0);
        assert!(OpaqueToken::parse("abc").is_none());
        assert!(OpaqueToken::parse(&"g".repeat(64)).is_none());
        assert!(!format!("{token:?}").contains(&text[..8]));
    }
}
