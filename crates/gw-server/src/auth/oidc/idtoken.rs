//! OIDC discovery, key sets and ID token validation.
//!
//! Discovery documents come from `<issuer>/.well-known/openid-configuration` and must name
//! exactly the configured issuer. Keys come only from that document's `jwks_uri`. Both are
//! cached for [`METADATA_TTL`]; a token signed with an unknown key id refreshes the key set,
//! at most once per cooldown, so a provider can rotate keys without a restart.
//!
//! An ID token is accepted when its algorithm is RS256, ES256 or `EdDSA` and matches the key,
//! the signature verifies, `iss` equals the issuer, `aud` contains the client id (with `azp`
//! equal to it when there are several audiences or `azp` is present), `exp` and `nbf` hold
//! with one minute of leeway, `iat` is not in the future, and `nonce` equals the value bound
//! to the browser.

use std::sync::Arc;

use axum::http::HeaderValue;
use axum::http::header::ACCEPT;
use gw_common::net::{NetClient, NetError, Url, check_url};
use jsonwebtoken::jwk::{Jwk, JwkSet, KeyAlgorithm, PublicKeyUse};
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use serde::Deserialize;
use serde_json::{Map, Value};

use super::{Identity, MAX_RESPONSE_BYTES, METADATA_TTL, OidcError, OidcState};

/// Accepted signature algorithms.
pub const ALGORITHMS: &[Algorithm] = &[Algorithm::RS256, Algorithm::ES256, Algorithm::EdDSA];
/// Clock skew tolerated on `exp`, `nbf` and `iat`.
pub const LEEWAY_SECS: u64 = 60;
const MAX_SUBJECT: usize = 255;
const MAX_GROUPS: usize = 256;
const MAX_CLAIM_TEXT: usize = 255;

/// The parts of a discovery document the server uses.
#[derive(Debug, Clone, Deserialize)]
pub struct Discovery {
    /// Issuer; must equal the configured one.
    pub issuer: String,
    /// Browser authorization endpoint.
    pub authorization_endpoint: String,
    /// Token endpoint.
    pub token_endpoint: String,
    /// Key set.
    pub jwks_uri: String,
    /// Client authentication methods at the token endpoint.
    #[serde(default)]
    pub token_endpoint_auth_methods_supported: Option<Vec<String>>,
    /// PKCE methods.
    #[serde(default)]
    pub code_challenge_methods_supported: Option<Vec<String>>,
}

impl Discovery {
    /// Whether the token endpoint takes the client secret in the form body rather than in
    /// HTTP basic authentication (the default).
    pub fn secret_in_body(&self) -> bool {
        self.token_endpoint_auth_methods_supported
            .as_ref()
            .is_some_and(|methods| {
                !methods.iter().any(|m| m == "client_secret_basic")
                    && methods.iter().any(|m| m == "client_secret_post")
            })
    }
}

fn accept_json() -> HeaderValue {
    HeaderValue::from_static("application/json")
}

/// GET `url` and parse the JSON body.
pub(super) async fn fetch_json<T: serde::de::DeserializeOwned>(
    client: &NetClient,
    url: &str,
    what: &str,
) -> Result<T, OidcError> {
    let response = client
        .get(url)
        .map_err(|e| OidcError::net(&e))?
        .header(ACCEPT, accept_json())
        .send(MAX_RESPONSE_BYTES)
        .await
        .map_err(|e| OidcError::net(&e))?;
    if !response.status.is_success() {
        return Err(OidcError::ProviderUnavailable(format!(
            "{what} answered {}",
            response.status.as_u16()
        )));
    }
    serde_json::from_slice(&response.body)
        .map_err(|_| OidcError::ProviderUnavailable(format!("{what} is not valid JSON")))
}

/// The discovery document of `issuer`, cached.
pub async fn discovery(
    oidc: &OidcState,
    client: &NetClient,
    issuer: &str,
) -> Result<Arc<Discovery>, OidcError> {
    if let Some((_, doc)) = OidcState::cached(&oidc.discovery, issuer, METADATA_TTL) {
        return Ok(doc);
    }
    let url = format!(
        "{}/.well-known/openid-configuration",
        issuer.trim_end_matches('/')
    );
    let doc: Discovery = fetch_json(client, &url, "the discovery document").await?;
    if doc.issuer != issuer {
        return Err(OidcError::Rejected(
            "the discovery document names another issuer".into(),
        ));
    }
    if doc
        .code_challenge_methods_supported
        .as_ref()
        .is_some_and(|methods| !methods.iter().any(|m| m == "S256"))
    {
        return Err(OidcError::Rejected(
            "the provider does not support PKCE with S256".into(),
        ));
    }
    // The authorization endpoint is handed to the browser, so it gets the same scheme and
    // address rules as the endpoints the server fetches.
    let allow = oidc.allowlist();
    for endpoint in [
        &doc.authorization_endpoint,
        &doc.token_endpoint,
        &doc.jwks_uri,
    ] {
        let url = Url::parse(endpoint).map_err(|_| {
            OidcError::Rejected("the discovery document has an invalid endpoint".into())
        })?;
        check_url(&url, &allow, None)
            .map_err(|blocked| OidcError::net(&NetError::Blocked(blocked)))?;
    }
    let doc = Arc::new(doc);
    OidcState::store(&oidc.discovery, issuer, Arc::clone(&doc));
    Ok(doc)
}

/// The key set at `jwks_uri`, cached; `refresh` fetches it again unless it was fetched
/// within the cooldown.
async fn keys(
    oidc: &OidcState,
    client: &NetClient,
    jwks_uri: &str,
    refresh: bool,
) -> Result<Arc<JwkSet>, OidcError> {
    if let Some((at, set)) = OidcState::cached(&oidc.jwks, jwks_uri, METADATA_TTL)
        && (!refresh || at.elapsed() < oidc.jwks_cooldown)
    {
        return Ok(set);
    }
    let set: JwkSet = fetch_json(client, jwks_uri, "the key set").await?;
    let set = Arc::new(set);
    OidcState::store(&oidc.jwks, jwks_uri, Arc::clone(&set));
    Ok(set)
}

/// The key for a token header: by key id, or the only signing key when the token has none.
fn select<'a>(set: &'a JwkSet, kid: Option<&str>) -> Option<&'a Jwk> {
    let signing = |jwk: &&Jwk| {
        jwk.common
            .public_key_use
            .as_ref()
            .is_none_or(|u| *u == PublicKeyUse::Signature)
    };
    if let Some(kid) = kid {
        return set
            .keys
            .iter()
            .filter(signing)
            .find(|jwk| jwk.common.key_id.as_deref() == Some(kid));
    }
    let mut candidates = set.keys.iter().filter(signing);
    let only = candidates.next()?;
    candidates.next().is_none().then_some(only)
}

/// What an ID token must say.
#[derive(Debug, Clone, Copy)]
pub struct Expected<'a> {
    /// The configured issuer.
    pub issuer: &'a str,
    /// The client id.
    pub client_id: &'a str,
    /// The nonce bound to the browser.
    pub nonce: &'a str,
    /// Claim naming the username.
    pub username_claim: &'a str,
    /// Claim listing groups.
    pub groups_claim: Option<&'a str>,
}

#[derive(Deserialize)]
struct Claims {
    sub: String,
    #[serde(default)]
    aud: Value,
    #[serde(default)]
    azp: Option<String>,
    #[serde(default)]
    nonce: Option<String>,
    #[serde(default)]
    iat: Option<Value>,
    #[serde(default)]
    auth_time: Option<Value>,
    #[serde(default)]
    amr: Option<Value>,
    #[serde(default)]
    acr: Option<Value>,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

fn rejected(reason: &str) -> OidcError {
    OidcError::Rejected(reason.to_owned())
}

/// A provider user id: 1 to 255 characters without control characters.
pub fn clean_subject(subject: &str) -> Result<String, OidcError> {
    if subject.is_empty()
        || subject.chars().count() > MAX_SUBJECT
        || subject.chars().any(char::is_control)
    {
        return Err(rejected("the subject is missing or malformed"));
    }
    Ok(subject.to_owned())
}

fn text_claim(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?.trim();
    (!text.is_empty()
        && text.chars().count() <= MAX_CLAIM_TEXT
        && !text.chars().any(char::is_control))
    .then(|| text.to_owned())
}

fn strings(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| text_claim(Some(item)))
            .take(MAX_GROUPS)
            .collect(),
        Some(single @ Value::String(_)) => text_claim(Some(single)).into_iter().collect(),
        _ => Vec::new(),
    }
}

fn seconds(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    value.as_i64().or_else(|| {
        value
            .as_f64()
            .filter(|f| f.is_finite() && f.abs() < 1e15)
            .map(|f| {
                // Whole seconds are enough; the value was range-checked above.
                #[allow(clippy::cast_possible_truncation)]
                let whole = f.trunc() as i64;
                whole
            })
    })
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    aws_lc_rs::constant_time::verify_slices_are_equal(a.as_bytes(), b.as_bytes()).is_ok()
}

/// Validate `token` against the provider's keys and `expected`; returns the identity.
pub async fn validate(
    oidc: &OidcState,
    client: &NetClient,
    discovery: &Discovery,
    token: &str,
    expected: &Expected<'_>,
) -> Result<Identity, OidcError> {
    let header =
        jsonwebtoken::decode_header(token).map_err(|_| rejected("the ID token is malformed"))?;
    if !ALGORITHMS.contains(&header.alg) {
        return Err(rejected(
            "the ID token uses an algorithm that is not allowed",
        ));
    }
    let kid = header.kid.as_deref();
    let mut set = keys(oidc, client, &discovery.jwks_uri, false).await?;
    if select(&set, kid).is_none() {
        set = keys(oidc, client, &discovery.jwks_uri, true).await?;
    }
    let jwk = select(&set, kid).ok_or_else(|| rejected("the ID token's key is unknown"))?;
    if let Some(alg) = jwk.common.key_algorithm
        && !matches!(
            (alg, header.alg),
            (KeyAlgorithm::RS256, Algorithm::RS256)
                | (KeyAlgorithm::ES256, Algorithm::ES256)
                | (KeyAlgorithm::EdDSA, Algorithm::EdDSA)
        )
    {
        return Err(rejected("the ID token's algorithm does not match its key"));
    }
    let key = DecodingKey::from_jwk(jwk).map_err(|_| rejected("the provider's key is unusable"))?;
    let mut validation = Validation::new(header.alg);
    validation.algorithms = vec![header.alg];
    validation.leeway = LEEWAY_SECS;
    validation.validate_exp = true;
    validation.validate_nbf = true;
    validation.set_issuer(&[expected.issuer]);
    validation.set_audience(&[expected.client_id]);
    validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
    let data = jsonwebtoken::decode::<Claims>(token, &key, &validation).map_err(|e| {
        OidcError::Rejected(format!("the ID token failed validation ({:?})", e.kind()))
    })?;
    let claims = data.claims;

    let audiences = match &claims.aud {
        Value::Array(list) => list.len(),
        _ => 1,
    };
    match claims.azp.as_deref() {
        Some(azp) if azp != expected.client_id => {
            return Err(rejected("the ID token was issued to another client"));
        }
        None if audiences > 1 => {
            return Err(rejected("the ID token has several audiences and no azp"));
        }
        _ => {}
    }
    let nonce_ok = claims
        .nonce
        .as_deref()
        .is_some_and(|nonce| constant_time_eq(nonce, expected.nonce));
    if !nonce_ok {
        return Err(rejected("the ID token's nonce does not match"));
    }
    let now = crate::auth::now().unix_timestamp();
    let skew = i64::try_from(LEEWAY_SECS).unwrap_or(60);
    if seconds(claims.iat.as_ref()).is_some_and(|iat| iat > now + skew) {
        return Err(rejected("the ID token was issued in the future"));
    }

    let rest = &claims.rest;
    let email_verified = match rest.get("email_verified") {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s.eq_ignore_ascii_case("true"),
        _ => false,
    };
    let username = match expected.username_claim {
        "sub" => Some(claims.sub.clone()),
        other => text_claim(rest.get(other)),
    };
    Ok(Identity {
        issuer: expected.issuer.to_owned(),
        subject: clean_subject(&claims.sub)?,
        email: text_claim(rest.get("email")),
        email_verified,
        username,
        display_name: text_claim(rest.get("name")),
        picture: text_claim(rest.get("picture")),
        groups: expected
            .groups_claim
            .map_or_else(Vec::new, |claim| strings(rest.get(claim))),
        amr: strings(claims.amr.as_ref()),
        acr: text_claim(claims.acr.as_ref()),
        auth_time: seconds(claims.auth_time.as_ref()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claims_are_read_defensively() {
        assert_eq!(strings(Some(&serde_json::json!(["a", 1, "b"]))), ["a", "b"]);
        assert_eq!(strings(Some(&serde_json::json!("solo"))), ["solo"]);
        assert_eq!(
            strings(Some(&serde_json::json!({"x": 1}))),
            Vec::<String>::new()
        );
        assert_eq!(seconds(Some(&serde_json::json!(12.7))), Some(12));
        assert_eq!(seconds(Some(&serde_json::json!("12"))), None);
        assert_eq!(text_claim(Some(&serde_json::json!("a\nb"))), None);
        assert!(clean_subject("").is_err());
        assert!(clean_subject(&"x".repeat(256)).is_err());
    }

    #[test]
    fn the_secret_goes_in_basic_auth_unless_only_post_is_offered() {
        let doc = |methods: Option<Vec<&str>>| Discovery {
            issuer: String::new(),
            authorization_endpoint: String::new(),
            token_endpoint: String::new(),
            jwks_uri: String::new(),
            token_endpoint_auth_methods_supported: methods
                .map(|m| m.into_iter().map(str::to_owned).collect()),
            code_challenge_methods_supported: None,
        };
        assert!(!doc(None).secret_in_body());
        assert!(!doc(Some(vec!["client_secret_basic", "client_secret_post"])).secret_in_body());
        assert!(doc(Some(vec!["client_secret_post"])).secret_in_body());
    }
}
