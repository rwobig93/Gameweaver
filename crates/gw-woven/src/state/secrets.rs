//! Secrets sealed with AES-256-GCM under the local key.
//!
//! Keys and nonces come from the operating system generator through `getrandom`; aws-lc-rs
//! only runs the cipher (its own generator aborts the process on Windows when a thread draws
//! from it during exit). Each row is bound to its table scope and name through the
//! associated data, so a row cannot be swapped for another one.

use std::sync::Arc;

use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use sqlx::{Row, SqliteConnection, SqlitePool};
use zeroize::Zeroizing;

use super::StateError;
use crate::keystore::{IdentityFile, Keystore};

const KEY_LEN: usize = 32;

/// Which table a secret lives in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SecretScope {
    /// `local_secrets` in `woven.db`.
    Local,
    /// `runtime_secrets` in `runtime.db`.
    Runtime,
}

impl SecretScope {
    fn label(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Runtime => "runtime",
        }
    }

    fn put_sql(self) -> &'static str {
        match self {
            Self::Local => {
                "INSERT INTO local_secrets (name, ciphertext, nonce) VALUES (?1, ?2, ?3) \
                 ON CONFLICT(name) DO UPDATE SET ciphertext = excluded.ciphertext, nonce = excluded.nonce"
            }
            Self::Runtime => {
                "INSERT INTO runtime_secrets (name, ciphertext, nonce) VALUES (?1, ?2, ?3) \
                 ON CONFLICT(name) DO UPDATE SET ciphertext = excluded.ciphertext, nonce = excluded.nonce"
            }
        }
    }

    fn get_sql(self) -> &'static str {
        match self {
            Self::Local => "SELECT ciphertext, nonce FROM local_secrets WHERE name = ?1",
            Self::Runtime => "SELECT ciphertext, nonce FROM runtime_secrets WHERE name = ?1",
        }
    }

    fn delete_sql(self) -> &'static str {
        match self {
            Self::Local => "DELETE FROM local_secrets WHERE name = ?1",
            Self::Runtime => "DELETE FROM runtime_secrets WHERE name = ?1",
        }
    }

    fn names_sql(self) -> &'static str {
        match self {
            Self::Local => "SELECT name FROM local_secrets ORDER BY name",
            Self::Runtime => "SELECT name FROM runtime_secrets ORDER BY name",
        }
    }
}

/// A sealed value: ciphertext with the authentication tag appended, and its nonce.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sealed {
    ciphertext: Vec<u8>,
    nonce: [u8; NONCE_LEN],
}

/// The local key and the seal and open operations.
pub struct Sealer {
    key: LessSafeKey,
}

impl std::fmt::Debug for Sealer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Sealer")
    }
}

impl Sealer {
    /// Read `identity/local.key`, or create it with a fresh random key when absent.
    pub fn load_or_create(identity: &Keystore) -> Result<Self, StateError> {
        if let Some(bytes) = identity.read(IdentityFile::LocalKey)? {
            return Self::from_key(bytes.expose());
        }
        let mut key = Zeroizing::new([0_u8; KEY_LEN]);
        getrandom::fill(key.as_mut_slice()).map_err(|_| StateError::Random)?;
        identity.write(IdentityFile::LocalKey, key.as_slice())?;
        Self::from_key(key.as_slice())
    }

    /// Sealer for a 32-byte key.
    pub fn from_key(key: &[u8]) -> Result<Self, StateError> {
        if key.len() != KEY_LEN {
            return Err(StateError::KeyLength);
        }
        let key = UnboundKey::new(&AES_256_GCM, key).map_err(|_| StateError::KeyLength)?;
        Ok(Self {
            key: LessSafeKey::new(key),
        })
    }

    fn aad(scope: SecretScope, name: &str) -> Vec<u8> {
        let mut aad = Vec::with_capacity(16 + name.len());
        aad.extend_from_slice(b"gw-woven/");
        aad.extend_from_slice(scope.label().as_bytes());
        aad.push(0);
        aad.extend_from_slice(name.as_bytes());
        aad
    }

    pub(super) fn seal(
        &self,
        scope: SecretScope,
        name: &str,
        plaintext: &[u8],
    ) -> Result<Sealed, StateError> {
        let failed = || StateError::Secret {
            action: "seal",
            name: name.to_owned(),
        };
        let mut nonce = [0_u8; NONCE_LEN];
        getrandom::fill(&mut nonce).map_err(|_| failed())?;
        let mut buffer = plaintext.to_vec();
        let sealed = self.key.seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(Self::aad(scope, name)),
            &mut buffer,
        );
        if sealed.is_err() {
            zeroize::Zeroize::zeroize(&mut buffer);
            return Err(failed());
        }
        Ok(Sealed {
            ciphertext: buffer,
            nonce,
        })
    }

    pub(super) fn open(
        &self,
        scope: SecretScope,
        name: &str,
        ciphertext: &[u8],
        nonce: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, StateError> {
        let failed = || StateError::Secret {
            action: "open",
            name: name.to_owned(),
        };
        let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| failed())?;
        let mut buffer = Zeroizing::new(ciphertext.to_vec());
        let plain_len = self
            .key
            .open_in_place(nonce, Aad::from(Self::aad(scope, name)), &mut buffer)
            .map_err(|_| failed())?
            .len();
        buffer.truncate(plain_len);
        Ok(buffer)
    }
}

/// Seal `plaintext` and store it under `name` on `conn`, replacing an existing value. Runs on
/// the caller's connection so it joins the caller's transaction.
pub(super) async fn put_on(
    conn: &mut SqliteConnection,
    sealer: &Sealer,
    scope: SecretScope,
    name: &str,
    plaintext: &[u8],
) -> Result<(), StateError> {
    let value = sealer.seal(scope, name, plaintext)?;
    sqlx::query(scope.put_sql())
        .bind(name)
        .bind(value.ciphertext)
        .bind(value.nonce.to_vec())
        .execute(conn)
        .await?;
    Ok(())
}

/// Remove the secret `name` on `conn`.
pub(super) async fn delete_on(
    conn: &mut SqliteConnection,
    scope: SecretScope,
    name: &str,
) -> Result<(), StateError> {
    sqlx::query(scope.delete_sql())
        .bind(name)
        .execute(conn)
        .await?;
    Ok(())
}

/// Whether either database holds a sealed secret.
pub(super) async fn any_sealed_secrets(
    woven: &SqlitePool,
    runtime: &SqlitePool,
) -> Result<bool, StateError> {
    for (pool, sql) in [
        (woven, "SELECT EXISTS (SELECT 1 FROM local_secrets)"),
        (runtime, "SELECT EXISTS (SELECT 1 FROM runtime_secrets)"),
    ] {
        if sqlx::query_scalar::<_, bool>(sql).fetch_one(pool).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Sealed secrets in one table.
#[derive(Debug, Clone)]
pub struct SecretsRepo {
    pool: SqlitePool,
    sealer: Arc<Sealer>,
    scope: SecretScope,
}

impl SecretsRepo {
    pub(super) fn new(pool: SqlitePool, sealer: Arc<Sealer>, scope: SecretScope) -> Self {
        Self {
            pool,
            sealer,
            scope,
        }
    }

    /// Store `plaintext` under `name`, replacing an existing value.
    pub async fn put(&self, name: &str, plaintext: &[u8]) -> Result<(), StateError> {
        let mut tx = self.pool.begin().await?;
        put_on(&mut tx, &self.sealer, self.scope, name, plaintext).await?;
        tx.commit().await?;
        Ok(())
    }

    /// The value stored under `name`; the buffer is wiped when dropped.
    pub async fn get(&self, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, StateError> {
        let Some(row) = sqlx::query(self.scope.get_sql())
            .bind(name)
            .fetch_optional(&self.pool)
            .await?
        else {
            return Ok(None);
        };
        let ciphertext: Vec<u8> = row.try_get("ciphertext")?;
        let nonce: Vec<u8> = row.try_get("nonce")?;
        self.sealer
            .open(self.scope, name, &ciphertext, &nonce)
            .map(Some)
    }

    /// Remove `name`; absent names are not an error.
    pub async fn delete(&self, name: &str) -> Result<(), StateError> {
        let mut tx = self.pool.begin().await?;
        delete_on(&mut tx, self.scope, name).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Every stored name, sorted.
    pub async fn names(&self) -> Result<Vec<String>, StateError> {
        let rows = sqlx::query(self.scope.names_sql())
            .fetch_all(&self.pool)
            .await?;
        rows.iter()
            .map(|row| row.try_get("name").map_err(StateError::from))
            .collect()
    }
}
