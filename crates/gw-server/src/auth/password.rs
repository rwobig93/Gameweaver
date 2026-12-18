//! Argon2id password hashing and the password policy.
//!
//! Hashing runs on the blocking pool behind a semaphore, so a burst of sign-ins cannot
//! exhaust memory (each hash holds `memory_kib` for its duration). Unknown accounts are
//! verified against a dummy hash so their timing matches a wrong password.

use std::sync::Arc;

use argon2::{Algorithm, Argon2, Params, PasswordHash, PasswordHasher, PasswordVerifier, Version};
use secrecy::{ExposeSecret, SecretString};
use tokio::sync::{OnceCell, Semaphore};

use super::{AuthError, OpaqueToken, fill_random};

/// Shortest accepted password, in characters.
pub const MIN_PASSWORD_CHARS: usize = 12;
/// Longest accepted password, in characters.
pub const MAX_PASSWORD_CHARS: usize = 128;

/// Lowest memory cost the configuration accepts, in KiB (19 MiB).
pub const MIN_MEMORY_KIB: u32 = 19 * 1024;
/// Lowest iteration count the configuration accepts.
pub const MIN_ITERATIONS: u32 = 2;
/// Highest memory cost the configuration accepts, in KiB (1 GiB).
pub const MAX_MEMORY_KIB: u32 = 1024 * 1024;
/// Highest parallelism the configuration accepts.
pub const MAX_PARALLELISM: u32 = 16;

const SALT_LEN: usize = 16;

/// Argon2id cost parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PasswordParams {
    /// Memory cost in KiB.
    pub memory_kib: u32,
    /// Number of passes.
    pub iterations: u32,
    /// Lanes.
    pub parallelism: u32,
}

impl PasswordParams {
    /// Check the parameters against the floor and ceiling the server enforces.
    pub fn validate(&self) -> Result<(), String> {
        if self.memory_kib < MIN_MEMORY_KIB || self.memory_kib > MAX_MEMORY_KIB {
            return Err(format!(
                "password_memory_kib must be between {MIN_MEMORY_KIB} and {MAX_MEMORY_KIB}"
            ));
        }
        if self.iterations < MIN_ITERATIONS {
            return Err(format!(
                "password_iterations must be at least {MIN_ITERATIONS}"
            ));
        }
        if self.parallelism == 0 || self.parallelism > MAX_PARALLELISM {
            return Err(format!(
                "password_parallelism must be between 1 and {MAX_PARALLELISM}"
            ));
        }
        Ok(())
    }
}

/// Check `password` against the policy: 12 to 128 characters, no composition rules.
pub fn check_policy(password: &SecretString) -> Result<(), AuthError> {
    let chars = password.expose_secret().chars().count();
    if chars < MIN_PASSWORD_CHARS {
        return Err(AuthError::Invalid(format!(
            "the password must be at least {MIN_PASSWORD_CHARS} characters"
        )));
    }
    if chars > MAX_PASSWORD_CHARS {
        return Err(AuthError::Invalid(format!(
            "the password must be at most {MAX_PASSWORD_CHARS} characters"
        )));
    }
    Ok(())
}

/// Result of verifying a password.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Verified {
    /// The password matched a stored hash.
    pub ok: bool,
    /// The stored hash uses other parameters than the configured ones and should be replaced.
    pub needs_rehash: bool,
}

/// Argon2id hasher with bounded concurrency.
#[derive(Debug)]
pub struct Passwords {
    params: Params,
    permits: Arc<Semaphore>,
    dummy: OnceCell<String>,
}

impl Passwords {
    /// Hasher using `params`, running at most `concurrency` hashes at once.
    ///
    /// Parameters are validated when the configuration loads; parameters argon2 itself
    /// rejects fall back to the library defaults, which equal the enforced floor.
    pub fn new(params: PasswordParams, concurrency: usize) -> Self {
        let params = Params::new(
            params.memory_kib,
            params.iterations,
            params.parallelism,
            None,
        )
        .unwrap_or_else(|error| {
            tracing::error!(%error, "invalid password hashing parameters; using the defaults");
            Params::DEFAULT
        });
        Self {
            params,
            permits: Arc::new(Semaphore::new(concurrency.max(1))),
            dummy: OnceCell::new(),
        }
    }

    /// Hash `password` with a fresh random salt into a PHC string.
    pub async fn hash(&self, password: &SecretString) -> Result<String, AuthError> {
        let params = self.params.clone();
        let password = password.clone();
        let mut salt = [0_u8; SALT_LEN];
        fill_random(&mut salt)?;
        self.blocking(move || {
            let hash = hasher(params)
                .hash_password_with_salt(password.expose_secret().as_bytes(), &salt)
                .map_err(|e| anyhow::anyhow!("password hashing failed: {e}"))?;
            Ok(hash.to_string())
        })
        .await
    }

    /// Verify `password` against `stored`, or against a dummy hash when there is no stored
    /// hash so the caller's timing does not reveal whether the account exists.
    pub async fn verify(
        &self,
        password: &SecretString,
        stored: Option<&str>,
    ) -> Result<Verified, AuthError> {
        let parsed = stored.and_then(|s| match PasswordHash::new(s) {
            Ok(_) => Some(s.to_owned()),
            Err(error) => {
                tracing::warn!(%error, "stored password hash cannot be parsed");
                None
            }
        });
        let real = parsed.is_some();
        let target = match parsed {
            Some(hash) => hash,
            None => self.dummy_hash().await?,
        };
        let params = self.params.clone();
        let password = password.clone();
        self.blocking(move || {
            let hash = PasswordHash::new(&target)
                .map_err(|e| anyhow::anyhow!("password hash cannot be parsed: {e}"))?;
            let matched = hasher(params.clone())
                .verify_password(password.expose_secret().as_bytes(), &hash)
                .is_ok();
            let ok = real && matched;
            Ok(Verified {
                ok,
                needs_rehash: ok && !uses_params(&hash, &params),
            })
        })
        .await
    }

    /// Compute the dummy hash ahead of the first sign-in.
    pub async fn warm_up(&self) {
        if let Err(error) = self.dummy_hash().await {
            tracing::warn!(%error, "cannot precompute the dummy password hash");
        }
    }

    async fn dummy_hash(&self) -> Result<String, AuthError> {
        self.dummy
            .get_or_try_init(|| async {
                let random = OpaqueToken::generate()?;
                self.hash(&SecretString::from(random.to_hex().as_str()))
                    .await
            })
            .await
            .cloned()
    }

    async fn blocking<T, F>(&self, work: F) -> Result<T, AuthError>
    where
        T: Send + 'static,
        F: FnOnce() -> anyhow::Result<T> + Send + 'static,
    {
        let permit = Arc::clone(&self.permits)
            .acquire_owned()
            .await
            .map_err(|_| anyhow::anyhow!("password hasher closed"))?;
        let result = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            work()
        })
        .await
        .map_err(|e| anyhow::anyhow!("password hashing task failed: {e}"))?;
        Ok(result?)
    }
}

fn hasher(params: Params) -> Argon2<'static> {
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
}

fn uses_params(hash: &PasswordHash, wanted: &Params) -> bool {
    if hash.algorithm != Algorithm::Argon2id.ident() || hash.version != Some(Version::V0x13.into())
    {
        return false;
    }
    Params::try_from(hash).is_ok_and(|p| {
        p.m_cost() == wanted.m_cost()
            && p.t_cost() == wanted.t_cost()
            && p.p_cost() == wanted.p_cost()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHEAP: PasswordParams = PasswordParams {
        memory_kib: 1024,
        iterations: 1,
        parallelism: 1,
    };

    fn secret(s: &str) -> SecretString {
        SecretString::from(s)
    }

    fn sample() -> String {
        OpaqueToken::generate().unwrap().to_hex().to_string()
    }

    #[tokio::test]
    async fn hash_verifies_and_rejects_others() {
        let passwords = Passwords::new(CHEAP, 2);
        let pw = sample();
        let hash = passwords.hash(&secret(&pw)).await.unwrap();
        assert!(hash.starts_with("$argon2id$v=19$m=1024,t=1,p=1$"), "{hash}");
        let ok = passwords.verify(&secret(&pw), Some(&hash)).await.unwrap();
        assert_eq!(
            ok,
            Verified {
                ok: true,
                needs_rehash: false
            }
        );
        let bad = passwords
            .verify(&secret(&sample()), Some(&hash))
            .await
            .unwrap();
        assert!(!bad.ok);
    }

    #[tokio::test]
    async fn unknown_account_never_verifies() {
        let passwords = Passwords::new(CHEAP, 1);
        let result = passwords.verify(&secret(&sample()), None).await.unwrap();
        assert!(!result.ok);
        let result = passwords
            .verify(&secret(&sample()), Some("not a phc string"))
            .await
            .unwrap();
        assert!(!result.ok);
        assert!(passwords.dummy.get().is_some());
    }

    #[tokio::test]
    async fn changed_params_request_a_rehash() {
        let old = Passwords::new(CHEAP, 1);
        let pw = sample();
        let hash = old.hash(&secret(&pw)).await.unwrap();
        let new = Passwords::new(
            PasswordParams {
                memory_kib: 2048,
                ..CHEAP
            },
            1,
        );
        let result = new.verify(&secret(&pw), Some(&hash)).await.unwrap();
        assert!(result.ok && result.needs_rehash);
    }

    #[test]
    fn policy_counts_characters() {
        assert!(check_policy(&secret("short")).is_err());
        assert!(check_policy(&secret(&"é".repeat(12))).is_ok());
        assert!(check_policy(&secret(&"a".repeat(129))).is_err());
    }

    #[test]
    fn params_floor_is_enforced() {
        let floor = PasswordParams {
            memory_kib: MIN_MEMORY_KIB,
            iterations: MIN_ITERATIONS,
            parallelism: 1,
        };
        assert!(floor.validate().is_ok());
        assert!(
            PasswordParams {
                memory_kib: MIN_MEMORY_KIB - 1,
                ..floor
            }
            .validate()
            .is_err()
        );
        assert!(
            PasswordParams {
                iterations: 1,
                ..floor
            }
            .validate()
            .is_err()
        );
        assert!(
            PasswordParams {
                parallelism: 0,
                ..floor
            }
            .validate()
            .is_err()
        );
    }
}
