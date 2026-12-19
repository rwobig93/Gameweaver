//! Steam accounts users store for `SteamCMD` logins, and the account each game server
//! installs with.
//!
//! The password is a sealed secret referenced by `password_secret_id`; deleting an account
//! deletes its secret (a trigger, so it also happens when the owner is deleted). A server
//! without a selection installs anonymously.

use std::fmt;
use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

/// Guard modes a row may hold.
pub const GUARD_MODES: [&str; 3] = ["none", "email", "mobile"];

/// One row of `steam_accounts`.
#[derive(Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct SteamAccountRow {
    /// Account id.
    pub id: String,
    /// The user who stored it; only they may use or change it.
    pub owner_id: String,
    /// Label shown in lists.
    pub label: String,
    /// Steam account name.
    pub username: String,
    /// The sealed password.
    pub password_secret_id: String,
    /// How Steam Guard codes arrive: one of [`GUARD_MODES`].
    pub guard_mode: String,
    /// Creation time.
    pub created_at: String,
    /// Last change.
    pub updated_at: String,
}

impl fmt::Debug for SteamAccountRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SteamAccountRow")
            .field("id", &self.id)
            .field("owner_id", &self.owner_id)
            .field("guard_mode", &self.guard_mode)
            .finish_non_exhaustive()
    }
}

/// Storage for Steam accounts and server selections.
pub trait SteamAccountRepo: Send + Sync {
    /// Store `row` inside `tx` (with its secret); [`DbError::Conflict`] on a bad owner or
    /// secret.
    fn create_in(
        &self,
        tx: &mut Tx,
        row: &SteamAccountRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// The account `id`.
    fn get(
        &self,
        id: &str,
    ) -> impl Future<Output = Result<Option<SteamAccountRow>, DbError>> + Send;
    /// Accounts of `owner_id`, by label.
    fn list_for_owner(
        &self,
        owner_id: &str,
    ) -> impl Future<Output = Result<Vec<SteamAccountRow>, DbError>> + Send;
    /// Every account, by owner and label.
    fn list_all(&self) -> impl Future<Output = Result<Vec<SteamAccountRow>, DbError>> + Send;
    /// Replace label, username, password secret, guard mode and `updated_at` of `row.id`
    /// inside `tx`; `false` when there is no such account.
    fn update_in(
        &self,
        tx: &mut Tx,
        row: &SteamAccountRow,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Delete account `id` (and its secret and selections); `false` when there was none.
    fn delete(&self, id: &str) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Select `account_id` for `server_id`, or clear the selection with `None`.
    fn select_for_server(
        &self,
        server_id: &str,
        account_id: Option<&str>,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// The account selected for `server_id`.
    fn for_server(
        &self,
        server_id: &str,
    ) -> impl Future<Output = Result<Option<SteamAccountRow>, DbError>> + Send;
    /// How many servers use account `id`.
    fn count_servers(&self, id: &str) -> impl Future<Output = Result<i64, DbError>> + Send;
}

/// [`SteamAccountRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlSteamAccountRepo {
    db: Db,
}

impl SqlSteamAccountRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

macro_rules! columns {
    () => {
        "id, owner_id, label, username, password_secret_id, guard_mode, created_at, updated_at"
    };
}

mod sql {
    pub const INSERT_SQLITE: &str = concat!(
        "INSERT INTO steam_accounts (",
        columns!(),
        ") VALUES (?, ?, ?, ?, ?, ?, ?, ?)"
    );
    pub const INSERT_PG: &str = concat!(
        "INSERT INTO steam_accounts (",
        columns!(),
        ") VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"
    );
    pub const GET_SQLITE: &str =
        concat!("SELECT ", columns!(), " FROM steam_accounts WHERE id = ?");
    pub const GET_PG: &str = concat!("SELECT ", columns!(), " FROM steam_accounts WHERE id = $1");
    pub const LIST_OWNER_SQLITE: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM steam_accounts WHERE owner_id = ? ORDER BY label, id"
    );
    pub const LIST_OWNER_PG: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM steam_accounts WHERE owner_id = $1 ORDER BY label, id"
    );
    pub const LIST_ALL: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM steam_accounts ORDER BY owner_id, label, id"
    );
    pub const UPDATE_SQLITE: &str = "UPDATE steam_accounts SET label = ?, username = ?, password_secret_id = ?, guard_mode = ?, updated_at = ? WHERE id = ?";
    pub const UPDATE_PG: &str = "UPDATE steam_accounts SET label = $1, username = $2, password_secret_id = $3, guard_mode = $4, updated_at = $5 WHERE id = $6";
    pub const DELETE_SQLITE: &str = "DELETE FROM steam_accounts WHERE id = ?";
    pub const DELETE_PG: &str = "DELETE FROM steam_accounts WHERE id = $1";
    pub const SELECT_SQLITE: &str = "INSERT INTO server_steam_accounts (server_id, steam_account_id) VALUES (?, ?) ON CONFLICT (server_id) DO UPDATE SET steam_account_id = excluded.steam_account_id";
    pub const SELECT_PG: &str = "INSERT INTO server_steam_accounts (server_id, steam_account_id) VALUES ($1, $2) ON CONFLICT (server_id) DO UPDATE SET steam_account_id = excluded.steam_account_id";
    pub const CLEAR_SQLITE: &str = "DELETE FROM server_steam_accounts WHERE server_id = ?";
    pub const CLEAR_PG: &str = "DELETE FROM server_steam_accounts WHERE server_id = $1";
    pub const FOR_SERVER_SQLITE: &str = "SELECT a.id, a.owner_id, a.label, a.username, a.password_secret_id, a.guard_mode, a.created_at, a.updated_at FROM steam_accounts a JOIN server_steam_accounts s ON s.steam_account_id = a.id WHERE s.server_id = ?";
    pub const FOR_SERVER_PG: &str = "SELECT a.id, a.owner_id, a.label, a.username, a.password_secret_id, a.guard_mode, a.created_at, a.updated_at FROM steam_accounts a JOIN server_steam_accounts s ON s.steam_account_id = a.id WHERE s.server_id = $1";
    pub const COUNT_SQLITE: &str =
        "SELECT COUNT(*) FROM server_steam_accounts WHERE steam_account_id = ?";
    pub const COUNT_PG: &str =
        "SELECT COUNT(*) FROM server_steam_accounts WHERE steam_account_id = $1";
}

macro_rules! bind_row {
    ($query:expr, $r:expr) => {
        $query
            .bind(&$r.id)
            .bind(&$r.owner_id)
            .bind(&$r.label)
            .bind(&$r.username)
            .bind(&$r.password_secret_id)
            .bind(&$r.guard_mode)
            .bind(&$r.created_at)
            .bind(&$r.updated_at)
    };
}

macro_rules! bind_update {
    ($query:expr, $r:expr) => {
        $query
            .bind(&$r.label)
            .bind(&$r.username)
            .bind(&$r.password_secret_id)
            .bind(&$r.guard_mode)
            .bind(&$r.updated_at)
            .bind(&$r.id)
    };
}

impl SteamAccountRepo for SqlSteamAccountRepo {
    async fn create_in(&self, tx: &mut Tx, row: &SteamAccountRow) -> Result<(), DbError> {
        match tx.conn() {
            TxConn::Sqlite(c) => {
                bind_row!(sqlx::query(sql::INSERT_SQLITE), row)
                    .execute(&mut *c)
                    .await?;
            }
            TxConn::Postgres(c) => {
                bind_row!(sqlx::query(sql::INSERT_PG), row)
                    .execute(&mut *c)
                    .await?;
            }
        }
        Ok(())
    }

    async fn get(&self, id: &str) -> Result<Option<SteamAccountRow>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::GET_SQLITE)
                    .bind(id)
                    .fetch_optional(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::GET_PG)
                    .bind(id)
                    .fetch_optional(&p.pool)
                    .await?
            }
        })
    }

    async fn list_for_owner(&self, owner_id: &str) -> Result<Vec<SteamAccountRow>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::LIST_OWNER_SQLITE)
                    .bind(owner_id)
                    .fetch_all(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::LIST_OWNER_PG)
                    .bind(owner_id)
                    .fetch_all(&p.pool)
                    .await?
            }
        })
    }

    async fn list_all(&self) -> Result<Vec<SteamAccountRow>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => sqlx::query_as(sql::LIST_ALL).fetch_all(&p.reader).await?,
            Db::Postgres(p) => sqlx::query_as(sql::LIST_ALL).fetch_all(&p.pool).await?,
        })
    }

    async fn update_in(&self, tx: &mut Tx, row: &SteamAccountRow) -> Result<bool, DbError> {
        let done = match tx.conn() {
            TxConn::Sqlite(c) => bind_update!(sqlx::query(sql::UPDATE_SQLITE), row)
                .execute(&mut *c)
                .await?
                .rows_affected(),
            TxConn::Postgres(c) => bind_update!(sqlx::query(sql::UPDATE_PG), row)
                .execute(&mut *c)
                .await?
                .rows_affected(),
        };
        Ok(done > 0)
    }

    async fn delete(&self, id: &str) -> Result<bool, DbError> {
        let done = match &self.db {
            Db::Sqlite(p) => sqlx::query(sql::DELETE_SQLITE)
                .bind(id)
                .execute(&p.writer)
                .await?
                .rows_affected(),
            Db::Postgres(p) => sqlx::query(sql::DELETE_PG)
                .bind(id)
                .execute(&p.pool)
                .await?
                .rows_affected(),
        };
        Ok(done > 0)
    }

    async fn select_for_server(
        &self,
        server_id: &str,
        account_id: Option<&str>,
    ) -> Result<(), DbError> {
        match (&self.db, account_id) {
            (Db::Sqlite(p), Some(account)) => {
                sqlx::query(sql::SELECT_SQLITE)
                    .bind(server_id)
                    .bind(account)
                    .execute(&p.writer)
                    .await?;
            }
            (Db::Postgres(p), Some(account)) => {
                sqlx::query(sql::SELECT_PG)
                    .bind(server_id)
                    .bind(account)
                    .execute(&p.pool)
                    .await?;
            }
            (Db::Sqlite(p), None) => {
                sqlx::query(sql::CLEAR_SQLITE)
                    .bind(server_id)
                    .execute(&p.writer)
                    .await?;
            }
            (Db::Postgres(p), None) => {
                sqlx::query(sql::CLEAR_PG)
                    .bind(server_id)
                    .execute(&p.pool)
                    .await?;
            }
        }
        Ok(())
    }

    async fn for_server(&self, server_id: &str) -> Result<Option<SteamAccountRow>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::FOR_SERVER_SQLITE)
                    .bind(server_id)
                    .fetch_optional(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::FOR_SERVER_PG)
                    .bind(server_id)
                    .fetch_optional(&p.pool)
                    .await?
            }
        })
    }

    async fn count_servers(&self, id: &str) -> Result<i64, DbError> {
        let (count,): (i64,) = match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::COUNT_SQLITE)
                    .bind(id)
                    .fetch_one(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::COUNT_PG)
                    .bind(id)
                    .fetch_one(&p.pool)
                    .await?
            }
        };
        Ok(count)
    }
}
