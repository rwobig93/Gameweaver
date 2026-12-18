//! First-run setup: a one-time token proves host access and creates the first admin.
//!
//! While setup is unclaimed the server keeps a random token in `data_dir/setup-token`
//! (owner-only) and prints it once to standard output, never to the log. Completing setup
//! claims a singleton row, so of two racing requests exactly one succeeds.

use std::io::Write;
use std::path::{Path, PathBuf};

use gw_db::repo::roles::{ADMIN_ROLE_ID, RoleRepo, SqlRoleRepo};
use gw_db::repo::users::{SqlUserRepo, UserKind, UserRepo, UserRow};
use gw_db::{Db, DbError};
use secrecy::{ExposeSecret, SecretString};
use zeroize::Zeroizing;

use super::accounts::{normalise_email, normalise_username};
use super::password::check_policy;
use super::session::{ClientInfo, IssuedSession, Sessions};
use super::throttle::Scope;
use super::{AuthError, AuthState, OpaqueToken, now, timestamp};
use crate::audit::{AuditActor, AuditEvent, AuditOutcome};

/// File name of the setup token inside the data directory.
pub const SETUP_TOKEN_FILE: &str = "setup-token";

/// The setup token file.
#[derive(Debug, Clone)]
pub struct SetupToken {
    path: PathBuf,
}

impl SetupToken {
    /// The token file inside `data_dir`.
    pub fn new(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join(SETUP_TOKEN_FILE),
        }
    }

    /// Location of the file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Replace the file with `token`, readable by the owner only on Unix.
    pub fn write(&self, token: &OpaqueToken) -> std::io::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let temp = self.path.with_extension("tmp");
        let _ = std::fs::remove_file(&temp);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        let mut content = Zeroizing::new(token.to_hex().to_string());
        content.push('\n');
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, &self.path)
    }

    /// The stored token, if the file exists and holds one.
    fn read(&self) -> Option<OpaqueToken> {
        let text = Zeroizing::new(std::fs::read_to_string(&self.path).ok()?);
        OpaqueToken::parse(text.trim())
    }

    /// Whether the file holds a token.
    pub fn exists(&self) -> bool {
        self.read().is_some()
    }

    /// Whether `candidate` equals the stored token, compared in constant time.
    pub fn matches(&self, candidate: &str) -> bool {
        let (Some(stored), Some(candidate)) = (self.read(), OpaqueToken::parse(candidate.trim()))
        else {
            return false;
        };
        aws_lc_rs::constant_time::verify_slices_are_equal(&stored.hash(), &candidate.hash()).is_ok()
    }

    /// Delete the file; a missing file is fine.
    pub fn remove(&self) -> std::io::Result<()> {
        match std::fs::remove_file(&self.path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

/// Fields of `POST /api/v1/setup`.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetupRequest {
    /// The token from `data_dir/setup-token`.
    #[schema(value_type = String, format = Password)]
    pub token: SecretString,
    /// Login name of the first admin.
    pub username: String,
    /// Email address of the first admin.
    pub email: String,
    /// Password of the first admin.
    #[schema(value_type = String, format = Password)]
    pub password: SecretString,
}

/// Setup operations over one database.
#[derive(Debug)]
pub struct Setup<'a> {
    db: &'a Db,
    auth: &'a AuthState,
}

impl<'a> Setup<'a> {
    /// Operations on `db`.
    pub fn new(db: &'a Db, auth: &'a AuthState) -> Self {
        Self { db, auth }
    }

    fn repo(&self) -> SqlUserRepo {
        SqlUserRepo::new(self.db.clone())
    }

    /// Whether first-run setup still has to happen.
    pub async fn required(&self) -> Result<bool, AuthError> {
        Ok(!self.repo().setup_claimed().await?)
    }

    /// Issue the token on a fresh installation, or remove a stale one after setup.
    pub async fn on_startup(&self) -> anyhow::Result<()> {
        let token_file = &self.auth.setup;
        if !self.required().await? {
            token_file.remove()?;
            return Ok(());
        }
        if token_file.exists() {
            println!(
                "first-run setup is pending; the setup token is in {}",
                token_file.path().display()
            );
            return Ok(());
        }
        let token = OpaqueToken::generate()?;
        token_file.write(&token).map_err(|e| {
            anyhow::anyhow!(
                "cannot write the setup token to {}: {e}",
                token_file.path().display()
            )
        })?;
        print_token(&token, token_file.path());
        tracing::info!(
            path = %token_file.path().display(),
            "first-run setup token issued"
        );
        Ok(())
    }

    /// Create the first admin with the setup token and sign them in.
    pub async fn complete(
        &self,
        request: SetupRequest,
        client: &ClientInfo,
    ) -> Result<(UserRow, IssuedSession), AuthError> {
        self.auth
            .throttle
            .hit_ip(Scope::Setup, client.ip)
            .map_err(|retry_after| AuthError::Throttled { retry_after })?;
        let username = normalise_username(&request.username)?;
        let email = normalise_email(&request.email)?;
        check_policy(&request.password)?;
        if !self.required().await? {
            return Err(AuthError::Conflict("setup is already complete"));
        }
        if !self.auth.setup.matches(request.token.expose_secret()) {
            self.auth.audit(
                AuditEvent::new("auth.setup", AuditActor::Anonymous)
                    .outcome(AuditOutcome::Denied)
                    .ip(client.ip)
                    .summary("invalid setup token"),
            );
            return Err(AuthError::Forbidden("invalid setup token"));
        }
        let hash = self.auth.passwords.hash(&request.password).await?;
        let at = timestamp(now());
        let user = UserRow {
            id: gw_db::new_id(),
            display_name: request.username.trim().to_owned(),
            username,
            email: Some(email),
            email_verified_at: None,
            kind: UserKind::User,
            disabled: false,
            password_hash: Some(hash),
            created_at: at.clone(),
            updated_at: at.clone(),
        };
        let (repo, roles, row) = (self.repo(), SqlRoleRepo::new(self.db.clone()), user.clone());
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    repo.create_in(tx, &row).await?;
                    roles.assign_in(tx, &row.id, ADMIN_ROLE_ID, &at).await?;
                    repo.claim_setup_in(tx, &row.id, &at).await
                })
            })
            .await
            .map_err(|e| match e {
                DbError::Conflict => AuthError::Conflict("setup is already complete"),
                other => other.into(),
            })?;
        if let Err(error) = self.auth.setup.remove() {
            tracing::warn!(%error, "cannot delete the used setup token file");
        }
        let session = Sessions::new(self.db, self.auth)
            .create(&user, client)
            .await?;
        self.auth.audit(
            AuditEvent::new(
                "auth.setup",
                AuditActor::User {
                    id: user.id.clone(),
                    username: user.username.clone(),
                },
            )
            .target("user", &user.id)
            .ip(client.ip)
            .summary("first admin created"),
        );
        Ok((user, session))
    }

    /// Issue a new setup token, allowed only while no enabled user account holds the Admin
    /// role. Returns the token.
    pub async fn regenerate(&self) -> Result<Zeroizing<String>, AuthError> {
        let (repo, roles) = (self.repo(), SqlRoleRepo::new(self.db.clone()));
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    if roles.count_enabled_holders_in(tx, ADMIN_ROLE_ID).await? > 0 {
                        return Ok(false);
                    }
                    repo.release_setup_in(tx).await?;
                    Ok(true)
                })
            })
            .await?
            .then_some(())
            .ok_or(AuthError::Conflict(
                "an enabled admin exists; use `admin reset-password` or `admin enable` instead",
            ))?;
        let token = OpaqueToken::generate()?;
        self.auth.setup.write(&token).map_err(|e| {
            anyhow::anyhow!(
                "cannot write the setup token to {}: {e}",
                self.auth.setup.path().display()
            )
        })?;
        self.auth.audit(
            AuditEvent::new("auth.setup_token", AuditActor::LocalCli).summary("setup token issued"),
        );
        Ok(token.to_hex())
    }
}

fn print_token(token: &OpaqueToken, path: &Path) {
    println!();
    println!(
        "First-run setup: open the web UI and enter this setup token to create the admin account:"
    );
    println!();
    println!("    {}", token.to_hex().as_str());
    println!();
    println!(
        "It is also stored in {} until setup completes.",
        path.display()
    );
    println!();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_file_round_trips_and_compares() {
        let dir = tempfile::tempdir().unwrap();
        let file = SetupToken::new(dir.path());
        assert!(!file.exists());
        assert!(!file.matches(""));
        let token = OpaqueToken::generate().unwrap();
        file.write(&token).unwrap();
        assert!(file.exists());
        assert!(file.matches(&token.to_hex()));
        assert!(file.matches(&token.to_hex().to_uppercase()));
        let other = OpaqueToken::generate().unwrap();
        assert!(!file.matches(&other.to_hex()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(file.path()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        file.write(&other).unwrap();
        assert!(file.matches(&other.to_hex()));
        file.remove().unwrap();
        file.remove().unwrap();
        assert!(!file.exists());
    }
}
