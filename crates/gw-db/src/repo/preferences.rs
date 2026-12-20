//! Interface preferences and the avatar of an account. Rows go with the account.
//!
//! Preferences are one validated JSON document per account; the server owns its shape.
//! Timestamps are fixed-width RFC 3339 UTC text supplied by the caller.

use std::future::Future;

use crate::{Db, DbError};

/// The stored avatar of an account.
#[derive(Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct AvatarRow {
    /// MIME type of `bytes`.
    pub content_type: String,
    /// The re-encoded image.
    pub bytes: Vec<u8>,
    /// Strong validator of `bytes`.
    pub etag: String,
    /// Last upload time.
    pub updated_at: String,
}

impl std::fmt::Debug for AvatarRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AvatarRow")
            .field("content_type", &self.content_type)
            .field("len", &self.bytes.len())
            .field("etag", &self.etag)
            .finish_non_exhaustive()
    }
}

/// Storage for preferences and avatars.
pub trait PreferenceRepo: Send + Sync {
    /// The preference document of `user_id`, if one was ever saved.
    fn get(&self, user_id: &str) -> impl Future<Output = Result<Option<String>, DbError>> + Send;
    /// Replace the document; [`DbError::Conflict`] when the account does not exist.
    fn put(
        &self,
        user_id: &str,
        data: &str,
        at: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// The avatar of `user_id`, if any.
    fn avatar(
        &self,
        user_id: &str,
    ) -> impl Future<Output = Result<Option<AvatarRow>, DbError>> + Send;
    /// The validator of the avatar without its bytes.
    fn avatar_etag(
        &self,
        user_id: &str,
    ) -> impl Future<Output = Result<Option<String>, DbError>> + Send;
    /// Store or replace the avatar; [`DbError::Conflict`] when the account does not exist.
    fn put_avatar(
        &self,
        user_id: &str,
        avatar: &AvatarRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Remove the avatar; returns whether there was one.
    fn delete_avatar(&self, user_id: &str) -> impl Future<Output = Result<bool, DbError>> + Send;
}

/// [`PreferenceRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlPreferenceRepo {
    db: Db,
}

impl SqlPreferenceRepo {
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

mod sql {
    pub const GET: &str = "SELECT data FROM user_preferences WHERE user_id = $1";
    pub const PUT: &str = "INSERT INTO user_preferences (user_id, data, updated_at) VALUES ($1, $2, $3) \
        ON CONFLICT (user_id) DO UPDATE SET data = excluded.data, updated_at = excluded.updated_at";
    pub const AVATAR: &str =
        "SELECT content_type, bytes, etag, updated_at FROM user_avatars WHERE user_id = $1";
    pub const ETAG: &str = "SELECT etag FROM user_avatars WHERE user_id = $1";
    pub const PUT_AVATAR: &str = "INSERT INTO user_avatars (user_id, content_type, bytes, etag, updated_at) \
        VALUES ($1, $2, $3, $4, $5) ON CONFLICT (user_id) DO UPDATE SET content_type = excluded.content_type, \
        bytes = excluded.bytes, etag = excluded.etag, updated_at = excluded.updated_at";
    pub const DELETE_AVATAR: &str = "DELETE FROM user_avatars WHERE user_id = $1";
}

impl PreferenceRepo for SqlPreferenceRepo {
    async fn get(&self, user_id: &str) -> Result<Option<String>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_scalar(sql::GET)
            .bind(user_id)
            .fetch_optional(e)
            .await?))
    }

    async fn put(&self, user_id: &str, data: &str, at: &str) -> Result<(), DbError> {
        on_writer!(&self.db, |e| {
            sqlx::query(sql::PUT)
                .bind(user_id)
                .bind(data)
                .bind(at)
                .execute(e)
                .await?;
        });
        Ok(())
    }

    async fn avatar(&self, user_id: &str) -> Result<Option<AvatarRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::AVATAR)
            .bind(user_id)
            .fetch_optional(e)
            .await?))
    }

    async fn avatar_etag(&self, user_id: &str) -> Result<Option<String>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_scalar(sql::ETAG)
            .bind(user_id)
            .fetch_optional(e)
            .await?))
    }

    async fn put_avatar(&self, user_id: &str, avatar: &AvatarRow) -> Result<(), DbError> {
        on_writer!(&self.db, |e| {
            sqlx::query(sql::PUT_AVATAR)
                .bind(user_id)
                .bind(&avatar.content_type)
                .bind(&avatar.bytes)
                .bind(&avatar.etag)
                .bind(&avatar.updated_at)
                .execute(e)
                .await?;
        });
        Ok(())
    }

    async fn delete_avatar(&self, user_id: &str) -> Result<bool, DbError> {
        let affected = on_writer!(&self.db, |e| sqlx::query(sql::DELETE_AVATAR)
            .bind(user_id)
            .execute(e)
            .await?
            .rows_affected());
        Ok(affected > 0)
    }
}
