//! Sign-in through external identity providers: generic OIDC (`OpenID` Connect), Google,
//! Discord and Spotify.
//!
//! The flow is the authorization code grant with PKCE (S256). Starting a sign-in stores a
//! single-use row under the SHA-256 of a random `state`, bound to the SHA-256 of a random
//! browser cookie; the PKCE verifier and the OIDC nonce are derived from that cookie and the
//! state, so the database never holds them. The callback takes the row once, checks the
//! binding, exchanges the code and, for OIDC providers, validates the ID token (signature
//! through a cached JWKS, issuer, audience, expiry and nonce).
//!
//! Accounts are linked on (provider, issuer, subject). An unlinked identity is refused unless
//! the provider allows auto-provisioning and the provider says the email address is
//! verified and no account uses it; email addresses never link an identity to an existing
//! account. A provider trusted for MFA whose token carries a matching `amr` or `acr` creates
//! a session that counts as a fresh second factor. Group-to-role mappings are applied at
//! each sign-in through the grant cache, never by ending sessions.
//!
//! Every outbound request goes through the SSRF-guarded [`gw_common::net`] client.

pub mod discord;
pub mod flow;
pub mod idtoken;
pub mod providers;
pub mod spotify;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use aws_lc_rs::hmac;
use axum::http::StatusCode;
use gw_common::net::{HostAllowlist, NetClient, NetClientBuilder, NetError, SharedAllowlist};

use crate::error::ApiError;
use crate::settings::{SettingDef, Settings, SettingsRegistry};

/// The setting that hides the local sign-in form.
pub const SSO_ONLY: &str = "auth.sso_only";
/// The setting naming private hosts the server may contact.
pub const ALLOWED_PRIVATE_HOSTS: &str = "net.allowed_private_hosts";
/// How long a started sign-in stays valid.
pub const PREAUTH_TTL: Duration = Duration::from_mins(10);
/// How recent a provider re-authentication must be to count for step-up.
pub const REAUTH_MAX_AGE: Duration = Duration::from_mins(5);
/// Largest provider response read (discovery, JWKS, token, profile).
pub const MAX_RESPONSE_BYTES: usize = 256 * 1024;
/// How long discovery documents and key sets are reused.
pub const METADATA_TTL: Duration = Duration::from_hours(1);
/// Shortest time between two key-set fetches triggered by an unknown key id.
pub const JWKS_REFRESH_COOLDOWN: Duration = Duration::from_secs(30);
/// Error code of the sign-in form while SSO-only mode is on.
pub const SSO_ONLY_CODE: &str = "sso_only";
/// Error code of a callback whose state is unknown, used, expired or not bound to the
/// browser.
pub const STATE_INVALID: &str = "oidc_state_invalid";

/// Add the identity-provider settings.
pub fn register_settings(registry: &mut SettingsRegistry) {
    registry.add(
        SettingDef::boolean(
            SSO_ONLY,
            false,
            "Hide the local sign-in form; Admins can still sign in locally from /login?local=1",
        )
        .admin_only(),
    );
}

/// Whether SSO-only mode is on. Missing runtime settings count as off.
pub fn sso_only(settings: Option<&Settings>) -> bool {
    settings.is_some_and(|s| s.get::<bool>(SSO_ONLY).unwrap_or(false))
}

/// A provider identity after the provider vouched for it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Identity {
    /// Issuer the subject belongs to.
    pub issuer: String,
    /// The provider's stable user id.
    pub subject: String,
    /// Email address, as the provider reports it.
    pub email: Option<String>,
    /// The provider says the email address is verified.
    pub email_verified: bool,
    /// Preferred username for a new account.
    pub username: Option<String>,
    /// Display name for a new account.
    pub display_name: Option<String>,
    /// Address of the provider's profile picture (the `picture` claim), for a new account's
    /// avatar.
    pub picture: Option<String>,
    /// Groups, for the role mapping.
    pub groups: Vec<String>,
    /// Authentication methods (`amr`).
    pub amr: Vec<String>,
    /// Authentication context class (`acr`).
    pub acr: Option<String>,
    /// When the user last authenticated at the provider (`auth_time`, Unix seconds).
    pub auth_time: Option<i64>,
}

/// Why a sign-in through a provider failed. [`OidcError::reason`] is the stable code the
/// sign-in page receives; details are logged, never shown.
#[derive(Debug, thiserror::Error)]
pub enum OidcError {
    /// The state is unknown, used, expired or not bound to this browser.
    #[error("the sign-in link is invalid or expired; start again")]
    StateInvalid,
    /// No enabled provider with that name.
    #[error("no such sign-in provider")]
    UnknownProvider,
    /// `http.public_url` is needed for the redirect URI.
    #[error("set http.public_url before using sign-in providers")]
    PublicUrlMissing,
    /// The provider reported an error or the user cancelled.
    #[error("the provider did not complete the sign-in")]
    ProviderDenied,
    /// The provider could not be reached or answered something unusable.
    #[error("the provider is unavailable: {0}")]
    ProviderUnavailable(String),
    /// The token or profile failed validation.
    #[error("the provider's answer was rejected: {0}")]
    Rejected(String),
    /// The identity is not linked to an account.
    #[error("this identity is not linked to an account")]
    NotLinked,
    /// The identity is linked to another account.
    #[error("this identity is linked to another account")]
    IdentityInUse,
    /// The account is disabled.
    #[error("the account is disabled")]
    AccountDisabled,
    /// The browser session changed since the flow started.
    #[error("the session changed; start again")]
    SessionMismatch,
    /// The provider cannot be made to sign the user in again.
    #[error("this provider cannot confirm a sign-in again")]
    ReauthUnsupported,
    /// Anything else.
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

impl OidcError {
    /// Stable code for the sign-in page.
    pub fn reason(&self) -> &'static str {
        match self {
            Self::StateInvalid => STATE_INVALID,
            Self::UnknownProvider => "unknown_provider",
            Self::PublicUrlMissing => "public_url_missing",
            Self::ProviderDenied => "provider_denied",
            Self::ProviderUnavailable(_) => "provider_unavailable",
            Self::Rejected(_) => "token_rejected",
            Self::NotLinked => "not_linked",
            Self::IdentityInUse => "identity_in_use",
            Self::AccountDisabled => "account_disabled",
            Self::SessionMismatch => "session_mismatch",
            Self::ReauthUnsupported => "reauth_unsupported",
            Self::Internal(_) => "internal",
        }
    }

    /// A transport failure of a provider request.
    pub fn net(error: &NetError) -> Self {
        Self::ProviderUnavailable(error.to_string())
    }
}

impl From<gw_db::DbError> for OidcError {
    fn from(error: gw_db::DbError) -> Self {
        Self::Internal(error.into())
    }
}

impl From<crate::auth::AuthError> for OidcError {
    fn from(error: crate::auth::AuthError) -> Self {
        Self::Internal(anyhow::anyhow!(error))
    }
}

impl From<OidcError> for ApiError {
    fn from(error: OidcError) -> Self {
        let (status, code) = match &error {
            OidcError::StateInvalid => (StatusCode::BAD_REQUEST, STATE_INVALID),
            OidcError::UnknownProvider => return ApiError::not_found("no such sign-in provider"),
            OidcError::PublicUrlMissing => (StatusCode::CONFLICT, "public_url_missing"),
            OidcError::Internal(_) => return ApiError::Internal(anyhow::anyhow!(error)),
            OidcError::ProviderUnavailable(_) => (StatusCode::BAD_GATEWAY, "provider_unavailable"),
            _ => (StatusCode::BAD_REQUEST, error.reason()),
        };
        let message = match &error {
            OidcError::ProviderUnavailable(_) => "the provider is unavailable".to_owned(),
            other => other.to_string(),
        };
        ApiError::Coded {
            status,
            code,
            message,
        }
    }
}

type Cached<T> = Mutex<HashMap<String, (Instant, Arc<T>)>>;

/// Process-wide identity-provider state: the outbound client and the metadata caches.
pub struct OidcState {
    allowlist: SharedAllowlist,
    builder: Mutex<Option<NetClientBuilder>>,
    client: OnceLock<NetClient>,
    discovery: Cached<idtoken::Discovery>,
    jwks: Cached<jsonwebtoken::jwk::JwkSet>,
    jwks_cooldown: Duration,
}

impl std::fmt::Debug for OidcState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OidcState").finish_non_exhaustive()
    }
}

impl Default for OidcState {
    fn default() -> Self {
        let allowlist = SharedAllowlist::default();
        Self::with_client(NetClientBuilder::new(allowlist.clone()), allowlist)
    }
}

impl OidcState {
    /// State whose outbound client comes from `builder`, which must vet against
    /// `allowlist`; tests use it to resolve names through a stub.
    pub fn with_client(builder: NetClientBuilder, allowlist: SharedAllowlist) -> Self {
        Self {
            allowlist,
            builder: Mutex::new(Some(builder)),
            client: OnceLock::new(),
            discovery: Mutex::new(HashMap::new()),
            jwks: Mutex::new(HashMap::new()),
            jwks_cooldown: JWKS_REFRESH_COOLDOWN,
        }
    }

    /// Allow a key-set refresh for an unknown key id after `cooldown` instead of the default.
    #[must_use]
    pub fn with_jwks_cooldown(mut self, cooldown: Duration) -> Self {
        self.jwks_cooldown = cooldown;
        self
    }

    /// The outbound client, with the allowlist brought up to date from `settings`.
    pub fn client(&self, settings: Option<&Settings>) -> Result<NetClient, OidcError> {
        let entries: Vec<String> = settings
            .and_then(|s| s.get::<Vec<String>>(ALLOWED_PRIVATE_HOSTS).ok())
            .unwrap_or_default();
        let (list, _) = HostAllowlist::parse(&entries);
        if *self.allowlist.get() != list {
            self.allowlist.set(list);
        }
        if let Some(client) = self.client.get() {
            return Ok(client.clone());
        }
        let builder = self
            .builder
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or_else(|| anyhow::anyhow!("no outbound client builder"))?;
        // A provider never needs a redirect on the token, key set or discovery requests, and
        // following one would resend the client secret, code and verifier.
        let client = builder
            .max_redirects(0)
            .build()
            .map_err(|e| OidcError::Internal(anyhow::anyhow!(e)))?;
        Ok(self.client.get_or_init(|| client).clone())
    }

    /// The current allowlist.
    pub fn allowlist(&self) -> Arc<HostAllowlist> {
        self.allowlist.get()
    }

    fn cached<T>(cache: &Cached<T>, key: &str, ttl: Duration) -> Option<(Instant, Arc<T>)> {
        let entries = cache.lock().unwrap_or_else(PoisonError::into_inner);
        entries
            .get(key)
            .filter(|(at, _)| at.elapsed() < ttl)
            .map(|(at, value)| (*at, Arc::clone(value)))
    }

    fn store<T>(cache: &Cached<T>, key: &str, value: Arc<T>) {
        let mut entries = cache.lock().unwrap_or_else(PoisonError::into_inner);
        if entries.len() >= 256 {
            entries.clear();
        }
        entries.insert(key.to_owned(), (Instant::now(), value));
    }

    /// Forget cached metadata of `issuer` and its key set, after its settings changed.
    pub fn forget(&self, issuer: &str) {
        let removed = self
            .discovery
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(issuer);
        if let Some((_, discovery)) = removed {
            self.jwks
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&discovery.jwks_uri);
        }
    }
}

/// Unpadded base64url, as PKCE and JOSE use it.
pub fn b64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..=chunk.len() {
            let index = (n >> (18 - 6 * i)) & 0x3f;
            out.push(char::from(ALPHABET[index as usize]));
        }
    }
    out
}

/// HMAC-SHA-256 of `parts` under `key`.
pub(crate) fn mac(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let key = hmac::Key::new(hmac::HMAC_SHA256, key);
    let mut context = hmac::Context::with_key(&key);
    for part in parts {
        context.update(part);
    }
    let mut out = [0_u8; 32];
    out.copy_from_slice(context.sign().as_ref());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64url_matches_rfc_4648() {
        for (input, expected) in [
            ("", ""),
            ("f", "Zg"),
            ("fo", "Zm8"),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg"),
            ("fooba", "Zm9vYmE"),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(b64url(input.as_bytes()), expected);
        }
        assert_eq!(b64url(&[0xfb, 0xff]), "-_8");
    }
}
