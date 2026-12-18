//! Secrets at rest against a real database: sealing through the store, KEK startup rules and
//! rotation. Runs on SQLite and, when `GW_TEST_PG_URL` is set, on PostgreSQL.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../../gw-db/tests/harness.rs"]
mod harness;

use std::path::Path;
use std::sync::Arc;

use gw_db::repo::secrets::{SecretRepo, SqlSecretRepo};
use gw_server::config::ServerConfig;
use gw_server::crypto::{
    self, CryptoError, KekLocator, KekOrigin, KeySetupError, SecretBinding, SecretStore,
    SecretStoreError,
};
use harness::with_each_backend;
use secrecy::ExposeSecret;

fn locator(config_dir: &Path) -> KekLocator {
    KekLocator {
        configured: None,
        credentials_dir: None,
        docker_secret: None,
        default_path: KekLocator::default_path_in(config_dir),
    }
}

fn value() -> String {
    format!("value-{}", uuid::Uuid::new_v4())
}

/// Assert that `path` has a protected DACL granting full control to `SYSTEM`,
/// `Administrators` and the owner only. `icacls /save` writes SDDL rather than account
/// names, so the check does not depend on the display language.
#[cfg(windows)]
fn assert_owner_only_dacl(path: &Path) {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("acl.txt");
    let status = std::process::Command::new("icacls")
        .arg(path)
        .arg("/save")
        .arg(&out)
        .arg("/q")
        .status()
        .unwrap();
    assert!(status.success(), "icacls failed: {status}");
    let raw = std::fs::read(&out).unwrap();
    let units: Vec<u16> = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    let text = String::from_utf16(&units).unwrap();
    let sddl = text.lines().nth(1).unwrap().trim();
    let (flags, aces) = sddl
        .strip_prefix("D:")
        .and_then(|rest| rest.split_once('('))
        .unwrap();
    assert!(flags.contains('P'), "DACL is not protected: {sddl}");
    let mut aces: Vec<&str> = aces.trim_end_matches(')').split(")(").collect();
    aces.sort_unstable();
    assert_eq!(aces, ["A;;FA;;;BA", "A;;FA;;;OW", "A;;FA;;;SY"], "{sddl}");
}

#[tokio::test(flavor = "multi_thread")]
async fn store_round_trips_and_rejects_another_owner() {
    with_each_backend(|db, _| async move {
        let dir = tempfile::tempdir().unwrap();
        let repo = SqlSecretRepo::new(db.clone());
        let loaded = crypto::load_or_create_with(&locator(dir.path()), dir.path(), &repo)
            .await
            .unwrap();
        let store = SecretStore::new(repo, loaded.kek);

        let owner = SecretBinding::new("servers", "row-1", "rcon_password");
        let plain = value();
        let id = store.seal(&owner, &plain).await.unwrap();
        assert_eq!(
            store.open(&id, &owner).await.unwrap().expose_secret(),
            plain
        );

        let other = SecretBinding::new("servers", "row-2", "rcon_password");
        assert!(matches!(
            store.open(&id, &other).await,
            Err(SecretStoreError::Crypto(CryptoError::BindingMismatch))
        ));

        let row_binding = SecretBinding::new("servers", "row-3", "admin_password");
        let pending = store.seal_row(&row_binding, &plain).unwrap();
        let (tx_store, tx_row) = (store.clone(), pending.clone());
        let rolled_back = db
            .tx(move |tx| {
                Box::pin(async move {
                    tx_store.insert_in(tx, &tx_row).await?;
                    Err::<(), _>(gw_db::DbError::Conflict)
                })
            })
            .await;
        assert!(rolled_back.is_err());
        assert!(
            store.open(&pending.id, &row_binding).await.is_err(),
            "rolled back"
        );
        let (tx_store, tx_row) = (store.clone(), pending.clone());
        db.tx(move |tx| Box::pin(async move { tx_store.insert_in(tx, &tx_row).await }))
            .await
            .unwrap();
        assert_eq!(
            store
                .open(&pending.id, &row_binding)
                .await
                .unwrap()
                .expose_secret(),
            plain
        );
        let (tx_store, tx_id) = (store.clone(), pending.id.clone());
        db.tx(move |tx| Box::pin(async move { tx_store.delete_in(tx, &tx_id).await }))
            .await
            .unwrap();

        store.delete(&id).await.unwrap();
        assert!(matches!(
            store.open(&id, &owner).await,
            Err(SecretStoreError::Db(gw_db::DbError::NotFound))
        ));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn fresh_start_creates_the_kek_in_the_config_dir_and_restart_reuses_it() {
    with_each_backend(|db, _| async move {
        let root = tempfile::tempdir().unwrap();
        let config_dir = root.path().join("config");
        std::fs::create_dir(&config_dir).unwrap();
        let mut config = ServerConfig::default();
        config.paths.data_dir = root.path().join("data");
        let repo = SqlSecretRepo::new(db.clone());

        let first = crypto::load_or_create_kek(&config, &config_dir, &repo)
            .await
            .unwrap();
        assert_eq!(first.origin, None, "generated on first start");
        assert_eq!(first.path, KekLocator::default_path_in(&config_dir));
        assert!(first.path.is_file());
        assert!(!first.path.starts_with(&config.paths.data_dir));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&first.path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o400);
        }
        #[cfg(windows)]
        assert_owner_only_dacl(&first.path);
        let text = std::fs::read_to_string(&first.path).unwrap();
        assert_eq!(
            text.trim_end().len(),
            64,
            "a plain hex key file on every OS"
        );
        assert_eq!(
            repo.active_key_id().await.unwrap().as_deref(),
            Some(first.kek.id())
        );

        let second = crypto::load_or_create_kek(&config, &config_dir, &repo)
            .await
            .unwrap();
        assert_eq!(second.origin, Some(KekOrigin::DefaultFile));
        assert_eq!(second.kek.id(), first.kek.id());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn kek_restored_to_another_host_opens_the_same_secrets() {
    with_each_backend(|db, _| async move {
        let repo = SqlSecretRepo::new(db.clone());
        let old_host = tempfile::tempdir().unwrap();
        let original =
            crypto::load_or_create_with(&locator(old_host.path()), old_host.path(), &repo)
                .await
                .unwrap();
        let store = SecretStore::new(repo.clone(), Arc::clone(&original.kek));
        let binding = SecretBinding::new("servers", "row-1", "rcon_password");
        let plain = value();
        let id = store.seal(&binding, &plain).await.unwrap();

        // A restore writes the backed-up bytes into the new host's config directory; nothing
        // in the file ties it to the machine or account that created it.
        let backup = std::fs::read(&original.path).unwrap();
        drop(old_host);
        let new_host = tempfile::tempdir().unwrap();
        let restored_path = KekLocator::default_path_in(new_host.path());
        std::fs::write(&restored_path, &backup).unwrap();

        let restored =
            crypto::load_or_create_with(&locator(new_host.path()), new_host.path(), &repo)
                .await
                .unwrap();
        assert_eq!(restored.origin, Some(KekOrigin::DefaultFile));
        assert_eq!(restored.path, restored_path);
        assert_eq!(restored.kek.id(), original.kek.id());
        let reopened = SecretStore::new(repo, restored.kek);
        assert_eq!(
            reopened.open(&id, &binding).await.unwrap().expose_secret(),
            plain
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unwritable_default_location_refuses_with_the_init_kek_command() {
    with_each_backend(|db, _| async move {
        let root = tempfile::tempdir().unwrap();
        // A regular file where the config directory should be makes creation fail for any
        // user, including root.
        let blocker = root.path().join("not-a-dir");
        std::fs::write(&blocker, "x").unwrap();
        let repo = SqlSecretRepo::new(db.clone());
        let err = crypto::load_or_create_with(&locator(&blocker), root.path(), &repo)
            .await
            .unwrap_err();
        assert!(matches!(err, KeySetupError::CannotCreate { .. }), "{err}");
        let message = err.to_string();
        let target = KekLocator::default_path_in(&blocker);
        assert!(
            message.contains(&format!(
                "gw-server secrets init-kek --out {}",
                target.display()
            )),
            "{message}"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn lost_or_wrong_kek_is_refused_when_secrets_exist() {
    with_each_backend(|db, _| async move {
        let dir = tempfile::tempdir().unwrap();
        let repo = SqlSecretRepo::new(db.clone());
        let loc = locator(dir.path());
        let loaded = crypto::load_or_create_with(&loc, dir.path(), &repo)
            .await
            .unwrap();
        let store = SecretStore::new(repo.clone(), loaded.kek);
        store
            .seal(&SecretBinding::new("t", "r", "c"), &value())
            .await
            .unwrap();

        std::fs::remove_file(&loaded.path).unwrap();
        let lost = crypto::load_or_create_with(&loc, dir.path(), &repo)
            .await
            .unwrap_err();
        assert!(
            matches!(lost, KeySetupError::Lost { count: 1, .. }),
            "{lost}"
        );
        assert!(
            !loaded.path.exists(),
            "a lost KEK is never silently replaced"
        );

        crypto::kek::generate(&loaded.path).unwrap();
        let wrong = crypto::load_or_create_with(&loc, dir.path(), &repo)
            .await
            .unwrap_err();
        assert!(
            matches!(wrong, KeySetupError::Mismatch { count: 1, .. }),
            "{wrong}"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn rotation_keeps_every_secret_readable_and_changes_key_id() {
    with_each_backend(|db, _| async move {
        let dir = tempfile::tempdir().unwrap();
        let repo = SqlSecretRepo::new(db.clone());
        let loc = locator(dir.path());
        let old = crypto::load_or_create_with(&loc, dir.path(), &repo)
            .await
            .unwrap();
        let store = SecretStore::new(repo.clone(), Arc::clone(&old.kek));
        let mut sealed = Vec::new();
        for i in 0..3 {
            let row = format!("row-{i}");
            let plain = value();
            let id = store
                .seal(&SecretBinding::new("servers", &row, "password"), &plain)
                .await
                .unwrap();
            sealed.push((id, row, plain));
        }

        let new_path = dir.path().join("kek.new");
        let new = Arc::new(crypto::kek::generate(&new_path).unwrap());
        assert!(matches!(
            crypto::rotate_kek(&db, Arc::clone(&old.kek), Arc::clone(&old.kek)).await,
            Err(KeySetupError::SameKey)
        ));
        let count = crypto::rotate_kek(&db, Arc::clone(&old.kek), Arc::clone(&new))
            .await
            .unwrap();
        assert_eq!(count, 3);
        assert_eq!(
            repo.active_key_id().await.unwrap().as_deref(),
            Some(new.id())
        );
        assert_eq!(repo.count_not_wrapped_by(new.id()).await.unwrap(), 0);

        let rotated = SecretStore::new(repo.clone(), Arc::clone(&new));
        for (id, row, plain) in &sealed {
            let binding = SecretBinding::new("servers", row, "password");
            assert_eq!(repo.get(id).await.unwrap().key_id, new.id());
            assert_eq!(
                rotated.open(id, &binding).await.unwrap().expose_secret(),
                plain
            );
            assert!(matches!(
                store.open(id, &binding).await,
                Err(SecretStoreError::Crypto(CryptoError::KeyMismatch { .. }))
            ));
        }

        // Rotating again from the retired key fails without changing anything.
        let third = Arc::new(crypto::kek::generate(&dir.path().join("kek.third")).unwrap());
        assert!(matches!(
            crypto::rotate_kek(&db, Arc::clone(&old.kek), third).await,
            Err(KeySetupError::Rewrap { .. })
        ));
        assert_eq!(
            repo.active_key_id().await.unwrap().as_deref(),
            Some(new.id())
        );
    })
    .await;
}
