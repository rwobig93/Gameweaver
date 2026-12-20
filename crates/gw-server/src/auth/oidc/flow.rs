//! The browser flow: start, callback, and what the callback does for sign-in, linking and
//! step-up re-authentication.

use std::collections::BTreeSet;
use std::time::Duration;

use axum::http::header::{ACCEPT, COOKIE};
use axum::http::{HeaderMap, HeaderValue};
use gw_common::net::{NetClient, Url, encode_component};
use gw_db::DbError;
use gw_db::repo::identity_links::{
    IdentityLinkRepo, IdentityLinkRow, PreauthPurpose, PreauthRow, SqlIdentityLinkRepo,
};
use gw_db::repo::identity_providers::{ProviderRepo, SqlProviderRepo};
use gw_db::repo::preferences::{AvatarRow, PreferenceRepo, SqlPreferenceRepo};
use gw_db::repo::roles::{ADMIN_ROLE_ID, RoleRepo, SqlRoleRepo};
use gw_db::repo::sessions::{SessionRepo, SqlSessionRepo};
use gw_db::repo::users::{SqlUserRepo, UserKind, UserRepo, UserRow};
use secrecy::ExposeSecret;
use serde::Deserialize;
use zeroize::Zeroizing;

use super::idtoken::{self, Expected};
use super::providers::{Provider, ProviderKind};
use super::{
    Identity, MAX_RESPONSE_BYTES, OidcError, PREAUTH_TTL, REAUTH_MAX_AGE, b64url, discord, mac,
    spotify,
};
use crate::app::AppState;
use crate::audit::{AuditActor, AuditEvent};
use crate::auth::accounts::{actor, normalise_email, normalise_username};
use crate::auth::mfa::SignIn;
use crate::auth::session::{ClientInfo, CurrentSession, IssuedSession, Sessions};
use crate::auth::throttle::Scope;
use crate::auth::{AuthError, fill_random, hex, now, sha256, timestamp};
use crate::rbac::{Invalidation, sole_enabled_admin_in};
use crate::users::avatar;

/// Cookie binding a sign-in in progress to the browser, over HTTPS.
pub const SECURE_COOKIE: &str = "__Host-gw_oidc";
/// The same cookie over plain HTTP.
pub const PLAIN_COOKIE: &str = "gw_oidc";
/// The web page the callback returns to.
pub const SSO_PAGE: &str = "/login/sso";

const PKCE_DOMAIN: &[u8] = b"gameweaver oidc pkce v1\0";
const NONCE_DOMAIN: &[u8] = b"gameweaver oidc nonce v1\0";
const MAX_RETURN_TO: usize = 512;

/// The binding cookie's name for the server's cookie policy.
pub fn cookie_name(secure: bool) -> &'static str {
    if secure { SECURE_COOKIE } else { PLAIN_COOKIE }
}

fn cookie_header(secure: bool, value: &str, max_age: Duration) -> HeaderValue {
    let flag = if secure { "; Secure" } else { "" };
    let text = format!(
        "{}={value}; Path=/; Max-Age={}; HttpOnly; SameSite=Lax{flag}",
        cookie_name(secure),
        max_age.as_secs()
    );
    let mut header = HeaderValue::from_str(&text)
        .unwrap_or_else(|_| HeaderValue::from_static("gw_oidc=; Max-Age=0"));
    header.set_sensitive(true);
    header
}

/// `Set-Cookie` value removing the binding cookie.
pub fn clear_cookie(secure: bool) -> HeaderValue {
    cookie_header(secure, "", Duration::ZERO)
}

/// The binding cookie the browser sent, decoded.
fn read_binding(headers: &HeaderMap, secure: bool) -> Option<Zeroizing<[u8; 32]>> {
    let name = cookie_name(secure);
    let value = headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.trim().to_owned())?;
    decode_hex32(&value)
}

fn decode_hex32(text: &str) -> Option<Zeroizing<[u8; 32]>> {
    let bytes = text.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let digit = |c: u8| {
        char::from(c)
            .to_digit(16)
            .and_then(|d| u8::try_from(d).ok())
    };
    let mut out = Zeroizing::new([0_u8; 32]);
    let (pairs, _) = bytes.as_chunks::<2>();
    for (slot, [high, low]) in out.iter_mut().zip(pairs) {
        *slot = (digit(*high)? << 4) | digit(*low)?;
    }
    Some(out)
}

/// The PKCE verifier and nonce of a flow, derived from the browser key and the state.
fn derive(key: &[u8; 32], state: &[u8; 32]) -> (Zeroizing<String>, Zeroizing<String>) {
    let verifier = b64url(&mac(key, &[PKCE_DOMAIN, state]));
    let nonce = b64url(&mac(key, &[NONCE_DOMAIN, state]));
    (Zeroizing::new(verifier), Zeroizing::new(nonce))
}

/// A same-origin relative path, or `/`.
pub fn clean_return_to(raw: Option<&str>) -> String {
    let Some(path) = raw.map(str::trim) else {
        return "/".to_owned();
    };
    let safe = path.starts_with('/')
        && !path.starts_with("//")
        && path.len() <= MAX_RETURN_TO
        && !path.contains('\\')
        && !path.chars().any(|c| c.is_control() || c.is_whitespace())
        && !path.starts_with("/api/");
    if safe {
        path.to_owned()
    } else {
        "/".to_owned()
    }
}

/// A started flow: where to send the browser and the binding cookie to set.
#[derive(Debug)]
pub struct Started {
    /// The provider's authorization URL.
    pub redirect_url: String,
    /// `Set-Cookie` value of the binding cookie.
    pub cookie: HeaderValue,
}

fn public_url(state: &AppState) -> Result<&str, OidcError> {
    state
        .config
        .http
        .public_url
        .as_deref()
        .ok_or(OidcError::PublicUrlMissing)
}

fn client(state: &AppState) -> Result<NetClient, OidcError> {
    state.oidc.client(state.settings.as_deref())
}

/// Endpoints of a provider for one flow.
struct Endpoints {
    issuer: String,
    authorization: String,
    token: String,
    profile: Option<String>,
    discovery: Option<std::sync::Arc<idtoken::Discovery>>,
}

async fn endpoints(
    state: &AppState,
    provider: &Provider,
    http: &NetClient,
) -> Result<Endpoints, OidcError> {
    if let Some(oauth) = provider.oauth_endpoints() {
        return Ok(Endpoints {
            issuer: oauth.issuer.to_owned(),
            authorization: oauth.authorization,
            token: oauth.token,
            profile: Some(oauth.profile),
            discovery: None,
        });
    }
    let issuer = provider
        .row
        .issuer
        .clone()
        .ok_or_else(|| anyhow::anyhow!("OIDC provider without issuer"))?;
    let doc = idtoken::discovery(&state.oidc, http, &issuer).await?;
    Ok(Endpoints {
        issuer,
        authorization: doc.authorization_endpoint.clone(),
        token: doc.token_endpoint.clone(),
        profile: None,
        discovery: Some(doc),
    })
}

/// Start a flow for `purpose` with provider `slug`. `session` is the signed-in session for
/// linking and re-authentication.
pub async fn start(
    state: &AppState,
    slug: &str,
    purpose: PreauthPurpose,
    return_to: Option<&str>,
    session: Option<&CurrentSession>,
) -> Result<Started, OidcError> {
    let public = public_url(state)?;
    let provider = Provider::load(state, slug).await?;
    // Discord and Spotify cannot be forced to sign the user in again and send no sign-in
    // time, so their answer would not prove presence.
    if purpose == PreauthPurpose::Reauth && !provider.kind.has_id_token() {
        return Err(OidcError::ReauthUnsupported);
    }
    let http = client(state)?;
    let endpoints = endpoints(state, &provider, &http).await?;
    let mut authorize = Url::parse(&endpoints.authorization)
        .map_err(|_| OidcError::Rejected("the authorization endpoint is invalid".into()))?;

    let mut key = Zeroizing::new([0_u8; 32]);
    let mut flow_state = [0_u8; 32];
    fill_random(key.as_mut_slice())?;
    fill_random(&mut flow_state)?;
    let (verifier, nonce) = derive(&key, &flow_state);
    let challenge = b64url(&sha256(verifier.as_bytes()));

    let at = now();
    let links = SqlIdentityLinkRepo::new(state.db().map_err(|e| anyhow::anyhow!(e))?.clone());
    if let Err(error) = links.delete_expired_preauth(&timestamp(at)).await {
        tracing::warn!(%error, "cannot remove expired sign-ins in progress");
    }
    links
        .insert_preauth(&PreauthRow {
            state_hash: sha256(&flow_state).to_vec(),
            binding_hash: sha256(key.as_slice()).to_vec(),
            provider_id: provider.row.id.clone(),
            purpose: purpose.as_str().to_owned(),
            user_id: session.map(|s| s.user.id.clone()),
            session_hash: session.map(|s| s.key.0.to_vec()),
            return_to: clean_return_to(return_to),
            created_at: timestamp(at),
            expires_at: timestamp(at + PREAUTH_TTL),
        })
        .await?;

    {
        let mut query = authorize.query_pairs_mut();
        query
            .append_pair("response_type", "code")
            .append_pair("client_id", &provider.row.client_id)
            .append_pair("redirect_uri", &provider.redirect_uri(public))
            .append_pair("scope", &provider.scopes.join(" "))
            .append_pair("state", &hex(&flow_state))
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256");
        if provider.kind.has_id_token() {
            query.append_pair("nonce", &nonce);
        }
        if purpose == PreauthPurpose::Reauth {
            query
                .append_pair("prompt", "login")
                .append_pair("max_age", "0");
        }
    }
    let secure = state.auth.sessions.cookie.secure();
    Ok(Started {
        redirect_url: authorize.to_string(),
        cookie: cookie_header(secure, &hex(key.as_slice()), PREAUTH_TTL),
    })
}

/// Query of the provider's redirect back.
#[derive(Debug, Default, Deserialize)]
pub struct CallbackQuery {
    /// The authorization code.
    #[serde(default)]
    pub code: Option<String>,
    /// The state from [`start`].
    #[serde(default)]
    pub state: Option<String>,
    /// The provider's error code, when it refused.
    #[serde(default)]
    pub error: Option<String>,
}

/// A finished flow.
#[derive(Debug)]
pub struct Finished {
    /// What the flow was for.
    pub purpose: PreauthPurpose,
    /// Where the web page continues.
    pub return_to: String,
    /// A new or rotated session.
    pub session: Option<IssuedSession>,
}

/// The state row of a callback, taken once and checked against the browser binding.
/// Every failure is [`OidcError::StateInvalid`].
pub async fn take_state(
    state: &AppState,
    slug: &str,
    query: &CallbackQuery,
    headers: &HeaderMap,
) -> Result<(PreauthRow, Zeroizing<[u8; 32]>, [u8; 32]), OidcError> {
    let raw_state = query
        .state
        .as_deref()
        .and_then(decode_hex32)
        .ok_or(OidcError::StateInvalid)?;
    let mut flow_state = [0_u8; 32];
    flow_state.copy_from_slice(raw_state.as_slice());
    let db = state.db().map_err(|e| anyhow::anyhow!(e))?;
    let row = SqlIdentityLinkRepo::new(db.clone())
        .take_preauth(&sha256(&flow_state))
        .await?
        .ok_or(OidcError::StateInvalid)?;
    let key = read_binding(headers, state.auth.sessions.cookie.secure())
        .ok_or(OidcError::StateInvalid)?;
    let bound = aws_lc_rs::constant_time::verify_slices_are_equal(
        &row.binding_hash,
        &sha256(key.as_slice()),
    )
    .is_ok();
    let live = row.expires_at > timestamp(now());
    let provider = SqlProviderRepo::new(db.clone()).find_by_slug(slug).await?;
    let same_provider = provider.is_some_and(|p| p.id == row.provider_id);
    if !bound || !live || !same_provider {
        return Err(OidcError::StateInvalid);
    }
    Ok((row, key, flow_state))
}

/// Finish a flow whose state passed [`take_state`].
pub async fn finish(
    state: &AppState,
    slug: &str,
    taken: (PreauthRow, Zeroizing<[u8; 32]>, [u8; 32]),
    query: &CallbackQuery,
    client_info: &ClientInfo,
    current: Option<CurrentSession>,
) -> Result<Finished, OidcError> {
    let (row, key, flow_state) = taken;
    let purpose = PreauthPurpose::parse(&row.purpose).ok_or(OidcError::StateInvalid)?;
    if query.error.is_some() {
        return Err(OidcError::ProviderDenied);
    }
    let code = query
        .code
        .as_deref()
        .filter(|c| !c.is_empty() && c.len() <= 2048)
        .ok_or(OidcError::ProviderDenied)?;
    let bound_session = match purpose {
        PreauthPurpose::Login => None,
        PreauthPurpose::Link | PreauthPurpose::Reauth => {
            let current = current.clone().ok_or(OidcError::SessionMismatch)?;
            let same = row.session_hash.as_deref() == Some(current.key.0.as_slice())
                && row.user_id.as_deref() == Some(current.user.id.as_str());
            if !same {
                return Err(OidcError::SessionMismatch);
            }
            Some(current)
        }
    };

    let provider = Provider::load(state, slug).await?;
    let (verifier, nonce) = derive(&key, &flow_state);
    let identity = identify(state, &provider, code, &verifier, &nonce).await?;
    let return_to = row.return_to.clone();
    let session = match (purpose, bound_session) {
        (PreauthPurpose::Login, _) => {
            Some(sign_in(state, &provider, &identity, client_info, current).await?)
        }
        (PreauthPurpose::Link, Some(current)) => {
            link(state, &provider, &identity, &current, client_info).await?;
            None
        }
        (PreauthPurpose::Reauth, Some(current)) => {
            reauthenticate(state, &provider, &identity, &current, client_info).await?
        }
        _ => return Err(OidcError::SessionMismatch),
    };
    Ok(Finished {
        purpose,
        return_to,
        session,
    })
}

#[derive(Deserialize)]
struct TokenResponse {
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    id_token: Option<String>,
}

#[derive(Deserialize)]
struct TokenErrorBody {
    #[serde(default)]
    error: Option<String>,
}

/// An OAuth error code reduced to safe characters for the log.
fn safe_code(code: Option<&str>) -> String {
    code.unwrap_or("unknown")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .take(64)
        .collect()
}

/// Exchange `code` at the token endpoint.
async fn exchange(
    http: &NetClient,
    provider: &Provider,
    token_url: &str,
    redirect_uri: &str,
    code: &str,
    verifier: &str,
    secret_in_body: bool,
) -> Result<TokenResponse, OidcError> {
    let secret = provider
        .client_secret
        .as_ref()
        .map(ExposeSecret::expose_secret);
    let client_id = provider.row.client_id.as_str();
    let mut form = vec![
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", redirect_uri),
        ("code_verifier", verifier),
    ];
    let mut request = http.post(token_url).map_err(|e| OidcError::net(&e))?;
    match secret {
        Some(secret) if !secret_in_body => {
            // RFC 6749 section 2.3.1: both parts are form-encoded before basic encoding.
            let (mut user, mut pass) = (String::new(), Zeroizing::new(String::new()));
            encode_component(&mut user, client_id);
            encode_component(&mut pass, secret);
            request = request.basic_auth(&user, &pass);
        }
        Some(secret) => {
            form.push(("client_id", client_id));
            form.push(("client_secret", secret));
        }
        None => form.push(("client_id", client_id)),
    }
    let response = request
        .header(ACCEPT, HeaderValue::from_static("application/json"))
        .form(&form)
        .send(MAX_RESPONSE_BYTES)
        .await
        .map_err(|e| OidcError::net(&e))?;
    if !response.status.is_success() {
        let code = serde_json::from_slice::<TokenErrorBody>(&response.body)
            .ok()
            .and_then(|b| b.error);
        return Err(OidcError::Rejected(format!(
            "the token endpoint refused the code ({})",
            safe_code(code.as_deref())
        )));
    }
    serde_json::from_slice(&response.body)
        .map_err(|_| OidcError::Rejected("the token response is not valid".into()))
}

/// Exchange the code and establish who signed in.
async fn identify(
    state: &AppState,
    provider: &Provider,
    code: &str,
    verifier: &str,
    nonce: &str,
) -> Result<Identity, OidcError> {
    let public = public_url(state)?;
    let http = client(state)?;
    let endpoints = endpoints(state, provider, &http).await?;
    let secret_in_body = endpoints
        .discovery
        .as_ref()
        .is_some_and(|d| d.secret_in_body());
    let tokens = exchange(
        &http,
        provider,
        &endpoints.token,
        &provider.redirect_uri(public),
        code,
        verifier,
        secret_in_body,
    )
    .await?;
    match (provider.kind, &endpoints.discovery) {
        (ProviderKind::Oidc | ProviderKind::Google, Some(discovery)) => {
            let token = tokens
                .id_token
                .as_deref()
                .ok_or_else(|| OidcError::Rejected("the provider sent no ID token".into()))?;
            let expected = Expected {
                issuer: &endpoints.issuer,
                client_id: &provider.row.client_id,
                nonce,
                username_claim: &provider.row.username_claim,
                groups_claim: provider.row.groups_claim.as_deref(),
            };
            idtoken::validate(&state.oidc, &http, discovery, token, &expected).await
        }
        (ProviderKind::Discord | ProviderKind::Spotify, _) => {
            let access = tokens
                .access_token
                .as_deref()
                .ok_or_else(|| OidcError::Rejected("the provider sent no access token".into()))?;
            let profile_url = endpoints
                .profile
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("OAuth provider without a profile endpoint"))?;
            let response = http
                .get(profile_url)
                .map_err(|e| OidcError::net(&e))?
                .bearer(access)
                .header(ACCEPT, HeaderValue::from_static("application/json"))
                .send(MAX_RESPONSE_BYTES)
                .await
                .map_err(|e| OidcError::net(&e))?;
            if !response.status.is_success() {
                return Err(OidcError::ProviderUnavailable(format!(
                    "the profile endpoint answered {}",
                    response.status.as_u16()
                )));
            }
            if provider.kind == ProviderKind::Discord {
                discord::identity(&response.body)
            } else {
                spotify::identity(&response.body)
            }
        }
        _ => Err(OidcError::Internal(anyhow::anyhow!(
            "OIDC provider without a discovery document"
        ))),
    }
}

fn links(state: &AppState) -> Result<SqlIdentityLinkRepo, OidcError> {
    Ok(SqlIdentityLinkRepo::new(
        state.db().map_err(|e| anyhow::anyhow!(e))?.clone(),
    ))
}

fn sso_actor() -> AuditActor {
    AuditActor::System { name: "sso" }
}

/// Record that an Admin used `provider`, which SSO-only mode needs.
async fn note_admin_use(
    state: &AppState,
    provider: &Provider,
    user: &UserRow,
) -> Result<(), OidcError> {
    let db = state.db().map_err(|e| anyhow::anyhow!(e))?;
    let holds = SqlRoleRepo::new(db.clone())
        .roles_of_user(&user.id)
        .await?
        .iter()
        .any(|r| r.id == ADMIN_ROLE_ID);
    if holds && provider.row.admin_verified_at.is_none() {
        SqlProviderRepo::new(db.clone())
            .mark_admin_verified(&provider.row.id, &timestamp(now()))
            .await?;
    }
    Ok(())
}

/// Sign in with a verified identity.
async fn sign_in(
    state: &AppState,
    provider: &Provider,
    identity: &Identity,
    client_info: &ClientInfo,
    previous: Option<CurrentSession>,
) -> Result<IssuedSession, OidcError> {
    let db = state.db().map_err(|e| anyhow::anyhow!(e))?;
    let links = links(state)?;
    let users = SqlUserRepo::new(db.clone());
    let link = links
        .find(&provider.row.id, &identity.issuer, &identity.subject)
        .await?;
    let first_sign_in = link.is_none();
    let (user, link_id) = match link {
        Some(link) => (users.get(&link.user_id).await?, link.id),
        None => provision(state, provider, identity, client_info).await?,
    };
    if user.disabled || user.kind != UserKind::User {
        state.auth.audit(
            AuditEvent::new("auth.login", AuditActor::Anonymous)
                .target("user", &user.id)
                .ip(client_info.ip)
                .outcome(crate::audit::AuditOutcome::Denied)
                .summary(format!("{}: account disabled", provider.row.slug)),
        );
        return Err(OidcError::AccountDisabled);
    }
    apply_role_mapping(state, provider, &user, identity).await?;
    let sessions = Sessions::new(db, &state.auth);
    if let Some(previous) = previous {
        sessions.revoke(&previous.user.id, previous.key).await?;
    }
    let mfa_asserted = provider
        .mfa_policy()
        .accepts(&identity.amr, identity.acr.as_deref());
    let issued = sessions
        .create_with(
            &user,
            client_info,
            SignIn::IdentityProvider { mfa_asserted },
        )
        .await?;
    links.touch(&link_id, &timestamp(now())).await?;
    if first_sign_in {
        adopt_picture(state, &user, identity.picture.as_deref()).await;
    }
    note_admin_use(state, provider, &user).await?;
    let mfa_note = if mfa_asserted {
        "; the provider vouched for a second factor"
    } else {
        ""
    };
    state.auth.audit(
        AuditEvent::new("auth.login", actor(&user))
            .target("user", &user.id)
            .ip(client_info.ip)
            .summary(format!("signed in with {}{mfa_note}", provider.row.slug)),
    );
    Ok(issued)
}

/// Use the provider's picture as the avatar of an account that has none. The address is
/// fetched through the vetted client, capped by the avatar size limit and re-encoded like an
/// upload; any failure is logged and the sign-in goes on.
async fn adopt_picture(state: &AppState, user: &UserRow, picture: Option<&str>) {
    let Some(url) = picture.filter(|url| url.starts_with("https://")) else {
        return;
    };
    let attempt = async {
        let repo = SqlPreferenceRepo::new(state.db().map_err(|e| e.to_string())?.clone());
        if repo
            .avatar_etag(&user.id)
            .await
            .map_err(|e| e.to_string())?
            .is_some()
        {
            return Ok(());
        }
        let limit =
            usize::try_from(avatar::max_bytes(state.settings.as_deref())).unwrap_or(usize::MAX);
        let response = client(state)
            .map_err(|e| e.to_string())?
            .get(url)
            .map_err(|e| e.to_string())?
            .send(limit)
            .await
            .map_err(|e| e.to_string())?;
        if !response.status.is_success() {
            return Err(format!("the picture answered {}", response.status.as_u16()));
        }
        let bytes = response.body;
        let processed = tokio::task::spawn_blocking(move || avatar::process(&bytes))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        repo.put_avatar(
            &user.id,
            &AvatarRow {
                content_type: avatar::CONTENT_TYPE.into(),
                bytes: processed.bytes,
                etag: processed.etag,
                updated_at: timestamp(now()),
            },
        )
        .await
        .map_err(|e| e.to_string())
    };
    if let Err(error) = attempt.await {
        tracing::debug!(%error, "cannot use the provider's picture as the avatar");
    }
}

/// A free username derived from `hint`.
async fn free_username(users: &SqlUserRepo, hint: &str) -> Result<String, OidcError> {
    let cleaned: String = hint
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches(|c: char| !c.is_ascii_alphanumeric())
        .chars()
        .take(56)
        .collect();
    let base = normalise_username(&cleaned).unwrap_or_else(|_| "user".to_owned());
    for attempt in 0..50_u32 {
        let candidate = if attempt == 0 {
            base.clone()
        } else {
            format!("{base}-{}", attempt + 1)
        };
        if users.find_by_username(&candidate).await?.is_none() {
            return Ok(candidate);
        }
    }
    let mut random = [0_u8; 4];
    fill_random(&mut random)?;
    Ok(format!("{base}-{}", hex(&random)))
}

/// Create an account for an unlinked identity when the provider allows it and the email
/// address is verified and unused. Email addresses never attach an identity to an
/// existing account.
async fn provision(
    state: &AppState,
    provider: &Provider,
    identity: &Identity,
    client_info: &ClientInfo,
) -> Result<(UserRow, String), OidcError> {
    let refuse = |why: &str| {
        state.auth.audit(
            AuditEvent::new("auth.login", AuditActor::Anonymous)
                .ip(client_info.ip)
                .outcome(crate::audit::AuditOutcome::Denied)
                .summary(format!("{}: identity not linked; {why}", provider.row.slug)),
        );
        OidcError::NotLinked
    };
    if !provider.row.allow_auto_provision {
        return Err(refuse("automatic accounts are off"));
    }
    let email = match identity.email.as_deref() {
        Some(email) if identity.email_verified => {
            normalise_email(email).map_err(|_| refuse("the email address is not valid"))?
        }
        _ => return Err(refuse("the provider did not verify an email address")),
    };
    let db = state.db().map_err(|e| anyhow::anyhow!(e))?;
    let users = SqlUserRepo::new(db.clone());
    if users.find_by_login(&email).await?.is_some() {
        return Err(refuse("the email address belongs to an existing account"));
    }
    let hint = identity
        .username
        .clone()
        .or_else(|| email.split('@').next().map(str::to_owned))
        .unwrap_or_default();
    let at = timestamp(now());
    let user = UserRow {
        id: gw_db::new_id(),
        username: free_username(&users, &hint).await?,
        email: Some(email.clone()),
        email_verified_at: Some(at.clone()),
        display_name: identity
            .display_name
            .clone()
            .unwrap_or_else(|| hint.clone()),
        kind: UserKind::User,
        disabled: false,
        password_hash: None,
        created_at: at.clone(),
        updated_at: at.clone(),
    };
    let link = IdentityLinkRow {
        id: gw_db::new_id(),
        user_id: user.id.clone(),
        provider_id: provider.row.id.clone(),
        issuer: identity.issuer.clone(),
        subject: identity.subject.clone(),
        email_at_link: Some(email),
        created_at: at.clone(),
        last_used_at: None,
    };
    let (repo, link_repo, insert, link_row) =
        (users.clone(), links(state)?, user.clone(), link.clone());
    db.tx(move |tx| {
        Box::pin(async move {
            repo.create_in(tx, &insert).await?;
            link_repo.create_in(tx, &link_row).await
        })
    })
    .await
    .map_err(|e| match e {
        DbError::Conflict => refuse("the account could not be created; try again"),
        other => other.into(),
    })?;
    state.auth.audit(
        AuditEvent::new("user.create", sso_actor())
            .target("user", &user.id)
            .ip(client_info.ip)
            .summary(format!(
                "account created for a {} sign-in",
                provider.row.slug
            )),
    );
    Ok((user, link.id))
}

/// Give and take the roles the provider's groups map to. Only roles named in the mapping
/// are touched; changes go through the grant cache, so the account stays signed in
/// everywhere and its next request uses the new roles.
async fn apply_role_mapping(
    state: &AppState,
    provider: &Provider,
    user: &UserRow,
    identity: &Identity,
) -> Result<(), OidcError> {
    if provider.mapping.is_empty() || provider.row.groups_claim.is_none() {
        return Ok(());
    }
    let groups: BTreeSet<&str> = identity.groups.iter().map(String::as_str).collect();
    let managed: BTreeSet<String> = provider.mapping.iter().map(|m| m.role_id.clone()).collect();
    let wanted: BTreeSet<String> = provider
        .mapping
        .iter()
        .filter(|m| groups.contains(m.group_name.as_str()))
        .map(|m| m.role_id.clone())
        .collect();
    let db = state.db().map_err(|e| anyhow::anyhow!(e))?;
    let roles = SqlRoleRepo::new(db.clone());
    let held: BTreeSet<String> = roles
        .roles_of_user(&user.id)
        .await?
        .into_iter()
        .map(|r| r.id)
        .collect();
    let add: Vec<String> = wanted.difference(&held).cloned().collect();
    let remove: Vec<String> = managed
        .difference(&wanted)
        .filter(|r| held.contains(*r))
        .cloned()
        .collect();
    if add.is_empty() && remove.is_empty() {
        return Ok(());
    }
    let (repo, uid, at, to_add, to_remove) = (
        roles.clone(),
        user.id.clone(),
        timestamp(now()),
        add.clone(),
        remove.clone(),
    );
    let kept_admin = db
        .tx(move |tx| {
            Box::pin(async move {
                for role in &to_add {
                    repo.assign_in(tx, &uid, role, &at).await?;
                }
                let mut kept_admin = false;
                for role in &to_remove {
                    if role == ADMIN_ROLE_ID && sole_enabled_admin_in(tx, &repo, &uid).await? {
                        kept_admin = true;
                        continue;
                    }
                    repo.unassign_in(tx, &uid, role).await?;
                }
                Ok(kept_admin)
            })
        })
        .await?;
    crate::rbac::cache::invalidate(&state.rbac.cache, &Invalidation::User(user.id.clone()));
    for role in &add {
        state.auth.audit(
            AuditEvent::new("role.assign", sso_actor())
                .target("user", &user.id)
                .summary(format!("role {role} from {} groups", provider.row.slug)),
        );
    }
    for role in remove
        .iter()
        .filter(|r| !(kept_admin && *r == ADMIN_ROLE_ID))
    {
        state.auth.audit(
            AuditEvent::new("role.unassign", sso_actor())
                .target("user", &user.id)
                .summary(format!("role {role} from {} groups", provider.row.slug)),
        );
    }
    if kept_admin {
        tracing::warn!(
            provider = %provider.row.slug,
            "kept the Admin role of the only enabled Admin although the provider's groups no longer map to it"
        );
    }
    Ok(())
}

/// Link a verified identity to the signed-in account.
async fn link(
    state: &AppState,
    provider: &Provider,
    identity: &Identity,
    current: &CurrentSession,
    client_info: &ClientInfo,
) -> Result<(), OidcError> {
    let links = links(state)?;
    match links
        .find(&provider.row.id, &identity.issuer, &identity.subject)
        .await?
    {
        Some(existing) if existing.user_id == current.user.id => return Ok(()),
        Some(_) => return Err(OidcError::IdentityInUse),
        None => {}
    }
    let row = IdentityLinkRow {
        id: gw_db::new_id(),
        user_id: current.user.id.clone(),
        provider_id: provider.row.id.clone(),
        issuer: identity.issuer.clone(),
        subject: identity.subject.clone(),
        email_at_link: identity.email.clone(),
        created_at: timestamp(now()),
        last_used_at: None,
    };
    let (repo, insert) = (links.clone(), row.clone());
    state
        .db()
        .map_err(|e| anyhow::anyhow!(e))?
        .tx(move |tx| Box::pin(async move { repo.create_in(tx, &insert).await }))
        .await
        .map_err(|e| match e {
            DbError::Conflict => OidcError::IdentityInUse,
            other => other.into(),
        })?;
    note_admin_use(state, provider, &current.user).await?;
    state.auth.audit(
        AuditEvent::new("auth.identity_link", actor(&current.user))
            .target("user", &current.user.id)
            .ip(client_info.ip)
            .summary(format!("linked a {} identity", provider.row.slug)),
    );
    Ok(())
}

/// Confirm the signed-in account at its provider again and record the session as freshly
/// re-authenticated. A provider trusted for MFA whose token carries the required method or
/// class also makes the second factor fresh, which rotates the session.
async fn reauthenticate(
    state: &AppState,
    provider: &Provider,
    identity: &Identity,
    current: &CurrentSession,
    client_info: &ClientInfo,
) -> Result<Option<IssuedSession>, OidcError> {
    let links = links(state)?;
    let linked = links
        .find(&provider.row.id, &identity.issuer, &identity.subject)
        .await?
        .is_some_and(|l| l.user_id == current.user.id);
    if !linked {
        return Err(OidcError::IdentityInUse);
    }
    let at = now();
    let max_age = i64::try_from(REAUTH_MAX_AGE.as_secs()).unwrap_or(300);
    let recent = identity.auth_time.is_some_and(|t| {
        let age = at.unix_timestamp() - t;
        (-i64::try_from(idtoken::LEEWAY_SECS).unwrap_or(60)..=max_age).contains(&age)
    });
    if !recent {
        return Err(OidcError::Rejected(
            "the provider did not sign the user in again".into(),
        ));
    }
    let db = state.db().map_err(|e| anyhow::anyhow!(e))?;
    let vouched = provider
        .mfa_policy()
        .accepts(&identity.amr, identity.acr.as_deref());
    if !vouched {
        // The confirmation proves the account owner is present, which is all enrollment
        // needs; it never counts as a second factor.
        let (repo, key, stamp) = (
            SqlSessionRepo::new(db.clone()),
            current.key.0,
            timestamp(at),
        );
        db.tx(move |tx| {
            Box::pin(async move { repo.set_reauthenticated_in(tx, &key, &stamp).await })
        })
        .await
        .map_err(|e| match e {
            DbError::NotFound => OidcError::SessionMismatch,
            other => other.into(),
        })?;
        note_admin_use(state, provider, &current.user).await?;
        return Ok(None);
    }
    let issued = Sessions::new(db, &state.auth)
        .mark_provider_reauth(current, &timestamp(at))
        .await
        .map_err(|e| match e {
            AuthError::Unauthenticated => OidcError::SessionMismatch,
            other => other.into(),
        })?;
    note_admin_use(state, provider, &current.user).await?;
    state.auth.audit(
        AuditEvent::new("mfa.verify", actor(&current.user))
            .target("user", &current.user.id)
            .ip(client_info.ip)
            .summary(format!("second factor confirmed by {}", provider.row.slug)),
    );
    Ok(Some(issued))
}

/// Throttle sign-in starts per client address like password attempts.
pub fn throttle_start(state: &AppState, ip: std::net::IpAddr) -> Result<(), AuthError> {
    state
        .auth
        .throttle
        .hit_ip(Scope::Login, ip)
        .map_err(|retry_after| AuthError::Throttled { retry_after })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn return_to_must_be_a_same_origin_path() {
        assert_eq!(
            clean_return_to(Some("/servers/1?tab=log")),
            "/servers/1?tab=log"
        );
        for bad in [
            "https://evil.example/",
            "//evil.example/",
            "/\\evil.example",
            "evil",
            "/a b",
            "/api/v1/auth/logout",
            "javascript:alert(1)",
        ] {
            assert_eq!(clean_return_to(Some(bad)), "/", "{bad}");
        }
        assert_eq!(clean_return_to(None), "/");
    }

    #[test]
    fn verifier_and_nonce_depend_on_both_halves() {
        let (k1, k2, s1, s2) = ([1_u8; 32], [2_u8; 32], [3_u8; 32], [4_u8; 32]);
        let (v, n) = derive(&k1, &s1);
        assert_eq!(v.len(), 43);
        assert_ne!(*v, *n);
        assert_ne!(*derive(&k2, &s1).0, *v);
        assert_ne!(*derive(&k1, &s2).0, *v);
        assert_eq!(*derive(&k1, &s1).1, *n);
    }

    #[test]
    fn binding_cookies_follow_the_cookie_policy() {
        let set = cookie_header(true, "ab", PREAUTH_TTL);
        let text = set.to_str().unwrap();
        assert!(
            text.starts_with(
                "__Host-gw_oidc=ab; Path=/; Max-Age=600; HttpOnly; SameSite=Lax; Secure"
            )
        );
        assert!(set.is_sensitive());
        assert!(
            clear_cookie(false)
                .to_str()
                .unwrap()
                .starts_with("gw_oidc=; Path=/; Max-Age=0")
        );
        let mut headers = HeaderMap::new();
        let value = hex(&[9_u8; 32]);
        headers.insert(
            COOKIE,
            HeaderValue::from_str(&format!("gw_oidc=x; __Host-gw_oidc={value}")).unwrap(),
        );
        assert_eq!(*read_binding(&headers, true).unwrap(), [9_u8; 32]);
        assert!(read_binding(&headers, false).is_none());
    }
}
