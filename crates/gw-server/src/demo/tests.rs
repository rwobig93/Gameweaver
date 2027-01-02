#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashSet;
use std::sync::Arc;

use gw_db::repo::audit::{AuditQuery, AuditRepo, SqlAuditRepo};
use gw_db::repo::game_servers::SecretColumn;
use gw_db::repo::hosts::{HostRepo, HostRow, SqlHostRepo};
use gw_db::repo::job_runs::{JobRunRepo, SqlJobRunRepo};
use gw_db::repo::preferences::{PreferenceRepo, SqlPreferenceRepo};
use gw_db::repo::secrets::SqlSecretRepo;
use gw_db::{Db, DbConfig};
use time::{Duration, OffsetDateTime};

use super::art::Scene;
use super::clock::DemoClock;
use super::data::{HostRef, Seed};
use super::{people, quiet};
use crate::catalog::images::{ImageKind, StoredImages};
use crate::crypto::{self, KekLocator, SecretStore};
use crate::users::preferences::Preferences;
use crate::woven::bundle::BundleStatus;
use crate::woven::install_commands::{
    HostInstall, InstallInputs, InstallSource, ReleaseInstallStatus, ServerInstallStatus,
};

#[test]
fn the_clock_anchors_to_the_start_of_the_hour() {
    let hour = OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap();
    let clock = DemoClock::at(hour + Duration::seconds(3599));
    assert_eq!(clock.anchor(), hour);
    assert!(clock.ago(1) < clock.text() && clock.text() < clock.ahead(1));
    assert_eq!(clock.millis_ago(0), clock.anchor().unix_timestamp() * 1000);
    assert_eq!(clock.daily_cron(610), "50 21 * * *");
}

#[test]
fn the_presented_release_has_a_bundle_and_a_newer_release_to_offer() {
    let release = super::release::PresentedRelease {
        version: gw_update::Version::parse(super::release::RELEASE).unwrap(),
        install: crate::updates::Install::Managed(gw_update::InstallKind::Tarball),
    };
    let bundle = release.bundle("/opt/gameweaver".into()).unwrap();
    assert_eq!(bundle.version, release.version);
    assert!(bundle.entry_named("install-sh").is_some());
    let kinds: HashSet<&str> = bundle
        .entries
        .keys()
        .filter_map(|key| match key {
            gw_update::ArtifactKey::Package { kind, .. } => Some(kind.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(kinds.len(), 5);

    let latest = super::release::check(DemoClock::current()).latest.unwrap();
    assert!(gw_update::Version::parse(&latest.version).unwrap() > release.version);
}

#[test]
fn the_presented_release_offers_install_commands_without_real_scripts() {
    let release = super::release::PresentedRelease {
        version: gw_update::Version::parse(super::release::RELEASE).unwrap(),
        install: crate::updates::Install::Managed(gw_update::InstallKind::Tarball),
    };
    let bundle = release.bundle("/opt/gameweaver".into()).unwrap();
    for script in [&bundle.scripts.sh, &bundle.scripts.ps1] {
        assert!(script.as_ref().unwrap().bytes.is_empty());
    }
    let sha256 = bundle.scripts.sh.as_ref().unwrap().sha256.clone();
    let install = HostInstall::new(InstallInputs {
        default_source: InstallSource::Server,
        version: &release.version,
        bundle: &BundleStatus::Verified(Arc::new(bundle)),
        server_url: "https://gw.example.com:7443",
        ca_sha256: &"c".repeat(64),
        downloads: &super::release::example_downloads(),
    });
    assert_eq!(install.server.status, ServerInstallStatus::Ready);
    assert_eq!(install.release.status, ReleaseInstallStatus::Ready);
    assert!(install.server.commands.unwrap().linux.contains(&sha256));
    assert!(install.release.github.is_some() && install.release.gitlab.is_some());
}

#[test]
fn every_scene_has_its_own_images_in_both_sizes() {
    let scenes = [
        Scene::Meadow,
        Scene::Keep,
        Scene::Arena,
        Scene::Sea,
        Scene::Orbit,
        Scene::Embers,
    ];
    let mut seen = HashSet::new();
    for scene in scenes {
        for kind in ImageKind::ALL {
            let image = scene.draw(kind);
            assert_eq!(image.dimensions(), Scene::size(kind), "{scene:?}");
            assert!(seen.insert(image.into_raw()), "{scene:?} repeats an image");
        }
    }
}

async fn database(dir: &std::path::Path) -> Db {
    let url = format!("sqlite://{}", dir.join("demo.db").display());
    let db = Db::connect(&DbConfig::new(url)).await.unwrap();
    db.migrate().await.unwrap();
    db
}

async fn secret_store(db: &Db, dir: &std::path::Path) -> SecretStore {
    let repo = SqlSecretRepo::new(db.clone());
    let locator = KekLocator {
        configured: None,
        credentials_dir: None,
        docker_secret: None,
        default_path: KekLocator::default_path_in(dir),
    };
    let loaded = crypto::load_or_create_with(&locator, dir, &repo)
        .await
        .unwrap();
    SecretStore::new(repo, loaded.kek)
}

async fn hosts(db: &Db, owner: &str, clock: DemoClock) -> Vec<HostRef> {
    let mut made = Vec::new();
    for index in 0..super::woven::HOSTS.len() {
        let row = HostRow {
            id: gw_db::new_id(),
            name: super::woven::HOSTS[index].name.to_owned(),
            owner_id: Some(owner.to_owned()),
            enabled: true,
            os: "linux".into(),
            arch: "x86_64".into(),
            woven_version: super::woven::HOSTS[index].woven.to_owned(),
            last_seen_at: None,
            created_at: clock.text(),
        };
        made.push(HostRef {
            id: row.id.clone(),
            index,
        });
        let repo = SqlHostRepo::new(db.clone());
        db.tx(move |tx| Box::pin(async move { repo.create_in(tx, &row).await }))
            .await
            .unwrap();
    }
    made
}

#[tokio::test]
async fn a_seeded_demo_is_complete_and_stays_offline() {
    let dir = tempfile::tempdir().unwrap();
    let db = database(dir.path()).await;
    let clock = DemoClock::current();
    quiet::apply(&db, clock).await.unwrap();
    let (sign_ins, people) = people::create(&db, clock).await.unwrap();
    let hosts = hosts(&db, people.admin(), clock).await;
    let seeding = Seed {
        db: &db,
        clock,
        people: &people,
        hosts: &hosts,
        secrets: Some(secret_store(&db, dir.path()).await),
        data_dir: dir.path(),
    };
    let world = seeding.run().await.unwrap();
    seeding.history(&world.servers).audit().await.unwrap();

    let names = serde_json::to_string(&sign_ins).unwrap();
    assert!(names.contains("casey.quinn") && names.contains("jamie.lee"));
    assert_eq!(world.servers.len(), 8);
    assert!(world.servers.iter().any(|s| s.name == "Survival World"));

    let games: Vec<String> = world.servers.iter().map(|s| s.game_id.clone()).collect();
    let images = StoredImages::load(&db, &games).await.unwrap();
    for server in &world.servers {
        let game = gw_db::repo::games::GameRepo::get(
            &gw_db::repo::games::SqlGameRepo::new(db.clone()),
            &server.game_id,
        )
        .await
        .unwrap();
        for kind in ImageKind::ALL {
            assert!(images.effective(&game, kind).is_some(), "{}", game.name);
        }
        let row = gw_db::repo::game_servers::GameServerRepo::get(
            &gw_db::repo::game_servers::SqlGameServerRepo::new(db.clone()),
            &server.id,
        )
        .await
        .unwrap();
        let column = if server.minecraft {
            SecretColumn::RconPassword
        } else {
            SecretColumn::Password
        };
        let secret = if column == SecretColumn::RconPassword {
            row.rcon_password_secret_id
        } else {
            row.password_secret_id
        };
        assert!(secret.is_some(), "{} has no password", server.name);
    }

    let jobs = SqlJobRunRepo::new(db.clone())
        .list_settings()
        .await
        .unwrap();
    for name in quiet::ONLINE_JOBS {
        assert!(jobs.iter().any(|j| j.job == name && !j.enabled), "{name}");
    }

    let stored = SqlPreferenceRepo::new(db.clone())
        .get(people.admin())
        .await
        .unwrap();
    assert!(Preferences::from_stored(stored.as_deref()).custom_themes[0].is_some());

    let audit = SqlAuditRepo::new(db.clone())
        .query(&AuditQuery {
            limit: 100,
            ..AuditQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(audit.len(), 21);
    let changed = audit
        .iter()
        .find(|row| row.target_id.as_deref() == Some("security.autoblock.threshold"))
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(changed.changes.as_deref().unwrap()).unwrap(),
        serde_json::json!({"value": {"before": 20, "after": 10}})
    );
    assert!(audit.iter().all(|row| row.at < clock.text()));
    db.close().await;
}

#[tokio::test]
async fn demo_jobs_are_one_running_and_one_failed_run() {
    let dir = tempfile::tempdir().unwrap();
    let db = database(dir.path()).await;
    let clock = DemoClock::current();
    let (_, people) = people::create(&db, clock).await.unwrap();

    super::jobs::DemoJobs::new(&db, clock)
        .insert(people.admin())
        .await
        .unwrap();

    let repo = SqlJobRunRepo::new(db.clone());
    let running = repo.last_run("steam.sync").await.unwrap().unwrap();
    assert_eq!(
        (running.outcome.as_str(), running.done, running.total),
        ("running", 46, Some(120))
    );
    assert!(repo.running_without_lease().await.unwrap().is_empty());
    let failed = repo.last_run("catalog.upstream").await.unwrap().unwrap();
    assert_eq!((failed.outcome.as_str(), failed.log_lines), ("failed", 2));
    db.close().await;
}
