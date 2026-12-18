//! Secrets at rest: envelope encryption under a key-encryption key (KEK) kept outside the
//! database and the data directory.
//!
//! Owning rows store the id of a row in `secrets`; [`SecretStore`] seals and opens those
//! rows, binding each to the owner's table, row id and column.

pub mod envelope;
pub mod kek;
#[cfg(windows)]
mod kek_windows;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gw_db::repo::secrets::{SecretRepo, SecretRow, SqlSecretRepo};
use gw_db::{Db, DbError, Tx};
use secrecy::SecretString;

pub use envelope::{CryptoError, SealedSecret, SecretBinding};
pub use kek::{Kek, KekError, KekLocation, KekLocator, KekOrigin, KeyMaterial};

use crate::config::ServerConfig;

/// Failure of a [`SecretStore`] operation.
#[derive(Debug, thiserror::Error)]
pub enum SecretStoreError {
    /// Sealing or opening failed.
    #[error(transparent)]
    Crypto(#[from] CryptoError),
    /// The database failed.
    #[error(transparent)]
    Db(#[from] DbError),
}

/// Seals and opens secrets stored in the `secrets` table. Cheap to clone, so a clone can be
/// moved into a [`Db::tx`] closure.
#[derive(Clone)]
pub struct SecretStore<R: SecretRepo = SqlSecretRepo> {
    repo: R,
    kek: Arc<Kek>,
}

impl<R: SecretRepo> std::fmt::Debug for SecretStore<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretStore")
            .field("key_id", &self.kek.id())
            .finish_non_exhaustive()
    }
}

impl<R: SecretRepo> SecretStore<R> {
    /// Store over `repo` using `kek`.
    pub fn new(repo: R, kek: Arc<Kek>) -> Self {
        Self { repo, kek }
    }

    /// Id of the KEK in use.
    pub fn key_id(&self) -> &str {
        self.kek.id()
    }

    /// Seal `plaintext` for `binding` and store it; returns the new secret id for the owning row.
    pub async fn seal(
        &self,
        binding: &SecretBinding<'_>,
        plaintext: &str,
    ) -> Result<String, SecretStoreError> {
        let row = self.sealed_row(binding, plaintext)?;
        self.repo.insert(&row).await?;
        Ok(row.id)
    }

    /// Seal `plaintext` without storing it. Store the row with [`SecretStore::insert_in`]
    /// inside the owner's transaction and put `row.id` in the owning row, so both commit
    /// together:
    ///
    /// ```ignore
    /// let secret = store.seal_row(&binding, password)?;
    /// let store = store.clone();
    /// db.tx(move |tx| Box::pin(async move {
    ///     store.insert_in(tx, &secret).await?;
    ///     servers.create_in(tx, &server.with_password_secret(&secret.id)).await
    /// })).await?;
    /// ```
    pub fn seal_row(
        &self,
        binding: &SecretBinding<'_>,
        plaintext: &str,
    ) -> Result<SecretRow, CryptoError> {
        self.sealed_row(binding, plaintext)
    }

    /// Store a row from [`SecretStore::seal_row`] inside `tx`.
    pub async fn insert_in(&self, tx: &mut Tx, row: &SecretRow) -> Result<(), DbError> {
        self.repo.insert_in(tx, row).await
    }

    /// Open secret `id`, which must have been sealed for `binding`.
    ///
    /// A failure is logged with the ids only, never ciphertext.
    pub async fn open(
        &self,
        id: &str,
        binding: &SecretBinding<'_>,
    ) -> Result<SecretString, SecretStoreError> {
        let row = self.repo.get(id).await?;
        envelope::open(&self.kek, binding, &sealed_from_row(row)).map_err(|error| {
            tracing::warn!(
                secret_id = id,
                table = binding.table,
                column = binding.column,
                %error,
                "secret failed to decrypt"
            );
            error.into()
        })
    }

    /// Delete secret `id`.
    pub async fn delete(&self, id: &str) -> Result<(), SecretStoreError> {
        Ok(self.repo.delete(id).await?)
    }

    /// Delete secret `id` inside `tx`, together with the owning row.
    pub async fn delete_in(&self, tx: &mut Tx, id: &str) -> Result<(), DbError> {
        self.repo.delete_in(tx, id).await
    }

    fn sealed_row(
        &self,
        binding: &SecretBinding<'_>,
        plaintext: &str,
    ) -> Result<SecretRow, CryptoError> {
        let sealed = envelope::seal(&self.kek, binding, plaintext)?;
        Ok(SecretRow {
            id: gw_db::new_id(),
            key_id: sealed.key_id,
            wrapped_dek: sealed.wrapped_dek,
            nonce: sealed.nonce,
            ciphertext: sealed.ciphertext,
            aad_hash: sealed.aad_hash,
        })
    }
}

fn sealed_from_row(row: SecretRow) -> SealedSecret {
    SealedSecret {
        key_id: row.key_id,
        wrapped_dek: row.wrapped_dek,
        nonce: row.nonce,
        ciphertext: row.ciphertext,
        aad_hash: row.aad_hash,
    }
}

/// Failure to provide a usable KEK at startup or during rotation.
#[derive(Debug, thiserror::Error)]
pub enum KeySetupError {
    /// The KEK could not be read or written.
    #[error(transparent)]
    Kek(#[from] KekError),
    /// No KEK exists and none could be created at the target.
    #[error(
        "no key-encryption key was found and none could be created at {} ({reason}); run `gw-server secrets init-kek --out {}` with write access to that location, or set security.kek_file",
        target.display(),
        target.display()
    )]
    CannotCreate {
        /// Where the KEK belongs.
        target: PathBuf,
        /// Why creating it failed.
        reason: String,
    },
    /// No KEK exists but the database holds secrets sealed under one.
    #[error(
        "no key-encryption key was found at {}, but the database holds {count} encrypted secrets; restore the KEK from its backup to that location (or set security.kek_file to it)",
        target.display()
    )]
    Lost {
        /// Where the KEK was expected.
        target: PathBuf,
        /// Secrets that cannot be opened without it.
        count: u64,
    },
    /// The KEK does not match the secrets in the database.
    #[error(
        "the key-encryption key {} (id {key_id}) does not match {count} encrypted secrets in the database (active key id {}); restore the KEK that belongs to this database, or the database backup that belongs to this KEK",
        path.display(),
        active.as_deref().unwrap_or("unknown")
    )]
    Mismatch {
        /// The KEK file in use.
        path: PathBuf,
        /// Its id.
        key_id: String,
        /// Id recorded in the database.
        active: Option<String>,
        /// Secrets wrapped by another key.
        count: u64,
    },
    /// The new KEK equals the current one.
    #[error("the new key-encryption key is the same as the current one")]
    SameKey,
    /// A stored secret could not be rewrapped.
    #[error("secret {id} could not be rewrapped: {source}")]
    Rewrap {
        /// The secret that failed.
        id: String,
        /// Why.
        source: CryptoError,
    },
    /// The database failed.
    #[error(transparent)]
    Db(#[from] DbError),
}

/// A KEK ready for use, with where it came from.
#[derive(Debug)]
pub struct LoadedKek {
    /// The key.
    pub kek: Arc<Kek>,
    /// Its file.
    pub path: PathBuf,
    /// The source it was found in; `None` when it was generated by this call.
    pub origin: Option<KekOrigin>,
}

/// Find or create the KEK for `config` and check it against the secrets in `db`.
///
/// A missing KEK is generated only when the database holds no secrets, so a lost key is
/// never silently replaced. A KEK inside `data_dir` logs a warning; a newly generated one
/// logs a reminder to back it up separately.
pub async fn load_or_create_kek(
    config: &ServerConfig,
    config_dir: &Path,
    repo: &impl SecretRepo,
) -> Result<LoadedKek, KeySetupError> {
    load_or_create_with(
        &KekLocator::new(config, config_dir),
        &config.paths.data_dir,
        repo,
    )
    .await
}

/// [`load_or_create_kek`] with explicit sources, for tests and tools.
pub async fn load_or_create_with(
    locator: &KekLocator,
    data_dir: &Path,
    repo: &impl SecretRepo,
) -> Result<LoadedKek, KeySetupError> {
    let loaded = match locator.locate() {
        KekLocation::Found { path, origin } => LoadedKek {
            kek: Arc::new(kek::load(&path)?),
            path,
            origin: Some(origin),
        },
        KekLocation::Missing { target } => {
            // Key ids are never empty, so this counts every stored secret.
            let count = repo.count_not_wrapped_by("").await?;
            if count > 0 {
                return Err(KeySetupError::Lost { target, count });
            }
            let kek = kek::generate(&target).map_err(|e| KeySetupError::CannotCreate {
                reason: match &e {
                    KekError::Create { error, .. } => error.to_string(),
                    other => other.to_string(),
                },
                target: target.clone(),
            })?;
            tracing::warn!(
                path = %target.display(),
                key_id = kek.id(),
                "generated a new key-encryption key; back it up now and keep it apart from database backups - without it the encrypted secrets cannot be recovered"
            );
            LoadedKek {
                kek: Arc::new(kek),
                path: target,
                origin: None,
            }
        }
    };
    if let Some(warning) = kek::data_dir_warning(&loaded.path, data_dir) {
        tracing::warn!("{warning}");
    }
    ensure_active_key(repo, &loaded).await?;
    Ok(loaded)
}

/// Refuse a KEK that does not wrap the stored secrets, then record it as the active key.
async fn ensure_active_key(
    repo: &impl SecretRepo,
    loaded: &LoadedKek,
) -> Result<(), KeySetupError> {
    let key_id = loaded.kek.id();
    let foreign = repo.count_not_wrapped_by(key_id).await?;
    let active = repo.active_key_id().await?;
    if foreign > 0 {
        return Err(KeySetupError::Mismatch {
            path: loaded.path.clone(),
            key_id: key_id.to_owned(),
            active,
            count: foreign,
        });
    }
    if active.as_deref() != Some(key_id) {
        repo.set_active_key_id(key_id).await?;
    }
    Ok(())
}

/// Rewrap every data key from `current` to `next` in one transaction and record `next` as
/// the active key. Returns the number of secrets rewrapped.
///
/// Values are not decrypted. Writers to `secrets` are blocked for the duration, so stop
/// the server first: one that keeps running still holds the old KEK.
pub async fn rotate_kek(db: &Db, current: Arc<Kek>, next: Arc<Kek>) -> Result<u64, KeySetupError> {
    if current.id() == next.id() {
        return Err(KeySetupError::SameKey);
    }
    let repo = SqlSecretRepo::new(db.clone());
    db.tx(move |tx| {
        Box::pin(async move {
            repo.lock_in(tx).await?;
            let rows = repo.list_in(tx).await?;
            let mut rewrapped = Vec::with_capacity(rows.len());
            for row in rows {
                let id = row.id.clone();
                match envelope::rewrap(&current, &next, &sealed_from_row(row)) {
                    Ok(sealed) => rewrapped.push((id, sealed.wrapped_dek)),
                    // Nothing was written yet, so committing this read-only transaction
                    // is harmless.
                    Err(source) => return Ok(Err(KeySetupError::Rewrap { id, source })),
                }
            }
            for (id, wrapped) in &rewrapped {
                repo.rewrap_in(tx, id, current.id(), next.id(), wrapped)
                    .await?;
            }
            repo.set_active_key_id_in(tx, next.id()).await?;
            Ok(Ok(rewrapped.len() as u64))
        })
    })
    .await?
}
