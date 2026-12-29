//! Host records: enrollment tokens, disabling and removal, the host lookup used by
//! authorization, the check that maps a client certificate to an enabled host, and the job
//! that removes expired tokens.
//!
//! Disabling or removing a host revokes every certificate it holds and announces the host
//! on [`WovenState::subscribe_revocations`](super::WovenState::subscribe_revocations), so the
//! live session is closed and the next connection is refused.

use std::net::IpAddr;

use axum::http::StatusCode;
use gw_db::repo::enroll_tokens::{EnrollTokenRepo, EnrollTokenRow, SqlEnrollTokenRepo};
use gw_db::repo::grants::{GrantRepo, SqlGrantRepo};
use gw_db::repo::hosts::{HostRepo, HostRow, SqlHostRepo};
use gw_db::repo::woven_certs::{SqlWovenCertRepo, WovenCertRepo};
use gw_db::{Db, DbError};
use time::OffsetDateTime;
use zeroize::Zeroizing;

use super::WovenState;
use super::ca::ClientCertId;
use super::install_commands::{HostInstall, InstallInputs, InstallSource, ReleaseDownloads};
use super::update_source;
use crate::app::AppState;
use crate::audit::{AuditEvent, AuditOutcome};
use crate::auth::{OpaqueToken, now, parse_timestamp, timestamp};
use crate::error::ApiError;
use crate::jobs::{Job, JobContext, JobDeps, JobFuture, JobReport, Schedule};
use crate::rbac::cache::Invalidation;
use crate::rbac::manage::audit_actor;
use crate::rbac::scope::{EntityLookup, LookupFuture};
use crate::rbac::{Authz, Scope, ScopeKind, Verb};

/// Lifetime of an enrollment token unless the request asks for another.
pub const DEFAULT_TOKEN_TTL_MINUTES: u32 = 30;
/// Longest lifetime of an enrollment token.
pub const MAX_TOKEN_TTL_MINUTES: u32 = 24 * 60;
/// Unused, unexpired tokens one account may hold.
pub const MAX_PENDING_TOKENS: i64 = 20;
/// Longest token label.
pub const MAX_LABEL: usize = 64;
/// Error code when the account holds [`MAX_PENDING_TOKENS`].
pub const ENROLL_TOKEN_LIMIT: &str = "enroll_token_limit";
/// Error code when no public host for Woven is configured.
pub const WOVEN_HOST_UNSET: &str = "woven_public_host_unset";

const CLEANUP_INTERVAL: std::time::Duration = std::time::Duration::from_mins(15);

/// Finds hosts in the database, for grants and checks on hosts.
#[derive(Debug, Clone)]
pub struct HostLookup {
    db: Db,
}

impl HostLookup {
    /// Lookup over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

impl EntityLookup for HostLookup {
    fn find<'a>(&'a self, id: &'a str) -> LookupFuture<'a> {
        Box::pin(async move {
            match SqlHostRepo::new(self.db.clone()).get(id).await {
                Ok(row) => Ok(Some(Scope::host(row.id))),
                Err(DbError::NotFound) => Ok(None),
                Err(other) => Err(other),
            }
        })
    }
}

/// A Woven connection whose client certificate maps to an enabled host. The Woven listener
/// inserts it into the request extensions of authenticated routes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WovenPeer {
    /// The host.
    pub host_id: String,
    /// Serial of the certificate the connection presented, lowercase hex.
    pub serial: String,
}

/// Why a client certificate does not admit a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PeerRejection {
    /// No such certificate or host, or the certificate does not parse.
    #[error("unknown certificate")]
    Unknown,
    /// The certificate was revoked.
    #[error("certificate revoked")]
    Revoked,
    /// The host is disabled.
    #[error("host disabled")]
    Disabled,
    /// The certificate expired.
    #[error("certificate expired")]
    Expired,
    /// The database could not be asked; the connection is refused.
    #[error("host check unavailable")]
    Unavailable,
}

impl PeerRejection {
    /// Whether Woven should be told it was revoked rather than that something failed.
    pub fn is_revocation(self) -> bool {
        matches!(self, Self::Revoked | Self::Disabled)
    }
}

/// Map a verified client certificate (DER) to its host at `at`: the serial must be one this
/// server issued for the host in the common name, unrevoked and unexpired, and the host must
/// exist and be enabled. Run on every connection; the TLS layer has already checked the chain.
pub async fn authenticate_peer(
    db: &Db,
    cert_der: &[u8],
    at: OffsetDateTime,
) -> Result<WovenPeer, PeerRejection> {
    let id = ClientCertId::parse(cert_der).ok_or(PeerRejection::Unknown)?;
    let unavailable = |error: DbError| {
        tracing::warn!(%error, "cannot check a Woven certificate");
        PeerRejection::Unavailable
    };
    let cert = match SqlWovenCertRepo::new(db.clone()).get_cert(&id.serial).await {
        Ok(cert) => cert,
        Err(DbError::NotFound) => return Err(PeerRejection::Unknown),
        Err(other) => return Err(unavailable(other)),
    };
    if cert.host_id != id.host_id {
        return Err(PeerRejection::Unknown);
    }
    if cert.revoked_at.is_some() {
        return Err(PeerRejection::Revoked);
    }
    if parse_timestamp(&cert.not_after).is_none_or(|end| end <= at) {
        return Err(PeerRejection::Expired);
    }
    let host = match SqlHostRepo::new(db.clone()).get(&cert.host_id).await {
        Ok(host) => host,
        Err(DbError::NotFound) => return Err(PeerRejection::Unknown),
        Err(other) => return Err(unavailable(other)),
    };
    if !host.enabled {
        return Err(PeerRejection::Disabled);
    }
    Ok(WovenPeer {
        host_id: host.id,
        serial: cert.serial,
    })
}

/// A new enrollment token, returned once.
pub struct CreatedEnrollment {
    /// Token row id.
    pub id: String,
    /// The token text (64 hex characters); shown once, never stored.
    pub token: Zeroizing<String>,
    /// Label of the token.
    pub label: String,
    /// The token is refused at or after this time.
    pub expires_at: String,
    /// Where Woven reaches this server.
    pub server_url: String,
    /// The CA fingerprint Woven pins.
    pub ca_sha256: String,
    /// The commands that install and enroll Woven in one go, per source.
    pub install: HostInstall,
}

impl std::fmt::Debug for CreatedEnrollment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreatedEnrollment")
            .field("id", &self.id)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// Clean a token label: trimmed, at most [`MAX_LABEL`] characters, no control characters.
pub fn clean_label(raw: Option<&str>) -> Result<String, ApiError> {
    let label = raw.map_or("", str::trim);
    if label.chars().count() > MAX_LABEL || label.chars().any(char::is_control) {
        return Err(ApiError::Validation(format!(
            "the label must be at most {MAX_LABEL} characters without control characters"
        )));
    }
    Ok(label.to_owned())
}

/// Host operations of the user API, built per request.
#[derive(Debug)]
pub struct Hosts<'a> {
    state: &'a AppState,
    db: &'a Db,
    woven: &'a WovenState,
}

impl<'a> Hosts<'a> {
    /// The service over `state`; an internal error when the database or Woven state is
    /// missing.
    pub fn new(state: &'a AppState) -> Result<Self, ApiError> {
        Ok(Self {
            state,
            db: state.db()?,
            woven: state.woven()?,
        })
    }

    /// Create an enrollment token for the acting account, valid for `ttl_minutes`.
    pub async fn create_enrollment(
        &self,
        authz: &Authz,
        label: String,
        ttl_minutes: u32,
        ip: IpAddr,
    ) -> Result<CreatedEnrollment, ApiError> {
        let creator = authz
            .account_id()
            .ok_or_else(|| ApiError::Forbidden("only accounts enroll hosts".into()))?
            .to_owned();
        if !(1..=MAX_TOKEN_TTL_MINUTES).contains(&ttl_minutes) {
            return Err(ApiError::Validation(format!(
                "ttl_minutes must be between 1 and {MAX_TOKEN_TTL_MINUTES}"
            )));
        }
        let endpoint = self.woven.endpoint().ok_or_else(|| ApiError::Coded {
            status: StatusCode::CONFLICT,
            code: WOVEN_HOST_UNSET,
            message:
                "set woven.public_host in the server configuration so hosts can reach this server"
                    .into(),
        })?;
        let secret = OpaqueToken::generate()?;
        let at = now();
        let row = EnrollTokenRow {
            id: gw_db::new_id(),
            token_hash: secret.hash().to_vec(),
            created_by: creator.clone(),
            label,
            created_at: timestamp(at),
            expires_at: timestamp(at + time::Duration::minutes(i64::from(ttl_minutes))),
            used_at: None,
            used_by_host: None,
        };
        let (repo, insert, now_text) = (
            SqlEnrollTokenRepo::new(self.db.clone()),
            row.clone(),
            row.created_at.clone(),
        );
        let stored = self
            .db
            .tx(move |tx| {
                Box::pin(async move {
                    let pending = repo
                        .count_pending_in(tx, &insert.created_by, &now_text)
                        .await?;
                    if pending >= MAX_PENDING_TOKENS {
                        return Ok(false);
                    }
                    repo.insert_in(tx, &insert).await?;
                    Ok(true)
                })
            })
            .await
            .map_err(ApiError::internal)?;
        if !stored {
            return Err(ApiError::Coded {
                status: StatusCode::CONFLICT,
                code: ENROLL_TOKEN_LIMIT,
                message: format!(
                    "at most {MAX_PENDING_TOKENS} unused enrollment tokens may be pending; wait for some to expire"
                ),
            });
        }
        self.state.auth.audit(
            AuditEvent::new("host.enroll_token_create", audit_actor(authz))
                .target("enroll_token", &row.id)
                .ip(ip)
                .summary(format!(
                    "enrollment token expiring {} ({ttl_minutes} minutes)",
                    row.expires_at
                )),
        );
        let (server_url, ca_sha256) = (endpoint.url(), self.woven.ca().fingerprint().to_owned());
        Ok(CreatedEnrollment {
            id: row.id,
            token: secret.to_hex(),
            label: row.label,
            expires_at: row.expires_at,
            install: self.install(&server_url, &ca_sha256),
            server_url,
            ca_sha256,
        })
    }

    /// The install commands for a server reached at `server_url` whose CA is `ca_sha256`.
    fn install(&self, server_url: &str, ca_sha256: &str) -> HostInstall {
        let bundle = self.woven.bundle();
        HostInstall::new(InstallInputs {
            default_source: InstallSource::from_setting(update_source::configured_source(
                self.state.settings.as_deref(),
            )),
            version: bundle.expected_version(),
            bundle: &bundle.status(),
            server_url,
            ca_sha256,
            downloads: &release_downloads(),
        })
    }

    /// The host `id` when `authz` holds `verb` on it: 404 when it does not exist or the
    /// caller cannot see it, 403 when the caller sees it but lacks the verb.
    pub async fn authorized(
        &self,
        authz: &Authz,
        id: &str,
        verb: Verb,
    ) -> Result<HostRow, ApiError> {
        let host = match SqlHostRepo::new(self.db.clone()).get(id).await {
            Ok(host) => host,
            Err(DbError::NotFound) => return Err(ApiError::not_found("not found")),
            Err(other) => return Err(ApiError::internal(other)),
        };
        authz.authorize(verb, Some(&Scope::host(host.id.clone())))?;
        Ok(host)
    }

    /// Disable `host` and revoke its certificates; its live session is closed. Idempotent.
    pub async fn disable(
        &self,
        authz: &Authz,
        host: HostRow,
        ip: IpAddr,
    ) -> Result<HostRow, ApiError> {
        let (hosts, certs, id, at) = (
            SqlHostRepo::new(self.db.clone()),
            SqlWovenCertRepo::new(self.db.clone()),
            host.id.clone(),
            timestamp(now()),
        );
        let (revoked, row) = self
            .db
            .tx(move |tx| {
                Box::pin(async move {
                    hosts.set_enabled_in(tx, &id, false).await?;
                    let revoked = certs.revoke_host_in(tx, &id, &at).await?;
                    Ok((revoked, hosts.get_in(tx, &id).await?))
                })
            })
            .await
            .map_err(|e| match e {
                DbError::NotFound => ApiError::not_found("not found"),
                other => ApiError::internal(other),
            })?;
        self.woven.announce_revocation(&row.id);
        self.state.auth.audit(
            AuditEvent::new("host.disable", audit_actor(authz))
                .target("host", &row.id)
                .ip(ip)
                .summary(format!(
                    "host {} disabled, {revoked} certificates revoked",
                    crate::audit::summary::label(&host.name)
                )),
        );
        Ok(row)
    }

    /// Remove `host`: revoke its certificates, drop the grants on it and delete it; its live
    /// session is closed.
    pub async fn delete(&self, authz: &Authz, host: HostRow, ip: IpAddr) -> Result<(), ApiError> {
        let (hosts, certs, grants, id, at) = (
            SqlHostRepo::new(self.db.clone()),
            SqlWovenCertRepo::new(self.db.clone()),
            SqlGrantRepo::new(self.db.clone()),
            host.id.clone(),
            timestamp(now()),
        );
        let revoked = self
            .db
            .tx(move |tx| {
                Box::pin(async move {
                    let revoked = certs.revoke_host_in(tx, &id, &at).await?;
                    grants
                        .delete_scope_in(tx, ScopeKind::Host.as_str(), &id)
                        .await?;
                    hosts.delete_in(tx, &id).await?;
                    Ok(revoked)
                })
            })
            .await
            .map_err(|e| match e {
                DbError::NotFound => ApiError::not_found("not found"),
                other => ApiError::internal(other),
            })?;
        self.woven.announce_revocation(&host.id);
        self.state.rbac.cache.invalidate(&Invalidation::All);
        self.state.auth.audit(
            AuditEvent::new("host.delete", audit_actor(authz))
                .target("host", &host.id)
                .ip(ip)
                .summary(format!(
                    "host {} removed, {revoked} certificates revoked",
                    crate::audit::summary::label(&host.name)
                )),
        );
        Ok(())
    }
}

/// Audit a refused Woven request without naming the token or the request body.
/// The release hosts install commands download from; a demo shows those of its example release.
fn release_downloads() -> ReleaseDownloads {
    #[cfg(feature = "demo")]
    if let Some(downloads) = crate::demo::presented_downloads() {
        return downloads;
    }
    ReleaseDownloads::built_in()
}

pub(super) fn audit_refused(state: &AppState, action: &'static str, ip: IpAddr, why: &str) {
    state.auth.audit(
        AuditEvent::new(action, crate::audit::AuditActor::Anonymous)
            .outcome(AuditOutcome::Denied)
            .ip(ip)
            .summary(why.to_owned()),
    );
}

/// Deletes enrollment tokens that expired unused.
pub struct EnrollTokenCleanup {
    db: Db,
}

impl EnrollTokenCleanup {
    /// The job over the database in `deps`.
    pub fn new(deps: &JobDeps) -> Self {
        Self {
            db: deps.db.clone(),
        }
    }
}

impl Job for EnrollTokenCleanup {
    fn name(&self) -> &'static str {
        "hosts.enroll_tokens_cleanup"
    }

    fn description(&self) -> &'static str {
        "Delete host enrollment tokens that expired unused"
    }

    fn schedule(&self) -> Schedule {
        Schedule::Interval(CLEANUP_INTERVAL)
    }

    fn run<'a>(&'a self, _ctx: &'a JobContext) -> JobFuture<'a> {
        Box::pin(async move {
            let removed = SqlEnrollTokenRepo::new(self.db.clone())
                .delete_expired_unused(&timestamp(now()))
                .await?;
            Ok(JobReport::new(format!(
                "{removed} expired enrollment tokens removed"
            )))
        })
    }
}
