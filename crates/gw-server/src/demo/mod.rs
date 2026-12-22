//! Demo data for the documentation screenshots: `gw-server demo seed`.
//!
//! Only built with the `demo` feature, which no release or dist build enables. The command
//! fills a database that a server runs on with accounts, games, servers, history and
//! notifications, enrolls three fake hosts through the real Woven listener and keeps them
//! connected until the process is stopped, so the hosts show as online with live metrics.
//! Account passwords are generated for every run and written to the credentials file; none
//! is stored in the source.

mod data;
mod woven;

use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use clap::Subcommand;
use gw_db::repo::enroll_tokens::{EnrollTokenRepo, EnrollTokenRow, SqlEnrollTokenRepo};
use gw_db::repo::roles::{ADMIN_ROLE_ID, RoleRepo, SqlRoleRepo, VIEWER_ROLE_ID};
use gw_db::repo::users::{SqlUserRepo, UserKind, UserRepo, UserRow};
use gw_db::{Db, DbConfig, new_id};
use secrecy::SecretString;
use serde::Serialize;

use crate::auth::password::{MIN_ITERATIONS, MIN_MEMORY_KIB, PasswordParams, Passwords};
use crate::auth::{OpaqueToken, now, timestamp};

/// Actions under `demo`.
#[derive(Debug, Subcommand)]
pub enum DemoAction {
    /// Seed a fresh database and keep three fake hosts connected until stopped.
    Seed(SeedArgs),
}

/// Options of `demo seed`.
#[derive(Debug, clap::Args)]
pub struct SeedArgs {
    /// URL of the database the server runs on, `sqlite://<path>` or `postgres://...`.
    #[arg(long)]
    pub db: String,
    /// Port of the Woven listener of the running server on 127.0.0.1.
    #[arg(long)]
    pub woven_port: u16,
    /// File that receives the generated account names and passwords as JSON.
    #[arg(long)]
    pub credentials_out: PathBuf,
    /// File created once the data is in place and the hosts are connected.
    #[arg(long)]
    pub ready_file: Option<PathBuf>,
}

/// Names and passwords of the demo accounts, as written to the credentials file.
#[derive(Debug, Serialize)]
struct Credentials {
    admin: Account,
    viewer: Account,
}

#[derive(Debug, Serialize)]
struct Account {
    username: String,
    password: String,
}

/// An account that is about to be stored.
struct NewAccount {
    username: &'static str,
    display_name: &'static str,
    role_id: &'static str,
}

const ACCOUNTS: [NewAccount; 2] = [
    NewAccount {
        username: "demo-admin",
        display_name: "Demo Admin",
        role_id: ADMIN_ROLE_ID,
    },
    NewAccount {
        username: "demo-viewer",
        display_name: "Demo Viewer",
        role_id: VIEWER_ROLE_ID,
    },
];

/// Run `action`.
pub async fn run(action: DemoAction) -> anyhow::Result<()> {
    match action {
        DemoAction::Seed(args) => seed(args).await,
    }
}

async fn seed(args: SeedArgs) -> anyhow::Result<()> {
    crate::http::tls::install_provider();
    let db = Db::connect(&DbConfig::new(args.db.clone()))
        .await
        .context("cannot open the database")?;
    db.migrate().await.context("cannot migrate the database")?;
    let result = seed_and_hold(&db, &args).await;
    db.close().await;
    result
}

async fn seed_and_hold(db: &Db, args: &SeedArgs) -> anyhow::Result<()> {
    let users = SqlUserRepo::new(db.clone());
    ensure!(
        !users.setup_claimed().await?,
        "the database already has accounts; seed a fresh one"
    );
    let (credentials, admin_id) = create_accounts(db).await?;
    write_private(
        &args.credentials_out,
        &serde_json::to_vec_pretty(&credentials)?,
    )?;

    let hosts = woven::enroll_hosts(db, args.woven_port, &admin_id).await?;
    let world = data::seed(db, &admin_id, &hosts).await?;
    let sessions = woven::connect(args.woven_port, hosts, &world).await?;
    if let Some(ready) = &args.ready_file {
        write_private(ready, b"ready")?;
    }
    tracing::info!(hosts = sessions.len(), "demo data seeded");
    woven::hold(sessions).await
}

async fn create_accounts(db: &Db) -> anyhow::Result<(Credentials, String)> {
    let hasher = Passwords::new(
        PasswordParams {
            memory_kib: MIN_MEMORY_KIB,
            iterations: MIN_ITERATIONS,
            parallelism: 1,
        },
        1,
    );
    let (users, roles) = (SqlUserRepo::new(db.clone()), SqlRoleRepo::new(db.clone()));
    let at = timestamp(now());
    let mut made = Vec::new();
    for account in &ACCOUNTS {
        let password = format!("{}-{}", uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let hash = hasher
            .hash(&SecretString::from(password.clone()))
            .await
            .map_err(|e| anyhow::anyhow!("cannot hash a password: {e}"))?;
        let row = UserRow {
            id: new_id(),
            username: account.username.to_owned(),
            email: Some(format!("{}@example.test", account.username)),
            email_verified_at: Some(at.clone()),
            display_name: account.display_name.to_owned(),
            kind: UserKind::User,
            disabled: false,
            password_hash: Some(hash),
            created_at: at.clone(),
            updated_at: at.clone(),
        };
        let (users, roles, stored, role, stamp) = (
            users.clone(),
            roles.clone(),
            row.clone(),
            account.role_id,
            at.clone(),
        );
        let first = made.is_empty();
        db.tx(move |tx| {
            Box::pin(async move {
                users.create_in(tx, &stored).await?;
                roles.assign_in(tx, &stored.id, role, &stamp).await?;
                if first {
                    users.claim_setup_in(tx, &stored.id, &stamp).await?;
                }
                Ok(())
            })
        })
        .await
        .context("cannot store an account")?;
        made.push((row.id, account.username, password));
    }
    let admin_id = made[0].0.clone();
    let mut accounts = made.into_iter().map(|(_, username, password)| Account {
        username: username.to_owned(),
        password,
    });
    let (Some(admin), Some(viewer)) = (accounts.next(), accounts.next()) else {
        bail!("the demo accounts were not created");
    };
    Ok((Credentials { admin, viewer }, admin_id))
}

/// A token for the enroll route, stored the way the API stores one.
pub(crate) async fn enroll_token(
    db: &Db,
    admin_id: &str,
    label: &str,
) -> anyhow::Result<zeroize::Zeroizing<String>> {
    let token = OpaqueToken::generate().map_err(|e| anyhow::anyhow!("no random token: {e}"))?;
    let at = now();
    let row = EnrollTokenRow {
        id: new_id(),
        token_hash: token.hash().to_vec(),
        created_by: admin_id.to_owned(),
        label: label.to_owned(),
        created_at: timestamp(at),
        expires_at: timestamp(at + time::Duration::minutes(30)),
        used_at: None,
        used_by_host: None,
    };
    let repo = SqlEnrollTokenRepo::new(db.clone());
    db.tx(move |tx| Box::pin(async move { repo.insert_in(tx, &row).await }))
        .await
        .context("cannot store an enrollment token")?;
    Ok(token.to_hex())
}

/// The address the fake hosts dial; the listener of a demo server is always local.
pub(crate) const WOVEN_ADDRESS: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

/// How long the seed waits for the server to answer on the Woven listener.
pub(crate) const LISTENER_WAIT: Duration = Duration::from_secs(60);

fn write_private(path: &PathBuf, bytes: &[u8]) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    std::fs::write(path, bytes).with_context(|| format!("cannot write {}", path.display()))
}
