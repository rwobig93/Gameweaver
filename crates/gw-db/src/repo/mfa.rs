//! Second factors: one TOTP authenticator per account and its one-time recovery codes.
//!
//! The TOTP secret is sealed in `secrets` and referenced by id; a trigger deletes it with
//! its row. Recovery codes are stored as SHA-256 only. Timestamps are fixed-width RFC 3339
//! UTC text supplied by the caller.

use std::fmt;
use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

/// One row of `user_mfa`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct MfaRow {
    /// The account.
    pub user_id: String,
    /// The sealed TOTP secret in `secrets`.
    pub totp_secret_id: String,
    /// When the first code confirmed the enrollment; `None` while it is pending.
    pub enabled_at: Option<String>,
    /// The newest accepted TOTP time step.
    pub last_used_step: Option<i64>,
    /// When the enrollment began.
    pub created_at: String,
}

impl MfaRow {
    /// Whether the enrollment was confirmed.
    pub fn enabled(&self) -> bool {
        self.enabled_at.is_some()
    }
}

/// One row of `recovery_codes`. `Debug` omits the hash.
#[derive(Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct RecoveryCodeRow {
    /// Row id.
    pub id: String,
    /// The account.
    pub user_id: String,
    /// SHA-256 of the normalised code.
    pub code_hash: Vec<u8>,
    /// When the code was used; `None` while it is still valid.
    pub used_at: Option<String>,
    /// When the code was issued.
    pub created_at: String,
}

impl fmt::Debug for RecoveryCodeRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecoveryCodeRow")
            .field("id", &self.id)
            .field("user_id", &self.user_id)
            .field("used_at", &self.used_at)
            .finish_non_exhaustive()
    }
}

/// Storage for second factors.
pub trait MfaRepo: Send + Sync {
    /// The authenticator of `user_id`, pending or enabled.
    fn get(&self, user_id: &str) -> impl Future<Output = Result<Option<MfaRow>, DbError>> + Send;
    /// Like [`MfaRepo::get`] inside `tx`.
    fn get_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
    ) -> impl Future<Output = Result<Option<MfaRow>, DbError>> + Send;
    /// Whether `user_id` has a confirmed authenticator.
    fn is_enabled(&self, user_id: &str) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Store a new pending authenticator; [`DbError::Conflict`] when one exists.
    fn insert_in(
        &self,
        tx: &mut Tx,
        row: &MfaRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Confirm the pending authenticator of `user_id` and record `step` as used;
    /// [`DbError::NotFound`] when there is no pending one.
    fn enable_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
        at: &str,
        step: i64,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Record `step` as used when it is newer than every step used before; `false` when it
    /// is not, or when no enabled authenticator exists. Atomic, so concurrent requests with
    /// the same code cannot both succeed.
    fn accept_step(
        &self,
        user_id: &str,
        step: i64,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Delete the authenticator of `user_id`; its secret goes with it. Returns whether it existed.
    fn delete_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Replace every recovery code of the account with `codes`.
    fn replace_recovery_codes_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
        codes: &[RecoveryCodeRow],
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// The recovery codes of `user_id` that were not used yet.
    fn unused_recovery_codes(
        &self,
        user_id: &str,
    ) -> impl Future<Output = Result<Vec<RecoveryCodeRow>, DbError>> + Send;
    /// Mark recovery code `id` used; `false` when it was used already.
    fn use_recovery_code(
        &self,
        id: &str,
        at: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Delete every recovery code of `user_id`; returns how many.
    fn delete_recovery_codes_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
    ) -> impl Future<Output = Result<u64, DbError>> + Send;
}

/// [`MfaRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlMfaRepo {
    db: Db,
}

impl SqlMfaRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

macro_rules! on_reader {
    ($db:expr, |$e:ident| $body:expr) => {
        match $db {
            Db::Sqlite(p) => {
                let $e = &p.reader;
                $body
            }
            Db::Postgres(p) => {
                let $e = &p.pool;
                $body
            }
        }
    };
}

macro_rules! on_writer {
    ($db:expr, |$e:ident| $body:expr) => {
        match $db {
            Db::Sqlite(p) => {
                let $e = &p.writer;
                $body
            }
            Db::Postgres(p) => {
                let $e = &p.pool;
                $body
            }
        }
    };
}

macro_rules! on_tx {
    ($tx:expr, |$c:ident| $body:expr) => {
        match $tx.conn() {
            TxConn::Sqlite($c) => $body,
            TxConn::Postgres($c) => $body,
        }
    };
}

mod sql {
    pub const GET: &str = "SELECT user_id, totp_secret_id, enabled_at, last_used_step, created_at FROM user_mfa WHERE user_id = $1";
    pub const ENABLED: &str =
        "SELECT COUNT(*) FROM user_mfa WHERE user_id = $1 AND enabled_at IS NOT NULL";
    pub const INSERT: &str = "INSERT INTO user_mfa (user_id, totp_secret_id, enabled_at, last_used_step, created_at) VALUES ($1, $2, $3, $4, $5)";
    pub const ENABLE: &str = "UPDATE user_mfa SET enabled_at = $1, last_used_step = $2 WHERE user_id = $3 AND enabled_at IS NULL";
    pub const ACCEPT_STEP: &str = "UPDATE user_mfa SET last_used_step = $1 WHERE user_id = $2 AND enabled_at IS NOT NULL AND (last_used_step IS NULL OR last_used_step < $3)";
    pub const DELETE: &str = "DELETE FROM user_mfa WHERE user_id = $1";
    pub const DELETE_CODES: &str = "DELETE FROM recovery_codes WHERE user_id = $1";
    pub const INSERT_CODE: &str = "INSERT INTO recovery_codes (id, user_id, code_hash, used_at, created_at) VALUES ($1, $2, $3, $4, $5)";
    pub const UNUSED_CODES: &str = "SELECT id, user_id, code_hash, used_at, created_at FROM recovery_codes WHERE user_id = $1 AND used_at IS NULL ORDER BY id";
    pub const USE_CODE: &str =
        "UPDATE recovery_codes SET used_at = $1 WHERE id = $2 AND used_at IS NULL";
}

impl MfaRepo for SqlMfaRepo {
    async fn get(&self, user_id: &str) -> Result<Option<MfaRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::GET)
            .bind(user_id)
            .fetch_optional(e)
            .await?))
    }

    async fn get_in(&self, tx: &mut Tx, user_id: &str) -> Result<Option<MfaRow>, DbError> {
        Ok(on_tx!(tx, |c| sqlx::query_as(sql::GET)
            .bind(user_id)
            .fetch_optional(c)
            .await?))
    }

    async fn is_enabled(&self, user_id: &str) -> Result<bool, DbError> {
        let (count,): (i64,) = on_reader!(&self.db, |e| sqlx::query_as(sql::ENABLED)
            .bind(user_id)
            .fetch_one(e)
            .await?);
        Ok(count > 0)
    }

    async fn insert_in(&self, tx: &mut Tx, row: &MfaRow) -> Result<(), DbError> {
        on_tx!(tx, |c| {
            sqlx::query(sql::INSERT)
                .bind(&row.user_id)
                .bind(&row.totp_secret_id)
                .bind(&row.enabled_at)
                .bind(row.last_used_step)
                .bind(&row.created_at)
                .execute(c)
                .await?;
        });
        Ok(())
    }

    async fn enable_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
        at: &str,
        step: i64,
    ) -> Result<(), DbError> {
        let affected = on_tx!(tx, |c| sqlx::query(sql::ENABLE)
            .bind(at)
            .bind(step)
            .bind(user_id)
            .execute(c)
            .await?
            .rows_affected());
        if affected == 0 {
            Err(DbError::NotFound)
        } else {
            Ok(())
        }
    }

    async fn accept_step(&self, user_id: &str, step: i64) -> Result<bool, DbError> {
        let affected = on_writer!(&self.db, |e| sqlx::query(sql::ACCEPT_STEP)
            .bind(step)
            .bind(user_id)
            .bind(step)
            .execute(e)
            .await?
            .rows_affected());
        Ok(affected > 0)
    }

    async fn delete_in(&self, tx: &mut Tx, user_id: &str) -> Result<bool, DbError> {
        let affected = on_tx!(tx, |c| sqlx::query(sql::DELETE)
            .bind(user_id)
            .execute(c)
            .await?
            .rows_affected());
        Ok(affected > 0)
    }

    async fn replace_recovery_codes_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
        codes: &[RecoveryCodeRow],
    ) -> Result<(), DbError> {
        on_tx!(tx, |c| {
            sqlx::query(sql::DELETE_CODES)
                .bind(user_id)
                .execute(&mut *c)
                .await?;
            for code in codes {
                sqlx::query(sql::INSERT_CODE)
                    .bind(&code.id)
                    .bind(user_id)
                    .bind(&code.code_hash)
                    .bind(&code.used_at)
                    .bind(&code.created_at)
                    .execute(&mut *c)
                    .await?;
            }
        });
        Ok(())
    }

    async fn unused_recovery_codes(&self, user_id: &str) -> Result<Vec<RecoveryCodeRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::UNUSED_CODES)
            .bind(user_id)
            .fetch_all(e)
            .await?))
    }

    async fn use_recovery_code(&self, id: &str, at: &str) -> Result<bool, DbError> {
        let affected = on_writer!(&self.db, |e| sqlx::query(sql::USE_CODE)
            .bind(at)
            .bind(id)
            .execute(e)
            .await?
            .rows_affected());
        Ok(affected > 0)
    }

    async fn delete_recovery_codes_in(&self, tx: &mut Tx, user_id: &str) -> Result<u64, DbError> {
        Ok(on_tx!(tx, |c| sqlx::query(sql::DELETE_CODES)
            .bind(user_id)
            .execute(c)
            .await?
            .rows_affected()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_hides_the_code_hash() {
        let row = RecoveryCodeRow {
            id: "r".into(),
            user_id: "u".into(),
            code_hash: vec![0xAB; 32],
            used_at: None,
            created_at: String::new(),
        };
        assert!(!format!("{row:?}").contains("171"));
    }
}
