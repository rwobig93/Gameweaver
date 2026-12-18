//! Host-local account recovery: `gw-server admin ...`.
//!
//! These commands talk to the database directly and never need email, so they work before
//! SMTP is set up and while the server is stopped. Access to the host (config file, data
//! directory and database) is the trust boundary: anyone who can run them can take over any
//! account. Every action ends the account's sessions and is audited with actor `local-cli`.

use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, bail};
use clap::Subcommand;
use gw_db::Db;
use gw_db::repo::users::{UserKind, UserRow};
use secrecy::SecretString;
use zeroize::Zeroizing;

use crate::audit::{AuditActor, AuditSink, DbAuditSink, FanoutAuditSink, StderrAuditSink};
use crate::auth::AuthState;
use crate::auth::accounts::Accounts;
use crate::auth::mfa::Mfa;
use crate::auth::setup::Setup;
use crate::config::ServerConfig;

/// Actions under `admin`.
#[derive(Debug, Subcommand)]
pub enum AdminAction {
    /// Print a one-time password reset link, or set the password read from standard input.
    ResetPassword {
        /// Username of the account.
        #[arg(long)]
        user: String,
        /// Read the new password from standard input instead of printing a reset link.
        #[arg(long)]
        password_stdin: bool,
        /// Config file; defaults to `GW_CONFIG` or the platform location.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Remove the account's second factors and end its sessions.
    ResetMfa {
        /// Username of the account.
        #[arg(long)]
        user: String,
        /// Config file; defaults to `GW_CONFIG` or the platform location.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Re-enable a disabled account.
    Enable {
        /// Username of the account.
        #[arg(long)]
        user: String,
        /// Config file; defaults to `GW_CONFIG` or the platform location.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Issue a new first-run setup token; refused while an enabled admin exists.
    SetupToken {
        /// Config file; defaults to `GW_CONFIG` or the platform location.
        #[arg(long)]
        config: Option<PathBuf>,
    },
}

/// Recovery operations on one database.
#[derive(Debug)]
pub struct AdminCli {
    db: Db,
    auth: AuthState,
}

impl AdminCli {
    /// Operations on `db` with the settings in `config`, auditing to `audit`.
    pub fn new(config: &ServerConfig, db: Db, audit: Arc<dyn AuditSink>) -> Self {
        Self {
            db,
            auth: AuthState::with_audit(config, audit),
        }
    }

    fn accounts(&self) -> Accounts<'_> {
        Accounts::new(&self.db, &self.auth)
    }

    async fn user(&self, username: &str) -> anyhow::Result<UserRow> {
        match self.accounts().by_username(username).await {
            Ok(user) => Ok(user),
            Err(crate::auth::AuthError::NotFound) => bail!("no account is named `{username}`"),
            Err(e) => Err(e.into()),
        }
    }

    /// Set the password to `password`, or issue a reset link when it is `None`. Returns the
    /// text to print.
    pub async fn reset_password(
        &self,
        username: &str,
        password: Option<SecretString>,
    ) -> anyhow::Result<String> {
        let user = self.user(username).await?;
        if user.kind != UserKind::User {
            bail!("`{username}` is a service account and has no password");
        }
        if let Some(password) = password {
            self.accounts()
                .set_password(&user.id, &password, AuditActor::LocalCli)
                .await?;
            return Ok(format!(
                "password of `{}` changed; all of its sessions were signed out",
                user.username
            ));
        }
        let link = self
            .accounts()
            .issue_reset(&user, AuditActor::LocalCli, None)
            .await?;
        let target = match &link.url {
            Some(url) => url.as_str().to_owned(),
            None => format!(
                "{}#token={} (on your server's address; set http.public_url to get a full link)",
                crate::auth::accounts::RESET_PAGE,
                link.token.as_str()
            ),
        };
        Ok(format!(
            "one-time reset link for `{}`, valid until {}:\n\n    {target}\n\nall of its sessions were signed out",
            user.username, link.expires_at
        ))
    }

    /// Remove the account's authenticator and recovery codes and end its sessions, so it
    /// signs in with its password alone and may enroll again. Needs no KEK.
    pub async fn reset_mfa(&self, username: &str) -> anyhow::Result<String> {
        let user = self.user(username).await?;
        let (had, _) = Mfa::new(&self.db, &self.auth)
            .reset(&user.id, AuditActor::LocalCli, None)
            .await?;
        Ok(if had {
            format!(
                "second factors of `{}` removed; all of its sessions were signed out",
                user.username
            )
        } else {
            format!(
                "`{}` had no second factor; all of its sessions were signed out",
                user.username
            )
        })
    }

    /// Re-enable the account and end any sessions it still has.
    pub async fn enable(&self, username: &str) -> anyhow::Result<String> {
        let user = self.user(username).await?;
        self.accounts()
            .set_disabled(&user.id, false, AuditActor::LocalCli)
            .await?;
        Ok(format!("`{}` is enabled", user.username))
    }

    /// Issue a new setup token when no enabled admin exists.
    pub async fn setup_token(&self) -> anyhow::Result<String> {
        let token = Setup::new(&self.db, &self.auth).regenerate().await?;
        Ok(format!(
            "new setup token (also written to {}):\n\n    {}\n\nopen the web UI to create the admin account",
            self.auth.setup.path().display(),
            token.as_str()
        ))
    }
}

/// Run `action`: load the config, open the database, act and print the result.
pub async fn run(action: AdminAction) -> anyhow::Result<()> {
    let config_path = match &action {
        AdminAction::ResetPassword { config, .. }
        | AdminAction::ResetMfa { config, .. }
        | AdminAction::Enable { config, .. }
        | AdminAction::SetupToken { config } => config.clone(),
    };
    let password = match &action {
        AdminAction::ResetPassword {
            password_stdin: true,
            ..
        } => Some(read_password_stdin()?),
        _ => None,
    };
    let path = crate::cli::resolve_config_path(config_path);
    let config = ServerConfig::load(path.as_deref())?;
    let db = crate::database::open(&config)
        .await
        .map_err(|e| anyhow::anyhow!("cannot open the database: {e}"))?;
    // The CLI runs in its own process, so its events are stored directly and flushed below.
    let store = DbAuditSink::spawn(db.clone());
    let audit = Arc::new(FanoutAuditSink(vec![
        Arc::new(StderrAuditSink),
        store.clone(),
    ]));
    let cli = AdminCli::new(&config, db.clone(), audit);
    let result = match action {
        AdminAction::ResetPassword { user, .. } => cli.reset_password(&user, password).await,
        AdminAction::ResetMfa { user, .. } => cli.reset_mfa(&user).await,
        AdminAction::Enable { user, .. } => cli.enable(&user).await,
        AdminAction::SetupToken { .. } => cli.setup_token().await,
    };
    store.shutdown().await;
    db.close().await;
    println!("{}", result?);
    Ok(())
}

/// Read a password from standard input, dropping one trailing line break.
fn read_password_stdin() -> anyhow::Result<SecretString> {
    let mut text = Zeroizing::new(String::new());
    std::io::stdin()
        .take(4096)
        .read_to_string(&mut text)
        .context("cannot read the password from standard input")?;
    let trimmed = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(&text);
    Ok(SecretString::from(trimmed))
}
