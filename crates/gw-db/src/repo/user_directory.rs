//! Read-only listing of every account with the facts an admin overview needs: kind, state,
//! whether it has a second factor and which global roles it holds.
//!
//! SQL uses `$n` placeholders, which both dialects accept; counts are cast to `BIGINT` so the
//! two backends decode them the same way.

use std::future::Future;

use crate::{Db, DbError};

/// One account of the directory. The password hash is never selected.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct DirectoryRow {
    /// Account id.
    pub id: String,
    /// Case-folded login name.
    pub username: String,
    /// Name shown in the UI.
    pub display_name: String,
    /// Email address, when the account has one.
    pub email: Option<String>,
    /// When the address was confirmed.
    pub email_verified_at: Option<String>,
    /// `user` or `service`.
    pub kind: String,
    /// Disabled accounts cannot sign in or use tokens.
    pub disabled: bool,
    /// Creation time.
    pub created_at: String,
    /// A self-registered account that has not confirmed its address yet.
    pub pending: bool,
    /// An authenticator is confirmed.
    pub mfa_enabled: bool,
}

#[derive(sqlx::FromRow)]
struct RawRow {
    id: String,
    username: String,
    display_name: String,
    email: Option<String>,
    email_verified_at: Option<String>,
    kind: String,
    disabled: bool,
    created_at: String,
    pending: i64,
    mfa_enabled: i64,
}

impl From<RawRow> for DirectoryRow {
    fn from(raw: RawRow) -> Self {
        Self {
            id: raw.id,
            username: raw.username,
            display_name: raw.display_name,
            email: raw.email,
            email_verified_at: raw.email_verified_at,
            kind: raw.kind,
            disabled: raw.disabled,
            created_at: raw.created_at,
            pending: raw.pending != 0,
            mfa_enabled: raw.mfa_enabled != 0,
        }
    }
}

/// Listing of accounts and their global role assignments.
pub trait UserDirectory: Send + Sync {
    /// Every account, by username.
    fn accounts(&self) -> impl Future<Output = Result<Vec<DirectoryRow>, DbError>> + Send;
    /// Every `(user_id, role_id)` assignment.
    fn role_links(&self) -> impl Future<Output = Result<Vec<(String, String)>, DbError>> + Send;
}

/// [`UserDirectory`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlUserDirectory {
    db: Db,
}

impl SqlUserDirectory {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

mod sql {
    pub const ACCOUNTS: &str = "SELECT u.id, u.username, u.display_name, u.email, u.email_verified_at, u.kind, u.disabled, u.created_at, \
         CAST((SELECT COUNT(*) FROM pending_registrations p WHERE p.user_id = u.id) AS BIGINT) AS pending, \
         CAST((SELECT COUNT(*) FROM user_mfa m WHERE m.user_id = u.id AND m.enabled_at IS NOT NULL) AS BIGINT) AS mfa_enabled \
         FROM users u ORDER BY u.username";
    pub const ROLE_LINKS: &str =
        "SELECT user_id, role_id FROM user_roles ORDER BY user_id, role_id";
}

impl UserDirectory for SqlUserDirectory {
    async fn accounts(&self) -> Result<Vec<DirectoryRow>, DbError> {
        let rows: Vec<RawRow> = match &self.db {
            Db::Sqlite(p) => sqlx::query_as(sql::ACCOUNTS).fetch_all(&p.reader).await?,
            Db::Postgres(p) => sqlx::query_as(sql::ACCOUNTS).fetch_all(&p.pool).await?,
        };
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn role_links(&self) -> Result<Vec<(String, String)>, DbError> {
        let rows = match &self.db {
            Db::Sqlite(p) => sqlx::query_as(sql::ROLE_LINKS).fetch_all(&p.reader).await?,
            Db::Postgres(p) => sqlx::query_as(sql::ROLE_LINKS).fetch_all(&p.pool).await?,
        };
        Ok(rows)
    }
}
