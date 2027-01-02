//! API tokens and their scopes, and the service accounts that own most of them.
//!
//! A token is looked up by its short public id; only the SHA-256 of the whole token is
//! stored. Timestamps are fixed-width RFC 3339 UTC text supplied by the caller, so string
//! comparison orders them.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;

use super::users::UserRow;
use crate::{Db, DbError, Tx, TxConn};

/// One row of `api_tokens` with its scopes. `Debug` omits the hash.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiTokenRow {
    /// Public lookup id, the 8 characters after `gw_`.
    pub id: String,
    /// The account the token acts as.
    pub user_id: String,
    /// Label chosen by its creator.
    pub name: String,
    /// SHA-256 of the whole token text.
    pub token_hash: Vec<u8>,
    /// Verbs the token may use, sorted.
    pub scopes: Vec<String>,
    /// Account that minted it; absent once that account is deleted.
    pub created_by: Option<String>,
    /// Creation time.
    pub created_at: String,
    /// The token is refused at or after this time.
    pub expires_at: String,
    /// Last accepted use, updated coarsely.
    pub last_used_at: Option<String>,
    /// Client address of the last accepted use.
    pub last_used_ip: Option<String>,
    /// When the token was revoked.
    pub revoked_at: Option<String>,
}

impl fmt::Debug for ApiTokenRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiTokenRow")
            .field("id", &self.id)
            .field("user_id", &self.user_id)
            .field("expires_at", &self.expires_at)
            .field("revoked_at", &self.revoked_at)
            .finish_non_exhaustive()
    }
}

#[derive(sqlx::FromRow)]
struct TokenColumns {
    id: String,
    user_id: String,
    name: String,
    token_hash: Vec<u8>,
    created_by: Option<String>,
    created_at: String,
    expires_at: String,
    last_used_at: Option<String>,
    last_used_ip: Option<String>,
    revoked_at: Option<String>,
}

impl TokenColumns {
    fn with_scopes(self, scopes: Vec<String>) -> ApiTokenRow {
        ApiTokenRow {
            id: self.id,
            user_id: self.user_id,
            name: self.name,
            token_hash: self.token_hash,
            scopes,
            created_by: self.created_by,
            created_at: self.created_at,
            expires_at: self.expires_at,
            last_used_at: self.last_used_at,
            last_used_ip: self.last_used_ip,
            revoked_at: self.revoked_at,
        }
    }
}

/// Storage for API tokens.
pub trait ApiTokenRepo: Send + Sync {
    /// Store a token and its scopes inside `tx`; [`DbError::Conflict`] when the id is taken.
    fn create_in(
        &self,
        tx: &mut Tx,
        token: &ApiTokenRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// The token with public id `id`.
    fn get(&self, id: &str) -> impl Future<Output = Result<Option<ApiTokenRow>, DbError>> + Send;
    /// Every token of `user_id`, newest first, revoked and expired ones included.
    fn list_for_user(
        &self,
        user_id: &str,
    ) -> impl Future<Output = Result<Vec<ApiTokenRow>, DbError>> + Send;
    /// Tokens of `user_id` that are neither revoked nor expired at `now`.
    fn count_active(
        &self,
        user_id: &str,
        now: &str,
    ) -> impl Future<Output = Result<i64, DbError>> + Send;
    /// Record a use at `now` from `ip` unless one was recorded at or after `stale_before`;
    /// returns whether the row changed.
    fn touch(
        &self,
        id: &str,
        now: &str,
        ip: &str,
        stale_before: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Revoke token `id` of `user_id` at `now` inside `tx`; `false` when there is no such
    /// token of that account or it was already revoked.
    fn revoke_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
        id: &str,
        now: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Revoke every token of `user_id` that is not revoked yet; returns how many.
    fn revoke_for_user_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
        now: &str,
    ) -> impl Future<Output = Result<u64, DbError>> + Send;
    /// Delete tokens that expired or were revoked before `cutoff`; their scopes go with them.
    /// Returns how many.
    fn delete_ended(&self, cutoff: &str) -> impl Future<Output = Result<u64, DbError>> + Send;
    /// Every service account, by username.
    fn service_accounts(&self) -> impl Future<Output = Result<Vec<UserRow>, DbError>> + Send;
}

/// [`ApiTokenRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlApiTokenRepo {
    db: Db,
}

impl SqlApiTokenRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

macro_rules! token_columns {
    () => {
        "id, user_id, name, token_hash, created_by, created_at, expires_at, last_used_at, last_used_ip, revoked_at"
    };
}

mod sql {
    pub const INSERT_SQLITE: &str = concat!(
        "INSERT INTO api_tokens (",
        token_columns!(),
        ") VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
    );
    pub const INSERT_PG: &str = concat!(
        "INSERT INTO api_tokens (",
        token_columns!(),
        ") VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)"
    );
    pub const INSERT_SCOPE_SQLITE: &str =
        "INSERT INTO api_token_scopes (token_id, verb) VALUES (?, ?)";
    pub const INSERT_SCOPE_PG: &str =
        "INSERT INTO api_token_scopes (token_id, verb) VALUES ($1, $2)";
    pub const GET_SQLITE: &str =
        concat!("SELECT ", token_columns!(), " FROM api_tokens WHERE id = ?");
    pub const GET_PG: &str = concat!(
        "SELECT ",
        token_columns!(),
        " FROM api_tokens WHERE id = $1"
    );
    pub const SCOPES_SQLITE: &str =
        "SELECT token_id, verb FROM api_token_scopes WHERE token_id = ? ORDER BY verb";
    pub const SCOPES_PG: &str =
        "SELECT token_id, verb FROM api_token_scopes WHERE token_id = $1 ORDER BY verb";
    pub const LIST_SQLITE: &str = concat!(
        "SELECT ",
        token_columns!(),
        " FROM api_tokens WHERE user_id = ? ORDER BY created_at DESC, id"
    );
    pub const LIST_PG: &str = concat!(
        "SELECT ",
        token_columns!(),
        " FROM api_tokens WHERE user_id = $1 ORDER BY created_at DESC, id"
    );
    pub const USER_SCOPES_SQLITE: &str = "SELECT s.token_id, s.verb FROM api_token_scopes s JOIN api_tokens t ON t.id = s.token_id WHERE t.user_id = ? ORDER BY s.verb";
    pub const USER_SCOPES_PG: &str = "SELECT s.token_id, s.verb FROM api_token_scopes s JOIN api_tokens t ON t.id = s.token_id WHERE t.user_id = $1 ORDER BY s.verb";
    pub const COUNT_ACTIVE_SQLITE: &str = "SELECT COUNT(*) FROM api_tokens WHERE user_id = ? AND revoked_at IS NULL AND expires_at > ?";
    pub const COUNT_ACTIVE_PG: &str = "SELECT COUNT(*) FROM api_tokens WHERE user_id = $1 AND revoked_at IS NULL AND expires_at > $2";
    pub const TOUCH_SQLITE: &str = "UPDATE api_tokens SET last_used_at = ?, last_used_ip = ? WHERE id = ? AND (last_used_at IS NULL OR last_used_at < ?)";
    pub const TOUCH_PG: &str = "UPDATE api_tokens SET last_used_at = $1, last_used_ip = $2 WHERE id = $3 AND (last_used_at IS NULL OR last_used_at < $4)";
    pub const REVOKE_SQLITE: &str =
        "UPDATE api_tokens SET revoked_at = ? WHERE id = ? AND user_id = ? AND revoked_at IS NULL";
    pub const REVOKE_PG: &str = "UPDATE api_tokens SET revoked_at = $1 WHERE id = $2 AND user_id = $3 AND revoked_at IS NULL";
    pub const REVOKE_USER_SQLITE: &str =
        "UPDATE api_tokens SET revoked_at = ? WHERE user_id = ? AND revoked_at IS NULL";
    pub const REVOKE_USER_PG: &str =
        "UPDATE api_tokens SET revoked_at = $1 WHERE user_id = $2 AND revoked_at IS NULL";
    pub const DELETE_ENDED_SQLITE: &str =
        "DELETE FROM api_tokens WHERE expires_at < ? OR revoked_at < ?";
    pub const DELETE_ENDED_PG: &str =
        "DELETE FROM api_tokens WHERE expires_at < $1 OR revoked_at < $2";
    pub const SERVICE_ACCOUNTS: &str = "SELECT id, username, email, email_verified_at, display_name, kind, disabled, password_hash, created_at, updated_at FROM users WHERE kind = 'service' ORDER BY username";
}

macro_rules! bind_token {
    ($query:expr, $t:expr) => {
        $query
            .bind(&$t.id)
            .bind(&$t.user_id)
            .bind(&$t.name)
            .bind(&$t.token_hash)
            .bind(&$t.created_by)
            .bind(&$t.created_at)
            .bind(&$t.expires_at)
            .bind(&$t.last_used_at)
            .bind(&$t.last_used_ip)
            .bind(&$t.revoked_at)
    };
}

fn group_scopes(pairs: Vec<(String, String)>) -> HashMap<String, Vec<String>> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    for (token_id, verb) in pairs {
        out.entry(token_id).or_default().push(verb);
    }
    out
}

impl ApiTokenRepo for SqlApiTokenRepo {
    async fn create_in(&self, tx: &mut Tx, token: &ApiTokenRow) -> Result<(), DbError> {
        match tx.conn() {
            TxConn::Sqlite(c) => {
                bind_token!(sqlx::query(sql::INSERT_SQLITE), token)
                    .execute(&mut *c)
                    .await?;
                for verb in &token.scopes {
                    sqlx::query(sql::INSERT_SCOPE_SQLITE)
                        .bind(&token.id)
                        .bind(verb)
                        .execute(&mut *c)
                        .await?;
                }
            }
            TxConn::Postgres(c) => {
                bind_token!(sqlx::query(sql::INSERT_PG), token)
                    .execute(&mut *c)
                    .await?;
                for verb in &token.scopes {
                    sqlx::query(sql::INSERT_SCOPE_PG)
                        .bind(&token.id)
                        .bind(verb)
                        .execute(&mut *c)
                        .await?;
                }
            }
        }
        Ok(())
    }

    async fn get(&self, id: &str) -> Result<Option<ApiTokenRow>, DbError> {
        let (row, scopes): (Option<TokenColumns>, Vec<(String, String)>) = match &self.db {
            Db::Sqlite(p) => {
                let row = sqlx::query_as(sql::GET_SQLITE)
                    .bind(id)
                    .fetch_optional(&p.reader)
                    .await?;
                let scopes = sqlx::query_as(sql::SCOPES_SQLITE)
                    .bind(id)
                    .fetch_all(&p.reader)
                    .await?;
                (row, scopes)
            }
            Db::Postgres(p) => {
                let row = sqlx::query_as(sql::GET_PG)
                    .bind(id)
                    .fetch_optional(&p.pool)
                    .await?;
                let scopes = sqlx::query_as(sql::SCOPES_PG)
                    .bind(id)
                    .fetch_all(&p.pool)
                    .await?;
                (row, scopes)
            }
        };
        Ok(row.map(|r| r.with_scopes(scopes.into_iter().map(|(_, verb)| verb).collect())))
    }

    async fn list_for_user(&self, user_id: &str) -> Result<Vec<ApiTokenRow>, DbError> {
        let (rows, scopes): (Vec<TokenColumns>, Vec<(String, String)>) = match &self.db {
            Db::Sqlite(p) => {
                let rows = sqlx::query_as(sql::LIST_SQLITE)
                    .bind(user_id)
                    .fetch_all(&p.reader)
                    .await?;
                let scopes = sqlx::query_as(sql::USER_SCOPES_SQLITE)
                    .bind(user_id)
                    .fetch_all(&p.reader)
                    .await?;
                (rows, scopes)
            }
            Db::Postgres(p) => {
                let rows = sqlx::query_as(sql::LIST_PG)
                    .bind(user_id)
                    .fetch_all(&p.pool)
                    .await?;
                let scopes = sqlx::query_as(sql::USER_SCOPES_PG)
                    .bind(user_id)
                    .fetch_all(&p.pool)
                    .await?;
                (rows, scopes)
            }
        };
        let mut scopes = group_scopes(scopes);
        Ok(rows
            .into_iter()
            .map(|row| {
                let own = scopes.remove(&row.id).unwrap_or_default();
                row.with_scopes(own)
            })
            .collect())
    }

    async fn count_active(&self, user_id: &str, now: &str) -> Result<i64, DbError> {
        let (count,): (i64,) = match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::COUNT_ACTIVE_SQLITE)
                    .bind(user_id)
                    .bind(now)
                    .fetch_one(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::COUNT_ACTIVE_PG)
                    .bind(user_id)
                    .bind(now)
                    .fetch_one(&p.pool)
                    .await?
            }
        };
        Ok(count)
    }

    async fn touch(
        &self,
        id: &str,
        now: &str,
        ip: &str,
        stale_before: &str,
    ) -> Result<bool, DbError> {
        let affected = match &self.db {
            Db::Sqlite(p) => sqlx::query(sql::TOUCH_SQLITE)
                .bind(now)
                .bind(ip)
                .bind(id)
                .bind(stale_before)
                .execute(&p.writer)
                .await?
                .rows_affected(),
            Db::Postgres(p) => sqlx::query(sql::TOUCH_PG)
                .bind(now)
                .bind(ip)
                .bind(id)
                .bind(stale_before)
                .execute(&p.pool)
                .await?
                .rows_affected(),
        };
        Ok(affected > 0)
    }

    async fn revoke_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
        id: &str,
        now: &str,
    ) -> Result<bool, DbError> {
        let affected = match tx.conn() {
            TxConn::Sqlite(c) => sqlx::query(sql::REVOKE_SQLITE)
                .bind(now)
                .bind(id)
                .bind(user_id)
                .execute(c)
                .await?
                .rows_affected(),
            TxConn::Postgres(c) => sqlx::query(sql::REVOKE_PG)
                .bind(now)
                .bind(id)
                .bind(user_id)
                .execute(c)
                .await?
                .rows_affected(),
        };
        Ok(affected > 0)
    }

    async fn revoke_for_user_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
        now: &str,
    ) -> Result<u64, DbError> {
        let affected = match tx.conn() {
            TxConn::Sqlite(c) => sqlx::query(sql::REVOKE_USER_SQLITE)
                .bind(now)
                .bind(user_id)
                .execute(c)
                .await?
                .rows_affected(),
            TxConn::Postgres(c) => sqlx::query(sql::REVOKE_USER_PG)
                .bind(now)
                .bind(user_id)
                .execute(c)
                .await?
                .rows_affected(),
        };
        Ok(affected)
    }

    async fn delete_ended(&self, cutoff: &str) -> Result<u64, DbError> {
        let affected = match &self.db {
            Db::Sqlite(p) => sqlx::query(sql::DELETE_ENDED_SQLITE)
                .bind(cutoff)
                .bind(cutoff)
                .execute(&p.writer)
                .await?
                .rows_affected(),
            Db::Postgres(p) => sqlx::query(sql::DELETE_ENDED_PG)
                .bind(cutoff)
                .bind(cutoff)
                .execute(&p.pool)
                .await?
                .rows_affected(),
        };
        Ok(affected)
    }

    async fn service_accounts(&self) -> Result<Vec<UserRow>, DbError> {
        let rows = match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::SERVICE_ACCOUNTS)
                    .fetch_all(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::SERVICE_ACCOUNTS)
                    .fetch_all(&p.pool)
                    .await?
            }
        };
        Ok(rows)
    }
}
