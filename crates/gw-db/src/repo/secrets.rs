//! Sealed secrets: envelope-encrypted values referenced by id from the rows that own them.
//!
//! The repository stores and returns opaque ciphertext; sealing, opening and key rotation
//! live in the server's crypto module, which holds the key-encryption key.

use std::fmt;
use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

/// One sealed secret as stored in the `secrets` table.
///
/// Every field except `id` and `key_id` is binary ciphertext or a digest; `Debug` prints
/// only the ids so the material never reaches logs.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretRow {
    /// Row id (`UUIDv7`), stored by owning rows.
    pub id: String,
    /// Id of the key-encryption key that wrapped `wrapped_dek`.
    pub key_id: String,
    /// The data key, encrypted by the key-encryption key.
    pub wrapped_dek: Vec<u8>,
    /// Nonce used to encrypt `ciphertext` with the data key.
    pub nonce: Vec<u8>,
    /// The secret value encrypted by the data key, tag appended.
    pub ciphertext: Vec<u8>,
    /// SHA-256 of the additional authenticated data that binds the secret to its owner.
    pub aad_hash: Vec<u8>,
}

impl fmt::Debug for SecretRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretRow")
            .field("id", &self.id)
            .field("key_id", &self.key_id)
            .finish_non_exhaustive()
    }
}

type RowTuple = (String, String, Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>);

impl From<RowTuple> for SecretRow {
    fn from((id, key_id, wrapped_dek, nonce, ciphertext, aad_hash): RowTuple) -> Self {
        Self {
            id,
            key_id,
            wrapped_dek,
            nonce,
            ciphertext,
            aad_hash,
        }
    }
}

/// Storage for sealed secrets and the id of the active key-encryption key.
pub trait SecretRepo: Send + Sync {
    /// Store a new sealed secret.
    fn insert(&self, row: &SecretRow) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Store a new sealed secret inside `tx`.
    fn insert_in(
        &self,
        tx: &mut Tx,
        row: &SecretRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Fetch a sealed secret; [`DbError::NotFound`] when the id is unknown.
    fn get(&self, id: &str) -> impl Future<Output = Result<SecretRow, DbError>> + Send;
    /// Delete a sealed secret; [`DbError::NotFound`] when the id is unknown.
    fn delete(&self, id: &str) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Delete a sealed secret inside `tx`; [`DbError::NotFound`] when the id is unknown.
    fn delete_in(&self, tx: &mut Tx, id: &str) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Block concurrent writers to `secrets` until `tx` ends. SQLite transactions already
    /// hold the single writer, so this only locks on PostgreSQL.
    fn lock_in(&self, tx: &mut Tx) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Every sealed secret, ordered by id.
    fn list_in(&self, tx: &mut Tx) -> impl Future<Output = Result<Vec<SecretRow>, DbError>> + Send;
    /// Replace the wrapped data key of `id`, provided it is still wrapped by `from_key_id`.
    ///
    /// Fails with [`DbError::VersionConflict`] when the row is gone or was rewrapped meanwhile.
    fn rewrap_in(
        &self,
        tx: &mut Tx,
        id: &str,
        from_key_id: &str,
        to_key_id: &str,
        wrapped_dek: &[u8],
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Number of secrets wrapped by a key other than `key_id`.
    fn count_not_wrapped_by(
        &self,
        key_id: &str,
    ) -> impl Future<Output = Result<u64, DbError>> + Send;
    /// The recorded active key id, if any.
    fn active_key_id(&self) -> impl Future<Output = Result<Option<String>, DbError>> + Send;
    /// Record `key_id` as the active key id.
    fn set_active_key_id(&self, key_id: &str) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Record `key_id` as the active key id inside `tx`.
    fn set_active_key_id_in(
        &self,
        tx: &mut Tx,
        key_id: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
}

/// [`SecretRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlSecretRepo {
    db: Db,
}

impl SqlSecretRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    /// The database this repository runs on, for transactions spanning several repositories.
    pub fn db(&self) -> &Db {
        &self.db
    }
}

mod sql {
    pub const INSERT_SQLITE: &str = "INSERT INTO secrets (id, key_id, wrapped_dek, nonce, ciphertext, aad_hash) VALUES (?, ?, ?, ?, ?, ?)";
    pub const INSERT_PG: &str = "INSERT INTO secrets (id, key_id, wrapped_dek, nonce, ciphertext, aad_hash) VALUES ($1, $2, $3, $4, $5, $6)";
    pub const GET_SQLITE: &str =
        "SELECT id, key_id, wrapped_dek, nonce, ciphertext, aad_hash FROM secrets WHERE id = ?";
    pub const GET_PG: &str =
        "SELECT id, key_id, wrapped_dek, nonce, ciphertext, aad_hash FROM secrets WHERE id = $1";
    pub const LIST: &str =
        "SELECT id, key_id, wrapped_dek, nonce, ciphertext, aad_hash FROM secrets ORDER BY id";
    pub const DELETE_SQLITE: &str = "DELETE FROM secrets WHERE id = ?";
    pub const DELETE_PG: &str = "DELETE FROM secrets WHERE id = $1";
    pub const LOCK_PG: &str = "LOCK TABLE secrets IN SHARE ROW EXCLUSIVE MODE";
    pub const REWRAP_SQLITE: &str =
        "UPDATE secrets SET key_id = ?, wrapped_dek = ? WHERE id = ? AND key_id = ?";
    pub const REWRAP_PG: &str =
        "UPDATE secrets SET key_id = $1, wrapped_dek = $2 WHERE id = $3 AND key_id = $4";
    pub const COUNT_OTHER_SQLITE: &str = "SELECT COUNT(*) FROM secrets WHERE key_id <> ?";
    pub const COUNT_OTHER_PG: &str = "SELECT COUNT(*) FROM secrets WHERE key_id <> $1";
    pub const ACTIVE: &str = "SELECT active_key_id FROM secret_kek WHERE singleton = 1";
    pub const SET_ACTIVE_SQLITE: &str = "INSERT INTO secret_kek (singleton, active_key_id) VALUES (1, ?) ON CONFLICT (singleton) DO UPDATE SET active_key_id = excluded.active_key_id";
    pub const SET_ACTIVE_PG: &str = "INSERT INTO secret_kek (singleton, active_key_id) VALUES (1, $1) ON CONFLICT (singleton) DO UPDATE SET active_key_id = EXCLUDED.active_key_id";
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

macro_rules! bind_row {
    ($query:expr, $row:expr) => {
        $query
            .bind(&$row.id)
            .bind(&$row.key_id)
            .bind(&$row.wrapped_dek)
            .bind(&$row.nonce)
            .bind(&$row.ciphertext)
            .bind(&$row.aad_hash)
    };
}

impl SecretRepo for SqlSecretRepo {
    async fn insert(&self, row: &SecretRow) -> Result<(), DbError> {
        match &self.db {
            Db::Sqlite(p) => {
                bind_row!(sqlx::query(sql::INSERT_SQLITE), row)
                    .execute(&p.writer)
                    .await?;
            }
            Db::Postgres(p) => {
                bind_row!(sqlx::query(sql::INSERT_PG), row)
                    .execute(&p.pool)
                    .await?;
            }
        }
        Ok(())
    }

    async fn insert_in(&self, tx: &mut Tx, row: &SecretRow) -> Result<(), DbError> {
        match tx.conn() {
            TxConn::Sqlite(c) => {
                bind_row!(sqlx::query(sql::INSERT_SQLITE), row)
                    .execute(c)
                    .await?;
            }
            TxConn::Postgres(c) => {
                bind_row!(sqlx::query(sql::INSERT_PG), row)
                    .execute(c)
                    .await?;
            }
        }
        Ok(())
    }

    async fn get(&self, id: &str) -> Result<SecretRow, DbError> {
        let row: RowTuple = match &self.db {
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
        Ok(row.into())
    }

    async fn delete(&self, id: &str) -> Result<(), DbError> {
        let affected = match &self.db {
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
        expect_one(affected)
    }

    async fn delete_in(&self, tx: &mut Tx, id: &str) -> Result<(), DbError> {
        let affected = match tx.conn() {
            TxConn::Sqlite(c) => sqlx::query(sql::DELETE_SQLITE)
                .bind(id)
                .execute(c)
                .await?
                .rows_affected(),
            TxConn::Postgres(c) => sqlx::query(sql::DELETE_PG)
                .bind(id)
                .execute(c)
                .await?
                .rows_affected(),
        };
        expect_one(affected)
    }

    async fn lock_in(&self, tx: &mut Tx) -> Result<(), DbError> {
        if let TxConn::Postgres(c) = tx.conn() {
            sqlx::query(sql::LOCK_PG).execute(c).await?;
        }
        Ok(())
    }

    async fn list_in(&self, tx: &mut Tx) -> Result<Vec<SecretRow>, DbError> {
        let rows: Vec<RowTuple> = match tx.conn() {
            TxConn::Sqlite(c) => sqlx::query_as(sql::LIST).fetch_all(c).await?,
            TxConn::Postgres(c) => sqlx::query_as(sql::LIST).fetch_all(c).await?,
        };
        Ok(rows.into_iter().map(SecretRow::from).collect())
    }

    async fn rewrap_in(
        &self,
        tx: &mut Tx,
        id: &str,
        from_key_id: &str,
        to_key_id: &str,
        wrapped_dek: &[u8],
    ) -> Result<(), DbError> {
        let affected = match tx.conn() {
            TxConn::Sqlite(c) => sqlx::query(sql::REWRAP_SQLITE)
                .bind(to_key_id)
                .bind(wrapped_dek)
                .bind(id)
                .bind(from_key_id)
                .execute(c)
                .await?
                .rows_affected(),
            TxConn::Postgres(c) => sqlx::query(sql::REWRAP_PG)
                .bind(to_key_id)
                .bind(wrapped_dek)
                .bind(id)
                .bind(from_key_id)
                .execute(c)
                .await?
                .rows_affected(),
        };
        DbError::expect_version_match(affected)
    }

    async fn count_not_wrapped_by(&self, key_id: &str) -> Result<u64, DbError> {
        let count: i64 = match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_scalar(sql::COUNT_OTHER_SQLITE)
                    .bind(key_id)
                    .fetch_one(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_scalar(sql::COUNT_OTHER_PG)
                    .bind(key_id)
                    .fetch_one(&p.pool)
                    .await?
            }
        };
        Ok(count_to_u64(count))
    }

    async fn active_key_id(&self) -> Result<Option<String>, DbError> {
        let id = match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_scalar(sql::ACTIVE)
                    .fetch_optional(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_scalar(sql::ACTIVE)
                    .fetch_optional(&p.pool)
                    .await?
            }
        };
        Ok(id)
    }

    async fn set_active_key_id(&self, key_id: &str) -> Result<(), DbError> {
        match &self.db {
            Db::Sqlite(p) => {
                sqlx::query(sql::SET_ACTIVE_SQLITE)
                    .bind(key_id)
                    .execute(&p.writer)
                    .await?;
            }
            Db::Postgres(p) => {
                sqlx::query(sql::SET_ACTIVE_PG)
                    .bind(key_id)
                    .execute(&p.pool)
                    .await?;
            }
        }
        Ok(())
    }

    async fn set_active_key_id_in(&self, tx: &mut Tx, key_id: &str) -> Result<(), DbError> {
        match tx.conn() {
            TxConn::Sqlite(c) => {
                sqlx::query(sql::SET_ACTIVE_SQLITE)
                    .bind(key_id)
                    .execute(c)
                    .await?;
            }
            TxConn::Postgres(c) => {
                sqlx::query(sql::SET_ACTIVE_PG)
                    .bind(key_id)
                    .execute(c)
                    .await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SELECT_COLUMNS: &str = "id, key_id, wrapped_dek, nonce, ciphertext, aad_hash";

    #[test]
    fn select_columns_match_the_row_tuple_order() {
        for query in [sql::GET_SQLITE, sql::GET_PG, sql::LIST] {
            assert!(query.contains(SELECT_COLUMNS), "{query}");
        }
    }

    #[test]
    fn debug_hides_material() {
        let row = SecretRow {
            id: "id".into(),
            key_id: "k".into(),
            wrapped_dek: vec![0xAB; 4],
            nonce: vec![0xCD; 4],
            ciphertext: vec![0xEF; 4],
            aad_hash: vec![0x12; 4],
        };
        let text = format!("{row:?}");
        assert!(!text.contains("171") && !text.contains("239"), "{text}");
    }
}
