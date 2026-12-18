//! Local accounts, one-time password reset tokens and the first-run setup claim.
//!
//! Usernames and email addresses are stored case-folded by the caller. Timestamps are
//! fixed-width RFC 3339 UTC text supplied by the caller, so string comparison orders them.

use std::fmt;
use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

/// Kind of account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserKind {
    /// A person signing in through the web UI.
    User,
    /// A non-interactive account that authenticates with API tokens only.
    Service,
}

impl UserKind {
    /// The stored form.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Service => "service",
        }
    }
}

impl TryFrom<String> for UserKind {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "user" => Ok(Self::User),
            "service" => Ok(Self::Service),
            other => Err(format!("unknown user kind `{other}`")),
        }
    }
}

/// One row of `users`. `Debug` omits the password hash.
#[derive(Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct UserRow {
    /// Row id (`UUIDv7`).
    pub id: String,
    /// Case-folded login name, unique.
    pub username: String,
    /// Case-folded email address, unique; required for `user`, absent for `service`.
    pub email: Option<String>,
    /// When the email address was confirmed.
    pub email_verified_at: Option<String>,
    /// Name shown in the UI.
    pub display_name: String,
    /// Account kind.
    #[sqlx(try_from = "String")]
    pub kind: UserKind,
    /// Holds the built-in Admin role.
    pub is_admin: bool,
    /// Disabled accounts cannot sign in and have no sessions.
    pub disabled: bool,
    /// Argon2id PHC string, absent for accounts without a local password.
    pub password_hash: Option<String>,
    /// Creation time.
    pub created_at: String,
    /// Last change time.
    pub updated_at: String,
}

impl fmt::Debug for UserRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UserRow")
            .field("id", &self.id)
            .field("username", &self.username)
            .field("kind", &self.kind)
            .field("is_admin", &self.is_admin)
            .field("disabled", &self.disabled)
            .finish_non_exhaustive()
    }
}

/// One row of `password_reset_tokens`.
#[derive(Clone, PartialEq, Eq)]
pub struct ResetTokenRow {
    /// SHA-256 of the token handed to the user.
    pub token_hash: Vec<u8>,
    /// Account whose password the token resets.
    pub user_id: String,
    /// Who issued it: a user id or `local-cli`.
    pub created_by: String,
    /// Issue time.
    pub created_at: String,
    /// The token is refused at or after this time.
    pub expires_at: String,
}

impl fmt::Debug for ResetTokenRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResetTokenRow")
            .field("user_id", &self.user_id)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// Storage for local accounts.
pub trait UserRepo: Send + Sync {
    /// Insert a new account inside `tx`; [`DbError::Conflict`] when the username or email is taken.
    fn create_in(
        &self,
        tx: &mut Tx,
        user: &UserRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Fetch an account; [`DbError::NotFound`] when the id is unknown.
    fn get(&self, id: &str) -> impl Future<Output = Result<UserRow, DbError>> + Send;
    /// The account whose username or email equals the case-folded `login`. Usernames never
    /// contain `@` and email addresses always do, so at most one account matches.
    fn find_by_login(
        &self,
        login: &str,
    ) -> impl Future<Output = Result<Option<UserRow>, DbError>> + Send;
    /// The account with the case-folded `username`.
    fn find_by_username(
        &self,
        username: &str,
    ) -> impl Future<Output = Result<Option<UserRow>, DbError>> + Send;
    /// Replace the password hash; [`DbError::NotFound`] when the id is unknown.
    fn set_password_hash_in(
        &self,
        tx: &mut Tx,
        id: &str,
        password_hash: &str,
        now: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Enable or disable an account; [`DbError::NotFound`] when the id is unknown.
    fn set_disabled_in(
        &self,
        tx: &mut Tx,
        id: &str,
        disabled: bool,
        now: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Number of enabled accounts holding Admin.
    fn count_enabled_admins(&self) -> impl Future<Output = Result<u64, DbError>> + Send;
    /// Number of enabled accounts holding Admin, inside `tx`.
    fn count_enabled_admins_in(
        &self,
        tx: &mut Tx,
    ) -> impl Future<Output = Result<u64, DbError>> + Send;
    /// Whether first-run setup has been claimed.
    fn setup_claimed(&self) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Claim first-run setup for `user_id`; [`DbError::Conflict`] when it is already claimed.
    fn claim_setup_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
        now: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Drop the setup claim so a new setup token can be used.
    fn release_setup_in(&self, tx: &mut Tx) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Store a password reset token.
    fn insert_reset_token_in(
        &self,
        tx: &mut Tx,
        token: &ResetTokenRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Delete the token with `token_hash` and return its account when it had not expired at `now`.
    ///
    /// The delete decides the winner, so a token is redeemed at most once even under races.
    fn take_reset_token_in(
        &self,
        tx: &mut Tx,
        token_hash: &[u8],
        now: &str,
    ) -> impl Future<Output = Result<Option<String>, DbError>> + Send;
    /// Delete every reset token of `user_id`.
    fn delete_reset_tokens_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
    ) -> impl Future<Output = Result<u64, DbError>> + Send;
}

/// [`UserRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlUserRepo {
    db: Db,
}

impl SqlUserRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    /// The database this repository runs on.
    pub fn db(&self) -> &Db {
        &self.db
    }
}

macro_rules! user_columns {
    () => {
        "id, username, email, email_verified_at, display_name, kind, is_admin, disabled, password_hash, created_at, updated_at"
    };
}

mod sql {
    pub const INSERT_SQLITE: &str = concat!(
        "INSERT INTO users (",
        user_columns!(),
        ") VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
    );
    pub const INSERT_PG: &str = concat!(
        "INSERT INTO users (",
        user_columns!(),
        ") VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)"
    );
    pub const GET_SQLITE: &str = concat!("SELECT ", user_columns!(), " FROM users WHERE id = ?");
    pub const GET_PG: &str = concat!("SELECT ", user_columns!(), " FROM users WHERE id = $1");
    pub const BY_LOGIN_SQLITE: &str = concat!(
        "SELECT ",
        user_columns!(),
        " FROM users WHERE username = ? OR email = ?"
    );
    pub const BY_LOGIN_PG: &str = concat!(
        "SELECT ",
        user_columns!(),
        " FROM users WHERE username = $1 OR email = $1"
    );
    pub const BY_USERNAME_SQLITE: &str =
        concat!("SELECT ", user_columns!(), " FROM users WHERE username = ?");
    pub const BY_USERNAME_PG: &str = concat!(
        "SELECT ",
        user_columns!(),
        " FROM users WHERE username = $1"
    );
    pub const SET_PASSWORD_SQLITE: &str =
        "UPDATE users SET password_hash = ?, updated_at = ? WHERE id = ?";
    pub const SET_PASSWORD_PG: &str =
        "UPDATE users SET password_hash = $1, updated_at = $2 WHERE id = $3";
    pub const SET_DISABLED_SQLITE: &str =
        "UPDATE users SET disabled = ?, updated_at = ? WHERE id = ?";
    pub const SET_DISABLED_PG: &str =
        "UPDATE users SET disabled = $1, updated_at = $2 WHERE id = $3";
    pub const COUNT_ADMINS_SQLITE: &str =
        "SELECT COUNT(*) FROM users WHERE is_admin = ? AND disabled = ?";
    pub const COUNT_ADMINS_PG: &str =
        "SELECT COUNT(*) FROM users WHERE is_admin = $1 AND disabled = $2";
    pub const SETUP_CLAIMED: &str = "SELECT COUNT(*) FROM setup_claim";
    pub const CLAIM_SQLITE: &str =
        "INSERT INTO setup_claim (singleton, user_id, claimed_at) VALUES (1, ?, ?)";
    pub const CLAIM_PG: &str =
        "INSERT INTO setup_claim (singleton, user_id, claimed_at) VALUES (1, $1, $2)";
    pub const RELEASE: &str = "DELETE FROM setup_claim";
    pub const INSERT_RESET_SQLITE: &str = "INSERT INTO password_reset_tokens (token_hash, user_id, created_by, created_at, expires_at) VALUES (?, ?, ?, ?, ?)";
    pub const INSERT_RESET_PG: &str = "INSERT INTO password_reset_tokens (token_hash, user_id, created_by, created_at, expires_at) VALUES ($1, $2, $3, $4, $5)";
    pub const GET_RESET_SQLITE: &str =
        "SELECT user_id, expires_at FROM password_reset_tokens WHERE token_hash = ?";
    pub const GET_RESET_PG: &str =
        "SELECT user_id, expires_at FROM password_reset_tokens WHERE token_hash = $1";
    pub const DELETE_RESET_SQLITE: &str = "DELETE FROM password_reset_tokens WHERE token_hash = ?";
    pub const DELETE_RESET_PG: &str = "DELETE FROM password_reset_tokens WHERE token_hash = $1";
    pub const DELETE_RESET_USER_SQLITE: &str =
        "DELETE FROM password_reset_tokens WHERE user_id = ?";
    pub const DELETE_RESET_USER_PG: &str = "DELETE FROM password_reset_tokens WHERE user_id = $1";
}

fn expect_one(rows_affected: u64) -> Result<(), DbError> {
    if rows_affected == 0 {
        Err(DbError::NotFound)
    } else {
        Ok(())
    }
}

fn count_to_u64(count: i64) -> u64 {
    u64::try_from(count).unwrap_or(0)
}

macro_rules! bind_user {
    ($query:expr, $u:expr) => {
        $query
            .bind(&$u.id)
            .bind(&$u.username)
            .bind(&$u.email)
            .bind(&$u.email_verified_at)
            .bind(&$u.display_name)
            .bind($u.kind.as_str())
            .bind($u.is_admin)
            .bind($u.disabled)
            .bind(&$u.password_hash)
            .bind(&$u.created_at)
            .bind(&$u.updated_at)
    };
}

impl UserRepo for SqlUserRepo {
    async fn create_in(&self, tx: &mut Tx, user: &UserRow) -> Result<(), DbError> {
        match tx.conn() {
            TxConn::Sqlite(c) => {
                bind_user!(sqlx::query(sql::INSERT_SQLITE), user)
                    .execute(c)
                    .await?;
            }
            TxConn::Postgres(c) => {
                bind_user!(sqlx::query(sql::INSERT_PG), user)
                    .execute(c)
                    .await?;
            }
        }
        Ok(())
    }

    async fn get(&self, id: &str) -> Result<UserRow, DbError> {
        let row = match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::GET_SQLITE)
                    .bind(id)
                    .fetch_one(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::GET_PG)
                    .bind(id)
                    .fetch_one(&p.pool)
                    .await?
            }
        };
        Ok(row)
    }

    async fn find_by_login(&self, login: &str) -> Result<Option<UserRow>, DbError> {
        let row = match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::BY_LOGIN_SQLITE)
                    .bind(login)
                    .bind(login)
                    .fetch_optional(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::BY_LOGIN_PG)
                    .bind(login)
                    .fetch_optional(&p.pool)
                    .await?
            }
        };
        Ok(row)
    }

    async fn find_by_username(&self, username: &str) -> Result<Option<UserRow>, DbError> {
        let row = match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::BY_USERNAME_SQLITE)
                    .bind(username)
                    .fetch_optional(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::BY_USERNAME_PG)
                    .bind(username)
                    .fetch_optional(&p.pool)
                    .await?
            }
        };
        Ok(row)
    }

    async fn set_password_hash_in(
        &self,
        tx: &mut Tx,
        id: &str,
        password_hash: &str,
        now: &str,
    ) -> Result<(), DbError> {
        let affected = match tx.conn() {
            TxConn::Sqlite(c) => sqlx::query(sql::SET_PASSWORD_SQLITE)
                .bind(password_hash)
                .bind(now)
                .bind(id)
                .execute(c)
                .await?
                .rows_affected(),
            TxConn::Postgres(c) => sqlx::query(sql::SET_PASSWORD_PG)
                .bind(password_hash)
                .bind(now)
                .bind(id)
                .execute(c)
                .await?
                .rows_affected(),
        };
        expect_one(affected)
    }

    async fn set_disabled_in(
        &self,
        tx: &mut Tx,
        id: &str,
        disabled: bool,
        now: &str,
    ) -> Result<(), DbError> {
        let affected = match tx.conn() {
            TxConn::Sqlite(c) => sqlx::query(sql::SET_DISABLED_SQLITE)
                .bind(disabled)
                .bind(now)
                .bind(id)
                .execute(c)
                .await?
                .rows_affected(),
            TxConn::Postgres(c) => sqlx::query(sql::SET_DISABLED_PG)
                .bind(disabled)
                .bind(now)
                .bind(id)
                .execute(c)
                .await?
                .rows_affected(),
        };
        expect_one(affected)
    }

    async fn count_enabled_admins(&self) -> Result<u64, DbError> {
        let count: i64 = match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_scalar(sql::COUNT_ADMINS_SQLITE)
                    .bind(true)
                    .bind(false)
                    .fetch_one(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_scalar(sql::COUNT_ADMINS_PG)
                    .bind(true)
                    .bind(false)
                    .fetch_one(&p.pool)
                    .await?
            }
        };
        Ok(count_to_u64(count))
    }

    async fn count_enabled_admins_in(&self, tx: &mut Tx) -> Result<u64, DbError> {
        let count: i64 = match tx.conn() {
            TxConn::Sqlite(c) => {
                sqlx::query_scalar(sql::COUNT_ADMINS_SQLITE)
                    .bind(true)
                    .bind(false)
                    .fetch_one(c)
                    .await?
            }
            TxConn::Postgres(c) => {
                sqlx::query_scalar(sql::COUNT_ADMINS_PG)
                    .bind(true)
                    .bind(false)
                    .fetch_one(c)
                    .await?
            }
        };
        Ok(count_to_u64(count))
    }

    async fn setup_claimed(&self) -> Result<bool, DbError> {
        let count: i64 = match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_scalar(sql::SETUP_CLAIMED)
                    .fetch_one(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_scalar(sql::SETUP_CLAIMED)
                    .fetch_one(&p.pool)
                    .await?
            }
        };
        Ok(count > 0)
    }

    async fn claim_setup_in(&self, tx: &mut Tx, user_id: &str, now: &str) -> Result<(), DbError> {
        match tx.conn() {
            TxConn::Sqlite(c) => {
                sqlx::query(sql::CLAIM_SQLITE)
                    .bind(user_id)
                    .bind(now)
                    .execute(c)
                    .await?;
            }
            TxConn::Postgres(c) => {
                sqlx::query(sql::CLAIM_PG)
                    .bind(user_id)
                    .bind(now)
                    .execute(c)
                    .await?;
            }
        }
        Ok(())
    }

    async fn release_setup_in(&self, tx: &mut Tx) -> Result<(), DbError> {
        match tx.conn() {
            TxConn::Sqlite(c) => {
                sqlx::query(sql::RELEASE).execute(c).await?;
            }
            TxConn::Postgres(c) => {
                sqlx::query(sql::RELEASE).execute(c).await?;
            }
        }
        Ok(())
    }

    async fn insert_reset_token_in(
        &self,
        tx: &mut Tx,
        token: &ResetTokenRow,
    ) -> Result<(), DbError> {
        macro_rules! bind_token {
            ($q:expr) => {
                $q.bind(&token.token_hash)
                    .bind(&token.user_id)
                    .bind(&token.created_by)
                    .bind(&token.created_at)
                    .bind(&token.expires_at)
            };
        }
        match tx.conn() {
            TxConn::Sqlite(c) => {
                bind_token!(sqlx::query(sql::INSERT_RESET_SQLITE))
                    .execute(c)
                    .await?;
            }
            TxConn::Postgres(c) => {
                bind_token!(sqlx::query(sql::INSERT_RESET_PG))
                    .execute(c)
                    .await?;
            }
        }
        Ok(())
    }

    async fn take_reset_token_in(
        &self,
        tx: &mut Tx,
        token_hash: &[u8],
        now: &str,
    ) -> Result<Option<String>, DbError> {
        let (row, deleted): (Option<(String, String)>, u64) = match tx.conn() {
            TxConn::Sqlite(c) => {
                let row = sqlx::query_as(sql::GET_RESET_SQLITE)
                    .bind(token_hash)
                    .fetch_optional(&mut *c)
                    .await?;
                let deleted = sqlx::query(sql::DELETE_RESET_SQLITE)
                    .bind(token_hash)
                    .execute(&mut *c)
                    .await?
                    .rows_affected();
                (row, deleted)
            }
            TxConn::Postgres(c) => {
                let row = sqlx::query_as(sql::GET_RESET_PG)
                    .bind(token_hash)
                    .fetch_optional(&mut *c)
                    .await?;
                let deleted = sqlx::query(sql::DELETE_RESET_PG)
                    .bind(token_hash)
                    .execute(&mut *c)
                    .await?
                    .rows_affected();
                (row, deleted)
            }
        };
        Ok(match row {
            Some((user_id, expires_at)) if deleted == 1 && expires_at.as_str() > now => {
                Some(user_id)
            }
            _ => None,
        })
    }

    async fn delete_reset_tokens_in(&self, tx: &mut Tx, user_id: &str) -> Result<u64, DbError> {
        let affected = match tx.conn() {
            TxConn::Sqlite(c) => sqlx::query(sql::DELETE_RESET_USER_SQLITE)
                .bind(user_id)
                .execute(c)
                .await?
                .rows_affected(),
            TxConn::Postgres(c) => sqlx::query(sql::DELETE_RESET_USER_PG)
                .bind(user_id)
                .execute(c)
                .await?
                .rows_affected(),
        };
        Ok(affected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_round_trips() {
        for kind in [UserKind::User, UserKind::Service] {
            assert_eq!(UserKind::try_from(kind.as_str().to_owned()), Ok(kind));
        }
        assert!(UserKind::try_from("robot".to_owned()).is_err());
    }

    #[test]
    fn debug_hides_the_password_hash() {
        let row = UserRow {
            id: "id".into(),
            username: "alice".into(),
            email: Some("alice@example.com".into()),
            email_verified_at: None,
            display_name: "Alice".into(),
            kind: UserKind::User,
            is_admin: false,
            disabled: false,
            password_hash: Some("$argon2id$hidden".into()),
            created_at: String::new(),
            updated_at: String::new(),
        };
        assert!(!format!("{row:?}").contains("argon2id"));
    }
}
