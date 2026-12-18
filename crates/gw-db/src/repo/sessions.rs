//! Browser sessions, keyed by the SHA-256 of the session id; the id itself is never stored.
//!
//! Timestamps are fixed-width RFC 3339 UTC text supplied by the caller, so string comparison
//! orders them.

use std::fmt;
use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

/// One row of `sessions`. `Debug` omits the id hash.
#[derive(Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct SessionRow {
    /// SHA-256 of the session id held by the browser.
    pub id_hash: Vec<u8>,
    /// Account the session belongs to.
    pub user_id: String,
    /// Sign-in time.
    pub created_at: String,
    /// Last request seen on the session, updated coarsely.
    pub last_seen_at: String,
    /// The session ends at this time regardless of activity.
    pub absolute_expiry: String,
    /// Client address at sign-in.
    pub ip: Option<String>,
    /// Client `User-Agent` at sign-in, truncated.
    pub user_agent: Option<String>,
    /// Every second factor the account requires has been presented.
    pub mfa_satisfied: bool,
    /// The account must enroll a second factor before using anything else.
    pub mfa_enrollment_required: bool,
    /// Last TOTP, recovery code or identity-provider MFA time.
    pub mfa_verified_at: Option<String>,
    /// Last time the session confirmed the account at an identity provider.
    pub reauthenticated_at: Option<String>,
}

impl fmt::Debug for SessionRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionRow")
            .field("user_id", &self.user_id)
            .field("created_at", &self.created_at)
            .field("last_seen_at", &self.last_seen_at)
            .field("absolute_expiry", &self.absolute_expiry)
            .finish_non_exhaustive()
    }
}

/// The second-factor columns of a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionMfa {
    /// Every second factor the account requires has been presented.
    pub satisfied: bool,
    /// The account must enroll a second factor before using anything else.
    pub enrollment_required: bool,
    /// Last TOTP, recovery code or identity-provider MFA time.
    pub verified_at: Option<String>,
}

/// Storage for browser sessions.
pub trait SessionRepo: Send + Sync {
    /// Store a new session.
    fn insert(&self, session: &SessionRow) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Store a new session inside `tx`.
    fn insert_in(
        &self,
        tx: &mut Tx,
        session: &SessionRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// The session with `id_hash`, if any; expiry is the caller's decision.
    fn get(
        &self,
        id_hash: &[u8],
    ) -> impl Future<Output = Result<Option<SessionRow>, DbError>> + Send;
    /// Set `last_seen_at` to `now` when it is older than `stale_before`; returns whether it wrote.
    fn touch(
        &self,
        id_hash: &[u8],
        now: &str,
        stale_before: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Replace the id hash of a session, keeping its other fields; [`DbError::NotFound`] when
    /// `old_hash` is unknown.
    fn rotate_in(
        &self,
        tx: &mut Tx,
        old_hash: &[u8],
        new_hash: &[u8],
        now: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Set the second-factor state of a session inside `tx`; [`DbError::NotFound`] when
    /// `id_hash` is unknown.
    fn set_mfa_in(
        &self,
        tx: &mut Tx,
        id_hash: &[u8],
        state: &SessionMfa,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Record that the session confirmed its account at an identity provider at `at`;
    /// [`DbError::NotFound`] when `id_hash` is unknown.
    fn set_reauthenticated_in(
        &self,
        tx: &mut Tx,
        id_hash: &[u8],
        at: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Delete one session; returns whether it existed.
    fn delete(&self, id_hash: &[u8]) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Delete one session inside `tx`; returns whether it existed.
    fn delete_in(
        &self,
        tx: &mut Tx,
        id_hash: &[u8],
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Delete every session of `user_id` except `keep`; returns how many were deleted.
    fn delete_for_user_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
        keep: Option<&[u8]>,
    ) -> impl Future<Output = Result<u64, DbError>> + Send;
    /// Every session of `user_id`, oldest first.
    fn list_for_user(
        &self,
        user_id: &str,
    ) -> impl Future<Output = Result<Vec<SessionRow>, DbError>> + Send;
    /// Delete sessions past `now` or idle since before `idle_cutoff`; returns how many.
    fn delete_expired(
        &self,
        now: &str,
        idle_cutoff: &str,
    ) -> impl Future<Output = Result<u64, DbError>> + Send;
}

/// [`SessionRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlSessionRepo {
    db: Db,
}

impl SqlSessionRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    /// The database this repository runs on.
    pub fn db(&self) -> &Db {
        &self.db
    }
}

macro_rules! session_columns {
    () => {
        "id_hash, user_id, created_at, last_seen_at, absolute_expiry, ip, user_agent, mfa_satisfied, mfa_enrollment_required, mfa_verified_at, reauthenticated_at"
    };
}

mod sql {
    pub const INSERT_SQLITE: &str = concat!(
        "INSERT INTO sessions (",
        session_columns!(),
        ") VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
    );
    pub const INSERT_PG: &str = concat!(
        "INSERT INTO sessions (",
        session_columns!(),
        ") VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)"
    );
    pub const GET_SQLITE: &str = concat!(
        "SELECT ",
        session_columns!(),
        " FROM sessions WHERE id_hash = ?"
    );
    pub const GET_PG: &str = concat!(
        "SELECT ",
        session_columns!(),
        " FROM sessions WHERE id_hash = $1"
    );
    pub const TOUCH_SQLITE: &str =
        "UPDATE sessions SET last_seen_at = ? WHERE id_hash = ? AND last_seen_at < ?";
    pub const TOUCH_PG: &str =
        "UPDATE sessions SET last_seen_at = $1 WHERE id_hash = $2 AND last_seen_at < $3";
    pub const ROTATE_SQLITE: &str =
        "UPDATE sessions SET id_hash = ?, last_seen_at = ? WHERE id_hash = ?";
    pub const ROTATE_PG: &str =
        "UPDATE sessions SET id_hash = $1, last_seen_at = $2 WHERE id_hash = $3";
    pub const SET_MFA: &str = "UPDATE sessions SET mfa_satisfied = $1, mfa_enrollment_required = $2, mfa_verified_at = $3 WHERE id_hash = $4";
    pub const SET_REAUTH: &str = "UPDATE sessions SET reauthenticated_at = $1 WHERE id_hash = $2";
    pub const DELETE_SQLITE: &str = "DELETE FROM sessions WHERE id_hash = ?";
    pub const DELETE_PG: &str = "DELETE FROM sessions WHERE id_hash = $1";
    pub const DELETE_USER_SQLITE: &str = "DELETE FROM sessions WHERE user_id = ?";
    pub const DELETE_USER_PG: &str = "DELETE FROM sessions WHERE user_id = $1";
    pub const DELETE_USER_KEEP_SQLITE: &str =
        "DELETE FROM sessions WHERE user_id = ? AND id_hash <> ?";
    pub const DELETE_USER_KEEP_PG: &str =
        "DELETE FROM sessions WHERE user_id = $1 AND id_hash <> $2";
    pub const LIST_USER_SQLITE: &str = concat!(
        "SELECT ",
        session_columns!(),
        " FROM sessions WHERE user_id = ? ORDER BY created_at"
    );
    pub const LIST_USER_PG: &str = concat!(
        "SELECT ",
        session_columns!(),
        " FROM sessions WHERE user_id = $1 ORDER BY created_at"
    );
    pub const DELETE_EXPIRED_SQLITE: &str =
        "DELETE FROM sessions WHERE absolute_expiry <= ? OR last_seen_at < ?";
    pub const DELETE_EXPIRED_PG: &str =
        "DELETE FROM sessions WHERE absolute_expiry <= $1 OR last_seen_at < $2";
}

macro_rules! bind_session {
    ($query:expr, $s:expr) => {
        $query
            .bind(&$s.id_hash)
            .bind(&$s.user_id)
            .bind(&$s.created_at)
            .bind(&$s.last_seen_at)
            .bind(&$s.absolute_expiry)
            .bind(&$s.ip)
            .bind(&$s.user_agent)
            .bind($s.mfa_satisfied)
            .bind($s.mfa_enrollment_required)
            .bind(&$s.mfa_verified_at)
            .bind(&$s.reauthenticated_at)
    };
}

impl SessionRepo for SqlSessionRepo {
    async fn insert(&self, session: &SessionRow) -> Result<(), DbError> {
        match &self.db {
            Db::Sqlite(p) => {
                bind_session!(sqlx::query(sql::INSERT_SQLITE), session)
                    .execute(&p.writer)
                    .await?;
            }
            Db::Postgres(p) => {
                bind_session!(sqlx::query(sql::INSERT_PG), session)
                    .execute(&p.pool)
                    .await?;
            }
        }
        Ok(())
    }

    async fn insert_in(&self, tx: &mut Tx, session: &SessionRow) -> Result<(), DbError> {
        match tx.conn() {
            TxConn::Sqlite(c) => {
                bind_session!(sqlx::query(sql::INSERT_SQLITE), session)
                    .execute(c)
                    .await?;
            }
            TxConn::Postgres(c) => {
                bind_session!(sqlx::query(sql::INSERT_PG), session)
                    .execute(c)
                    .await?;
            }
        }
        Ok(())
    }

    async fn get(&self, id_hash: &[u8]) -> Result<Option<SessionRow>, DbError> {
        let row = match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::GET_SQLITE)
                    .bind(id_hash)
                    .fetch_optional(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::GET_PG)
                    .bind(id_hash)
                    .fetch_optional(&p.pool)
                    .await?
            }
        };
        Ok(row)
    }

    async fn touch(&self, id_hash: &[u8], now: &str, stale_before: &str) -> Result<bool, DbError> {
        let affected = match &self.db {
            Db::Sqlite(p) => sqlx::query(sql::TOUCH_SQLITE)
                .bind(now)
                .bind(id_hash)
                .bind(stale_before)
                .execute(&p.writer)
                .await?
                .rows_affected(),
            Db::Postgres(p) => sqlx::query(sql::TOUCH_PG)
                .bind(now)
                .bind(id_hash)
                .bind(stale_before)
                .execute(&p.pool)
                .await?
                .rows_affected(),
        };
        Ok(affected > 0)
    }

    async fn rotate_in(
        &self,
        tx: &mut Tx,
        old_hash: &[u8],
        new_hash: &[u8],
        now: &str,
    ) -> Result<(), DbError> {
        let affected = match tx.conn() {
            TxConn::Sqlite(c) => sqlx::query(sql::ROTATE_SQLITE)
                .bind(new_hash)
                .bind(now)
                .bind(old_hash)
                .execute(c)
                .await?
                .rows_affected(),
            TxConn::Postgres(c) => sqlx::query(sql::ROTATE_PG)
                .bind(new_hash)
                .bind(now)
                .bind(old_hash)
                .execute(c)
                .await?
                .rows_affected(),
        };
        if affected == 0 {
            Err(DbError::NotFound)
        } else {
            Ok(())
        }
    }

    async fn set_mfa_in(
        &self,
        tx: &mut Tx,
        id_hash: &[u8],
        state: &SessionMfa,
    ) -> Result<(), DbError> {
        let affected = match tx.conn() {
            TxConn::Sqlite(c) => sqlx::query(sql::SET_MFA)
                .bind(state.satisfied)
                .bind(state.enrollment_required)
                .bind(&state.verified_at)
                .bind(id_hash)
                .execute(c)
                .await?
                .rows_affected(),
            TxConn::Postgres(c) => sqlx::query(sql::SET_MFA)
                .bind(state.satisfied)
                .bind(state.enrollment_required)
                .bind(&state.verified_at)
                .bind(id_hash)
                .execute(c)
                .await?
                .rows_affected(),
        };
        if affected == 0 {
            Err(DbError::NotFound)
        } else {
            Ok(())
        }
    }

    async fn set_reauthenticated_in(
        &self,
        tx: &mut Tx,
        id_hash: &[u8],
        at: &str,
    ) -> Result<(), DbError> {
        let affected = match tx.conn() {
            TxConn::Sqlite(c) => sqlx::query(sql::SET_REAUTH)
                .bind(at)
                .bind(id_hash)
                .execute(c)
                .await?
                .rows_affected(),
            TxConn::Postgres(c) => sqlx::query(sql::SET_REAUTH)
                .bind(at)
                .bind(id_hash)
                .execute(c)
                .await?
                .rows_affected(),
        };
        if affected == 0 {
            Err(DbError::NotFound)
        } else {
            Ok(())
        }
    }

    async fn delete(&self, id_hash: &[u8]) -> Result<bool, DbError> {
        let affected = match &self.db {
            Db::Sqlite(p) => sqlx::query(sql::DELETE_SQLITE)
                .bind(id_hash)
                .execute(&p.writer)
                .await?
                .rows_affected(),
            Db::Postgres(p) => sqlx::query(sql::DELETE_PG)
                .bind(id_hash)
                .execute(&p.pool)
                .await?
                .rows_affected(),
        };
        Ok(affected > 0)
    }

    async fn delete_in(&self, tx: &mut Tx, id_hash: &[u8]) -> Result<bool, DbError> {
        let affected = match tx.conn() {
            TxConn::Sqlite(c) => sqlx::query(sql::DELETE_SQLITE)
                .bind(id_hash)
                .execute(c)
                .await?
                .rows_affected(),
            TxConn::Postgres(c) => sqlx::query(sql::DELETE_PG)
                .bind(id_hash)
                .execute(c)
                .await?
                .rows_affected(),
        };
        Ok(affected > 0)
    }

    async fn delete_for_user_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
        keep: Option<&[u8]>,
    ) -> Result<u64, DbError> {
        let affected = match (tx.conn(), keep) {
            (TxConn::Sqlite(c), None) => sqlx::query(sql::DELETE_USER_SQLITE)
                .bind(user_id)
                .execute(c)
                .await?
                .rows_affected(),
            (TxConn::Sqlite(c), Some(keep)) => sqlx::query(sql::DELETE_USER_KEEP_SQLITE)
                .bind(user_id)
                .bind(keep)
                .execute(c)
                .await?
                .rows_affected(),
            (TxConn::Postgres(c), None) => sqlx::query(sql::DELETE_USER_PG)
                .bind(user_id)
                .execute(c)
                .await?
                .rows_affected(),
            (TxConn::Postgres(c), Some(keep)) => sqlx::query(sql::DELETE_USER_KEEP_PG)
                .bind(user_id)
                .bind(keep)
                .execute(c)
                .await?
                .rows_affected(),
        };
        Ok(affected)
    }

    async fn list_for_user(&self, user_id: &str) -> Result<Vec<SessionRow>, DbError> {
        let rows = match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::LIST_USER_SQLITE)
                    .bind(user_id)
                    .fetch_all(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::LIST_USER_PG)
                    .bind(user_id)
                    .fetch_all(&p.pool)
                    .await?
            }
        };
        Ok(rows)
    }

    async fn delete_expired(&self, now: &str, idle_cutoff: &str) -> Result<u64, DbError> {
        let affected = match &self.db {
            Db::Sqlite(p) => sqlx::query(sql::DELETE_EXPIRED_SQLITE)
                .bind(now)
                .bind(idle_cutoff)
                .execute(&p.writer)
                .await?
                .rows_affected(),
            Db::Postgres(p) => sqlx::query(sql::DELETE_EXPIRED_PG)
                .bind(now)
                .bind(idle_cutoff)
                .execute(&p.pool)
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
    fn debug_hides_the_id_hash() {
        let row = SessionRow {
            id_hash: vec![0xAB; 32],
            user_id: "u".into(),
            created_at: String::new(),
            last_seen_at: String::new(),
            absolute_expiry: String::new(),
            ip: None,
            user_agent: None,
            mfa_satisfied: true,
            mfa_enrollment_required: false,
            mfa_verified_at: None,
            reauthenticated_at: None,
        };
        assert!(!format!("{row:?}").contains("171"));
    }
}
