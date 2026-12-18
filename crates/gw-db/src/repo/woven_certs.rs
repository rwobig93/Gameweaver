//! The internal Woven certificate authority and the client certificates it issued.
//!
//! `woven_ca` holds the CA certificates (the private keys are sealed in `secrets`); rows that
//! are not retired form the trust bundle and exactly one of them is active, the one that
//! signs. `woven_certs` records every client certificate by serial so a connection can be
//! refused once its certificate is revoked. Timestamps are fixed-width RFC 3339 UTC text
//! supplied by the caller. SQL uses `$n` placeholders, which both dialects accept.

use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

/// One row of `woven_ca`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct WovenCaRow {
    /// Row id (`UUIDv7`).
    pub id: String,
    /// The CA certificate, PEM.
    pub cert_pem: String,
    /// Lowercase hex SHA-256 of the CA's `SubjectPublicKeyInfo`, the pin Woven checks.
    pub spki_sha256: String,
    /// Id of the sealed private key in `secrets`.
    pub key_secret_id: String,
    /// Whether this CA signs new certificates; at most one row is active.
    pub active: bool,
    /// End of the CA certificate's validity.
    pub not_after: String,
    /// Creation time.
    pub created_at: String,
    /// When the CA left the trust bundle.
    pub retired_at: Option<String>,
}

/// One row of `woven_certs`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct WovenCertRow {
    /// Certificate serial, lowercase hex.
    pub serial: String,
    /// The host the certificate names.
    pub host_id: String,
    /// Issue time.
    pub issued_at: String,
    /// End of validity.
    pub not_after: String,
    /// When the certificate was revoked.
    pub revoked_at: Option<String>,
}

/// Storage for the Woven CA and the certificates it issued.
pub trait WovenCertRepo: Send + Sync {
    /// The CAs that are not retired, the active one first.
    fn trusted_cas(&self) -> impl Future<Output = Result<Vec<WovenCaRow>, DbError>> + Send;
    /// Store a CA; [`DbError::Conflict`] when another active CA exists.
    fn insert_ca_in(
        &self,
        tx: &mut Tx,
        ca: &WovenCaRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Record an issued certificate; [`DbError::Conflict`] for a repeated serial or an
    /// unknown host.
    fn insert_cert_in(
        &self,
        tx: &mut Tx,
        cert: &WovenCertRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// One certificate by serial; [`DbError::NotFound`] when the serial is unknown.
    fn get_cert(&self, serial: &str) -> impl Future<Output = Result<WovenCertRow, DbError>> + Send;
    /// The certificates of a host, newest first.
    fn certs_for_host(
        &self,
        host_id: &str,
    ) -> impl Future<Output = Result<Vec<WovenCertRow>, DbError>> + Send;
    /// Revoke every unrevoked certificate of a host at `at`; returns how many.
    fn revoke_host_in(
        &self,
        tx: &mut Tx,
        host_id: &str,
        at: &str,
    ) -> impl Future<Output = Result<u64, DbError>> + Send;
}

/// [`WovenCertRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlWovenCertRepo {
    db: Db,
}

impl SqlWovenCertRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

macro_rules! ca_columns {
    () => {
        "id, cert_pem, spki_sha256, key_secret_id, active, not_after, created_at, retired_at"
    };
}

macro_rules! cert_columns {
    () => {
        "serial, host_id, issued_at, not_after, revoked_at"
    };
}

mod sql {
    pub const TRUSTED_CAS: &str = concat!(
        "SELECT ",
        ca_columns!(),
        " FROM woven_ca WHERE retired_at IS NULL ORDER BY active DESC, created_at DESC, id DESC"
    );
    pub const INSERT_CA: &str = concat!(
        "INSERT INTO woven_ca (",
        ca_columns!(),
        ") VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"
    );
    pub const INSERT_CERT: &str = concat!(
        "INSERT INTO woven_certs (",
        cert_columns!(),
        ") VALUES ($1, $2, $3, $4, $5)"
    );
    pub const GET_CERT: &str = concat!(
        "SELECT ",
        cert_columns!(),
        " FROM woven_certs WHERE serial = $1"
    );
    pub const HOST_CERTS: &str = concat!(
        "SELECT ",
        cert_columns!(),
        " FROM woven_certs WHERE host_id = $1 ORDER BY issued_at DESC, serial DESC"
    );
    pub const REVOKE_HOST: &str =
        "UPDATE woven_certs SET revoked_at = $2 WHERE host_id = $1 AND revoked_at IS NULL";
}

impl WovenCertRepo for SqlWovenCertRepo {
    async fn trusted_cas(&self) -> Result<Vec<WovenCaRow>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::TRUSTED_CAS)
                    .fetch_all(&p.reader)
                    .await?
            }
            Db::Postgres(p) => sqlx::query_as(sql::TRUSTED_CAS).fetch_all(&p.pool).await?,
        })
    }

    async fn insert_ca_in(&self, tx: &mut Tx, ca: &WovenCaRow) -> Result<(), DbError> {
        macro_rules! run {
            ($c:expr) => {
                sqlx::query(sql::INSERT_CA)
                    .bind(&ca.id)
                    .bind(&ca.cert_pem)
                    .bind(&ca.spki_sha256)
                    .bind(&ca.key_secret_id)
                    .bind(ca.active)
                    .bind(&ca.not_after)
                    .bind(&ca.created_at)
                    .bind(&ca.retired_at)
                    .execute($c)
                    .await?
                    .rows_affected()
            };
        }
        match tx.conn() {
            TxConn::Sqlite(c) => run!(c),
            TxConn::Postgres(c) => run!(c),
        };
        Ok(())
    }

    async fn insert_cert_in(&self, tx: &mut Tx, cert: &WovenCertRow) -> Result<(), DbError> {
        macro_rules! run {
            ($c:expr) => {
                sqlx::query(sql::INSERT_CERT)
                    .bind(&cert.serial)
                    .bind(&cert.host_id)
                    .bind(&cert.issued_at)
                    .bind(&cert.not_after)
                    .bind(&cert.revoked_at)
                    .execute($c)
                    .await?
                    .rows_affected()
            };
        }
        match tx.conn() {
            TxConn::Sqlite(c) => run!(c),
            TxConn::Postgres(c) => run!(c),
        };
        Ok(())
    }

    async fn get_cert(&self, serial: &str) -> Result<WovenCertRow, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::GET_CERT)
                    .bind(serial)
                    .fetch_one(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::GET_CERT)
                    .bind(serial)
                    .fetch_one(&p.pool)
                    .await?
            }
        })
    }

    async fn certs_for_host(&self, host_id: &str) -> Result<Vec<WovenCertRow>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::HOST_CERTS)
                    .bind(host_id)
                    .fetch_all(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::HOST_CERTS)
                    .bind(host_id)
                    .fetch_all(&p.pool)
                    .await?
            }
        })
    }

    async fn revoke_host_in(&self, tx: &mut Tx, host_id: &str, at: &str) -> Result<u64, DbError> {
        macro_rules! run {
            ($c:expr) => {
                sqlx::query(sql::REVOKE_HOST)
                    .bind(host_id)
                    .bind(at)
                    .execute($c)
                    .await?
                    .rows_affected()
            };
        }
        Ok(match tx.conn() {
            TxConn::Sqlite(c) => run!(c),
            TxConn::Postgres(c) => run!(c),
        })
    }
}
