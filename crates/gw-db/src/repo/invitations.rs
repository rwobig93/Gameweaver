//! Pending invitations to create an account, with the global roles the account receives.
//!
//! Only the SHA-256 of an invitation token is stored. An invitation is deleted when it is
//! accepted or revoked, so it works once, and there is at most one per email address.
//! Timestamps are fixed-width RFC 3339 UTC text supplied by the caller. SQL uses `$n`
//! placeholders, which both dialects accept.

use std::fmt;
use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

/// One row of `invitations`.
#[derive(Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct InvitationRow {
    /// Row id (`UUIDv7`).
    pub id: String,
    /// The invited address, case-folded.
    pub email: String,
    /// SHA-256 of the token sent to the address.
    pub token_hash: Vec<u8>,
    /// The account that invited.
    pub invited_by: String,
    /// Issue time of the current token.
    pub created_at: String,
    /// The token is refused at or after this time.
    pub expires_at: String,
}

impl fmt::Debug for InvitationRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InvitationRow")
            .field("id", &self.id)
            .field("email", &self.email)
            .field("invited_by", &self.invited_by)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// An invitation with the ids of the roles it grants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvitationWithRoles {
    /// The invitation.
    pub row: InvitationRow,
    /// Role ids, sorted.
    pub roles: Vec<String>,
}

/// Storage for invitations.
pub trait InvitationRepo: Send + Sync {
    /// Store an invitation with its roles; [`DbError::Conflict`] when the address already has
    /// one or a role does not exist.
    fn insert_in(
        &self,
        tx: &mut Tx,
        row: &InvitationRow,
        roles: &[String],
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Delete the invitation of `email` when it expired at or before `now`.
    fn delete_expired_for_email_in(
        &self,
        tx: &mut Tx,
        email: &str,
        now: &str,
    ) -> impl Future<Output = Result<u64, DbError>> + Send;
    /// The invitation `id`, or `None`.
    fn get(
        &self,
        id: &str,
    ) -> impl Future<Output = Result<Option<InvitationWithRoles>, DbError>> + Send;
    /// The invitation with `token_hash`, or `None`; does not use it up.
    fn find_by_token(
        &self,
        token_hash: &[u8],
    ) -> impl Future<Output = Result<Option<InvitationWithRoles>, DbError>> + Send;
    /// Every invitation, newest first.
    fn list(&self) -> impl Future<Output = Result<Vec<InvitationWithRoles>, DbError>> + Send;
    /// Replace the token and expiry of invitation `id`; `false` when it does not exist.
    fn replace_token_in(
        &self,
        tx: &mut Tx,
        id: &str,
        token_hash: &[u8],
        created_at: &str,
        expires_at: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Delete the invitation with `token_hash` and return it when it had not expired at
    /// `now`. The delete decides the winner, so an invitation is taken at most once.
    fn take_in(
        &self,
        tx: &mut Tx,
        token_hash: &[u8],
        now: &str,
    ) -> impl Future<Output = Result<Option<InvitationWithRoles>, DbError>> + Send;
    /// Delete invitation `id`; `false` when it does not exist.
    fn delete_in(
        &self,
        tx: &mut Tx,
        id: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
}

/// [`InvitationRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlInvitationRepo {
    db: Db,
}

impl SqlInvitationRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

macro_rules! columns {
    () => {
        "id, email, token_hash, invited_by, created_at, expires_at"
    };
}

mod sql {
    pub const INSERT: &str = concat!(
        "INSERT INTO invitations (",
        columns!(),
        ") VALUES ($1, $2, $3, $4, $5, $6)"
    );
    pub const INSERT_ROLE: &str =
        "INSERT INTO invitation_roles (invitation_id, role_id) VALUES ($1, $2)";
    pub const DELETE_EXPIRED_EMAIL: &str =
        "DELETE FROM invitations WHERE email = $1 AND expires_at <= $2";
    pub const GET: &str = concat!("SELECT ", columns!(), " FROM invitations WHERE id = $1");
    pub const BY_TOKEN: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM invitations WHERE token_hash = $1"
    );
    pub const LIST: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM invitations ORDER BY created_at DESC, id DESC"
    );
    pub const ROLES: &str =
        "SELECT role_id FROM invitation_roles WHERE invitation_id = $1 ORDER BY role_id";
    pub const ALL_ROLES: &str =
        "SELECT invitation_id, role_id FROM invitation_roles ORDER BY invitation_id, role_id";
    pub const REPLACE_TOKEN: &str =
        "UPDATE invitations SET token_hash = $1, created_at = $2, expires_at = $3 WHERE id = $4";
    pub const DELETE: &str = "DELETE FROM invitations WHERE id = $1";
    pub const DELETE_BY_TOKEN: &str = "DELETE FROM invitations WHERE token_hash = $1";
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

macro_rules! on_tx {
    ($tx:expr, |$c:ident| $body:expr) => {
        match $tx.conn() {
            TxConn::Sqlite($c) => $body,
            TxConn::Postgres($c) => $body,
        }
    };
}

impl SqlInvitationRepo {
    async fn with_roles(
        &self,
        row: Option<InvitationRow>,
    ) -> Result<Option<InvitationWithRoles>, DbError> {
        let Some(row) = row else {
            return Ok(None);
        };
        let roles: Vec<String> = on_reader!(&self.db, |e| sqlx::query_scalar(sql::ROLES)
            .bind(&row.id)
            .fetch_all(e)
            .await?);
        Ok(Some(InvitationWithRoles { row, roles }))
    }
}

impl InvitationRepo for SqlInvitationRepo {
    async fn insert_in(
        &self,
        tx: &mut Tx,
        row: &InvitationRow,
        roles: &[String],
    ) -> Result<(), DbError> {
        on_tx!(tx, |c| {
            sqlx::query(sql::INSERT)
                .bind(&row.id)
                .bind(&row.email)
                .bind(&row.token_hash)
                .bind(&row.invited_by)
                .bind(&row.created_at)
                .bind(&row.expires_at)
                .execute(&mut *c)
                .await?;
            for role in roles {
                sqlx::query(sql::INSERT_ROLE)
                    .bind(&row.id)
                    .bind(role)
                    .execute(&mut *c)
                    .await?;
            }
        });
        Ok(())
    }

    async fn delete_expired_for_email_in(
        &self,
        tx: &mut Tx,
        email: &str,
        now: &str,
    ) -> Result<u64, DbError> {
        Ok(on_tx!(tx, |c| sqlx::query(sql::DELETE_EXPIRED_EMAIL)
            .bind(email)
            .bind(now)
            .execute(c)
            .await?
            .rows_affected()))
    }

    async fn get(&self, id: &str) -> Result<Option<InvitationWithRoles>, DbError> {
        let row: Option<InvitationRow> = on_reader!(&self.db, |e| sqlx::query_as(sql::GET)
            .bind(id)
            .fetch_optional(e)
            .await?);
        self.with_roles(row).await
    }

    async fn find_by_token(
        &self,
        token_hash: &[u8],
    ) -> Result<Option<InvitationWithRoles>, DbError> {
        let row: Option<InvitationRow> = on_reader!(&self.db, |e| sqlx::query_as(sql::BY_TOKEN)
            .bind(token_hash)
            .fetch_optional(e)
            .await?);
        self.with_roles(row).await
    }

    async fn list(&self) -> Result<Vec<InvitationWithRoles>, DbError> {
        let rows: Vec<InvitationRow> =
            on_reader!(&self.db, |e| sqlx::query_as(sql::LIST).fetch_all(e).await?);
        let pairs: Vec<(String, String)> = on_reader!(&self.db, |e| sqlx::query_as(sql::ALL_ROLES)
            .fetch_all(e)
            .await?);
        Ok(rows
            .into_iter()
            .map(|row| {
                let roles = pairs
                    .iter()
                    .filter(|(invitation, _)| *invitation == row.id)
                    .map(|(_, role)| role.clone())
                    .collect();
                InvitationWithRoles { row, roles }
            })
            .collect())
    }

    async fn replace_token_in(
        &self,
        tx: &mut Tx,
        id: &str,
        token_hash: &[u8],
        created_at: &str,
        expires_at: &str,
    ) -> Result<bool, DbError> {
        let affected = on_tx!(tx, |c| sqlx::query(sql::REPLACE_TOKEN)
            .bind(token_hash)
            .bind(created_at)
            .bind(expires_at)
            .bind(id)
            .execute(c)
            .await?
            .rows_affected());
        Ok(affected > 0)
    }

    async fn take_in(
        &self,
        tx: &mut Tx,
        token_hash: &[u8],
        now: &str,
    ) -> Result<Option<InvitationWithRoles>, DbError> {
        let (row, roles, deleted): (Option<InvitationRow>, Vec<String>, u64) = on_tx!(tx, |c| {
            let row: Option<InvitationRow> = sqlx::query_as(sql::BY_TOKEN)
                .bind(token_hash)
                .fetch_optional(&mut *c)
                .await?;
            let roles = match &row {
                Some(row) => {
                    sqlx::query_scalar(sql::ROLES)
                        .bind(&row.id)
                        .fetch_all(&mut *c)
                        .await?
                }
                None => Vec::new(),
            };
            let deleted = sqlx::query(sql::DELETE_BY_TOKEN)
                .bind(token_hash)
                .execute(&mut *c)
                .await?
                .rows_affected();
            (row, roles, deleted)
        });
        Ok(row
            .filter(|row| deleted == 1 && row.expires_at.as_str() > now)
            .map(|row| InvitationWithRoles { row, roles }))
    }

    async fn delete_in(&self, tx: &mut Tx, id: &str) -> Result<bool, DbError> {
        let affected = on_tx!(tx, |c| sqlx::query(sql::DELETE)
            .bind(id)
            .execute(c)
            .await?
            .rows_affected());
        Ok(affected > 0)
    }
}
