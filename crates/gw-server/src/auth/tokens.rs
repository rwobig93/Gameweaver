//! API tokens: scoped, expiring credentials for scripts and service accounts.
//!
//! A token reads `gw_<id>_<secret>`: `id` is 8 base62 characters used for lookup, `secret`
//! is 43 base62 characters (256 bits) from the OS generator. Only the SHA-256 of the whole
//! text is stored and compared in constant time; the text is shown once, at creation.
//!
//! A request authenticates with a token through `Authorization: Bearer <token>`. It acts as
//! the token's owner with the owner's current grants (through the grant cache, so changes
//! apply live) limited to the token's scopes. Bearer requests are not cookie-based, so they
//! need no CSRF header; a request that sends both a bearer token and the session cookie is
//! refused, so a cookie can never ride along on a request that skipped the CSRF check.
//! Failed attempts are limited per client address and never lock the owner's account.

use std::collections::BTreeSet;
use std::fmt;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::http::{HeaderMap, StatusCode, header::AUTHORIZATION};
use gw_db::repo::api_tokens::{ApiTokenRepo, ApiTokenRow, SqlApiTokenRepo};
use gw_db::repo::users::{SqlUserRepo, UserRepo, UserRow};
use gw_db::{Db, DbError};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::session::CurrentSession;
use super::stepup::{OperationGroup, require_fresh_mfa};
use super::throttle::Scope;
use super::{fill_random, now, sha256, timestamp};
use crate::app::AppState;
use crate::audit::{AuditActor, AuditEvent, AuditOutcome};
use crate::error::ApiError;
use crate::rbac::Authz;
use crate::rbac::catalog::{Verb, VerbSet};
use crate::rbac::manage::{Rbac, audit_actor};

/// Start of every token; secret scanners match `gw_[0-9A-Za-z]{8}_[0-9A-Za-z]{43}`.
pub const TOKEN_PREFIX: &str = "gw_";
/// Characters of the lookup id.
pub const ID_CHARS: usize = 8;
/// Characters of the secret part.
pub const SECRET_CHARS: usize = 43;
/// Length of a whole token.
pub const TOKEN_CHARS: usize = TOKEN_PREFIX.len() + ID_CHARS + 1 + SECRET_CHARS;
/// Lifetime when the request names none.
pub const DEFAULT_LIFETIME_DAYS: u32 = 90;
/// Longest lifetime.
pub const MAX_LIFETIME_DAYS: u32 = 365;
/// Tokens an account may hold that are neither revoked nor expired.
pub const MAX_ACTIVE_TOKENS: i64 = 50;
/// Error code of a route that needs a browser session but got a bearer token.
pub const SESSION_REQUIRED: &str = "session_required";
/// Error code of a request that sends both a bearer token and the session cookie.
pub const AMBIGUOUS_CREDENTIALS: &str = "ambiguous_credentials";
/// Error code of an account that holds [`MAX_ACTIVE_TOKENS`] already.
pub const TOKEN_LIMIT: &str = "token_limit";
/// Warning code of a token that keeps the owner's Admin role.
pub const TOKEN_FULL_ACCESS: &str = "token_full_access";
const TOKEN_FULL_ACCESS_MESSAGE: &str = "This token has full administrator access. If it leaks, whoever holds it has full control of this server and every connected host. Prefer a token with only the scopes it needs, or a service account with a scoped role for automation.";

const BASE62: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
/// Largest multiple of 62 that fits a byte; bytes at or above it are discarded so every
/// character is equally likely.
const UNBIASED_BELOW: u8 = 248;
const MAX_NAME: usize = 64;
/// `last_used_at` is rewritten at most this often per token.
const TOUCH_INTERVAL: Duration = Duration::from_secs(60);
/// Attempts to find an unused id before giving up.
const ID_ATTEMPTS: usize = 4;

/// The 403 `session_required` refusal.
pub fn session_required_error() -> ApiError {
    ApiError::Coded {
        status: StatusCode::FORBIDDEN,
        code: SESSION_REQUIRED,
        message: "this action needs a signed-in browser session; API tokens cannot do it".into(),
    }
}

/// The 400 `ambiguous_credentials` refusal.
pub fn ambiguous_credentials_error() -> ApiError {
    ApiError::Coded {
        status: StatusCode::BAD_REQUEST,
        code: AMBIGUOUS_CREDENTIALS,
        message: "send either a bearer token or the session cookie, not both".into(),
    }
}

fn invalid_token() -> ApiError {
    ApiError::Unauthorized("invalid or expired API token".into())
}

/// The credential of an `Authorization: Bearer` header, when the request has one.
///
/// Other schemes are ignored, so a reverse proxy's own `Basic` authentication does not
/// interfere. A bearer header without a usable value, or more than one bearer header, yields
/// an empty credential, which never authenticates.
pub fn bearer_credential(headers: &HeaderMap) -> Option<&str> {
    let mut found = None;
    for value in headers.get_all(AUTHORIZATION) {
        let bytes = value.as_bytes();
        let scheme = bytes
            .get(..6)
            .is_some_and(|s| s.eq_ignore_ascii_case(b"bearer"));
        if !scheme || bytes.get(6).is_some_and(|b| *b != b' ') {
            continue;
        }
        if found.is_some() {
            return Some("");
        }
        let rest = bytes.get(6..).unwrap_or_default();
        found = Some(std::str::from_utf8(rest).map_or("", str::trim));
    }
    found
}

/// Whether the request carries an `Authorization: Bearer` header.
pub fn has_bearer(headers: &HeaderMap) -> bool {
    bearer_credential(headers).is_some()
}

/// The browser session of `authz`, or 403 `session_required` for a token principal.
pub fn require_session(authz: &Authz) -> Result<&CurrentSession, ApiError> {
    authz.session.as_ref().ok_or_else(session_required_error)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    aws_lc_rs::constant_time::verify_slices_are_equal(a, b).is_ok()
}

fn push_random_base62(out: &mut String, count: usize) -> Result<(), ApiError> {
    let mut pool = Zeroizing::new([0_u8; 64]);
    let target = out.len() + count;
    while out.len() < target {
        fill_random(pool.as_mut_slice()).map_err(ApiError::from)?;
        for byte in pool.iter().filter(|b| **b < UNBIASED_BELOW) {
            if out.len() == target {
                break;
            }
            out.push(char::from(BASE62[usize::from(*byte % 62)]));
        }
    }
    Ok(())
}

fn is_base62(text: &str) -> bool {
    text.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// A whole token. Zeroed on drop and never printed by `Debug`.
pub struct TokenSecret(Zeroizing<String>);

impl TokenSecret {
    /// A new random token.
    pub fn generate() -> Result<Self, ApiError> {
        let mut text = Zeroizing::new(String::with_capacity(TOKEN_CHARS));
        text.push_str(TOKEN_PREFIX);
        push_random_base62(&mut text, ID_CHARS)?;
        text.push('_');
        push_random_base62(&mut text, SECRET_CHARS)?;
        Ok(Self(text))
    }

    /// Parse the text a client sent; `None` unless it has the exact token shape.
    pub fn parse(text: &str) -> Option<Self> {
        let rest = text.strip_prefix(TOKEN_PREFIX)?;
        let (id, secret) = rest.split_once('_')?;
        let valid = text.len() == TOKEN_CHARS
            && id.len() == ID_CHARS
            && secret.len() == SECRET_CHARS
            && is_base62(id)
            && is_base62(secret);
        valid.then(|| Self(Zeroizing::new(text.to_owned())))
    }

    /// The public lookup id.
    pub fn id(&self) -> &str {
        let start = TOKEN_PREFIX.len();
        self.0.get(start..start + ID_CHARS).unwrap_or_default()
    }

    /// SHA-256 of the whole text, the only form that is stored.
    pub fn hash(&self) -> [u8; 32] {
        sha256(self.0.as_bytes())
    }

    /// The text, to show once.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for TokenSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TokenSecret([redacted])")
    }
}

/// Body that creates a token.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewToken {
    /// Label, 1 to 64 characters.
    pub name: String,
    /// Verbs the token may use; each must be held by the account the token acts as.
    pub scopes: Vec<String>,
    /// Lifetime in days, 1 to 365; 90 when omitted.
    #[serde(default)]
    pub expires_in_days: Option<u32>,
}

/// Where a token stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TokenStatus {
    /// Usable.
    Active,
    /// Past its expiry.
    Expired,
    /// Revoked.
    Revoked,
}

/// A token as listed; never contains the token text.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct TokenView {
    /// Public id, also the 8 characters after `gw_` in the token.
    pub id: String,
    /// Label.
    pub name: String,
    /// Verbs the token may use.
    pub scopes: Vec<String>,
    /// Account that created it.
    #[schema(required = true)]
    pub created_by: Option<String>,
    /// Creation time.
    pub created_at: String,
    /// The token is refused from this time.
    pub expires_at: String,
    /// Last use, updated at most once a minute.
    #[schema(required = true)]
    pub last_used_at: Option<String>,
    /// Client address of the last use.
    #[schema(required = true)]
    pub last_used_ip: Option<String>,
    /// Revocation time.
    #[schema(required = true)]
    pub revoked_at: Option<String>,
    /// Where the token stands now.
    pub status: TokenStatus,
    /// The token has full administrator access: its scopes cover every permission and its
    /// owner currently holds the Admin role.
    pub admin_level: bool,
}

impl TokenView {
    fn new(row: ApiTokenRow, at: &str, admin_level: bool) -> Self {
        let status = if row.revoked_at.is_some() {
            TokenStatus::Revoked
        } else if row.expires_at.as_str() <= at {
            TokenStatus::Expired
        } else {
            TokenStatus::Active
        };
        Self {
            id: row.id,
            name: row.name,
            scopes: row.scopes,
            created_by: row.created_by,
            created_at: row.created_at,
            expires_at: row.expires_at,
            last_used_at: row.last_used_at,
            last_used_ip: row.last_used_ip,
            revoked_at: row.revoked_at,
            status,
            admin_level,
        }
    }
}

/// A caution about a token, shown to whoever creates it.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct TokenWarning {
    /// Stable machine-readable code.
    pub code: &'static str,
    /// Text to show to the person creating the token.
    pub message: &'static str,
}

/// A token just created: its details and, once, its text.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct CreatedToken {
    /// The stored details.
    pub token: TokenView,
    /// The token text; shown only in this response.
    #[schema(format = Password)]
    pub value: String,
    /// Cautions about this token; empty when there are none.
    pub warnings: Vec<TokenWarning>,
}

fn clean_name(raw: &str) -> Result<String, ApiError> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME || name.chars().any(char::is_control) {
        return Err(ApiError::Validation(format!(
            "the token name must be 1 to {MAX_NAME} characters without control characters"
        )));
    }
    Ok(name.to_owned())
}

fn parse_scopes(texts: &[String]) -> Result<VerbSet, ApiError> {
    if texts.is_empty() {
        return Err(ApiError::Validation(
            "a token needs at least one scope".into(),
        ));
    }
    if texts.len() > Verb::ALL.len() {
        return Err(ApiError::Validation("too many scopes".into()));
    }
    texts
        .iter()
        .map(|t| {
            Verb::parse(t.trim())
                .ok_or_else(|| ApiError::Validation(format!("unknown permission `{}`", t.trim())))
        })
        .collect()
}

fn names(verbs: &VerbSet) -> Vec<String> {
    verbs.iter().map(|v| v.as_str().to_owned()).collect()
}

/// Token operations for one request.
#[derive(Debug)]
pub struct ApiTokens<'a> {
    state: &'a AppState,
    db: &'a Db,
}

impl<'a> ApiTokens<'a> {
    /// Operations on the state's database.
    pub fn new(state: &'a AppState) -> Result<Self, ApiError> {
        Ok(Self {
            state,
            db: state.db()?,
        })
    }

    fn repo(&self) -> SqlApiTokenRepo {
        SqlApiTokenRepo::new(self.db.clone())
    }

    /// Resolve the bearer `credential` sent from `ip` to its owner, limited to its scopes.
    ///
    /// 429 while the address is backing off; 401 for anything that is not a live token of
    /// an enabled account. Unknown and malformed tokens count against the address; revoked
    /// and expired ones do not, since their sender held a real token.
    pub async fn authenticate(&self, credential: &str, ip: IpAddr) -> Result<Authz, ApiError> {
        let throttle = &self.state.auth.throttle;
        throttle
            .check_ip(Scope::Token, ip)
            .map_err(|retry_after| ApiError::RateLimited {
                retry_after_secs: Some(retry_after.as_secs().max(1)),
            })?;
        let refuse = |id: Option<&str>, reason: &str, counts: bool| {
            if counts {
                throttle.fail_ip(Scope::Token, ip);
            }
            let mut event = AuditEvent::new("token.auth", AuditActor::Anonymous)
                .outcome(AuditOutcome::Denied)
                .ip(ip)
                .summary(reason.to_owned());
            if let Some(id) = id {
                event = event.target("token", id);
            }
            self.state.auth.audit(event);
            invalid_token()
        };
        let Some(secret) = TokenSecret::parse(credential) else {
            return Err(refuse(None, "malformed token", true));
        };
        let row = self
            .repo()
            .get(secret.id())
            .await
            .map_err(ApiError::internal)?;
        let Some(row) = row.filter(|r| constant_time_eq(&r.token_hash, &secret.hash())) else {
            return Err(refuse(None, "unknown token", true));
        };
        let at = now();
        let at_text = timestamp(at);
        if row.revoked_at.is_some() {
            return Err(refuse(Some(&row.id), "revoked token", false));
        }
        if row.expires_at <= at_text {
            return Err(refuse(Some(&row.id), "expired token", false));
        }
        let owner = match SqlUserRepo::new(self.db.clone()).get(&row.user_id).await {
            Ok(owner) => owner,
            Err(DbError::NotFound) => return Err(refuse(Some(&row.id), "owner missing", false)),
            Err(other) => return Err(ApiError::internal(other)),
        };
        if owner.disabled {
            return Err(refuse(Some(&row.id), "owner disabled", false));
        }
        let stale_before = timestamp(at - TOUCH_INTERVAL);
        if row
            .last_used_at
            .as_deref()
            .is_none_or(|used| used < stale_before.as_str())
            && let Err(error) = self
                .repo()
                .touch(&row.id, &at_text, &ip.to_string(), &stale_before)
                .await
        {
            tracing::warn!(token_id = %row.id, %error, "cannot record API token use");
        }
        let grants = self
            .state
            .rbac
            .cache
            .get_or_load(self.db, &owner.id)
            .await
            .map_err(ApiError::internal)?;
        let scopes: VerbSet = row.scopes.iter().filter_map(|v| Verb::parse(v)).collect();
        Ok(Authz::for_user(
            &owner,
            Arc::new(grants.restricted_to(&scopes)),
        ))
    }

    /// Every token of `owner_id`, newest first.
    pub async fn list(&self, owner_id: &str) -> Result<Vec<TokenView>, ApiError> {
        let at = timestamp(now());
        let rows = self
            .repo()
            .list_for_user(owner_id)
            .await
            .map_err(ApiError::internal)?;
        let grants = self
            .state
            .rbac
            .cache
            .get_or_load(self.db, owner_id)
            .await
            .map_err(ApiError::internal)?;
        Ok(rows
            .into_iter()
            .map(|row| {
                let scopes: VerbSet = row.scopes.iter().filter_map(|v| Verb::parse(v)).collect();
                let admin_level = grants.keeps_admin_under(&scopes);
                TokenView::new(row, &at, admin_level)
            })
            .collect())
    }

    /// Mint a token for account `owner_id`, as `authz`.
    ///
    /// Needs a browser session (a token cannot mint tokens), passes the grant ceiling for an
    /// action on the owner (an actor whose verbs are not a superset of the owner's gets 403
    /// `grant_exceeds_actor`), and asks for a fresh second factor (`auth.stepup.tokens`).
    /// Every scope must be a verb the owner holds, so the token never carries more than
    /// the owner, and through the ceiling more than its creator.
    pub async fn mint(
        &self,
        authz: &Authz,
        owner_id: &str,
        request: NewToken,
        ip: IpAddr,
    ) -> Result<CreatedToken, ApiError> {
        let creator = require_session(authz)?.user.id.clone();
        let rbac = Rbac::new(self.state)?;
        let owner = rbac
            .target_account(authz, owner_id, "token.create", Some(ip))
            .await?;
        require_fresh_mfa(self.state, authz, OperationGroup::Tokens).await?;
        let name = clean_name(&request.name)?;
        let scopes = parse_scopes(&request.scopes)?;
        let days = request.expires_in_days.unwrap_or(DEFAULT_LIFETIME_DAYS);
        if !(1..=MAX_LIFETIME_DAYS).contains(&days) {
            return Err(ApiError::Validation(format!(
                "expires_in_days must be 1 to {MAX_LIFETIME_DAYS}"
            )));
        }
        let grants = rbac.effective(&owner.id).await?;
        let held = grants.all_verbs();
        let missing: BTreeSet<_> = scopes.difference(&held).copied().collect();
        if !missing.is_empty() {
            return Err(ApiError::Validation(format!(
                "the account does not hold: {}",
                names(&missing).join(", ")
            )));
        }
        let at = now();
        let created_at = timestamp(at);
        let active = self
            .repo()
            .count_active(&owner.id, &created_at)
            .await
            .map_err(ApiError::internal)?;
        if active >= MAX_ACTIVE_TOKENS {
            return Err(ApiError::Coded {
                status: StatusCode::CONFLICT,
                code: TOKEN_LIMIT,
                message: format!(
                    "the account already has {MAX_ACTIVE_TOKENS} active tokens; revoke one first"
                ),
            });
        }
        let admin_level = grants.keeps_admin_under(&scopes);
        let expires_at = timestamp(at + time::Duration::days(i64::from(days)));
        let (row, secret) = self
            .store(&owner, &name, &scopes, &creator, &created_at, &expires_at)
            .await?;
        self.state.auth.audit(
            AuditEvent::new("token.create", audit_actor(authz))
                .target("token", &row.id)
                .ip(ip)
                .summary(format!(
                    "created API token {} for {} ({}); scopes: {}; expires {expires_at}; admin_level: {admin_level}",
                    crate::audit::summary::label(&row.name),
                    owner.username,
                    owner.id,
                    row.scopes.join(", ")
                )),
        );
        let warnings = if admin_level {
            vec![TokenWarning {
                code: TOKEN_FULL_ACCESS,
                message: TOKEN_FULL_ACCESS_MESSAGE,
            }]
        } else {
            Vec::new()
        };
        Ok(CreatedToken {
            token: TokenView::new(row, &created_at, admin_level),
            value: secret.expose().to_owned(),
            warnings,
        })
    }

    async fn store(
        &self,
        owner: &UserRow,
        name: &str,
        scopes: &VerbSet,
        creator: &str,
        created_at: &str,
        expires_at: &str,
    ) -> Result<(ApiTokenRow, TokenSecret), ApiError> {
        for _ in 0..ID_ATTEMPTS {
            let secret = TokenSecret::generate()?;
            let row = ApiTokenRow {
                id: secret.id().to_owned(),
                user_id: owner.id.clone(),
                name: name.to_owned(),
                token_hash: secret.hash().to_vec(),
                scopes: names(scopes),
                created_by: Some(creator.to_owned()),
                created_at: created_at.to_owned(),
                expires_at: expires_at.to_owned(),
                last_used_at: None,
                last_used_ip: None,
                revoked_at: None,
            };
            let (repo, insert) = (self.repo(), row.clone());
            match self
                .db
                .tx(move |tx| Box::pin(async move { repo.create_in(tx, &insert).await }))
                .await
            {
                Ok(()) => return Ok((row, secret)),
                // A random id that is already taken; draw another.
                Err(DbError::Conflict) => {}
                Err(other) => return Err(ApiError::internal(other)),
            }
        }
        Err(ApiError::internal(anyhow::anyhow!(
            "no unused API token id after {ID_ATTEMPTS} attempts"
        )))
    }

    /// Revoke token `token_id` of account `owner_id`, as `authz`; 404 when the account has
    /// no such token. Revoking an already revoked token succeeds. Asks for a fresh second
    /// factor (`auth.stepup.tokens`).
    pub async fn revoke(
        &self,
        authz: &Authz,
        owner_id: &str,
        token_id: &str,
        ip: IpAddr,
    ) -> Result<(), ApiError> {
        let found = self
            .repo()
            .get(token_id)
            .await
            .map_err(ApiError::internal)?
            .filter(|row| row.user_id == owner_id)
            .ok_or_else(|| ApiError::not_found("not found"))?;
        require_fresh_mfa(self.state, authz, OperationGroup::Tokens).await?;
        let (repo, owner, id, at) = (
            self.repo(),
            owner_id.to_owned(),
            found.id.clone(),
            timestamp(now()),
        );
        let changed = self
            .db
            .tx(move |tx| Box::pin(async move { repo.revoke_in(tx, &owner, &id, &at).await }))
            .await
            .map_err(ApiError::internal)?;
        if changed {
            self.state.auth.audit(
                AuditEvent::new("token.revoke", audit_actor(authz))
                    .target("token", &found.id)
                    .ip(ip)
                    .summary(format!(
                        "revoked API token {} of account {owner_id}",
                        crate::audit::summary::label(&found.name)
                    )),
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    #[test]
    fn generated_tokens_have_the_documented_shape() {
        let token = TokenSecret::generate().unwrap();
        let text = token.expose();
        assert_eq!(text.len(), TOKEN_CHARS);
        assert!(text.starts_with("gw_"));
        assert_eq!(&text[11..12], "_");
        assert!(is_base62(&text[3..11]) && is_base62(&text[12..]));
        assert_eq!(token.id(), &text[3..11]);
        let parsed = TokenSecret::parse(text).unwrap();
        assert_eq!(parsed.hash(), token.hash());
        assert_ne!(
            TokenSecret::generate().unwrap().expose(),
            token.expose(),
            "tokens are random"
        );
        assert!(!format!("{token:?}").contains(&text[12..20]));
    }

    #[test]
    fn parse_rejects_anything_else() {
        let good = TokenSecret::generate().unwrap();
        let text = good.expose();
        for bad in [
            String::new(),
            "gw_".into(),
            text[..TOKEN_CHARS - 1].to_owned(),
            format!("{text}x"),
            text.replacen("gw_", "GW_", 1),
            format!("{}-{}", &text[..11], &text[12..]),
            format!("{}!{}", &text[..20], &text[21..]),
            format!("{}é{}", &text[..20], &text[22..]),
        ] {
            assert!(TokenSecret::parse(&bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn characters_are_unbiased_base62() {
        let mut text = String::new();
        push_random_base62(&mut text, 62 * 200).unwrap();
        let distinct: BTreeSet<char> = text.chars().collect();
        assert_eq!(distinct.len(), 62);
        assert_eq!(usize::from(UNBIASED_BELOW) % 62, 0);
    }

    fn headers(values: &[&'static str]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for value in values {
            map.append(AUTHORIZATION, HeaderValue::from_static(value));
        }
        map
    }

    #[test]
    fn only_the_bearer_scheme_is_read() {
        assert_eq!(bearer_credential(&headers(&[])), None);
        assert_eq!(bearer_credential(&headers(&["Basic abc"])), None);
        assert_eq!(bearer_credential(&headers(&["Bearerx abc"])), None);
        assert_eq!(bearer_credential(&headers(&["Bearer abc "])), Some("abc"));
        assert_eq!(bearer_credential(&headers(&["bEaReR abc"])), Some("abc"));
        assert_eq!(bearer_credential(&headers(&["Bearer"])), Some(""));
        assert_eq!(
            bearer_credential(&headers(&["Basic x", "Bearer abc"])),
            Some("abc")
        );
        assert_eq!(
            bearer_credential(&headers(&["Bearer abc", "Bearer def"])),
            Some("")
        );
    }
}
