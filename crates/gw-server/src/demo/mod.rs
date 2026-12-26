//! Demo data for the documentation screenshots: `gw-server demo seed`.
//!
//! Only built with the `demo` feature, which no release or dist build enables. The command
//! fills a database that a server runs on with accounts, games, servers, history and
//! notifications, enrolls three fake hosts through the real Woven listener and keeps them
//! connected until the process is stopped, so the hosts show as online with steady metrics.
//! Every time is relative to the start of the current hour. Account and server passwords are
//! generated for every run; none is stored in the source.

mod art;
mod clock;
mod data;
mod games;
mod history;
mod people;
mod quiet;
#[cfg(test)]
mod tests;
mod update_check;
mod woven;

use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, ensure};
use clap::Subcommand;
use gw_db::repo::enroll_tokens::{EnrollTokenRepo, EnrollTokenRow, SqlEnrollTokenRepo};
use gw_db::repo::secrets::SqlSecretRepo;
use gw_db::repo::users::{SqlUserRepo, UserRepo};
use gw_db::{Db, DbConfig, new_id};
use serde::Serialize;

use self::clock::DemoClock;
use self::data::Seed;
use self::people::SignIns;
use crate::auth::{OpaqueToken, now, timestamp};
use crate::config::ServerConfig;
use crate::crypto::{self, SecretStore};

/// The release a demo server and its up-to-date hosts present.
const RELEASE: &str = "1.4.0";
/// Makes a server built with the `demo` feature present [`RELEASE`] instead of its own
/// version, so hosts have an update to show.
const RELEASE_ENV: &str = "GW_DEMO_RELEASE";

/// How long the fake hosts run before the seed reports it is ready.
const SETTLE: Duration = Duration::from_secs(5);

/// The version to present instead of the built one, when asked for.
pub(crate) fn presented_release() -> Option<&'static str> {
    std::env::var_os(RELEASE_ENV)
        .is_some_and(|value| value == "1")
        .then_some(RELEASE)
}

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
    /// File that receives the generated account names and passwords and the time the demo
    /// data is relative to, as JSON.
    #[arg(long)]
    pub credentials_out: PathBuf,
    /// File created once the data is in place and the hosts are connected.
    #[arg(long)]
    pub ready_file: Option<PathBuf>,
    /// Config file of the running server; with it the servers get passwords, sealed with
    /// that server's key.
    #[arg(long)]
    pub config: Option<PathBuf>,
}

#[derive(Debug, Serialize)]
struct Credentials {
    #[serde(flatten)]
    sign_ins: SignIns,
    /// The time all demo data is relative to, for a browser clock to be frozen at.
    anchor: String,
}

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

/// The secret store of the server configured in `path`.
async fn secret_store(db: &Db, path: &Path) -> anyhow::Result<SecretStore> {
    let config = ServerConfig::load(Some(path)).context("cannot read the server config")?;
    let repo = SqlSecretRepo::new(db.clone());
    let loaded =
        crypto::load_or_create_kek(&config, &crate::config::config_dir(Some(path)), &repo).await?;
    Ok(SecretStore::new(repo, Arc::clone(&loaded.kek)))
}

async fn seed_and_hold(db: &Db, args: &SeedArgs) -> anyhow::Result<()> {
    let users = SqlUserRepo::new(db.clone());
    ensure!(
        !users.setup_claimed().await?,
        "the database already has accounts; seed a fresh one"
    );
    let clock = DemoClock::current();
    quiet::apply(db, clock).await?;
    let (sign_ins, people) = people::create(db, clock).await?;
    write_private(
        &args.credentials_out,
        &serde_json::to_vec_pretty(&Credentials {
            sign_ins,
            anchor: clock.text(),
        })?,
    )?;
    let secrets = if let Some(path) = &args.config {
        Some(secret_store(db, path).await?)
    } else {
        tracing::warn!("no --config given: the demo servers get no passwords");
        None
    };

    let hosts = woven::enroll_hosts(db, args.woven_port, people.admin()).await?;
    let refs: Vec<_> = hosts.iter().map(woven::EnrolledHost::reference).collect();
    let work_dir = args.credentials_out.parent().unwrap_or(Path::new("."));
    let seeding = Seed {
        db,
        clock,
        people: &people,
        hosts: &refs,
        secrets,
        data_dir: work_dir,
    };
    let world = seeding.run().await?;
    let sessions = woven::connect(args.woven_port, hosts, &world).await?;
    let count = sessions.len();
    let mut holding = tokio::spawn(woven::hold(sessions));
    // The hosts report themselves first, so what the server records about that is in place.
    tokio::select! {
        ended = &mut holding => return ended?,
        () = tokio::time::sleep(SETTLE) => {}
    }
    seeding.history(&world.servers).audit().await?;
    if let Some(path) = &args.config {
        update_check::record(path, clock)?;
    }
    if let Some(ready) = &args.ready_file {
        write_private(ready, b"ready")?;
    }
    tracing::info!(hosts = count, anchor = %clock.text(), "demo data seeded");
    holding.await?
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
