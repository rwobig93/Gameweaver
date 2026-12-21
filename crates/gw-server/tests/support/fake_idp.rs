//! An in-process identity provider on 127.0.0.1: OIDC discovery, a key set with RSA, P-256
//! and Ed25519 keys generated at start, a token endpoint that checks PKCE and the client
//! credentials, signed ID tokens, and Discord- and Spotify-style profile endpoints.
//!
//! The test plays the browser: it reads the authorization URL the server redirects to and
//! calls [`FakeIdp::authorize`], which records the request and returns the code the
//! provider would send back.
#![allow(dead_code, unreachable_pub, clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use aws_lc_rs::digest::{SHA256, digest};
use aws_lc_rs::rand::{SystemRandom, fill};
use aws_lc_rs::rsa::KeySize;
use aws_lc_rs::signature::{
    ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, Ed25519KeyPair, KeyPair, RSA_PKCS1_SHA256,
    RsaKeyPair,
};
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use gw_common::net::{Url, encode_component};
use gw_server::auth::oidc::b64url;
use serde_json::{Value, json};

/// Signature algorithm of the next ID token.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Alg {
    #[default]
    Rs256,
    Es256,
    EdDsa,
}

impl Alg {
    fn name(self) -> &'static str {
        match self {
            Self::Rs256 => "RS256",
            Self::Es256 => "ES256",
            Self::EdDsa => "EdDSA",
        }
    }
}

/// A defect put into the next ID token.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Tamper {
    #[default]
    None,
    /// The payload changes after signing.
    Signature,
    /// `alg: none` and no signature.
    AlgNone,
    /// Issued to another client.
    Audience,
    /// A nonce the browser never had.
    Nonce,
    /// Expired an hour ago.
    Expired,
    /// Another issuer.
    Issuer,
    /// Signed with a key the key set never lists.
    UnpublishedKey,
}

enum Signer {
    Rsa(RsaKeyPair),
    Ec(EcdsaKeyPair),
    Ed(Ed25519KeyPair),
}

struct Key {
    kid: String,
    alg: Alg,
    signer: Signer,
}

fn random_hex(len: usize) -> String {
    let mut bytes = vec![0_u8; len];
    fill(&mut bytes).unwrap();
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// Content of a DER INTEGER without leading zeros, and the input after it.
fn der_read(input: &[u8], tag: u8) -> (&[u8], &[u8]) {
    assert_eq!(input[0], tag, "unexpected DER tag");
    let (len, start) = match input[1] {
        short if short < 0x80 => (usize::from(short), 2),
        0x81 => (usize::from(input[2]), 3),
        0x82 => ((usize::from(input[2]) << 8) | usize::from(input[3]), 4),
        other => panic!("unexpected DER length {other}"),
    };
    (&input[start..start + len], &input[start + len..])
}

fn strip_zeros(bytes: &[u8]) -> Vec<u8> {
    bytes.iter().copied().skip_while(|b| *b == 0).collect()
}

impl Key {
    fn generate(alg: Alg) -> Self {
        let signer = match alg {
            Alg::Rs256 => Signer::Rsa(RsaKeyPair::generate(KeySize::Rsa2048).unwrap()),
            Alg::Es256 => {
                Signer::Ec(EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING).unwrap())
            }
            Alg::EdDsa => Signer::Ed(Ed25519KeyPair::generate().unwrap()),
        };
        Self {
            kid: random_hex(8),
            alg,
            signer,
        }
    }

    fn jwk(&self) -> Value {
        let common = json!({ "kid": self.kid, "use": "sig", "alg": self.alg.name() });
        let mut jwk = match &self.signer {
            Signer::Rsa(key) => {
                // RFC 8017 RSAPublicKey: SEQUENCE { INTEGER n, INTEGER e }.
                let (sequence, _) = der_read(key.public_key().as_ref(), 0x30);
                let (n, rest) = der_read(sequence, 0x02);
                let (e, _) = der_read(rest, 0x02);
                json!({ "kty": "RSA", "n": b64url(&strip_zeros(n)), "e": b64url(&strip_zeros(e)) })
            }
            Signer::Ec(key) => {
                let point = key.public_key().as_ref();
                assert_eq!(point.len(), 65, "uncompressed P-256 point");
                json!({
                    "kty": "EC",
                    "crv": "P-256",
                    "x": b64url(&point[1..33]),
                    "y": b64url(&point[33..65]),
                })
            }
            Signer::Ed(key) => {
                json!({ "kty": "OKP", "crv": "Ed25519", "x": b64url(key.public_key().as_ref()) })
            }
        };
        let object = jwk.as_object_mut().unwrap();
        for (name, value) in common.as_object().unwrap() {
            object.insert(name.clone(), value.clone());
        }
        jwk
    }

    fn sign(&self, message: &[u8]) -> Vec<u8> {
        match &self.signer {
            Signer::Rsa(key) => {
                let mut signature = vec![0_u8; key.public_modulus_len()];
                key.sign(
                    &RSA_PKCS1_SHA256,
                    &SystemRandom::new(),
                    message,
                    &mut signature,
                )
                .unwrap();
                signature
            }
            Signer::Ec(key) => key
                .sign(&SystemRandom::new(), message)
                .unwrap()
                .as_ref()
                .to_vec(),
            Signer::Ed(key) => key.sign(message).as_ref().to_vec(),
        }
    }
}

struct Grant {
    nonce: Option<String>,
    challenge: String,
    redirect_uri: String,
    claims: Value,
}

struct Inner {
    base: String,
    client_id: String,
    client_secret: String,
    keys: Vec<Key>,
    unpublished: Key,
    alg: Alg,
    tamper: Tamper,
    jwks_uri: Option<String>,
    authorization_endpoint: Option<String>,
    token_redirect: bool,
    redirected_calls: usize,
    codes: HashMap<String, Grant>,
    access: HashMap<String, Value>,
    token_calls: usize,
    jwks_calls: usize,
}

type Shared = Arc<Mutex<Inner>>;

fn lock(inner: &Shared) -> MutexGuard<'_, Inner> {
    inner.lock().unwrap()
}

/// What the browser was sent to the provider with.
#[derive(Debug, Clone)]
pub struct Authorization {
    /// The code to return to the callback.
    pub code: String,
    /// The state to return to the callback.
    pub state: String,
    /// Every parameter of the authorization URL.
    pub params: HashMap<String, String>,
}

/// The running provider.
#[derive(Clone)]
pub struct FakeIdp {
    /// `http://127.0.0.1:<port>`; the issuer and the base of every endpoint.
    pub base: String,
    /// The client id the server is registered with.
    pub client_id: String,
    /// The client secret, generated at start.
    pub client_secret: String,
    inner: Shared,
}

fn now() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap()
}

fn std_base64(bytes: &[u8]) -> String {
    let url = b64url(bytes).replace('-', "+").replace('_', "/");
    let padding = (4 - url.len() % 4) % 4;
    format!("{url}{}", "=".repeat(padding))
}

fn oauth_error(code: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        axum::Json(json!({ "error": code })),
    )
        .into_response()
}

fn parse_form(text: &str) -> HashMap<String, String> {
    Url::parse(&format!("http://form.invalid/?{text}"))
        .unwrap()
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

async fn discovery(State(inner): State<Shared>) -> Response {
    let inner = lock(&inner);
    let base = &inner.base;
    axum::Json(json!({
        "issuer": base,
        "authorization_endpoint": inner.authorization_endpoint.clone().unwrap_or_else(|| format!("{base}/authorize")),
        "token_endpoint": format!("{base}/token"),
        "jwks_uri": inner.jwks_uri.clone().unwrap_or_else(|| format!("{base}/jwks")),
        "response_types_supported": ["code"],
        "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": ["RS256", "ES256", "EdDSA"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["client_secret_basic", "client_secret_post"],
    }))
    .into_response()
}

async fn jwks(State(inner): State<Shared>) -> Response {
    let mut inner = lock(&inner);
    inner.jwks_calls += 1;
    let keys: Vec<Value> = inner.keys.iter().map(Key::jwk).collect();
    axum::Json(json!({ "keys": keys })).into_response()
}

fn mint(inner: &mut Inner, grant: &Grant) -> String {
    let tamper = std::mem::take(&mut inner.tamper);
    let at = now();
    let mut claims = json!({
        "iss": inner.base,
        "aud": inner.client_id,
        "iat": at,
        "exp": at + 300,
        "nonce": grant.nonce,
    });
    let object = claims.as_object_mut().unwrap();
    for (name, value) in grant.claims.as_object().unwrap() {
        object.insert(name.clone(), value.clone());
    }
    match tamper {
        Tamper::Audience => {
            object.insert("aud".into(), json!("someone-else"));
        }
        Tamper::Nonce => {
            object.insert("nonce".into(), json!(random_hex(16)));
        }
        Tamper::Expired => {
            object.insert("iat".into(), json!(at - 7200));
            object.insert("exp".into(), json!(at - 3600));
        }
        Tamper::Issuer => {
            object.insert("iss".into(), json!("https://issuer.invalid"));
        }
        _ => {}
    }
    let key = if tamper == Tamper::UnpublishedKey {
        &inner.unpublished
    } else {
        inner
            .keys
            .iter()
            .find(|k| k.alg == inner.alg)
            .expect("a published key of the chosen algorithm")
    };
    let alg = if tamper == Tamper::AlgNone {
        "none"
    } else {
        key.alg.name()
    };
    let header = json!({ "alg": alg, "kid": key.kid, "typ": "JWT" });
    let input = format!(
        "{}.{}",
        b64url(header.to_string().as_bytes()),
        b64url(claims.to_string().as_bytes())
    );
    match tamper {
        Tamper::AlgNone => format!("{input}."),
        Tamper::Signature => {
            let signature = b64url(&key.sign(input.as_bytes()));
            claims["sub"] = json!("someone-else");
            format!(
                "{}.{}.{signature}",
                b64url(header.to_string().as_bytes()),
                b64url(claims.to_string().as_bytes())
            )
        }
        _ => format!("{input}.{}", b64url(&key.sign(input.as_bytes()))),
    }
}

async fn token(State(inner): State<Shared>, headers: HeaderMap, body: String) -> Response {
    let mut inner = lock(&inner);
    inner.token_calls += 1;
    if inner.token_redirect {
        let location = format!("{}/token-followed", inner.base);
        return (
            StatusCode::TEMPORARY_REDIRECT,
            [(header::LOCATION, location)],
        )
            .into_response();
    }
    let form = parse_form(&body);
    if form.get("grant_type").map(String::as_str) != Some("authorization_code") {
        return oauth_error("unsupported_grant_type");
    }
    let mut basic = String::new();
    encode_component(&mut basic, &inner.client_id);
    basic.push(':');
    encode_component(&mut basic, &inner.client_secret);
    let basic_ok = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == format!("Basic {}", std_base64(basic.as_bytes())));
    let post_ok = form.get("client_id") == Some(&inner.client_id)
        && form.get("client_secret") == Some(&inner.client_secret);
    if !basic_ok && !post_ok {
        return oauth_error("invalid_client");
    }
    let Some(grant) = form.get("code").and_then(|c| inner.codes.remove(c)) else {
        return oauth_error("invalid_grant");
    };
    if form.get("redirect_uri") != Some(&grant.redirect_uri) {
        return oauth_error("invalid_grant");
    }
    let verifier = form.get("code_verifier").cloned().unwrap_or_default();
    if b64url(digest(&SHA256, verifier.as_bytes()).as_ref()) != grant.challenge {
        return oauth_error("invalid_grant");
    }
    let access_token = random_hex(16);
    inner
        .access
        .insert(access_token.clone(), grant.claims.clone());
    let mut reply =
        json!({ "access_token": access_token, "token_type": "Bearer", "expires_in": 300 });
    if grant.nonce.is_some() {
        reply["id_token"] = json!(mint(&mut inner, &grant));
    }
    axum::Json(reply).into_response()
}

async fn followed(State(inner): State<Shared>) -> Response {
    lock(&inner).redirected_calls += 1;
    oauth_error("invalid_grant")
}

async fn profile(State(inner): State<Shared>, headers: HeaderMap) -> Response {
    let inner = lock(&inner);
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    match token.and_then(|t| inner.access.get(t)) {
        Some(profile) => axum::Json(profile.clone()).into_response(),
        None => StatusCode::UNAUTHORIZED.into_response(),
    }
}

impl FakeIdp {
    /// Start a provider with one key per algorithm, signing with RS256.
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let inner = Arc::new(Mutex::new(Inner {
            base: base.clone(),
            client_id: "gameweaver-test".into(),
            client_secret: random_hex(24),
            keys: vec![
                Key::generate(Alg::Rs256),
                Key::generate(Alg::Es256),
                Key::generate(Alg::EdDsa),
            ],
            unpublished: Key::generate(Alg::Es256),
            alg: Alg::Rs256,
            tamper: Tamper::None,
            jwks_uri: None,
            authorization_endpoint: None,
            token_redirect: false,
            redirected_calls: 0,
            codes: HashMap::new(),
            access: HashMap::new(),
            token_calls: 0,
            jwks_calls: 0,
        }));
        let app = Router::new()
            .route("/.well-known/openid-configuration", get(discovery))
            .route("/jwks", get(jwks))
            .route("/token", post(token))
            .route("/token-followed", post(followed))
            .route("/users/@me", get(profile))
            .route("/v1/me", get(profile))
            .with_state(Arc::clone(&inner));
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let (client_id, client_secret) = {
            let guard = lock(&inner);
            (guard.client_id.clone(), guard.client_secret.clone())
        };
        Self {
            base,
            client_id,
            client_secret,
            inner,
        }
    }

    /// Accept the authorization request at `url` for a user described by `claims` (ID
    /// token claims, or the profile for OAuth kinds).
    pub fn authorize(&self, url: &str, claims: Value) -> Authorization {
        let params: HashMap<String, String> = Url::parse(url)
            .unwrap()
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        assert_eq!(params["response_type"], "code");
        assert_eq!(params["client_id"], self.client_id);
        assert_eq!(params["code_challenge_method"], "S256");
        assert_eq!(params["code_challenge"].len(), 43);
        let code = random_hex(16);
        lock(&self.inner).codes.insert(
            code.clone(),
            Grant {
                nonce: params.get("nonce").cloned(),
                challenge: params["code_challenge"].clone(),
                redirect_uri: params["redirect_uri"].clone(),
                claims,
            },
        );
        Authorization {
            code,
            state: params["state"].clone(),
            params,
        }
    }

    /// Sign the following ID tokens with `alg`.
    pub fn use_alg(&self, alg: Alg) {
        lock(&self.inner).alg = alg;
    }

    /// Put `tamper` into the next ID token.
    pub fn tamper_next(&self, tamper: Tamper) {
        lock(&self.inner).tamper = tamper;
    }

    /// Replace the key of `alg` with a new one under a new key id.
    pub fn rotate(&self, alg: Alg) {
        let mut inner = lock(&self.inner);
        inner.keys.retain(|k| k.alg != alg);
        inner.keys.push(Key::generate(alg));
    }

    /// Advertise `uri` as the key set in the discovery document.
    pub fn advertise_jwks_uri(&self, uri: Option<String>) {
        lock(&self.inner).jwks_uri = uri;
    }

    /// Advertise `uri` as the authorization endpoint in the discovery document.
    pub fn advertise_authorization_endpoint(&self, uri: Option<String>) {
        lock(&self.inner).authorization_endpoint = uri;
    }

    /// Answer token requests with a 307 to another endpoint of this provider.
    pub fn redirect_token_requests(&self, on: bool) {
        lock(&self.inner).token_redirect = on;
    }

    /// Requests the redirect target of the token endpoint received.
    pub fn redirected_calls(&self) -> usize {
        lock(&self.inner).redirected_calls
    }

    /// Requests the token endpoint received.
    pub fn token_calls(&self) -> usize {
        lock(&self.inner).token_calls
    }

    /// Requests the key set endpoint received.
    pub fn jwks_calls(&self) -> usize {
        lock(&self.inner).jwks_calls
    }
}
