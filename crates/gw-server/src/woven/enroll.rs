//! The Woven-facing enrollment and renewal routes, served on the Woven listener only:
//!
//! - `POST /woven/v1/enroll` takes a one-time token and a CSR without a client certificate.
//!   It is throttled per client address, has a 16 KiB body limit and answers every invalid,
//!   used or expired token with the same 401. The token is consumed in the same transaction
//!   that creates the host, records the certificate and makes the token's creator the owner.
//! - `POST /woven/v1/renew` needs the [`WovenPeer`] the listener attaches after checking the
//!   client certificate, and issues a new certificate once two thirds of the current one's
//!   validity have passed.
//!
//! Neither the token nor the CSR is ever logged or echoed back.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use axum::body::Bytes;
use axum::extract::{ConnectInfo, DefaultBodyLimit, FromRequestParts, State};
use axum::http::StatusCode;
use axum::http::header::CACHE_CONTROL;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Extension, Json, Router};
use gw_db::DbError;
use gw_db::repo::enroll_tokens::{EnrollTokenRepo, SqlEnrollTokenRepo};
use gw_db::repo::grants::{GrantRepo, SqlGrantRepo};
use gw_db::repo::host_allotment::{HostAllotmentRepo, SqlHostAllotmentRepo};
use gw_db::repo::hosts::{HostRepo, HostRow, SqlHostRepo};
use gw_db::repo::users::{SqlUserRepo, UserRepo};
use gw_db::repo::woven_certs::{SqlWovenCertRepo, WovenCertRepo, WovenCertRow};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tower_http::limit::RequestBodyLimitLayer;

use super::WovenState;
use super::ca::{CsrKey, IssuedCert, renewal_due};
use super::hosts::{WovenPeer, audit_refused};
use crate::app::AppState;
use crate::audit::{AuditActor, AuditEvent};
use crate::auth::{OpaqueToken, now, parse_timestamp, timestamp};
use crate::error::ApiError;
use crate::rbac::Scope;
use crate::rbac::cache::Invalidation;
use crate::rbac::manage::owner_row;

pub use gw_protocol::listener::{
    ENROLL_PATH, EnrollRequest, EnrollResponse, RENEW_PATH, RENEWAL_NOT_DUE, RenewRequest,
    RenewResponse,
};

/// Largest request body on these routes.
pub const BODY_LIMIT: usize = 16 * 1024;
/// Message of every refused enrollment token, whatever the reason.
const REFUSED: &str = "enrollment refused";

/// The enrollment and renewal routes, for the Woven listener.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route(ENROLL_PATH, post(enroll))
        .route(RENEW_PATH, post(renew))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .layer(RequestBodyLimitLayer::new(BODY_LIMIT))
}

/// The TCP peer address. Forwarding headers are ignored: the Woven listener terminates TLS
/// itself, so a forwarded address could only be a spoofed one.
#[derive(Debug, Clone, Copy)]
pub struct PeerAddr(pub IpAddr);

impl<S: Send + Sync> FromRequestParts<S> for PeerAddr {
    type Rejection = std::convert::Infallible;

    fn from_request_parts(
        parts: &mut Parts,
        _state: &S,
    ) -> impl Future<Output = Result<Self, Self::Rejection>> + Send {
        let ip = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED), |info| {
                info.0.ip().to_canonical()
            });
        std::future::ready(Ok(Self(ip)))
    }
}

/// Parse a JSON body without echoing any of it in the error.
fn parse_body<T: DeserializeOwned>(body: &[u8]) -> Result<T, ApiError> {
    serde_json::from_slice(body).map_err(|_| ApiError::Validation("invalid request body".into()))
}

fn no_store(body: impl Serialize) -> Response {
    (StatusCode::OK, [(CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

fn refused() -> ApiError {
    ApiError::Unauthorized(REFUSED.into())
}

/// Woven-reported host facts after validation.
#[derive(Debug, Clone)]
struct HostFacts {
    hostname: String,
    os: String,
    arch: String,
    woven_version: String,
}

fn field(name: &str, value: &str, max: usize, free_text: bool) -> Result<String, ApiError> {
    let value = value.trim();
    let valid = !value.is_empty()
        && value.chars().count() <= max
        && if free_text {
            !value.chars().any(char::is_control)
        } else {
            value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'))
        };
    if valid {
        Ok(value.to_owned())
    } else {
        Err(ApiError::Validation(format!(
            "{name} must be 1 to {max} characters{}",
            if free_text {
                " without control characters"
            } else {
                " of letters, digits, `.`, `_`, `+` and `-`"
            }
        )))
    }
}

impl HostFacts {
    fn from_request(request: &EnrollRequest) -> Result<Self, ApiError> {
        Ok(Self {
            hostname: field("hostname", &request.hostname, 128, true)?,
            os: field("os", &request.os, 32, false)?,
            arch: field("arch", &request.arch, 32, false)?,
            woven_version: field("woven_version", &request.woven_version, 64, false)?,
        })
    }
}

async fn enroll(State(state): State<AppState>, PeerAddr(ip): PeerAddr, body: Bytes) -> Response {
    match enroll_inner(&state, ip, &body).await {
        Ok(response) => no_store(response),
        Err(error) => error.into_response(),
    }
}

async fn enroll_inner(
    state: &AppState,
    ip: IpAddr,
    body: &[u8],
) -> Result<EnrollResponse, ApiError> {
    let woven = state.woven()?;
    // Counted before the body is read, so every attempt counts.
    woven
        .enroll_limit
        .hit(&ip.to_string())
        .map_err(|wait| ApiError::RateLimited {
            retry_after_secs: Some(wait.as_secs().max(1)),
        })?;
    let request: EnrollRequest = parse_body(body)?;
    let facts = HostFacts::from_request(&request)?;
    let csr =
        CsrKey::from_pem(&request.csr_pem).map_err(|e| ApiError::Validation(e.to_string()))?;
    let Some(token) = OpaqueToken::parse(&request.token) else {
        audit_refused(state, "host.enroll", ip, "malformed enrollment token");
        return Err(refused());
    };
    drop(request);
    enroll_host(state, woven, &token, &csr, facts, ip).await
}

/// Consume `token` and enroll a host over `csr`; 401 with one generic message for unknown,
/// used and expired tokens and tokens whose creator is disabled.
async fn enroll_host(
    state: &AppState,
    woven: &WovenState,
    token: &OpaqueToken,
    csr: &CsrKey,
    facts: HostFacts,
    ip: IpAddr,
) -> Result<EnrollResponse, ApiError> {
    let db = state.db()?;
    let host_id = gw_db::new_id();
    let at = now();
    // Signed before the token is checked, so the transaction never waits on the CA key;
    // a certificate for a refused token is dropped unrecorded and unseen.
    let issued = woven
        .ca()
        .key()
        .await
        .map_err(ApiError::internal)?
        .issue_client(csr, &host_id, at)
        .map_err(ApiError::internal)?;
    let tokens = SqlEnrollTokenRepo::new(db.clone());
    let allotments = SqlHostAllotmentRepo::new(db.clone());
    let visibility = crate::hosts::allotment::default_visibility(state.settings.as_ref());
    let hosts = SqlHostRepo::new(db.clone());
    let certs = SqlWovenCertRepo::new(db.clone());
    let grants = SqlGrantRepo::new(db.clone());
    let users = SqlUserRepo::new(db.clone());
    let (hash, now_text) = (token.hash(), timestamp(at));
    let record = cert_row(&issued, &host_id);
    let new_host = host_id.clone();
    let outcome = db
        .tx(move |tx| {
            Box::pin(async move {
                let Some(token) = tokens.consume_in(tx, &hash, &now_text).await? else {
                    return Ok(Err("invalid, used or expired enrollment token"));
                };
                let creator = users.get_in(tx, &token.created_by).await?;
                if creator.disabled {
                    // The token stays consumed: a disabled account's tokens must not work.
                    return Ok(Err("enrollment token of a disabled account"));
                }
                let name = if token.label.is_empty() {
                    facts.hostname
                } else {
                    token.label.clone()
                };
                let host = HostRow {
                    id: new_host.clone(),
                    name,
                    owner_id: Some(token.created_by.clone()),
                    enabled: true,
                    os: facts.os,
                    arch: facts.arch,
                    woven_version: facts.woven_version,
                    last_seen_at: None,
                    created_at: now_text.clone(),
                };
                hosts.create_in(tx, &host).await?;
                allotments
                    .set_visibility_in(tx, &new_host, visibility)
                    .await?;
                tokens.set_used_by_in(tx, &token.id, &new_host).await?;
                certs.insert_cert_in(tx, &record).await?;
                let owner = owner_row(
                    Scope::host(new_host.clone()).key(),
                    &token.created_by,
                    &token.created_by,
                );
                grants.set_owner_in(tx, &owner).await?;
                Ok(Ok((token, host)))
            })
        })
        .await
        .map_err(ApiError::internal)?;
    let (token_row, host) = match outcome {
        Ok(done) => done,
        Err(why) => {
            audit_refused(state, "host.enroll", ip, why);
            return Err(refused());
        }
    };
    state
        .rbac
        .cache
        .invalidate(&Invalidation::User(token_row.created_by.clone()));
    state.auth.audit(
        AuditEvent::new(
            "host.enroll",
            AuditActor::Woven {
                id: host.id.clone(),
            },
        )
        .target("host", &host.id)
        .ip(ip)
        .summary(format!(
            "host {} enrolled with token {} of account {}, certificate {}",
            crate::audit::summary::label(&host.name),
            token_row.id,
            token_row.created_by,
            issued.serial
        )),
    );
    Ok(EnrollResponse {
        host_id: host.id,
        cert_pem: issued.pem,
        ca_bundle_pem: woven.ca().bundle_pem(),
    })
}

fn cert_row(issued: &IssuedCert, host_id: &str) -> WovenCertRow {
    WovenCertRow {
        serial: issued.serial.clone(),
        host_id: host_id.to_owned(),
        issued_at: timestamp(issued.issued_at),
        not_after: timestamp(issued.not_after),
        revoked_at: None,
    }
}

async fn renew(
    State(state): State<AppState>,
    PeerAddr(ip): PeerAddr,
    peer: Option<Extension<WovenPeer>>,
    body: Bytes,
) -> Response {
    let result = match peer {
        Some(Extension(peer)) => renew_inner(&state, &peer, ip, &body).await,
        None => Err(ApiError::Unauthorized(
            "a valid client certificate is required".into(),
        )),
    };
    match result {
        Ok(response) => no_store(response),
        Err(error) => error.into_response(),
    }
}

async fn renew_inner(
    state: &AppState,
    peer: &WovenPeer,
    ip: IpAddr,
    body: &[u8],
) -> Result<RenewResponse, ApiError> {
    let woven = state.woven()?;
    let db = state.db()?;
    let request: RenewRequest = parse_body(body)?;
    let csr =
        CsrKey::from_pem(&request.csr_pem).map_err(|e| ApiError::Validation(e.to_string()))?;
    let current = match SqlWovenCertRepo::new(db.clone())
        .get_cert(&peer.serial)
        .await
    {
        Ok(cert) if cert.host_id == peer.host_id && cert.revoked_at.is_none() => cert,
        Ok(_) | Err(DbError::NotFound) => {
            audit_refused(
                state,
                "host.cert_renew",
                ip,
                "unknown or revoked certificate",
            );
            return Err(ApiError::Unauthorized("certificate not accepted".into()));
        }
        Err(other) => return Err(ApiError::internal(other)),
    };
    let at = now();
    let (Some(issued_at), Some(not_after)) = (
        parse_timestamp(&current.issued_at),
        parse_timestamp(&current.not_after),
    ) else {
        return Err(ApiError::internal(anyhow::anyhow!(
            "certificate {} has unreadable times",
            current.serial
        )));
    };
    if !renewal_due(issued_at, not_after, at) {
        return Err(ApiError::Coded {
            status: StatusCode::CONFLICT,
            code: RENEWAL_NOT_DUE,
            message: "renew once two thirds of the certificate's validity have passed".into(),
        });
    }
    let issued = woven
        .ca()
        .key()
        .await
        .map_err(ApiError::internal)?
        .issue_client(&csr, &peer.host_id, at)
        .map_err(ApiError::internal)?;
    let (hosts, certs, record, host_id) = (
        SqlHostRepo::new(db.clone()),
        SqlWovenCertRepo::new(db.clone()),
        cert_row(&issued, &peer.host_id),
        peer.host_id.clone(),
    );
    let stored = db
        .tx(move |tx| {
            Box::pin(async move {
                match hosts.get_in(tx, &host_id).await {
                    Ok(host) if host.enabled => {}
                    Ok(_) | Err(DbError::NotFound) => return Ok(false),
                    Err(other) => return Err(other),
                }
                certs.insert_cert_in(tx, &record).await?;
                Ok(true)
            })
        })
        .await
        .map_err(ApiError::internal)?;
    if !stored {
        audit_refused(state, "host.cert_renew", ip, "host disabled or removed");
        return Err(ApiError::Unauthorized("certificate not accepted".into()));
    }
    state.auth.audit(
        AuditEvent::new(
            "host.cert_renew",
            AuditActor::Woven {
                id: peer.host_id.clone(),
            },
        )
        .target("host", &peer.host_id)
        .ip(ip)
        .summary(format!(
            "certificate {} renewed as {}",
            current.serial, issued.serial
        )),
    );
    Ok(RenewResponse {
        cert_pem: issued.pem,
        ca_bundle_pem: woven.ca().bundle_pem(),
    })
}
