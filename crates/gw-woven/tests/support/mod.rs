//! A real in-process server listener and an enrolled Woven identity, shared by the
//! integration tests that run Woven against it.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gw_server::http::tls as server_tls;
use gw_server::woven::hub::WovenHub;
use gw_server::woven::listener::{self, ListenerHandle};
use gw_woven::conn::EnrolledServer;
use gw_woven::conn::client::ConnectionConfig;
use gw_woven::conn::enroll::{Enrollment, Token};
use gw_woven::keystore::{Keystore, Principal};
use tokio::net::TcpListener;

use crate::authz::World;
use crate::woven_support::admin_token;

pub const WAIT: Duration = Duration::from_secs(15);

pub async fn serve_on(world: &World, port: u16) -> ListenerHandle {
    server_tls::install_provider();
    let tcp = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
    listener::start(world.app.state.clone(), tcp).unwrap()
}

pub async fn serve(world: &World) -> (u16, ListenerHandle) {
    let handle = serve_on(world, 0).await;
    (handle.local_addr().port(), handle)
}

pub async fn stop_server(world: &World, handle: ListenerHandle) {
    world.app.state.shutdown.cancel();
    tokio::time::timeout(WAIT, handle.join()).await.unwrap();
}

pub fn hub(world: &World) -> Arc<WovenHub> {
    Arc::clone(world.app.state.woven().unwrap().hub())
}

pub fn fingerprint(world: &World) -> String {
    world
        .app
        .state
        .woven()
        .unwrap()
        .ca()
        .fingerprint()
        .to_owned()
}

pub fn url(port: u16) -> String {
    format!("https://localhost:{port}")
}

pub fn keystore(dir: &Path) -> Arc<Keystore> {
    Arc::new(Keystore::new(dir.join("identity"), Principal::CurrentUser).unwrap())
}

pub async fn enroll(world: &World, port: u16, store: &Keystore) -> EnrolledServer {
    let (token, _) = admin_token(world).await;
    Enrollment::new(&url(port), &fingerprint(world), false)
        .unwrap()
        .run(store, Token::parse(&token).unwrap())
        .await
        .unwrap()
}

/// Connection timings short enough for tests.
pub fn fast(status: PathBuf) -> ConnectionConfig {
    ConnectionConfig {
        backoff_base: Duration::from_millis(100),
        backoff_cap: Duration::from_millis(1600),
        connect_timeout: Duration::from_secs(2),
        welcome_timeout: Duration::from_secs(5),
        status_file: Some(status),
        ..ConnectionConfig::default()
    }
}
