//! What the SMTP check has proven about the current settings.
//!
//! The status is derived, never stored as a value that could be left stale. A pass of the
//! check stores a digest of the whole configuration, sealed; the status is whatever the
//! current settings still match. Changing any SMTP setting, from the API, the database or
//! an environment variable, makes the digests differ, so the status drops back to
//! `configured` with no hook that could be forgotten.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gw_db::Db;
use gw_db::repo::email_outbox::{EmailStateRepo, EmailStateRow, SqlEmailStateRepo};
use serde::Serialize;
use utoipa::ToSchema;

use super::EmailError;
use super::transport::SmtpConfig;
use crate::auth::{now, timestamp};
use crate::crypto::{SecretBinding, SecretStore};

/// How long a computed status is reused.
const CACHE_TTL: Duration = Duration::from_secs(5);

/// How far the SMTP settings are proven.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SmtpStatus {
    /// No host or sender is set.
    Unconfigured,
    /// Settings exist and have not passed a check since the last change.
    Configured,
    /// The server accepted a connection and the credentials.
    Validated,
    /// Validated, and a test message was delivered since the last change.
    Verified,
}

/// A level of the check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Proof {
    /// Connection and sign-in passed.
    Validated,
    /// A test message was delivered; implies [`Proof::Validated`].
    Verified,
}

impl Proof {
    fn kind(self) -> &'static str {
        match self {
            Self::Validated => "validated",
            Self::Verified => "verified",
        }
    }
}

#[derive(Debug, Clone)]
struct Cached {
    digest: String,
    status: SmtpStatus,
    at: Instant,
}

/// Reads and records the proof of the check.
#[derive(Debug)]
pub struct StatusStore {
    db: Db,
    repo: SqlEmailStateRepo,
    secrets: Arc<SecretStore>,
    cache: Mutex<Option<Cached>>,
}

fn binding(kind: &str) -> SecretBinding<'_> {
    SecretBinding::new("email_status", kind, "secret_id")
}

impl StatusStore {
    /// A store over `db`; digests are sealed with `secrets`.
    pub fn new(db: Db, secrets: Arc<SecretStore>) -> Self {
        Self {
            repo: SqlEmailStateRepo::new(db.clone()),
            db,
            secrets,
            cache: Mutex::new(None),
        }
    }

    fn cached(&self) -> std::sync::MutexGuard<'_, Option<Cached>> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn proven(&self, proof: Proof, digest: &str) -> Result<bool, EmailError> {
        let Some(row) = self.repo.get(proof.kind()).await? else {
            return Ok(false);
        };
        let stored = self
            .secrets
            .open(&row.secret_id, &binding(proof.kind()))
            .await;
        Ok(match stored {
            Ok(secret) => {
                use secrecy::ExposeSecret;
                secret.expose_secret() == digest
            }
            // A digest that cannot be opened proves nothing.
            Err(_) => false,
        })
    }

    /// The status of `config`.
    pub async fn status(&self, config: &SmtpConfig) -> Result<SmtpStatus, EmailError> {
        if !config.is_configured() {
            return Ok(SmtpStatus::Unconfigured);
        }
        let digest = config.digest();
        if let Some(cached) = self.cached().as_ref()
            && cached.digest == digest
            && cached.at.elapsed() < CACHE_TTL
        {
            return Ok(cached.status);
        }
        let status = if self.proven(Proof::Verified, &digest).await? {
            SmtpStatus::Verified
        } else if self.proven(Proof::Validated, &digest).await? {
            SmtpStatus::Validated
        } else {
            SmtpStatus::Configured
        };
        *self.cached() = Some(Cached {
            digest,
            status,
            at: Instant::now(),
        });
        Ok(status)
    }

    /// Record that `config` passed `proof`; a verified configuration is validated as well.
    pub async fn record(&self, config: &SmtpConfig, proof: Proof) -> Result<(), EmailError> {
        let digest = config.digest();
        let kinds: &[Proof] = match proof {
            Proof::Validated => &[Proof::Validated],
            Proof::Verified => &[Proof::Validated, Proof::Verified],
        };
        let at = timestamp(now());
        let mut work = Vec::new();
        for kind in kinds {
            let row = self.secrets.seal_row(&binding(kind.kind()), &digest)?;
            work.push((kind.kind(), row));
        }
        let (repo, secrets) = (self.repo.clone(), Arc::clone(&self.secrets));
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    for (kind, sealed) in work {
                        let old = repo.get_in(tx, kind).await?;
                        secrets.insert_in(tx, &sealed).await?;
                        repo.upsert_in(
                            tx,
                            &EmailStateRow {
                                kind: kind.to_owned(),
                                secret_id: sealed.id.clone(),
                                at: at.clone(),
                            },
                        )
                        .await?;
                        if let Some(old) = old {
                            secrets.delete_in(tx, &old.secret_id).await?;
                        }
                    }
                    Ok(())
                })
            })
            .await?;
        *self.cached() = None;
        Ok(())
    }
}
