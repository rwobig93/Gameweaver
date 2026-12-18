//! One-time tokens that confirm an email address or an email change.
//!
//! Only the SHA-256 of a token is stored, and a token is deleted when it is taken, so it
//! works once. Timestamps are fixed-width RFC 3339 UTC text supplied by the caller. SQL uses
//! `$n` placeholders, which both dialects accept.

use std::fmt;
use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

/// Purpose of a token that confirms the account's current address.
pub const VERIFY: &str = "verify";
/// Purpose of a token that confirms a new address before it replaces the current one.
pub const CHANGE_EMAIL: &str = "change_email";

/// One row of `email_tokens`.
#[derive(Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct EmailTokenRow {
    /// Row id (`UUIDv7`).
    pub id: String,
    /// The account the token belongs to.
    pub user_id: String,
    /// [`VERIFY`] or [`CHANGE_EMAIL`].
    pub purpose: String,
    /// SHA-256 of the token handed to the user.
    pub token_hash: Vec<u8>,
    /// The address the token confirms.
    pub target_email: String,
    /// Who asked for it: the account's id.
    pub created_by: String,
    /// Issue time.
    pub created_at: String,
    /// The token is refused at or after this time.
    pub expires_at: String,
}

impl fmt::Debug for EmailTokenRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EmailTokenRow")
            .field("id", &self.id)
            .field("user_id", &self.user_id)
            .field("purpose", &self.purpose)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// Storage for email confirmation tokens.
pub trait EmailTokenRepo: Send + Sync {
    /// Store a token.
    fn insert_in(
        &self,
        tx: &mut Tx,
        token: &EmailTokenRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Delete the token with `token_hash` and return it when it had not expired at `now`.
    ///
    /// The delete decides the winner, so a token is taken at most once even under races.
    fn take_in(
        &self,
        tx: &mut Tx,
        token_hash: &[u8],
        now: &str,
    ) -> impl Future<Output = Result<Option<EmailTokenRow>, DbError>> + Send;
    /// Delete the tokens of `user_id` with `purpose`, or all of them when it is `None`.
    fn delete_for_user_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
        purpose: Option<&str>,
    ) -> impl Future<Output = Result<u64, DbError>> + Send;
    /// The tokens of `user_id`, newest first.
    fn list_for_user(
        &self,
        user_id: &str,
    ) -> impl Future<Output = Result<Vec<EmailTokenRow>, DbError>> + Send;
    /// Delete tokens that expired at or before `now`; returns how many.
    fn delete_expired(&self, now: &str) -> impl Future<Output = Result<u64, DbError>> + Send;
}

/// [`EmailTokenRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlEmailTokenRepo {
    db: Db,
}

impl SqlEmailTokenRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

macro_rules! columns {
    () => {
        "id, user_id, purpose, token_hash, target_email, created_by, created_at, expires_at"
    };
}

mod sql {
    pub const INSERT: &str = concat!(
        "INSERT INTO email_tokens (",
        columns!(),
        ") VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"
    );
    pub const GET: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM email_tokens WHERE token_hash = $1"
    );
    pub const DELETE: &str = "DELETE FROM email_tokens WHERE token_hash = $1";
    pub const DELETE_USER: &str = "DELETE FROM email_tokens WHERE user_id = $1";
    pub const DELETE_USER_PURPOSE: &str =
        "DELETE FROM email_tokens WHERE user_id = $1 AND purpose = $2";
    pub const LIST_USER: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM email_tokens WHERE user_id = $1 ORDER BY created_at DESC, id DESC"
    );
    pub const DELETE_EXPIRED: &str = "DELETE FROM email_tokens WHERE expires_at <= $1";
}

impl EmailTokenRepo for SqlEmailTokenRepo {
    async fn insert_in(&self, tx: &mut Tx, token: &EmailTokenRow) -> Result<(), DbError> {
        macro_rules! run {
            ($c:expr) => {
                sqlx::query(sql::INSERT)
                    .bind(&token.id)
                    .bind(&token.user_id)
                    .bind(&token.purpose)
                    .bind(&token.token_hash)
                    .bind(&token.target_email)
                    .bind(&token.created_by)
                    .bind(&token.created_at)
                    .bind(&token.expires_at)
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

    async fn take_in(
        &self,
        tx: &mut Tx,
        token_hash: &[u8],
        now: &str,
    ) -> Result<Option<EmailTokenRow>, DbError> {
        macro_rules! run {
            ($c:expr) => {{
                let c = $c;
                let row: Option<EmailTokenRow> = sqlx::query_as(sql::GET)
                    .bind(token_hash)
                    .fetch_optional(&mut *c)
                    .await?;
                let deleted = sqlx::query(sql::DELETE)
                    .bind(token_hash)
                    .execute(&mut *c)
                    .await?
                    .rows_affected();
                (row, deleted)
            }};
        }
        let (row, deleted) = match tx.conn() {
            TxConn::Sqlite(c) => run!(c),
            TxConn::Postgres(c) => run!(c),
        };
        Ok(row.filter(|row| deleted == 1 && row.expires_at.as_str() > now))
    }

    async fn delete_for_user_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
        purpose: Option<&str>,
    ) -> Result<u64, DbError> {
        macro_rules! run {
            ($c:expr) => {
                match purpose {
                    Some(purpose) => sqlx::query(sql::DELETE_USER_PURPOSE)
                        .bind(user_id)
                        .bind(purpose)
                        .execute($c)
                        .await?
                        .rows_affected(),
                    None => sqlx::query(sql::DELETE_USER)
                        .bind(user_id)
                        .execute($c)
                        .await?
                        .rows_affected(),
                }
            };
        }
        Ok(match tx.conn() {
            TxConn::Sqlite(c) => run!(c),
            TxConn::Postgres(c) => run!(c),
        })
    }

    async fn list_for_user(&self, user_id: &str) -> Result<Vec<EmailTokenRow>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::LIST_USER)
                    .bind(user_id)
                    .fetch_all(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::LIST_USER)
                    .bind(user_id)
                    .fetch_all(&p.pool)
                    .await?
            }
        })
    }

    async fn delete_expired(&self, now: &str) -> Result<u64, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => sqlx::query(sql::DELETE_EXPIRED)
                .bind(now)
                .execute(&p.writer)
                .await?
                .rows_affected(),
            Db::Postgres(p) => sqlx::query(sql::DELETE_EXPIRED)
                .bind(now)
                .execute(&p.pool)
                .await?
                .rows_affected(),
        })
    }
}
