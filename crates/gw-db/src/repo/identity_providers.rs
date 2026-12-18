//! External sign-in providers and their group-to-role mappings.
//!
//! The client secret lives sealed in `secrets`; a provider row holds its id only, and a
//! trigger deletes it with the provider.

use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

/// One row of `identity_providers`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ProviderRow {
    /// Row id.
    pub id: String,
    /// URL name, unique, such as `google` or `authentik`.
    pub slug: String,
    /// `oidc`, `google`, `discord` or `spotify`.
    pub kind: String,
    /// Name on the sign-in page.
    pub display_name: String,
    /// Sign-ins are accepted.
    pub enabled: bool,
    /// OIDC issuer URL; `None` for OAuth2-only kinds.
    pub issuer: Option<String>,
    /// Override of the authorization endpoint (OAuth2-only kinds).
    pub authorization_url: Option<String>,
    /// Override of the token endpoint (OAuth2-only kinds).
    pub token_url: Option<String>,
    /// Override of the profile endpoint (OAuth2-only kinds).
    pub userinfo_url: Option<String>,
    /// OAuth client id.
    pub client_id: String,
    /// Sealed client secret, when the provider uses one.
    pub client_secret_id: Option<String>,
    /// Space-separated scopes requested.
    pub scopes: String,
    /// Claim used as the username of provisioned accounts.
    pub username_claim: String,
    /// Claim listing the user's groups, for the role mapping.
    pub groups_claim: Option<String>,
    /// Unlinked identities with a verified, unused email address get a new account.
    pub allow_auto_provision: bool,
    /// The provider is trusted to vouch for a second factor.
    pub satisfies_mfa: bool,
    /// Space-separated `amr` values, any of which must be present.
    pub required_amr: String,
    /// Required `acr` value.
    pub required_acr: Option<String>,
    /// First successful sign-in or link by an Admin.
    pub admin_verified_at: Option<String>,
    /// Optimistic concurrency version.
    pub version: i64,
    /// Creation time.
    pub created_at: String,
    /// Last change.
    pub updated_at: String,
}

/// One group-to-role mapping.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, sqlx::FromRow)]
pub struct ProviderRoleRow {
    /// Group name as the provider sends it.
    pub group_name: String,
    /// Role given to members of the group.
    pub role_id: String,
}

/// Storage for identity providers.
pub trait ProviderRepo: Send + Sync {
    /// Every provider, by display name.
    fn list(&self) -> impl Future<Output = Result<Vec<ProviderRow>, DbError>> + Send;
    /// The provider with `id`.
    fn get(&self, id: &str) -> impl Future<Output = Result<ProviderRow, DbError>> + Send;
    /// The provider with `slug`, if any.
    fn find_by_slug(
        &self,
        slug: &str,
    ) -> impl Future<Output = Result<Option<ProviderRow>, DbError>> + Send;
    /// Insert a provider inside `tx`.
    fn create_in(
        &self,
        tx: &mut Tx,
        row: &ProviderRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Replace every editable column of `row` when its stored version is `row.version`;
    /// [`DbError::VersionConflict`] otherwise. The version is incremented.
    fn update_in(
        &self,
        tx: &mut Tx,
        row: &ProviderRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Delete a provider; its links, mappings and secret go with it.
    fn delete_in(&self, tx: &mut Tx, id: &str) -> impl Future<Output = Result<(), DbError>> + Send;
    /// The group-to-role mapping of a provider.
    fn roles(
        &self,
        provider_id: &str,
    ) -> impl Future<Output = Result<Vec<ProviderRoleRow>, DbError>> + Send;
    /// Replace the group-to-role mapping of a provider.
    fn set_roles_in(
        &self,
        tx: &mut Tx,
        provider_id: &str,
        roles: &[ProviderRoleRow],
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Record the first sign-in by an Admin; later calls keep the first time.
    fn mark_admin_verified(
        &self,
        id: &str,
        at: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Whether any enabled provider has been used by an Admin.
    fn any_admin_verified(&self) -> impl Future<Output = Result<bool, DbError>> + Send;
}

/// [`ProviderRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlProviderRepo {
    db: Db,
}

impl SqlProviderRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

macro_rules! provider_columns {
    () => {
        "id, slug, kind, display_name, enabled, issuer, authorization_url, token_url, userinfo_url, client_id, client_secret_id, scopes, username_claim, groups_claim, allow_auto_provision, satisfies_mfa, required_amr, required_acr, admin_verified_at, version, created_at, updated_at"
    };
}

mod sql {
    pub const LIST: &str = concat!(
        "SELECT ",
        provider_columns!(),
        " FROM identity_providers ORDER BY display_name, slug"
    );
    pub const GET: &str = concat!(
        "SELECT ",
        provider_columns!(),
        " FROM identity_providers WHERE id = $1"
    );
    pub const BY_SLUG: &str = concat!(
        "SELECT ",
        provider_columns!(),
        " FROM identity_providers WHERE slug = $1"
    );
    pub const INSERT: &str = concat!(
        "INSERT INTO identity_providers (",
        provider_columns!(),
        ") VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21, $22)"
    );
    pub const UPDATE: &str = "UPDATE identity_providers SET slug = $1, display_name = $2, enabled = $3, issuer = $4, authorization_url = $5, token_url = $6, userinfo_url = $7, client_id = $8, client_secret_id = $9, scopes = $10, username_claim = $11, groups_claim = $12, allow_auto_provision = $13, satisfies_mfa = $14, required_amr = $15, required_acr = $16, updated_at = $17, version = version + 1 WHERE id = $18 AND version = $19";
    pub const DELETE: &str = "DELETE FROM identity_providers WHERE id = $1";
    pub const ROLES: &str = "SELECT group_name, role_id FROM identity_provider_roles WHERE provider_id = $1 ORDER BY group_name, role_id";
    pub const DELETE_ROLES: &str = "DELETE FROM identity_provider_roles WHERE provider_id = $1";
    pub const INSERT_ROLE: &str = "INSERT INTO identity_provider_roles (provider_id, group_name, role_id) VALUES ($1, $2, $3)";
    pub const MARK_VERIFIED: &str = "UPDATE identity_providers SET admin_verified_at = $1 WHERE id = $2 AND admin_verified_at IS NULL";
    pub const ANY_VERIFIED: &str = "SELECT COUNT(*) FROM identity_providers WHERE enabled = $1 AND admin_verified_at IS NOT NULL";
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

impl ProviderRepo for SqlProviderRepo {
    async fn list(&self) -> Result<Vec<ProviderRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::LIST)
            .fetch_all(e)
            .await?))
    }

    async fn get(&self, id: &str) -> Result<ProviderRow, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::GET)
            .bind(id)
            .fetch_one(e)
            .await?))
    }

    async fn find_by_slug(&self, slug: &str) -> Result<Option<ProviderRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::BY_SLUG)
            .bind(slug)
            .fetch_optional(e)
            .await?))
    }

    async fn create_in(&self, tx: &mut Tx, r: &ProviderRow) -> Result<(), DbError> {
        on_tx!(tx, |c| sqlx::query(sql::INSERT)
            .bind(&r.id)
            .bind(&r.slug)
            .bind(&r.kind)
            .bind(&r.display_name)
            .bind(r.enabled)
            .bind(&r.issuer)
            .bind(&r.authorization_url)
            .bind(&r.token_url)
            .bind(&r.userinfo_url)
            .bind(&r.client_id)
            .bind(&r.client_secret_id)
            .bind(&r.scopes)
            .bind(&r.username_claim)
            .bind(&r.groups_claim)
            .bind(r.allow_auto_provision)
            .bind(r.satisfies_mfa)
            .bind(&r.required_amr)
            .bind(&r.required_acr)
            .bind(&r.admin_verified_at)
            .bind(r.version)
            .bind(&r.created_at)
            .bind(&r.updated_at)
            .execute(c)
            .await?
            .rows_affected());
        Ok(())
    }

    async fn update_in(&self, tx: &mut Tx, r: &ProviderRow) -> Result<(), DbError> {
        let affected = on_tx!(tx, |c| sqlx::query(sql::UPDATE)
            .bind(&r.slug)
            .bind(&r.display_name)
            .bind(r.enabled)
            .bind(&r.issuer)
            .bind(&r.authorization_url)
            .bind(&r.token_url)
            .bind(&r.userinfo_url)
            .bind(&r.client_id)
            .bind(&r.client_secret_id)
            .bind(&r.scopes)
            .bind(&r.username_claim)
            .bind(&r.groups_claim)
            .bind(r.allow_auto_provision)
            .bind(r.satisfies_mfa)
            .bind(&r.required_amr)
            .bind(&r.required_acr)
            .bind(&r.updated_at)
            .bind(&r.id)
            .bind(r.version)
            .execute(c)
            .await?
            .rows_affected());
        DbError::expect_version_match(affected)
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

    async fn roles(&self, provider_id: &str) -> Result<Vec<ProviderRoleRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::ROLES)
            .bind(provider_id)
            .fetch_all(e)
            .await?))
    }

    async fn set_roles_in(
        &self,
        tx: &mut Tx,
        provider_id: &str,
        roles: &[ProviderRoleRow],
    ) -> Result<(), DbError> {
        on_tx!(tx, |c| sqlx::query(sql::DELETE_ROLES)
            .bind(provider_id)
            .execute(&mut *c)
            .await?
            .rows_affected());
        for role in roles {
            on_tx!(tx, |c| sqlx::query(sql::INSERT_ROLE)
                .bind(provider_id)
                .bind(&role.group_name)
                .bind(&role.role_id)
                .execute(c)
                .await?
                .rows_affected());
        }
        Ok(())
    }

    async fn mark_admin_verified(&self, id: &str, at: &str) -> Result<(), DbError> {
        on_writer!(&self.db, |e| sqlx::query(sql::MARK_VERIFIED)
            .bind(at)
            .bind(id)
            .execute(e)
            .await?
            .rows_affected());
        Ok(())
    }

    async fn any_admin_verified(&self) -> Result<bool, DbError> {
        let (count,): (i64,) = on_reader!(&self.db, |e| sqlx::query_as(sql::ANY_VERIFIED)
            .bind(true)
            .fetch_one(e)
            .await?);
        Ok(count > 0)
    }
}
