//! Log output of the secrets layer. It needs a process of its own, as nextest gives each test,
//! because the global callsite interest cache makes a thread-local subscriber unreliable when other
//! tests run in the same process.
#![allow(clippy::unwrap_used)]

use std::io::Write;
use std::sync::{Arc, Mutex};

use gw_db::repo::secrets::SqlSecretRepo;
use gw_db::{Db, DbConfig};
use gw_server::crypto::{self, KekLocator, SecretBinding, SecretStore};

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Capture {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

#[tokio::test]
async fn kek_warnings_are_logged_without_key_material_or_ciphertext() {
    crate::process::require_own_process();
    let capture = Capture::default();
    let sink = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || sink.clone())
        .with_max_level(tracing::Level::TRACE)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    std::fs::create_dir(&data).unwrap();
    let url = format!("sqlite://{}", data.join("gw.db").display());
    let db = Db::connect(&DbConfig::new(url)).await.unwrap();
    db.migrate().await.unwrap();
    let repo = SqlSecretRepo::new(db.clone());

    // A KEK configured inside the data directory is generated there, with a warning.
    let inside = data.join("kek");
    let locator = KekLocator {
        configured: Some(inside.clone()),
        credentials_dir: None,
        docker_secret: None,
        default_path: KekLocator::default_path_in(root.path()),
    };
    let loaded = crypto::load_or_create_with(&locator, &data, &repo)
        .await
        .unwrap();
    let logs = capture.text();
    assert!(
        logs.contains("generated a new key-encryption key"),
        "{logs}"
    );
    assert!(logs.contains("back it up"), "{logs}");
    assert!(logs.contains("is inside the data directory"), "{logs}");

    let store = SecretStore::new(repo, loaded.kek);
    let plain = format!("value-{}", uuid::Uuid::new_v4());
    let id = store
        .seal(&SecretBinding::new("servers", "row-1", "password"), &plain)
        .await
        .unwrap();
    assert!(
        store
            .open(&id, &SecretBinding::new("servers", "row-2", "password"))
            .await
            .is_err()
    );
    let logs = capture.text();
    assert!(logs.contains("secret failed to decrypt"), "{logs}");
    assert!(logs.contains(&id), "{logs}");

    let key_hex = crypto::kek::read_material(&inside).unwrap().to_hex();
    assert!(!logs.contains(&key_hex[..16]), "log leaked key material");
    assert!(!logs.contains(&plain), "log leaked the secret value");
    db.close().await;
}
