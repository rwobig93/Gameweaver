//! Provider kinds, their presets, and the Admin operations that configure providers.
//!
//! Providers live in `identity_providers`. Client secrets are sealed through the
//! [`SecretStore`](crate::crypto::SecretStore) bound to the provider row, never returned by the API and redacted in the
//! audit trail. Changing credentials (client id, client secret, issuer or endpoints) needs a
//! fresh second factor (`auth.stepup.secrets`); changing the group-to-role mapping needs one
//! for `auth.stepup.users_roles`. Every change notifies the Admins.

use std::collections::BTreeSet;
use std::net::IpAddr;

use gw_common::net::{Url, check_url};
use gw_db::DbError;
use gw_db::repo::identity_providers::{
    ProviderRepo, ProviderRoleRow, ProviderRow, SqlProviderRepo,
};
use gw_db::repo::roles::{RoleRepo, SqlRoleRepo};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;

use super::{OidcError, discord, spotify};
use crate::app::AppState;
use crate::audit::diff::{self, secret_changed};
use crate::audit::{AuditEvent, AuditOutcome};
use crate::auth::mfa::IdpMfaPolicy;
use crate::auth::stepup::{OperationGroup, require_fresh_mfa};
use crate::auth::{now, timestamp};
use crate::crypto::SecretBinding;
use crate::error::ApiError;
use crate::rbac::Authz;
use crate::rbac::manage::audit_actor;

/// Issuer of Google accounts.
pub const GOOGLE_ISSUER: &str = "https://accounts.google.com";
/// Path of the callback under `http.public_url`; `{slug}` is the provider's name.
pub const CALLBACK_PATH: &str = "/api/v1/auth/oidc/{slug}/callback";

const MAX_SLUG: usize = 32;
const MAX_TEXT: usize = 255;
const MAX_URL: usize = 2048;
const MAX_SECRET: usize = 1024;
const MAX_SCOPES: usize = 20;
const MAX_AMR: usize = 10;
const MAX_MAPPINGS: usize = 100;

/// What a provider speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    /// Any OIDC provider found through its issuer's discovery document.
    Oidc,
    /// Google accounts (OIDC with a fixed issuer).
    Google,
    /// Discord (OAuth 2.0 with PKCE and the `/users/@me` profile).
    Discord,
    /// Spotify (OAuth 2.0 with PKCE and the `/v1/me` profile).
    Spotify,
}

impl ProviderKind {
    /// Stored form.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Oidc => "oidc",
            Self::Google => "google",
            Self::Discord => "discord",
            Self::Spotify => "spotify",
        }
    }

    /// Parse the stored form.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "oidc" => Some(Self::Oidc),
            "google" => Some(Self::Google),
            "discord" => Some(Self::Discord),
            "spotify" => Some(Self::Spotify),
            _ => None,
        }
    }

    /// The provider returns a signed ID token, so it can vouch for a second factor.
    pub fn has_id_token(self) -> bool {
        matches!(self, Self::Oidc | Self::Google)
    }

    fn default_scopes(self) -> &'static [&'static str] {
        match self {
            Self::Oidc | Self::Google => &["openid", "email", "profile"],
            Self::Discord => discord::SCOPES,
            Self::Spotify => spotify::SCOPES,
        }
    }

    fn default_username_claim(self) -> &'static str {
        match self {
            Self::Oidc => "preferred_username",
            Self::Google => "email",
            Self::Discord | Self::Spotify => "username",
        }
    }
}

/// Endpoints of an OAuth 2.0 provider without discovery.
#[derive(Debug, Clone)]
pub struct OAuthEndpoints {
    /// Issuer recorded on links.
    pub issuer: &'static str,
    /// Browser authorization endpoint.
    pub authorization: String,
    /// Token endpoint.
    pub token: String,
    /// Profile endpoint.
    pub profile: String,
}

/// An enabled provider ready for a sign-in.
pub struct Provider {
    /// The stored row.
    pub row: ProviderRow,
    /// Its kind.
    pub kind: ProviderKind,
    /// The opened client secret.
    pub client_secret: Option<SecretString>,
    /// Scopes requested.
    pub scopes: Vec<String>,
    /// `amr` values of which one is required for MFA.
    pub required_amr: Vec<String>,
    /// Group-to-role mapping.
    pub mapping: Vec<ProviderRoleRow>,
}

impl std::fmt::Debug for Provider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Provider")
            .field("slug", &self.row.slug)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

fn secret_binding(provider_id: &str) -> SecretBinding<'_> {
    SecretBinding::new("identity_providers", provider_id, "client_secret_id")
}

fn split(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_owned).collect()
}

impl Provider {
    /// The enabled provider named `slug`.
    pub async fn load(state: &AppState, slug: &str) -> Result<Self, OidcError> {
        let repo = SqlProviderRepo::new(state.db().map_err(|e| anyhow::anyhow!(e))?.clone());
        let row = repo
            .find_by_slug(slug)
            .await?
            .filter(|row| row.enabled)
            .ok_or(OidcError::UnknownProvider)?;
        let kind = ProviderKind::parse(&row.kind)
            .ok_or_else(|| anyhow::anyhow!("unknown provider kind {}", row.kind))?;
        let client_secret = match &row.client_secret_id {
            Some(id) => Some(
                state
                    .secrets()
                    .map_err(|e| anyhow::anyhow!(e))?
                    .open(id, &secret_binding(&row.id))
                    .await
                    .map_err(|e| anyhow::anyhow!(e))?,
            ),
            None => None,
        };
        let mapping = repo.roles(&row.id).await?;
        Ok(Self {
            scopes: split(&row.scopes),
            required_amr: split(&row.required_amr),
            kind,
            client_secret,
            mapping,
            row,
        })
    }

    /// The redirect URI registered at the provider.
    pub fn redirect_uri(&self, public_url: &str) -> String {
        redirect_uri(public_url, &self.row.slug)
    }

    /// When this provider's sign-in counts as a second factor.
    pub fn mfa_policy(&self) -> IdpMfaPolicy<'_> {
        IdpMfaPolicy {
            satisfies_mfa: self.row.satisfies_mfa && self.kind.has_id_token(),
            required_amr: &self.required_amr,
            required_acr: self.row.required_acr.as_deref(),
        }
    }

    /// Endpoints of an OAuth 2.0 kind, with the stored overrides.
    pub fn oauth_endpoints(&self) -> Option<OAuthEndpoints> {
        let (issuer, authorization, token, profile) = match self.kind {
            ProviderKind::Discord => (
                discord::ISSUER,
                discord::AUTHORIZE_URL,
                discord::TOKEN_URL,
                discord::PROFILE_URL,
            ),
            ProviderKind::Spotify => (
                spotify::ISSUER,
                spotify::AUTHORIZE_URL,
                spotify::TOKEN_URL,
                spotify::PROFILE_URL,
            ),
            ProviderKind::Oidc | ProviderKind::Google => return None,
        };
        let or = |stored: &Option<String>, preset: &str| {
            stored.clone().unwrap_or_else(|| preset.to_owned())
        };
        Some(OAuthEndpoints {
            issuer,
            authorization: or(&self.row.authorization_url, authorization),
            token: or(&self.row.token_url, token),
            profile: or(&self.row.userinfo_url, profile),
        })
    }
}

/// The redirect URI of provider `slug` under `public_url`.
pub fn redirect_uri(public_url: &str, slug: &str) -> String {
    format!(
        "{}{}",
        public_url.trim_end_matches('/'),
        CALLBACK_PATH.replace("{slug}", slug)
    )
}

// --- Admin API types ---

/// A group-to-role mapping entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RoleMapping {
    /// Group name as the provider sends it in the groups claim.
    pub group: String,
    /// Role given to members of the group.
    pub role_id: String,
}

/// Settings of a provider, as sent by an Admin.
#[derive(Debug, Deserialize, ToSchema)]
#[allow(clippy::struct_excessive_bools)] // independent provider options, exposed as is
#[serde(deny_unknown_fields)]
pub struct ProviderInput {
    /// Name shown on the sign-in page.
    pub display_name: String,
    /// Sign-ins are accepted.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Issuer URL (`oidc`); Google uses its fixed issuer.
    #[serde(default)]
    pub issuer: Option<String>,
    /// Override of the authorization endpoint (`discord`, `spotify`).
    #[serde(default)]
    pub authorization_url: Option<String>,
    /// Override of the token endpoint (`discord`, `spotify`).
    #[serde(default)]
    pub token_url: Option<String>,
    /// Override of the profile endpoint (`discord`, `spotify`).
    #[serde(default)]
    pub userinfo_url: Option<String>,
    /// OAuth client id.
    pub client_id: String,
    /// OAuth client secret. On update, leave it out to keep the stored one.
    #[serde(default)]
    #[schema(value_type = Option<String>, format = Password)]
    pub client_secret: Option<SecretString>,
    /// On update, remove the stored client secret.
    #[serde(default)]
    pub clear_client_secret: bool,
    /// Scopes; defaults per kind. `openid` is always requested from OIDC providers.
    #[serde(default)]
    pub scopes: Option<Vec<String>>,
    /// ID-token claim used as the username of provisioned accounts.
    #[serde(default)]
    pub username_claim: Option<String>,
    /// ID-token claim listing the user's groups.
    #[serde(default)]
    pub groups_claim: Option<String>,
    /// Roles given per group at each sign-in.
    #[serde(default)]
    pub role_mappings: Vec<RoleMapping>,
    /// Create accounts for unlinked identities with a verified, unused email address.
    #[serde(default)]
    pub allow_auto_provision: bool,
    /// Trust the provider's second factor (`oidc` and `google` only).
    #[serde(default)]
    pub satisfies_mfa: bool,
    /// When trusted, the token's `amr` must contain one of these.
    #[serde(default)]
    pub required_amr: Vec<String>,
    /// When trusted, the token's `acr` must equal this.
    #[serde(default)]
    pub required_acr: Option<String>,
}

fn default_true() -> bool {
    true
}

/// Body of `POST /api/v1/identity-providers`.
#[derive(Debug, Deserialize, ToSchema)]
pub struct NewProvider {
    /// URL name, `a-z`, digits and `-`; part of the redirect URI.
    pub slug: String,
    /// Provider kind.
    pub kind: ProviderKind,
    /// The settings.
    #[serde(flatten)]
    pub settings: ProviderInput,
}

/// Body of `PUT /api/v1/identity-providers/{id}`: every setting, and the version read.
#[derive(Debug, Deserialize, ToSchema)]
pub struct ProviderUpdate {
    /// `version` of the provider as read; a newer stored version is refused with 412.
    pub version: i64,
    /// The settings.
    #[serde(flatten)]
    pub settings: ProviderInput,
}

/// A provider as shown to Admins. The client secret is never returned.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[allow(clippy::struct_excessive_bools)] // independent provider options, exposed as is
pub struct ProviderView {
    id: String,
    slug: String,
    kind: ProviderKind,
    display_name: String,
    enabled: bool,
    #[schema(required = true)]
    issuer: Option<String>,
    #[schema(required = true)]
    authorization_url: Option<String>,
    #[schema(required = true)]
    token_url: Option<String>,
    #[schema(required = true)]
    userinfo_url: Option<String>,
    client_id: String,
    /// A client secret is stored.
    client_secret_set: bool,
    scopes: Vec<String>,
    username_claim: String,
    #[schema(required = true)]
    groups_claim: Option<String>,
    role_mappings: Vec<RoleMapping>,
    allow_auto_provision: bool,
    satisfies_mfa: bool,
    required_amr: Vec<String>,
    #[schema(required = true)]
    required_acr: Option<String>,
    /// The redirect URI to register at the provider; `null` until `http.public_url` is set.
    #[schema(required = true)]
    redirect_uri: Option<String>,
    /// First sign-in by an Admin; SSO-only mode needs one.
    #[schema(required = true)]
    admin_verified_at: Option<String>,
    version: i64,
    created_at: String,
    updated_at: String,
}

impl ProviderView {
    fn new(row: &ProviderRow, mapping: &[ProviderRoleRow], public_url: Option<&str>) -> Self {
        Self {
            id: row.id.clone(),
            slug: row.slug.clone(),
            kind: ProviderKind::parse(&row.kind).unwrap_or(ProviderKind::Oidc),
            display_name: row.display_name.clone(),
            enabled: row.enabled,
            issuer: row.issuer.clone(),
            authorization_url: row.authorization_url.clone(),
            token_url: row.token_url.clone(),
            userinfo_url: row.userinfo_url.clone(),
            client_id: row.client_id.clone(),
            client_secret_set: row.client_secret_id.is_some(),
            scopes: split(&row.scopes),
            username_claim: row.username_claim.clone(),
            groups_claim: row.groups_claim.clone(),
            role_mappings: mapping
                .iter()
                .map(|m| RoleMapping {
                    group: m.group_name.clone(),
                    role_id: m.role_id.clone(),
                })
                .collect(),
            allow_auto_provision: row.allow_auto_provision,
            satisfies_mfa: row.satisfies_mfa,
            required_amr: split(&row.required_amr),
            required_acr: row.required_acr.clone(),
            redirect_uri: public_url.map(|url| redirect_uri(url, &row.slug)),
            admin_verified_at: row.admin_verified_at.clone(),
            version: row.version,
            created_at: row.created_at.clone(),
            updated_at: row.updated_at.clone(),
        }
    }
}

/// A provider as listed on the sign-in page.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PublicProvider {
    /// URL name, for `/api/v1/auth/oidc/{slug}/start`.
    pub slug: String,
    /// Name to show.
    pub display_name: String,
    /// Provider kind, for an icon.
    pub kind: ProviderKind,
}

// --- validation ---

fn invalid(message: impl Into<String>) -> ApiError {
    ApiError::Validation(message.into())
}

fn clean_text(field: &str, raw: &str, required: bool) -> Result<String, ApiError> {
    let text = raw.trim();
    if (required && text.is_empty())
        || text.chars().count() > MAX_TEXT
        || text.chars().any(char::is_control)
    {
        return Err(invalid(format!(
            "{field} must be {} to {MAX_TEXT} characters without control characters",
            u8::from(required)
        )));
    }
    Ok(text.to_owned())
}

fn clean_optional(field: &str, raw: Option<&str>) -> Result<Option<String>, ApiError> {
    match raw.map(str::trim).filter(|t| !t.is_empty()) {
        Some(text) => clean_text(field, text, true).map(Some),
        None => Ok(None),
    }
}

/// A token as OAuth uses them for scopes and `amr` values.
fn clean_token(field: &str, raw: &str) -> Result<String, ApiError> {
    let text = raw.trim();
    let ok = !text.is_empty()
        && text.len() <= 128
        && text
            .bytes()
            .all(|b| (0x21..=0x7e).contains(&b) && b != b'"' && b != b'\\');
    if ok {
        Ok(text.to_owned())
    } else {
        Err(invalid(format!(
            "{field} entries must be 1 to 128 printable characters without spaces or quotes"
        )))
    }
}

fn clean_slug(raw: &str) -> Result<String, ApiError> {
    let slug = raw.trim().to_ascii_lowercase();
    let ok = (1..=MAX_SLUG).contains(&slug.len())
        && slug
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if ok {
        Ok(slug)
    } else {
        Err(invalid(format!(
            "slug must be 1 to {MAX_SLUG} lowercase letters, digits or dashes, starting with a letter or digit"
        )))
    }
}

/// An absolute URL the server may contact: `https`, or `http` for an allowlisted host, no
/// credentials or fragment, and no reserved address.
fn clean_url(state: &AppState, field: &str, raw: &str, issuer: bool) -> Result<String, ApiError> {
    let text = raw.trim();
    let url = Url::parse(text)
        .ok()
        .filter(|_| text.len() <= MAX_URL)
        .ok_or_else(|| invalid(format!("{field} must be an absolute URL")))?;
    if url.fragment().is_some() || (issuer && url.query().is_some()) {
        return Err(invalid(format!(
            "{field} must not have a fragment{}",
            if issuer { " or query" } else { "" }
        )));
    }
    let allow = {
        state
            .oidc
            .client(state.settings.as_deref())
            .map_err(ApiError::from)?;
        state.oidc.allowlist()
    };
    check_url(&url, &allow, None).map_err(|blocked| invalid(format!("{field}: {}", blocked.0)))?;
    Ok(text.to_owned())
}

/// The validated row fields of `input` for `kind`; ids, slug, versions and times are the
/// caller's.
fn validated(
    state: &AppState,
    kind: ProviderKind,
    input: &ProviderInput,
) -> Result<(ProviderRow, Vec<ProviderRoleRow>), ApiError> {
    let display_name = clean_text("display_name", &input.display_name, true)?;
    let client_id = clean_text("client_id", &input.client_id, true)?;
    if input
        .client_secret
        .as_ref()
        .is_some_and(|s| s.expose_secret().is_empty() || s.expose_secret().len() > MAX_SECRET)
    {
        return Err(invalid(format!(
            "client_secret must be 1 to {MAX_SECRET} characters"
        )));
    }
    let issuer = match kind {
        ProviderKind::Oidc => Some(clean_url(
            state,
            "issuer",
            input
                .issuer
                .as_deref()
                .ok_or_else(|| invalid("issuer is required for OIDC providers"))?,
            true,
        )?),
        ProviderKind::Google => match input.issuer.as_deref().map(str::trim) {
            None | Some(GOOGLE_ISSUER) => Some(GOOGLE_ISSUER.to_owned()),
            Some(_) => return Err(invalid("Google uses its fixed issuer")),
        },
        ProviderKind::Discord | ProviderKind::Spotify => {
            if input.issuer.is_some() {
                return Err(invalid("OAuth 2.0 providers take no issuer"));
            }
            None
        }
    };
    let endpoint = |field: &str, value: &Option<String>| -> Result<Option<String>, ApiError> {
        match value.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            Some(_) if kind.has_id_token() => Err(invalid(format!(
                "{field} comes from the issuer's discovery document for this kind"
            ))),
            Some(url) => clean_url(state, field, url, false).map(Some),
            None => Ok(None),
        }
    };
    let authorization_url = endpoint("authorization_url", &input.authorization_url)?;
    let token_url = endpoint("token_url", &input.token_url)?;
    let userinfo_url = endpoint("userinfo_url", &input.userinfo_url)?;

    let mut scopes: Vec<String> = match &input.scopes {
        Some(list) => list
            .iter()
            .map(|s| clean_token("scopes", s))
            .collect::<Result<_, _>>()?,
        None => kind
            .default_scopes()
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
    };
    if kind.has_id_token() && !scopes.iter().any(|s| s == "openid") {
        scopes.insert(0, "openid".to_owned());
    }
    let mut seen = BTreeSet::new();
    scopes.retain(|s| seen.insert(s.clone()));
    if scopes.len() > MAX_SCOPES {
        return Err(invalid(format!("at most {MAX_SCOPES} scopes")));
    }

    if input.satisfies_mfa && !kind.has_id_token() {
        return Err(invalid(
            "only OIDC and Google providers can vouch for a second factor",
        ));
    }
    if input.required_amr.len() > MAX_AMR {
        return Err(invalid(format!("at most {MAX_AMR} required_amr values")));
    }
    let required_amr = input
        .required_amr
        .iter()
        .map(|a| clean_token("required_amr", a))
        .collect::<Result<Vec<_>, _>>()?;
    let acr = match input.required_acr.as_deref() {
        Some(acr) if !acr.trim().is_empty() => Some(clean_token("required_acr", acr)?),
        _ => None,
    };
    if input.satisfies_mfa && required_amr.is_empty() && acr.is_none() {
        return Err(invalid(
            "satisfies_mfa needs required_amr or required_acr, or any sign-in would count as a second factor",
        ));
    }
    let username_claim = clean_optional("username_claim", input.username_claim.as_deref())?
        .unwrap_or_else(|| kind.default_username_claim().to_owned());
    let groups_claim = clean_optional("groups_claim", input.groups_claim.as_deref())?;
    if input.role_mappings.len() > MAX_MAPPINGS {
        return Err(invalid(format!("at most {MAX_MAPPINGS} role mappings")));
    }
    if !input.role_mappings.is_empty() && (groups_claim.is_none() || !kind.has_id_token()) {
        return Err(invalid(
            "role mappings need an OIDC or Google provider with a groups_claim",
        ));
    }
    let mut mapping = Vec::with_capacity(input.role_mappings.len());
    for entry in &input.role_mappings {
        mapping.push(ProviderRoleRow {
            group_name: clean_text("group", &entry.group, true)?,
            role_id: clean_text("role_id", &entry.role_id, true)?,
        });
    }
    mapping.sort();
    mapping.dedup();

    let at = timestamp(now());
    let row = ProviderRow {
        id: String::new(),
        slug: String::new(),
        kind: kind.as_str().to_owned(),
        display_name,
        enabled: input.enabled,
        issuer,
        authorization_url,
        token_url,
        userinfo_url,
        client_id,
        client_secret_id: None,
        scopes: scopes.join(" "),
        username_claim,
        groups_claim,
        allow_auto_provision: input.allow_auto_provision,
        satisfies_mfa: input.satisfies_mfa,
        required_amr: required_amr.join(" "),
        required_acr: acr,
        admin_verified_at: None,
        version: 1,
        created_at: at.clone(),
        updated_at: at,
    };
    Ok((row, mapping))
}

fn db_error(error: DbError) -> ApiError {
    match error {
        DbError::NotFound => ApiError::not_found("no such identity provider"),
        DbError::Conflict => ApiError::Conflict("a provider with this slug exists".into()),
        DbError::VersionConflict => ApiError::Coded {
            status: axum::http::StatusCode::PRECONDITION_FAILED,
            code: "version_conflict",
            message: "the provider changed since it was read".into(),
        },
        other => ApiError::internal(other),
    }
}

/// Fields whose change counts as a credential change: what identifies the provider, plus
/// everything deciding who may sign in and whether its sign-in counts as a second factor.
fn credentials_changed(before: &ProviderRow, after: &ProviderRow, secret_changed: bool) -> bool {
    secret_changed
        || before.enabled != after.enabled
        || before.allow_auto_provision != after.allow_auto_provision
        || before.satisfies_mfa != after.satisfies_mfa
        || before.required_amr != after.required_amr
        || before.required_acr != after.required_acr
        || before.client_id != after.client_id
        || before.issuer != after.issuer
        || before.authorization_url != after.authorization_url
        || before.token_url != after.token_url
        || before.userinfo_url != after.userinfo_url
}

/// Admin operations on identity providers.
#[derive(Debug)]
pub struct ProviderAdmin<'a> {
    state: &'a AppState,
    repo: SqlProviderRepo,
}

impl<'a> ProviderAdmin<'a> {
    /// Operations on the state's database.
    pub fn new(state: &'a AppState) -> Result<Self, ApiError> {
        Ok(Self {
            repo: SqlProviderRepo::new(state.db()?.clone()),
            state,
        })
    }

    fn view(&self, row: &ProviderRow, mapping: &[ProviderRoleRow]) -> ProviderView {
        ProviderView::new(row, mapping, self.state.config.http.public_url.as_deref())
    }

    /// Only Admins configure providers: a provider decides who signs in and which roles
    /// they get.
    fn require_admin(
        &self,
        authz: &Authz,
        action: &'static str,
        ip: IpAddr,
    ) -> Result<(), ApiError> {
        if authz.is_admin() {
            return Ok(());
        }
        self.state.auth.audit(
            AuditEvent::new(action, audit_actor(authz))
                .outcome(AuditOutcome::Denied)
                .ip(ip)
                .summary("only an Admin can configure identity providers"),
        );
        Err(ApiError::Forbidden(
            "only an Admin can configure identity providers".into(),
        ))
    }

    async fn check_roles(&self, mapping: &[ProviderRoleRow]) -> Result<(), ApiError> {
        let roles = SqlRoleRepo::new(self.state.db()?.clone());
        for entry in mapping {
            match roles.get(&entry.role_id).await {
                Ok(_) => {}
                Err(DbError::NotFound) => {
                    return Err(invalid(format!("no role with id {}", entry.role_id)));
                }
                Err(other) => return Err(ApiError::internal(other)),
            }
        }
        Ok(())
    }

    /// Every provider.
    pub async fn list(&self, authz: &Authz, ip: IpAddr) -> Result<Vec<ProviderView>, ApiError> {
        self.require_admin(authz, "auth.provider_list", ip)?;
        let mut out = Vec::new();
        for row in self.repo.list().await.map_err(db_error)? {
            let mapping = self.repo.roles(&row.id).await.map_err(db_error)?;
            out.push(self.view(&row, &mapping));
        }
        Ok(out)
    }

    /// One provider.
    pub async fn get(&self, authz: &Authz, id: &str, ip: IpAddr) -> Result<ProviderView, ApiError> {
        self.require_admin(authz, "auth.provider_read", ip)?;
        let row = self.repo.get(id).await.map_err(db_error)?;
        let mapping = self.repo.roles(id).await.map_err(db_error)?;
        Ok(self.view(&row, &mapping))
    }

    /// Create a provider.
    pub async fn create(
        &self,
        authz: &Authz,
        input: NewProvider,
        ip: IpAddr,
    ) -> Result<ProviderView, ApiError> {
        self.require_admin(authz, "auth.provider_create", ip)?;
        let slug = clean_slug(&input.slug)?;
        let (mut row, mapping) = validated(self.state, input.kind, &input.settings)?;
        self.check_roles(&mapping).await?;
        require_fresh_mfa(self.state, authz, OperationGroup::Secrets).await?;
        if !mapping.is_empty() {
            require_fresh_mfa(self.state, authz, OperationGroup::UsersRoles).await?;
        }
        row.id = gw_db::new_id();
        row.slug = slug;
        let store = self.state.secrets()?.clone();
        let sealed = match &input.settings.client_secret {
            Some(secret) => Some(
                store
                    .seal_row(&secret_binding(&row.id), secret.expose_secret())
                    .map_err(ApiError::internal)?,
            ),
            None => None,
        };
        row.client_secret_id = sealed.as_ref().map(|s| s.id.clone());
        let (repo, insert, roles) = (self.repo.clone(), row.clone(), mapping.clone());
        self.state
            .db()?
            .tx(move |tx| {
                Box::pin(async move {
                    if let Some(sealed) = &sealed {
                        store.insert_in(tx, sealed).await?;
                    }
                    repo.create_in(tx, &insert).await?;
                    repo.set_roles_in(tx, &insert.id, &roles).await
                })
            })
            .await
            .map_err(db_error)?;
        let view = self.view(&row, &mapping);
        let mut changes = diff::diff_of("identity_provider", None, Some(&view));
        if row.client_secret_id.is_some()
            && let (Some(changes), Some(secret)) = (
                changes.as_object_mut(),
                secret_changed("client_secret").as_object(),
            )
        {
            changes.extend(secret.clone());
        }
        self.state.auth.audit(
            AuditEvent::new("auth.provider_create", audit_actor(authz))
                .target("identity_provider", &row.id)
                .ip(ip)
                .summary(format!(
                    "added identity provider {} ({})",
                    row.slug, row.kind
                ))
                .changes(changes),
        );
        notify(
            self.state,
            authz,
            &format!("identity provider {} added", row.slug),
        )
        .await;
        Ok(view)
    }

    /// Replace a provider's settings.
    pub async fn update(
        &self,
        authz: &Authz,
        id: &str,
        input: ProviderUpdate,
        ip: IpAddr,
    ) -> Result<ProviderView, ApiError> {
        self.require_admin(authz, "auth.provider_update", ip)?;
        let before = self.repo.get(id).await.map_err(db_error)?;
        let before_mapping = self.repo.roles(id).await.map_err(db_error)?;
        if before.version != input.version {
            return Err(db_error(DbError::VersionConflict));
        }
        let kind = ProviderKind::parse(&before.kind)
            .ok_or_else(|| ApiError::internal(anyhow::anyhow!("unknown provider kind")))?;
        let (mut row, mapping) = validated(self.state, kind, &input.settings)?;
        self.check_roles(&mapping).await?;
        let settings = &input.settings;
        let replaces_secret = settings.client_secret.is_some();
        let clears_secret = settings.clear_client_secret && !replaces_secret;
        let secret_changes =
            replaces_secret || (clears_secret && before.client_secret_id.is_some());
        if credentials_changed(&before, &row, secret_changes) {
            require_fresh_mfa(self.state, authz, OperationGroup::Secrets).await?;
        }
        if mapping != before_mapping {
            require_fresh_mfa(self.state, authz, OperationGroup::UsersRoles).await?;
        }
        row.id = before.id.clone();
        row.slug = before.slug.clone();
        row.version = before.version;
        row.created_at = before.created_at.clone();
        row.admin_verified_at = before.admin_verified_at.clone();
        let store = self.state.secrets()?.clone();
        let sealed = match &settings.client_secret {
            Some(secret) => Some(
                store
                    .seal_row(&secret_binding(&row.id), secret.expose_secret())
                    .map_err(ApiError::internal)?,
            ),
            None => None,
        };
        row.client_secret_id = match (&sealed, clears_secret) {
            (Some(sealed), _) => Some(sealed.id.clone()),
            (None, true) => None,
            (None, false) => before.client_secret_id.clone(),
        };
        let old_secret = before
            .client_secret_id
            .clone()
            .filter(|old| row.client_secret_id.as_deref() != Some(old.as_str()));
        let (repo, write, roles) = (self.repo.clone(), row.clone(), mapping.clone());
        self.state
            .db()?
            .tx(move |tx| {
                Box::pin(async move {
                    if let Some(sealed) = &sealed {
                        store.insert_in(tx, sealed).await?;
                    }
                    repo.update_in(tx, &write).await?;
                    repo.set_roles_in(tx, &write.id, &roles).await?;
                    if let Some(old) = &old_secret {
                        store.delete_in(tx, old).await?;
                    }
                    Ok(())
                })
            })
            .await
            .map_err(db_error)?;
        if let Some(issuer) = &before.issuer {
            self.state.oidc.forget(issuer);
        }
        row.version += 1;
        let (old_view, view) = (
            self.view(&before, &before_mapping),
            self.view(&row, &mapping),
        );
        let mut changes = diff::diff_of("identity_provider", Some(&old_view), Some(&view));
        if secret_changes
            && let (Some(changes), Some(secret)) = (
                changes.as_object_mut(),
                secret_changed("client_secret").as_object(),
            )
        {
            changes.extend(secret.clone());
        }
        let fields: Vec<String> = changes
            .as_object()
            .map_or_default(|map| map.keys().cloned().collect());
        let summary = if fields.is_empty() {
            format!("saved identity provider {} without changes", row.slug)
        } else {
            format!(
                "changed {} of identity provider {}",
                crate::audit::summary::list(&fields),
                row.slug
            )
        };
        self.state.auth.audit(
            AuditEvent::new("auth.provider_update", audit_actor(authz))
                .target("identity_provider", &row.id)
                .ip(ip)
                .summary(summary)
                .changes(changes),
        );
        notify(
            self.state,
            authz,
            &format!("identity provider {} changed", row.slug),
        )
        .await;
        Ok(view)
    }

    /// Delete a provider with its links and secret.
    pub async fn delete(&self, authz: &Authz, id: &str, ip: IpAddr) -> Result<(), ApiError> {
        self.require_admin(authz, "auth.provider_delete", ip)?;
        let before = self.repo.get(id).await.map_err(db_error)?;
        require_fresh_mfa(self.state, authz, OperationGroup::Secrets).await?;
        let (repo, id_owned) = (self.repo.clone(), id.to_owned());
        self.state
            .db()?
            .tx(move |tx| Box::pin(async move { repo.delete_in(tx, &id_owned).await }))
            .await
            .map_err(db_error)?;
        if let Some(issuer) = &before.issuer {
            self.state.oidc.forget(issuer);
        }
        self.state.auth.audit(
            AuditEvent::new("auth.provider_delete", audit_actor(authz))
                .target("identity_provider", id)
                .ip(ip)
                .summary(format!("removed identity provider {}", before.slug))
                .changes(json!({ "slug": { "before": before.slug, "after": null } })),
        );
        notify(
            self.state,
            authz,
            &format!("identity provider {} removed", before.slug),
        )
        .await;
        Ok(())
    }
}

/// The enabled providers for the sign-in page.
pub async fn public_list(state: &AppState) -> Result<Vec<PublicProvider>, ApiError> {
    let rows = SqlProviderRepo::new(state.db()?.clone())
        .list()
        .await
        .map_err(db_error)?;
    Ok(rows
        .into_iter()
        .filter(|row| row.enabled)
        .filter_map(|row| {
            Some(PublicProvider {
                kind: ProviderKind::parse(&row.kind)?,
                slug: row.slug,
                display_name: row.display_name,
            })
        })
        .collect())
}

/// Error code of turning SSO-only mode on before any Admin used a provider.
pub const SSO_ONLY_UNVERIFIED: &str = "sso_only_unverified";

/// Refuse with 409 `sso_only_unverified` unless an Admin has signed in or linked through an
/// enabled provider, so SSO-only mode cannot lock every Admin out of the normal sign-in.
pub async fn require_admin_verified_provider(state: &AppState) -> Result<(), ApiError> {
    let verified = SqlProviderRepo::new(state.db()?.clone())
        .any_admin_verified()
        .await
        .map_err(ApiError::internal)?;
    if verified {
        Ok(())
    } else {
        Err(ApiError::Coded {
            status: axum::http::StatusCode::CONFLICT,
            code: SSO_ONLY_UNVERIFIED,
            message: "sign in through an enabled identity provider as an Admin before turning on SSO-only mode".into(),
        })
    }
}

async fn notify(state: &AppState, authz: &Authz, what: &str) {
    let actor = audit_actor(authz).display();
    crate::api::settings::notify_admins(state, &actor, &[what]).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_are_url_safe() {
        assert_eq!(clean_slug(" Google ").unwrap(), "google");
        assert_eq!(clean_slug("my-idp-2").unwrap(), "my-idp-2");
        for bad in ["", "-x", "a b", "a/b", "ä", &"a".repeat(33)] {
            assert!(clean_slug(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn redirect_uris_follow_the_public_url() {
        assert_eq!(
            redirect_uri("https://gw.example.com/", "authentik"),
            "https://gw.example.com/api/v1/auth/oidc/authentik/callback"
        );
    }

    #[test]
    fn only_id_token_kinds_vouch_for_mfa() {
        assert!(ProviderKind::Oidc.has_id_token() && ProviderKind::Google.has_id_token());
        assert!(!ProviderKind::Discord.has_id_token() && !ProviderKind::Spotify.has_id_token());
        for kind in ["oidc", "google", "discord", "spotify"] {
            assert_eq!(ProviderKind::parse(kind).unwrap().as_str(), kind);
        }
    }
}
