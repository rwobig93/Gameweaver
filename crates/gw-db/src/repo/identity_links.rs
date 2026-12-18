//! Accounts linked to identity-provider identities, and sign-ins in progress.
//!
//! A link is keyed by provider, issuer and subject; email addresses are recorded for
//! display only and never used to find a link. A sign-in in progress is stored under the
//! SHA-256 of its `state`, bound to the SHA-256 of a browser cookie, and taken exactly once.

use std::fmt;
use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

/// One row of `identity_links`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct IdentityLinkRow {
    /// Row id.
    pub id: String,
    /// The linked account.
    pub user_id: String,
    /// The provider.
    pub provider_id: String,
    /// Issuer the subject belongs to.
    pub issuer: String,
    /// The provider's stable user id.
    pub subject: String,
    /// Email address the provider reported when the link was made.
    pub email_at_link: Option<String>,
    /// When the link was made.
    pub created_at: String,
    /// Last sign-in through the link.
    pub last_used_at: Option<String>,
}

/// What a sign-in in progress is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreauthPurpose {
    /// Sign in.
    Login,
    /// Link an identity to the signed-in account.
    Link,
    /// Confirm the signed-in account again for step-up.
    Reauth,
}

impl PreauthPurpose {
    /// Stored form.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Login => "login",
            Self::Link => "link",
            Self::Reauth => "reauth",
        }
    }

    /// Parse the stored form.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "login" => Some(Self::Login),
            "link" => Some(Self::Link),
            "reauth" => Some(Self::Reauth),
            _ => None,
        }
    }
}

/// One row of `oidc_preauth`. `Debug` omits the hashes.
#[derive(Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct PreauthRow {
    /// SHA-256 of the `state` parameter.
    pub state_hash: Vec<u8>,
    /// SHA-256 of the browser binding cookie.
    pub binding_hash: Vec<u8>,
    /// The provider.
    pub provider_id: String,
    /// `login`, `link` or `reauth`.
    pub purpose: String,
    /// The signed-in account, for `link` and `reauth`.
    pub user_id: Option<String>,
    /// SHA-256 of the session id, for `link` and `reauth`.
    pub session_hash: Option<Vec<u8>>,
    /// Same-origin path to return to.
    pub return_to: String,
    /// Start time.
    pub created_at: String,
    /// Refused from this time.
    pub expires_at: String,
}

impl fmt::Debug for PreauthRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreauthRow")
            .field("provider_id", &self.provider_id)
            .field("purpose", &self.purpose)
            .field("user_id", &self.user_id)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// Outcome of [`IdentityLinkRepo::unlink_keeping_sign_in`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unlink {
    /// The link was deleted.
    Removed,
    /// The account has no such link.
    NotFound,
    /// Kept: the link is the account's only way to sign in.
    LastSignIn,
}

/// Storage for identity links and sign-ins in progress.
pub trait IdentityLinkRepo: Send + Sync {
    /// The link of `subject` at `issuer` through `provider_id`, if any.
    fn find(
        &self,
        provider_id: &str,
        issuer: &str,
        subject: &str,
    ) -> impl Future<Output = Result<Option<IdentityLinkRow>, DbError>> + Send;
    /// The link with `id`.
    fn get(&self, id: &str) -> impl Future<Output = Result<IdentityLinkRow, DbError>> + Send;
    /// Every link of an account, oldest first.
    fn list_for_user(
        &self,
        user_id: &str,
    ) -> impl Future<Output = Result<Vec<IdentityLinkRow>, DbError>> + Send;
    /// Store a link inside `tx`; [`DbError::Conflict`] when the identity or the account's
    /// link to that provider exists.
    fn create_in(
        &self,
        tx: &mut Tx,
        row: &IdentityLinkRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Delete a link of `user_id`; returns whether it existed.
    fn delete_for_user(
        &self,
        id: &str,
        user_id: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Delete a link of `user_id` unless it is the account's last way to sign in (no
    /// password and no other link). The check and the delete are one transaction that holds
    /// the account row, so concurrent unlinks cannot remove every method.
    fn unlink_keeping_sign_in(
        &self,
        id: &str,
        user_id: &str,
    ) -> impl Future<Output = Result<Unlink, DbError>> + Send;
    /// Record a sign-in through a link.
    fn touch(&self, id: &str, at: &str) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Store a sign-in in progress.
    fn insert_preauth(&self, row: &PreauthRow) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Remove and return the sign-in in progress with `state_hash`. Of concurrent callers
    /// at most one gets the row; expiry is the caller's decision.
    fn take_preauth(
        &self,
        state_hash: &[u8],
    ) -> impl Future<Output = Result<Option<PreauthRow>, DbError>> + Send;
    /// Delete sign-ins in progress that expired before `now`; returns how many.
    fn delete_expired_preauth(
        &self,
        now: &str,
    ) -> impl Future<Output = Result<u64, DbError>> + Send;
}

/// [`IdentityLinkRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlIdentityLinkRepo {
    db: Db,
}

impl SqlIdentityLinkRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

macro_rules! link_columns {
    () => {
        "id, user_id, provider_id, issuer, subject, email_at_link, created_at, last_used_at"
    };
}

macro_rules! preauth_columns {
    () => {
        "state_hash, binding_hash, provider_id, purpose, user_id, session_hash, return_to, created_at, expires_at"
    };
}

mod sql {
    pub const FIND: &str = concat!(
        "SELECT ",
        link_columns!(),
        " FROM identity_links WHERE provider_id = $1 AND issuer = $2 AND subject = $3"
    );
    pub const GET: &str = concat!(
        "SELECT ",
        link_columns!(),
        " FROM identity_links WHERE id = $1"
    );
    pub const LIST_USER: &str = concat!(
        "SELECT ",
        link_columns!(),
        " FROM identity_links WHERE user_id = $1 ORDER BY created_at, id"
    );
    pub const INSERT: &str = concat!(
        "INSERT INTO identity_links (",
        link_columns!(),
        ") VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"
    );
    pub const DELETE_USER: &str = "DELETE FROM identity_links WHERE id = $1 AND user_id = $2";
    pub const LOCK_USER_PG: &str = "SELECT id FROM users WHERE id = $1 FOR UPDATE";
    pub const HAS_PASSWORD: &str =
        "SELECT COUNT(*) FROM users WHERE id = $1 AND password_hash IS NOT NULL";
    pub const COUNT_LINK: &str =
        "SELECT COUNT(*) FROM identity_links WHERE id = $1 AND user_id = $2";
    pub const COUNT_OTHER_LINKS: &str =
        "SELECT COUNT(*) FROM identity_links WHERE user_id = $1 AND id <> $2";
    pub const TOUCH: &str = "UPDATE identity_links SET last_used_at = $1 WHERE id = $2";
    pub const INSERT_PREAUTH: &str = concat!(
        "INSERT INTO oidc_preauth (",
        preauth_columns!(),
        ") VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)"
    );
    pub const GET_PREAUTH: &str = concat!(
        "SELECT ",
        preauth_columns!(),
        " FROM oidc_preauth WHERE state_hash = $1"
    );
    pub const DELETE_PREAUTH: &str = "DELETE FROM oidc_preauth WHERE state_hash = $1";
    pub const DELETE_EXPIRED: &str = "DELETE FROM oidc_preauth WHERE expires_at <= $1";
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

impl IdentityLinkRepo for SqlIdentityLinkRepo {
    async fn find(
        &self,
        provider_id: &str,
        issuer: &str,
        subject: &str,
    ) -> Result<Option<IdentityLinkRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::FIND)
            .bind(provider_id)
            .bind(issuer)
            .bind(subject)
            .fetch_optional(e)
            .await?))
    }

    async fn get(&self, id: &str) -> Result<IdentityLinkRow, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::GET)
            .bind(id)
            .fetch_one(e)
            .await?))
    }

    async fn list_for_user(&self, user_id: &str) -> Result<Vec<IdentityLinkRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::LIST_USER)
            .bind(user_id)
            .fetch_all(e)
            .await?))
    }

    async fn create_in(&self, tx: &mut Tx, r: &IdentityLinkRow) -> Result<(), DbError> {
        on_tx!(tx, |c| sqlx::query(sql::INSERT)
            .bind(&r.id)
            .bind(&r.user_id)
            .bind(&r.provider_id)
            .bind(&r.issuer)
            .bind(&r.subject)
            .bind(&r.email_at_link)
            .bind(&r.created_at)
            .bind(&r.last_used_at)
            .execute(c)
            .await?
            .rows_affected());
        Ok(())
    }

    async fn delete_for_user(&self, id: &str, user_id: &str) -> Result<bool, DbError> {
        let affected = on_writer!(&self.db, |e| sqlx::query(sql::DELETE_USER)
            .bind(id)
            .bind(user_id)
            .execute(e)
            .await?
            .rows_affected());
        Ok(affected > 0)
    }

    async fn unlink_keeping_sign_in(&self, id: &str, user_id: &str) -> Result<Unlink, DbError> {
        let (id, user_id) = (id.to_owned(), user_id.to_owned());
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    // PostgreSQL serialises unlinks of one account on its row; SQLite
                    // transactions already hold the single writer.
                    if let TxConn::Postgres(c) = tx.conn() {
                        sqlx::query(sql::LOCK_USER_PG)
                            .bind(&user_id)
                            .fetch_optional(c)
                            .await?;
                    }
                    let exists: i64 = on_tx!(tx, |c| sqlx::query_scalar(sql::COUNT_LINK)
                        .bind(&id)
                        .bind(&user_id)
                        .fetch_one(c)
                        .await?);
                    if exists == 0 {
                        return Ok(Unlink::NotFound);
                    }
                    let password: i64 = on_tx!(tx, |c| sqlx::query_scalar(sql::HAS_PASSWORD)
                        .bind(&user_id)
                        .fetch_one(c)
                        .await?);
                    let others: i64 = on_tx!(tx, |c| sqlx::query_scalar(sql::COUNT_OTHER_LINKS)
                        .bind(&user_id)
                        .bind(&id)
                        .fetch_one(c)
                        .await?);
                    if password == 0 && others == 0 {
                        return Ok(Unlink::LastSignIn);
                    }
                    let deleted = on_tx!(tx, |c| sqlx::query(sql::DELETE_USER)
                        .bind(&id)
                        .bind(&user_id)
                        .execute(c)
                        .await?
                        .rows_affected());
                    Ok(if deleted > 0 {
                        Unlink::Removed
                    } else {
                        Unlink::NotFound
                    })
                })
            })
            .await
    }

    async fn touch(&self, id: &str, at: &str) -> Result<(), DbError> {
        on_writer!(&self.db, |e| sqlx::query(sql::TOUCH)
            .bind(at)
            .bind(id)
            .execute(e)
            .await?
            .rows_affected());
        Ok(())
    }

    async fn insert_preauth(&self, r: &PreauthRow) -> Result<(), DbError> {
        on_writer!(&self.db, |e| sqlx::query(sql::INSERT_PREAUTH)
            .bind(&r.state_hash)
            .bind(&r.binding_hash)
            .bind(&r.provider_id)
            .bind(&r.purpose)
            .bind(&r.user_id)
            .bind(&r.session_hash)
            .bind(&r.return_to)
            .bind(&r.created_at)
            .bind(&r.expires_at)
            .execute(e)
            .await?
            .rows_affected());
        Ok(())
    }

    async fn take_preauth(&self, state_hash: &[u8]) -> Result<Option<PreauthRow>, DbError> {
        let hash = state_hash.to_vec();
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    let row: Option<PreauthRow> = on_tx!(tx, |c| sqlx::query_as(sql::GET_PREAUTH)
                        .bind(&hash)
                        .fetch_optional(c)
                        .await?);
                    if row.is_none() {
                        return Ok(None);
                    }
                    // Only the caller whose delete removed the row may use it.
                    let deleted = on_tx!(tx, |c| sqlx::query(sql::DELETE_PREAUTH)
                        .bind(&hash)
                        .execute(c)
                        .await?
                        .rows_affected());
                    Ok(row.filter(|_| deleted == 1))
                })
            })
            .await
    }

    async fn delete_expired_preauth(&self, now: &str) -> Result<u64, DbError> {
        Ok(on_writer!(&self.db, |e| sqlx::query(sql::DELETE_EXPIRED)
            .bind(now)
            .execute(e)
            .await?
            .rows_affected()))
    }
}
