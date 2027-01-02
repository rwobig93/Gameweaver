//! Grants: a verb or an entity level given to a user or a role at a scope.
//!
//! `permission` holds a verb (`server.start`) or a level (`level:edit`); `scope_type` is
//! `global` (with an empty `scope_id`) or an entity kind such as `server`. The server
//! interprets these strings; rows it does not recognize grant nothing. SQL uses `$n`
//! placeholders, which both dialects accept.

use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

/// `scope_type` of grants that apply everywhere.
pub const GLOBAL_SCOPE: &str = "global";
/// `permission` of the Admin level, the level the owner row carries.
pub const ADMIN_LEVEL: &str = "level:admin";

/// Who a grant is given to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum GrantPrincipal {
    /// One account.
    User(String),
    /// Every holder of a role.
    Role(String),
}

impl GrantPrincipal {
    /// `user` or `role`.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::User(_) => "user",
            Self::Role(_) => "role",
        }
    }

    /// The account or role id.
    pub fn id(&self) -> &str {
        match self {
            Self::User(id) | Self::Role(id) => id,
        }
    }

    fn columns(&self) -> (Option<&str>, Option<&str>) {
        match self {
            Self::User(id) => (Some(id), None),
            Self::Role(id) => (None, Some(id)),
        }
    }
}

/// One row of `grants`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantRow {
    /// Row id (`UUIDv7`).
    pub id: String,
    /// The grantee.
    pub principal: GrantPrincipal,
    /// A verb or `level:<name>`.
    pub permission: String,
    /// `global` or an entity kind.
    pub scope_type: String,
    /// Entity id; empty for global grants.
    pub scope_id: String,
    /// Marks the single owner row of an entity.
    pub owner: bool,
    /// Account id or `local-cli` of whoever created the grant.
    pub created_by: Option<String>,
    /// Creation time.
    pub created_at: String,
}

/// A grant with the name of its grantee.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedGrantRow {
    /// The grant.
    pub grant: GrantRow,
    /// Display name of the account or name of the role; `None` when the grantee is gone.
    pub principal_name: Option<String>,
}

#[derive(sqlx::FromRow)]
struct RawNamedGrant {
    #[sqlx(flatten)]
    grant: RawGrant,
    principal_name: Option<String>,
}

#[derive(sqlx::FromRow)]
struct RawGrant {
    id: String,
    user_id: Option<String>,
    role_id: Option<String>,
    permission: String,
    scope_type: String,
    scope_id: String,
    owner: bool,
    created_by: Option<String>,
    created_at: String,
}

impl TryFrom<RawGrant> for GrantRow {
    type Error = DbError;

    fn try_from(raw: RawGrant) -> Result<Self, DbError> {
        let principal = match (raw.user_id, raw.role_id) {
            (Some(user), None) => GrantPrincipal::User(user),
            (None, Some(role)) => GrantPrincipal::Role(role),
            // The table constraint makes this unreachable short of a corrupted database.
            _ => {
                return Err(DbError::Sqlx(sqlx::Error::Decode(
                    "a grant must name exactly one of user_id and role_id".into(),
                )));
            }
        };
        Ok(Self {
            id: raw.id,
            principal,
            permission: raw.permission,
            scope_type: raw.scope_type,
            scope_id: raw.scope_id,
            owner: raw.owner,
            created_by: raw.created_by,
            created_at: raw.created_at,
        })
    }
}

fn convert(rows: Vec<RawGrant>) -> Result<Vec<GrantRow>, DbError> {
    rows.into_iter().map(GrantRow::try_from).collect()
}

fn convert_named(rows: Vec<RawNamedGrant>) -> Result<Vec<NamedGrantRow>, DbError> {
    rows.into_iter()
        .map(|raw| {
            Ok(NamedGrantRow {
                grant: raw.grant.try_into()?,
                principal_name: raw.principal_name,
            })
        })
        .collect()
}

/// Storage for grants.
pub trait GrantRepo: Send + Sync {
    /// One grant; [`DbError::NotFound`] when the id is unknown.
    fn get(&self, id: &str) -> impl Future<Output = Result<GrantRow, DbError>> + Send;
    /// Grants that apply to an account: its own and those of every role it holds.
    fn for_user(
        &self,
        user_id: &str,
    ) -> impl Future<Output = Result<Vec<GrantRow>, DbError>> + Send;
    /// Grants that apply to an account, inside `tx`.
    fn for_user_in(
        &self,
        tx: &mut Tx,
        user_id: &str,
    ) -> impl Future<Output = Result<Vec<GrantRow>, DbError>> + Send;
    /// Grants given directly to a principal.
    fn for_principal(
        &self,
        principal: &GrantPrincipal,
    ) -> impl Future<Output = Result<Vec<GrantRow>, DbError>> + Send;
    /// Grants at one scope.
    fn for_scope(
        &self,
        scope_type: &str,
        scope_id: &str,
    ) -> impl Future<Output = Result<Vec<GrantRow>, DbError>> + Send;
    /// [`for_principal`](Self::for_principal) with the grantee's name.
    fn named_for_principal(
        &self,
        principal: &GrantPrincipal,
    ) -> impl Future<Output = Result<Vec<NamedGrantRow>, DbError>> + Send;
    /// [`for_scope`](Self::for_scope) with each grantee's name.
    fn named_for_scope(
        &self,
        scope_type: &str,
        scope_id: &str,
    ) -> impl Future<Output = Result<Vec<NamedGrantRow>, DbError>> + Send;
    /// Insert a grant; [`DbError::Conflict`] when the same grant exists or the principal is
    /// unknown.
    fn create_in(
        &self,
        tx: &mut Tx,
        grant: &GrantRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Delete a grant; [`DbError::NotFound`] when the id is unknown.
    fn delete_in(&self, tx: &mut Tx, id: &str) -> impl Future<Output = Result<(), DbError>> + Send;
    /// The owner of an entity, if it has one.
    fn owner_of(
        &self,
        scope_type: &str,
        scope_id: &str,
    ) -> impl Future<Output = Result<Option<String>, DbError>> + Send;
    /// The owner of an entity inside `tx`. It stays the owner until `tx` ends only while the
    /// caller holds the lock on the entity's row.
    fn owner_of_in(
        &self,
        tx: &mut Tx,
        scope_type: &str,
        scope_id: &str,
    ) -> impl Future<Output = Result<Option<String>, DbError>> + Send;
    /// Make `grant` (an Admin-level user grant flagged owner) the entity's owner row,
    /// replacing any previous owner row and the new owner's own Admin-level grant there.
    fn set_owner_in(
        &self,
        tx: &mut Tx,
        grant: &GrantRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Delete every grant at a scope, for example when the entity is deleted.
    fn delete_scope_in(
        &self,
        tx: &mut Tx,
        scope_type: &str,
        scope_id: &str,
    ) -> impl Future<Output = Result<u64, DbError>> + Send;
}

/// [`GrantRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlGrantRepo {
    db: Db,
}

impl SqlGrantRepo {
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

macro_rules! on_tx {
    ($tx:expr, |$c:ident| $body:expr) => {
        match $tx.conn() {
            TxConn::Sqlite($c) => $body,
            TxConn::Postgres($c) => $body,
        }
    };
}

macro_rules! grant_columns {
    () => {
        "id, user_id, role_id, permission, scope_type, scope_id, owner, created_by, created_at"
    };
}

macro_rules! named_grants {
    ($filter:literal) => {
        concat!(
            "SELECT g.id, g.user_id, g.role_id, g.permission, g.scope_type, g.scope_id, g.owner, ",
            "g.created_by, g.created_at, COALESCE(u.display_name, r.name) AS principal_name ",
            "FROM grants g LEFT JOIN users u ON u.id = g.user_id ",
            "LEFT JOIN roles r ON r.id = g.role_id WHERE ",
            $filter,
            " ORDER BY g.id"
        )
    };
}

mod sql {
    pub const NAMED_FOR_USER: &str = named_grants!("g.user_id = $1");
    pub const NAMED_FOR_ROLE: &str = named_grants!("g.role_id = $1");
    pub const NAMED_FOR_SCOPE: &str = named_grants!("g.scope_type = $1 AND g.scope_id = $2");
    pub const GET: &str = concat!("SELECT ", grant_columns!(), " FROM grants WHERE id = $1");
    pub const FOR_USER: &str = concat!(
        "SELECT ",
        grant_columns!(),
        " FROM grants WHERE user_id = $1 OR role_id IN (SELECT role_id FROM user_roles WHERE user_id = $1) ORDER BY id"
    );
    pub const FOR_USER_DIRECT: &str = concat!(
        "SELECT ",
        grant_columns!(),
        " FROM grants WHERE user_id = $1 ORDER BY id"
    );
    pub const FOR_ROLE: &str = concat!(
        "SELECT ",
        grant_columns!(),
        " FROM grants WHERE role_id = $1 ORDER BY id"
    );
    pub const FOR_SCOPE: &str = concat!(
        "SELECT ",
        grant_columns!(),
        " FROM grants WHERE scope_type = $1 AND scope_id = $2 ORDER BY id"
    );
    pub const INSERT: &str = concat!(
        "INSERT INTO grants (",
        grant_columns!(),
        ") VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)"
    );
    pub const DELETE: &str = "DELETE FROM grants WHERE id = $1";
    pub const OWNER: &str =
        "SELECT user_id FROM grants WHERE scope_type = $1 AND scope_id = $2 AND owner = $3";
    pub const DELETE_OWNER: &str =
        "DELETE FROM grants WHERE scope_type = $1 AND scope_id = $2 AND owner = $3";
    pub const DELETE_SAME: &str = "DELETE FROM grants WHERE user_id = $1 AND permission = $2 AND scope_type = $3 AND scope_id = $4";
    pub const DELETE_SCOPE: &str = "DELETE FROM grants WHERE scope_type = $1 AND scope_id = $2";
}

macro_rules! bind_grant {
    ($query:expr, $g:expr) => {{
        let (user_id, role_id) = $g.principal.columns();
        $query
            .bind(&$g.id)
            .bind(user_id)
            .bind(role_id)
            .bind(&$g.permission)
            .bind(&$g.scope_type)
            .bind(&$g.scope_id)
            .bind($g.owner)
            .bind(&$g.created_by)
            .bind(&$g.created_at)
    }};
}

impl GrantRepo for SqlGrantRepo {
    async fn get(&self, id: &str) -> Result<GrantRow, DbError> {
        let raw: RawGrant = on_reader!(&self.db, |e| sqlx::query_as(sql::GET)
            .bind(id)
            .fetch_one(e)
            .await?);
        raw.try_into()
    }

    async fn for_user(&self, user_id: &str) -> Result<Vec<GrantRow>, DbError> {
        convert(on_reader!(&self.db, |e| sqlx::query_as(sql::FOR_USER)
            .bind(user_id)
            .fetch_all(e)
            .await?))
    }

    async fn for_user_in(&self, tx: &mut Tx, user_id: &str) -> Result<Vec<GrantRow>, DbError> {
        convert(on_tx!(tx, |c| sqlx::query_as(sql::FOR_USER)
            .bind(user_id)
            .fetch_all(c)
            .await?))
    }

    async fn for_principal(&self, principal: &GrantPrincipal) -> Result<Vec<GrantRow>, DbError> {
        let query = match principal {
            GrantPrincipal::User(_) => sql::FOR_USER_DIRECT,
            GrantPrincipal::Role(_) => sql::FOR_ROLE,
        };
        convert(on_reader!(&self.db, |e| sqlx::query_as(query)
            .bind(principal.id())
            .fetch_all(e)
            .await?))
    }

    async fn for_scope(&self, scope_type: &str, scope_id: &str) -> Result<Vec<GrantRow>, DbError> {
        convert(on_reader!(&self.db, |e| sqlx::query_as(sql::FOR_SCOPE)
            .bind(scope_type)
            .bind(scope_id)
            .fetch_all(e)
            .await?))
    }

    async fn named_for_principal(
        &self,
        principal: &GrantPrincipal,
    ) -> Result<Vec<NamedGrantRow>, DbError> {
        let query = match principal {
            GrantPrincipal::User(_) => sql::NAMED_FOR_USER,
            GrantPrincipal::Role(_) => sql::NAMED_FOR_ROLE,
        };
        convert_named(on_reader!(&self.db, |e| sqlx::query_as(query)
            .bind(principal.id())
            .fetch_all(e)
            .await?))
    }

    async fn named_for_scope(
        &self,
        scope_type: &str,
        scope_id: &str,
    ) -> Result<Vec<NamedGrantRow>, DbError> {
        convert_named(on_reader!(&self.db, |e| sqlx::query_as(
            sql::NAMED_FOR_SCOPE
        )
        .bind(scope_type)
        .bind(scope_id)
        .fetch_all(e)
        .await?))
    }

    async fn create_in(&self, tx: &mut Tx, grant: &GrantRow) -> Result<(), DbError> {
        on_tx!(tx, |c| {
            bind_grant!(sqlx::query(sql::INSERT), grant)
                .execute(c)
                .await?;
        });
        Ok(())
    }

    async fn delete_in(&self, tx: &mut Tx, id: &str) -> Result<(), DbError> {
        let affected = on_tx!(tx, |c| sqlx::query(sql::DELETE)
            .bind(id)
            .execute(c)
            .await?
            .rows_affected());
        if affected == 0 {
            Err(DbError::NotFound)
        } else {
            Ok(())
        }
    }

    async fn owner_of(&self, scope_type: &str, scope_id: &str) -> Result<Option<String>, DbError> {
        let owner: Option<Option<String>> =
            on_reader!(&self.db, |e| sqlx::query_scalar(sql::OWNER)
                .bind(scope_type)
                .bind(scope_id)
                .bind(true)
                .fetch_optional(e)
                .await?);
        Ok(owner.flatten())
    }

    async fn owner_of_in(
        &self,
        tx: &mut Tx,
        scope_type: &str,
        scope_id: &str,
    ) -> Result<Option<String>, DbError> {
        let owner: Option<Option<String>> = on_tx!(tx, |c| sqlx::query_scalar(sql::OWNER)
            .bind(scope_type)
            .bind(scope_id)
            .bind(true)
            .fetch_optional(c)
            .await?);
        Ok(owner.flatten())
    }

    async fn set_owner_in(&self, tx: &mut Tx, grant: &GrantRow) -> Result<(), DbError> {
        let GrantPrincipal::User(user_id) = &grant.principal else {
            return Err(DbError::Conflict);
        };
        on_tx!(tx, |c| {
            sqlx::query(sql::DELETE_OWNER)
                .bind(&grant.scope_type)
                .bind(&grant.scope_id)
                .bind(true)
                .execute(&mut *c)
                .await?;
            sqlx::query(sql::DELETE_SAME)
                .bind(user_id)
                .bind(&grant.permission)
                .bind(&grant.scope_type)
                .bind(&grant.scope_id)
                .execute(&mut *c)
                .await?;
            bind_grant!(sqlx::query(sql::INSERT), grant)
                .execute(&mut *c)
                .await?;
        });
        Ok(())
    }

    async fn delete_scope_in(
        &self,
        tx: &mut Tx,
        scope_type: &str,
        scope_id: &str,
    ) -> Result<u64, DbError> {
        Ok(on_tx!(tx, |c| sqlx::query(sql::DELETE_SCOPE)
            .bind(scope_type)
            .bind(scope_id)
            .execute(c)
            .await?
            .rows_affected()))
    }
}
