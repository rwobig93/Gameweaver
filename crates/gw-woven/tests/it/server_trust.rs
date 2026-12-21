//! Woven's trust in the listener it dials: a rogue TLS server presenting certificates that do
//! not chain to the pinned CA is refused during the handshake, both at enrollment (the
//! `--ca-sha256` pin) and on later sessions (the stored CA bundle), and nothing is sent to it.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use gw_testkit::pki::{Leaf, TestCa};
use gw_woven::conn::ServerUrl;
use gw_woven::conn::enroll::{EnrollError, Enrollment, Token};
use gw_woven::conn::tls::{self, ConnectError};
use gw_woven::keystore::{Keystore, KeystoreStatus, Principal};
use rustls::pki_types::CertificateDer;
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;
use uuid::Uuid;

const LIMIT: Duration = Duration::from_secs(5);

/// What a rogue server saw.
#[derive(Debug, Default)]
struct Seen {
    /// TLS handshakes the client completed.
    handshakes: usize,
    /// Application bytes the client sent after a handshake.
    bytes: usize,
}

/// A TLS 1.3 server on 127.0.0.1 presenting `chain`, recording what clients do.
struct Rogue {
    port: u16,
    seen: Arc<Mutex<Seen>>,
    task: JoinHandle<()>,
}

impl Rogue {
    async fn start(chain: Vec<CertificateDer<'static>>, leaf: &Leaf) -> Self {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let mut config = rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(chain, leaf.key())
            .unwrap();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = tcp.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Seen::default()));
        let record = Arc::clone(&seen);
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = tcp.accept().await else {
                    continue;
                };
                let (acceptor, record) = (acceptor.clone(), Arc::clone(&record));
                tokio::spawn(async move {
                    let Ok(mut tls) = acceptor.accept(stream).await else {
                        return;
                    };
                    record.lock().unwrap().handshakes += 1;
                    let mut buf = vec![0; 4096];
                    while let Ok(Ok(n)) = tokio::time::timeout(LIMIT, tls.read(&mut buf)).await
                        && n > 0
                    {
                        record.lock().unwrap().bytes += n;
                    }
                });
            }
        });
        Self { port, seen, task }
    }

    fn url(&self) -> String {
        format!("https://localhost:{}", self.port)
    }

    fn server(&self) -> ServerUrl {
        ServerUrl::parse(&self.url()).unwrap()
    }

    fn handshakes(&self) -> usize {
        self.seen.lock().unwrap().handshakes
    }

    fn bytes(&self) -> usize {
        self.seen.lock().unwrap().bytes
    }
}

impl Drop for Rogue {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Certificates a rogue server could present instead of the listener's, each with the reason
/// it must fail. The pinned CA's own certificate is public, so an impostor can put it in its
/// chain.
fn impostors(pinned: &TestCa) -> Vec<(&'static str, Vec<CertificateDer<'static>>, Leaf)> {
    // Same name as the real CA, different key.
    let rogue = TestCa::new("Gameweaver Woven CA").unwrap();
    let from_rogue = rogue.server(&["localhost"]).unwrap();
    let wrong_name = pinned.server(&["panel.example.net"]).unwrap();
    vec![
        (
            "a rogue leaf next to the real CA certificate",
            vec![from_rogue.cert.clone(), pinned.cert().clone()],
            from_rogue.clone(),
        ),
        (
            "a rogue CA with the real CA's name",
            vec![from_rogue.cert.clone(), rogue.cert().clone()],
            from_rogue,
        ),
        (
            "a leaf of the real CA for another name",
            vec![wrong_name.cert.clone(), pinned.cert().clone()],
            wrong_name,
        ),
    ]
}

fn install_provider() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

#[tokio::test(flavor = "multi_thread")]
async fn enrollment_refuses_a_listener_that_does_not_chain_to_the_pinned_ca() {
    install_provider();
    let pinned = TestCa::new("Gameweaver Woven CA").unwrap();
    let pin = tls::spki_sha256(pinned.cert()).unwrap();
    let enrollment = || Arc::new(tls::enrollment_config(&pin).unwrap());

    // The genuine listener chain passes, so the refusals below come from the chain alone.
    let genuine = pinned.server(&["localhost"]).unwrap();
    let server = Rogue::start(vec![genuine.cert.clone(), pinned.cert().clone()], &genuine).await;
    tls::connect(&server.server(), enrollment(), LIMIT)
        .await
        .unwrap();

    for (case, chain, leaf) in impostors(&pinned) {
        let rogue = Rogue::start(chain, &leaf).await;
        let error = tls::connect(&rogue.server(), enrollment(), LIMIT)
            .await
            .expect_err(case);
        assert!(matches!(error, ConnectError::Tls { .. }), "{case}: {error}");
        assert_eq!(rogue.handshakes(), 0, "{case}");

        // The full enrollment stops at the handshake: the token never leaves the host.
        let dir = tempfile::tempdir().unwrap();
        let store = Keystore::new(dir.path().join("identity"), Principal::CurrentUser).unwrap();
        let token = Uuid::new_v4().simple().to_string().repeat(2);
        let error = Enrollment::new(&rogue.url(), &pin, false)
            .unwrap()
            .run(&store, Token::parse(&token).unwrap())
            .await
            .expect_err(case);
        assert!(
            matches!(error, EnrollError::Unreachable(_)),
            "{case}: {error}"
        );
        assert_eq!((rogue.handshakes(), rogue.bytes()), (0, 0), "{case}");
        assert_eq!(
            store.status().unwrap(),
            KeystoreStatus::NotEnrolled,
            "{case}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn sessions_refuse_a_listener_outside_the_stored_bundle() {
    install_provider();
    let pinned = TestCa::new("Gameweaver Woven CA").unwrap();
    let client = pinned.client(&Uuid::new_v4().to_string()).unwrap();
    let session = || {
        Arc::new(
            tls::session_config(
                std::slice::from_ref(pinned.cert()),
                client.cert.clone(),
                client.key(),
            )
            .unwrap(),
        )
    };

    let genuine = pinned.server(&["localhost"]).unwrap();
    let server = Rogue::start(vec![genuine.cert.clone(), pinned.cert().clone()], &genuine).await;
    tls::connect(&server.server(), session(), LIMIT)
        .await
        .unwrap();

    for (case, chain, leaf) in impostors(&pinned) {
        let rogue = Rogue::start(chain, &leaf).await;
        let error = tls::connect(&rogue.server(), session(), LIMIT)
            .await
            .expect_err(case);
        assert!(matches!(error, ConnectError::Tls { .. }), "{case}: {error}");
        assert_eq!((rogue.handshakes(), rogue.bytes()), (0, 0), "{case}");
    }
}
