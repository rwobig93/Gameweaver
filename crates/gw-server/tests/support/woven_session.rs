//! The server side of the fake Woven in `gw_testkit::fake_woven`: start and stop the real
//! Woven listener of a test world, and enroll hosts through the enroll route so the fake can
//! connect with their client certificates.
//!
//! Include it after the auth, authz, harness and Woven support modules:
//!
//! ```ignore
//! #[path = "support/woven_session.rs"]
//! mod woven_session;
//! ```
#![allow(
    dead_code,
    unused_imports,
    unreachable_pub,
    clippy::unwrap_used,
    clippy::expect_used
)]

use std::ops::Deref;

use gw_server::http::tls;
use gw_server::woven::enroll::ENROLL_PATH;
use gw_server::woven::listener::{self, ListenerHandle};
use gw_testkit::fake_woven::Credentials;
pub use gw_testkit::fake_woven::{FakeWoven, WAIT, hello};
use gw_testkit::pki::Leaf;
use rcgen::{CertificateParams, KeyPair, PKCS_ECDSA_P256_SHA256};
use tokio::net::TcpListener;

use crate::authz::World;
use crate::woven_support::{admin_token, enroll_body, leaf, woven};

/// Start the Woven listener of `world` on 127.0.0.1; returns its port.
pub async fn serve(world: &World) -> (u16, ListenerHandle) {
    tls::install_provider();
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let handle = listener::start(world.app.state.clone(), tcp).unwrap();
    (handle.local_addr().port(), handle)
}

/// Stop the listener of `world`.
pub async fn stop(world: &World, handle: ListenerHandle) {
    world.app.state.shutdown.cancel();
    tokio::time::timeout(WAIT, handle.join()).await.unwrap();
}

/// A host enrolled through the enroll route, with its key and trust bundle. It derefs to the
/// [`Credentials`] the fake connects with.
pub struct Identity {
    pub host_id: String,
    credentials: Credentials,
}

impl Deref for Identity {
    type Target = Credentials;

    fn deref(&self) -> &Credentials {
        &self.credentials
    }
}

impl Identity {
    /// Enroll a new host from client address `ip` with a fresh Admin token.
    pub async fn enroll(world: &World, ip: u8) -> Self {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let csr = CertificateParams::default()
            .serialize_request(&key)
            .unwrap()
            .pem()
            .unwrap();
        let (token, _) = admin_token(world).await;
        let reply = woven(world, ENROLL_PATH, &enroll_body(&token, &csr), ip, None).await;
        assert!(reply.status.is_success(), "{reply:?}");
        let client = Leaf::from_parts(
            leaf(reply.body["cert_pem"].as_str().unwrap()),
            key.serialize_der(),
        );
        Self {
            host_id: reply.body["host_id"].as_str().unwrap().to_owned(),
            credentials: Credentials::from_bundle_pem(
                reply.body["ca_bundle_pem"].as_str().unwrap(),
            )
            .with_client(client),
        }
    }
}
