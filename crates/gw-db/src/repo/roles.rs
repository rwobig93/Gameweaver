//! Roles (named sets of global permission verbs), their verbs and role assignments.
//!
//! Verbs are stored as text and interpreted by the server's permission catalogue; unknown
//! verbs are kept but grant nothing. The four built-in roles are created by the migration
//! with fixed ids. SQL uses `$n` placeholders, which both dialects accept.

use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

/// Id of the built-in Admin role. Its verbs are every verb and are not stored.
pub const ADMIN_ROLE_ID: &str = "00000000-0000-7000-8000-000000000001";
/// Id of the built-in Operator role.
pub const OPERATOR_ROLE_ID: &str = "00000000-0000-7000-8000-000000000002";
/// Id of the built-in User role.
pub const USER_ROLE_ID: &str = "00000000-0000-7000-8000-000000000003";
/// Id of the built-in Viewer role.
pub const VIEWER_ROLE_ID: &str = "00000000-0000-7000-8000-000000000004";

/// One row of `roles`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct RoleRow {
    /// Row id; fixed for built-in roles, `UUIDv7` otherwise.
    pub id: String,
    /// Unique display name.
    pub name: String,
    /// Free-text description.
    pub description: String,
    /// Built-in roles cannot be deleted or renamed.
    pub builtin: bool,
    /// Holders must enroll a second factor.
    pub require_mfa: bool,
    /// Optimistic concurrency version, bumped by every update.
    pub version: i64,
    /// Creation time.
    pub created_at: String,
    /// Last change time.
    pub updated_at: String,
}

/// Storage for roles, role verbs and role assignments.
pub trait RoleRepo: Send + Sync {
    /// Every role, built-in roles first, then by name.
    fn list(&self) -> impl Future<Output = Result<Vec<RoleRow>, DbError>> + Send;
    /// One role; [`DbError::NotFound`] when the id is unknown.
    fn get(&self, id: &str) -> impl Future<Output = Result<RoleRow, DbError>> + Send;
    /// One role inside `tx`; [`DbError::NotFound`] when the id is unknown.
    fn get_in(
        &self,
        tx: &mut Tx,
        id: &str,
    ) -> impl Future<Output = Result<RoleRow, DbError>> + Send;
    /// Stored verbs of a role, sorted.
    fn verbs(&self, role_id: &str) -> impl Future<Output = Result<Vec<String>, DbError>> + Send;
    /// Stored verbs of a role inside `tx`, sorted.
    fn verbs_in(
        &self,
        tx: &mut Tx,
        role_id: &str,
    ) -> impl Future<Output = Result<Vec<String>, DbError>> + Send;
    /// Every stored `(role_id, verb)` pair.
    fn all_verbs(&self) -> impl Future<Output = Result<Vec<(String, String)>, DbError>> + Send;
    /// Insert a role; [`DbError::Conflict`] when the name is taken.
    fn create_in(
        &self,
        tx: &mut Tx,
        role: &RoleRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Store name, description, `require_mfa` and `updated_at` when the row is still at
    /// `expected_version`, and bump the version; [`DbError::VersionConflict`] otherwise.
    fn update_in(
        &self,
        tx: &mut Tx,
        role: &RoleRow,
        expected_version: i64,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Replace the stored verbs of a role.
    fn set_verbs_in(
        &self,
        tx: &mut Tx,
        role_id: &str,
        verbs: &[String],
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Delete a custom role; [`DbError::NotFound`] when no custom role has the id.
    fn delete_in(&self, tx: &mut Tx, id: &str) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Roles held by an account, by name.
    fn roles_of_user(
        &self,
        user_id: &str,
    ) -> impl Future<Output = Result<Vec<RoleRow>, DbError>> + Send;
    /// Roles held by an account inside `tx`, by name.
    fn roles_of_user_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
    ) -> impl Future<Output = Result<Vec<RoleRow>, DbError>> + Send;
    /// Distinct stored verbs of every role an account holds.
    fn verbs_of_user(
        &self,
        user_id: &str,
    ) -> impl Future<Output = Result<Vec<String>, DbError>> + Send;
    /// Accounts holding a role, sorted.
    fn holders(&self, role_id: &str) -> impl Future<Output = Result<Vec<String>, DbError>> + Send;
    /// Accounts holding a role inside `tx`, sorted.
    fn holders_in(
        &self,
        tx: &mut Tx,
        role_id: &str,
    ) -> impl Future<Output = Result<Vec<String>, DbError>> + Send;
    /// Give an account a role; `false` when it already held it. [`DbError::Conflict`] when
    /// the account or role does not exist.
    fn assign_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
        role_id: &str,
        now: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Take a role from an account; `false` when it did not hold it.
    fn unassign_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
        role_id: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Whether an account holds a role, inside `tx`.
    fn holds_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
        role_id: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Serialise transactions that can reduce the holders of `role_id`.
    ///
    /// PostgreSQL locks the role row until commit; SQLite needs nothing because every write
    /// transaction already holds the single writer.
    fn lock_in(
        &self,
        tx: &mut Tx,
        role_id: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Enabled interactive accounts (kind `user`) holding a role.
    fn count_enabled_holders(
        &self,
        role_id: &str,
    ) -> impl Future<Output = Result<u64, DbError>> + Send;
    /// Enabled interactive accounts (kind `user`) holding a role, inside `tx`.
    fn count_enabled_holders_in(
        &self,
        tx: &mut Tx,
        role_id: &str,
    ) -> impl Future<Output = Result<u64, DbError>> + Send;
    /// Enabled interactive accounts holding a role other than `except_user_id`, inside `tx`.
    fn count_enabled_holders_except_in(
        &self,
        tx: &mut Tx,
        role_id: &str,
        except_user_id: &str,
    ) -> impl Future<Output = Result<u64, DbError>> + Send;
}

/// [`RoleRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlRoleRepo {
    db: Db,
}

impl SqlRoleRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

/// Run `$body` with `$e` bound to the read executor of `$db`.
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

/// Run `$body` with `$c` bound to the connection of `$tx`.
macro_rules! on_tx {
    ($tx:expr, |$c:ident| $body:expr) => {
        match $tx.conn() {
            TxConn::Sqlite($c) => $body,
            TxConn::Postgres($c) => $body,
        }
    };
}

macro_rules! role_columns {
    ($p:literal) => {
        concat!(
            $p,
            "id, ",
            $p,
            "name, ",
            $p,
            "description, ",
            $p,
            "builtin, ",
            $p,
            "require_mfa, ",
            $p,
            "version, ",
            $p,
            "created_at, ",
            $p,
            "updated_at"
        )
    };
}

mod sql {
    pub const LIST: &str = concat!(
        "SELECT ",
        role_columns!(""),
        " FROM roles ORDER BY builtin DESC, name"
    );
    pub const GET: &str = concat!("SELECT ", role_columns!(""), " FROM roles WHERE id = $1");
    pub const VERBS: &str = "SELECT verb FROM role_permissions WHERE role_id = $1 ORDER BY verb";
    pub const ALL_VERBS: &str = "SELECT role_id, verb FROM role_permissions ORDER BY role_id, verb";
    pub const INSERT: &str = concat!(
        "INSERT INTO roles (",
        role_columns!(""),
        ") VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"
    );
    pub const UPDATE: &str = "UPDATE roles SET name = $1, description = $2, require_mfa = $3, updated_at = $4, version = version + 1 WHERE id = $5 AND version = $6";
    pub const DELETE_VERBS: &str = "DELETE FROM role_permissions WHERE role_id = $1";
    pub const INSERT_VERB: &str = "INSERT INTO role_permissions (role_id, verb) VALUES ($1, $2)";
    pub const DELETE: &str = "DELETE FROM roles WHERE id = $1 AND builtin = $2";
    pub const OF_USER: &str = concat!(
        "SELECT ",
        role_columns!("r."),
        " FROM roles r JOIN user_roles ur ON ur.role_id = r.id WHERE ur.user_id = $1 ORDER BY r.name"
    );
    pub const VERBS_OF_USER: &str = "SELECT DISTINCT rp.verb FROM role_permissions rp JOIN user_roles ur ON ur.role_id = rp.role_id WHERE ur.user_id = $1 ORDER BY rp.verb";
    pub const HOLDERS: &str = "SELECT user_id FROM user_roles WHERE role_id = $1 ORDER BY user_id";
    pub const ASSIGN: &str = "INSERT INTO user_roles (user_id, role_id, created_at) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING";
    pub const UNASSIGN: &str = "DELETE FROM user_roles WHERE user_id = $1 AND role_id = $2";
    pub const HOLDS: &str = "SELECT COUNT(*) FROM user_roles WHERE user_id = $1 AND role_id = $2";
    pub const LOCK_PG: &str = "SELECT id FROM roles WHERE id = $1 FOR UPDATE";
    pub const COUNT_ENABLED: &str = "SELECT COUNT(*) FROM user_roles ur JOIN users u ON u.id = ur.user_id WHERE ur.role_id = $1 AND u.disabled = $2 AND u.kind = 'user'";
    pub const COUNT_ENABLED_EXCEPT: &str = "SELECT COUNT(*) FROM user_roles ur JOIN users u ON u.id = ur.user_id WHERE ur.role_id = $1 AND u.disabled = $2 AND u.kind = 'user' AND u.id <> $3";
}

fn count_to_u64(count: i64) -> u64 {
    u64::try_from(count).unwrap_or(0)
}

impl RoleRepo for SqlRoleRepo {
    async fn list(&self) -> Result<Vec<RoleRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::LIST)
            .fetch_all(e)
            .await?))
    }

    async fn get(&self, id: &str) -> Result<RoleRow, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::GET)
            .bind(id)
            .fetch_one(e)
            .await?))
    }

    async fn get_in(&self, tx: &mut Tx, id: &str) -> Result<RoleRow, DbError> {
        Ok(on_tx!(tx, |c| sqlx::query_as(sql::GET)
            .bind(id)
            .fetch_one(c)
            .await?))
    }

    async fn verbs(&self, role_id: &str) -> Result<Vec<String>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_scalar(sql::VERBS)
            .bind(role_id)
            .fetch_all(e)
            .await?))
    }

    async fn verbs_in(&self, tx: &mut Tx, role_id: &str) -> Result<Vec<String>, DbError> {
        Ok(on_tx!(tx, |c| sqlx::query_scalar(sql::VERBS)
            .bind(role_id)
            .fetch_all(c)
            .await?))
    }

    async fn all_verbs(&self) -> Result<Vec<(String, String)>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::ALL_VERBS)
            .fetch_all(e)
            .await?))
    }

    async fn create_in(&self, tx: &mut Tx, role: &RoleRow) -> Result<(), DbError> {
        on_tx!(tx, |c| {
            sqlx::query(sql::INSERT)
                .bind(&role.id)
                .bind(&role.name)
                .bind(&role.description)
                .bind(role.builtin)
                .bind(role.require_mfa)
                .bind(role.version)
                .bind(&role.created_at)
                .bind(&role.updated_at)
                .execute(c)
                .await?;
        });
        Ok(())
    }

    async fn update_in(
        &self,
        tx: &mut Tx,
        role: &RoleRow,
        expected_version: i64,
    ) -> Result<(), DbError> {
        let affected = on_tx!(tx, |c| sqlx::query(sql::UPDATE)
            .bind(&role.name)
            .bind(&role.description)
            .bind(role.require_mfa)
            .bind(&role.updated_at)
            .bind(&role.id)
            .bind(expected_version)
            .execute(c)
            .await?
            .rows_affected());
        DbError::expect_version_match(affected)
    }

    async fn set_verbs_in(
        &self,
        tx: &mut Tx,
        role_id: &str,
        verbs: &[String],
    ) -> Result<(), DbError> {
        on_tx!(tx, |c| {
            sqlx::query(sql::DELETE_VERBS)
                .bind(role_id)
                .execute(&mut *c)
                .await?;
            for verb in verbs {
                sqlx::query(sql::INSERT_VERB)
                    .bind(role_id)
                    .bind(verb)
                    .execute(&mut *c)
                    .await?;
            }
        });
        Ok(())
    }

    async fn delete_in(&self, tx: &mut Tx, id: &str) -> Result<(), DbError> {
        let affected = on_tx!(tx, |c| sqlx::query(sql::DELETE)
            .bind(id)
            .bind(false)
            .execute(c)
            .await?
            .rows_affected());
        if affected == 0 {
            Err(DbError::NotFound)
        } else {
            Ok(())
        }
    }

    async fn roles_of_user(&self, user_id: &str) -> Result<Vec<RoleRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::OF_USER)
            .bind(user_id)
            .fetch_all(e)
            .await?))
    }

    async fn roles_of_user_in(&self, tx: &mut Tx, user_id: &str) -> Result<Vec<RoleRow>, DbError> {
        Ok(on_tx!(tx, |c| sqlx::query_as(sql::OF_USER)
            .bind(user_id)
            .fetch_all(c)
            .await?))
    }

    async fn verbs_of_user(&self, user_id: &str) -> Result<Vec<String>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_scalar(
            sql::VERBS_OF_USER
        )
        .bind(user_id)
        .fetch_all(e)
        .await?))
    }

    async fn holders(&self, role_id: &str) -> Result<Vec<String>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_scalar(sql::HOLDERS)
            .bind(role_id)
            .fetch_all(e)
            .await?))
    }

    async fn holders_in(&self, tx: &mut Tx, role_id: &str) -> Result<Vec<String>, DbError> {
        Ok(on_tx!(tx, |c| sqlx::query_scalar(sql::HOLDERS)
            .bind(role_id)
            .fetch_all(c)
            .await?))
    }

    async fn assign_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
        role_id: &str,
        now: &str,
    ) -> Result<bool, DbError> {
        let affected = on_tx!(tx, |c| sqlx::query(sql::ASSIGN)
            .bind(user_id)
            .bind(role_id)
            .bind(now)
            .execute(c)
            .await?
            .rows_affected());
        Ok(affected > 0)
    }

    async fn unassign_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
        role_id: &str,
    ) -> Result<bool, DbError> {
        let affected = on_tx!(tx, |c| sqlx::query(sql::UNASSIGN)
            .bind(user_id)
            .bind(role_id)
            .execute(c)
            .await?
            .rows_affected());
        Ok(affected > 0)
    }

    async fn holds_in(&self, tx: &mut Tx, user_id: &str, role_id: &str) -> Result<bool, DbError> {
        let count: i64 = on_tx!(tx, |c| sqlx::query_scalar(sql::HOLDS)
            .bind(user_id)
            .bind(role_id)
            .fetch_one(c)
            .await?);
        Ok(count > 0)
    }

    async fn lock_in(&self, tx: &mut Tx, role_id: &str) -> Result<(), DbError> {
        if let TxConn::Postgres(c) = tx.conn() {
            sqlx::query(sql::LOCK_PG)
                .bind(role_id)
                .fetch_optional(c)
                .await?;
        }
        Ok(())
    }

    async fn count_enabled_holders(&self, role_id: &str) -> Result<u64, DbError> {
        let count: i64 = on_reader!(&self.db, |e| sqlx::query_scalar(sql::COUNT_ENABLED)
            .bind(role_id)
            .bind(false)
            .fetch_one(e)
            .await?);
        Ok(count_to_u64(count))
    }

    async fn count_enabled_holders_in(&self, tx: &mut Tx, role_id: &str) -> Result<u64, DbError> {
        let count: i64 = on_tx!(tx, |c| sqlx::query_scalar(sql::COUNT_ENABLED)
            .bind(role_id)
            .bind(false)
            .fetch_one(c)
            .await?);
        Ok(count_to_u64(count))
    }

    async fn count_enabled_holders_except_in(
        &self,
        tx: &mut Tx,
        role_id: &str,
        except_user_id: &str,
    ) -> Result<u64, DbError> {
        let count: i64 = on_tx!(tx, |c| sqlx::query_scalar(sql::COUNT_ENABLED_EXCEPT)
            .bind(role_id)
            .bind(false)
            .bind(except_user_id)
            .fetch_one(c)
            .await?);
        Ok(count_to_u64(count))
    }
}
