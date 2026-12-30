//! What a version check builds, and where it reads a hash, is asked over https only: a redirect
//! to plain http is refused, also to a host that may use it elsewhere.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use gw_common::net::{HostAllowlist, NetClientBuilder, NetError, SharedAllowlist};
use gw_server::auth::hex;
use gw_server::catalog::manual::files::FileStore;
use gw_server::catalog::manual::version_check::{
    CheckError, CheckSetup, Download, Fetcher, Follow, HashFile, VersionCheckConfig,
};
use gw_testkit::pki::TestCa;
use serde_json::{from_value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

use crate::game_files_api::{Reply, reply, serve};

const PACKAGE: &[u8] = b"pretend this is an archive";

/// A plain http server with every file, and an https server that sends each address below
/// `/moved` there and answers the others itself.
struct Vendor {
    https: u16,
    asked_plain: Arc<AtomicUsize>,
    allow: SharedAllowlist,
    ca: TestCa,
}

fn answer(path: &str) -> Reply {
    match path {
        "/v" => reply(json!({"v": "1.0"}).to_string()),
        "/1.0.json" => reply(json!({"url": "https://127.0.0.1/x.zip"}).to_string()),
        "/1.0.sha256" => reply(hex(&Sha256::digest(PACKAGE))),
        _ => reply(PACKAGE),
    }
}

impl Vendor {
    async fn start() -> Self {
        let asked_plain = Arc::new(AtomicUsize::new(0));
        let asked = Arc::clone(&asked_plain);
        let plain = serve(move |_, path| {
            asked.fetch_add(1, Ordering::SeqCst);
            answer(path)
        })
        .await;
        let ca = TestCa::new("Vendor test CA").unwrap();
        let leaf = ca.server(&["127.0.0.1"]).unwrap();
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![leaf.cert.clone()], leaf.key())
            .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let https = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let Ok(mut stream) = acceptor.accept(stream).await else {
                        return;
                    };
                    let mut head = Vec::new();
                    while !head.ends_with(b"\r\n\r\n") {
                        match stream.read_u8().await {
                            Ok(byte) => head.push(byte),
                            Err(_) => return,
                        }
                    }
                    let head = String::from_utf8_lossy(&head).to_string();
                    let path = head.split_whitespace().nth(1).unwrap_or("/");
                    let (status, body) = match path.strip_prefix("/moved") {
                        Some(rest) => {
                            let to = format!("302 X\r\nLocation: http://127.0.0.1:{plain}{rest}");
                            (to, Vec::new())
                        }
                        None => ("200 X".to_owned(), answer(path).body),
                    };
                    let length = body.len();
                    let head = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(&body).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Self {
            https,
            asked_plain,
            allow: SharedAllowlist::new(HostAllowlist::parse(&["127.0.0.1"]).0),
            ca,
        }
    }

    fn at(&self, path: &str) -> String {
        format!("https://127.0.0.1:{}{path}", self.https)
    }

    fn client(&self) -> NetClientBuilder {
        NetClientBuilder::new(self.allow.clone()).trust(self.ca.cert().clone())
    }

    fn fetcher(&self) -> Fetcher {
        Fetcher::with_builder(self.client(), self.allow.clone())
    }

    fn setup(&self, change: impl FnOnce(&mut VersionCheckConfig)) -> CheckSetup {
        let mut config: VersionCheckConfig =
            from_value(json!({"url": self.at("/v"), "version_selector": "$.v"})).unwrap();
        change(&mut config);
        CheckSetup {
            enabled: true,
            auto_fetch: false,
            allowed_download_hosts: vec!["127.0.0.1".to_owned()],
            config,
        }
    }

    fn asked_plain(&self) -> usize {
        self.asked_plain.load(Ordering::SeqCst)
    }
}

#[tokio::test]
async fn a_redirect_from_https_to_http_is_only_followed_where_plain_http_is_allowed() {
    let vendor = Vendor::start().await;
    let url = vendor.at("/moved/v");
    let strict = vendor.client().https_only(true).build().unwrap();
    let refused = strict.get(&url).unwrap().send(1024).await.unwrap_err();
    assert!(matches!(refused, NetError::Blocked(_)), "{refused}");
    assert_eq!(vendor.asked_plain(), 0);
    let lenient = vendor.client().build().unwrap();
    let answer = lenient.get(&url).unwrap().send(1024).await.unwrap();
    assert!(answer.status.is_success());
    assert_eq!(vendor.asked_plain(), 1);
}

#[tokio::test]
async fn a_hash_and_a_built_address_never_come_over_plain_http() {
    let vendor = Vendor::start().await;
    let hash_at = |path: &str| HashFile {
        url_template: vendor.at(path),
    };
    let direct = vendor.setup(|config| {
        config.download_url_template = Some(vendor.at("/{version}.zip"));
        config.hash_file = Some(hash_at("/{version}.sha256"));
    });
    let report = vendor.fetcher().evaluate(&direct).await;
    assert_eq!(report.errors, Vec::<String>::new());
    assert_eq!(report.hash, Some(hex(&Sha256::digest(PACKAGE))));

    let moved_hash = vendor.setup(|config| {
        config.download_url_template = Some(vendor.at("/{version}.zip"));
        config.hash_file = Some(hash_at("/moved/{version}.sha256"));
    });
    let moved_follow = vendor.setup(|config| {
        config.follow = Some(Follow {
            url_template: Some(vendor.at("/moved/{version}.json")),
            ..Follow::default()
        });
        config.download_url_selector = Some("$.url".to_owned());
    });
    for (setup, step) in [(moved_hash, "hash_file:"), (moved_follow, "follow request")] {
        let report = vendor.fetcher().evaluate(&setup).await;
        let [error] = report.errors.as_slice() else {
            panic!("{:?}", report.errors);
        };
        assert!(error.starts_with(step), "{error}");
        assert!(error.contains("only https is allowed"), "{error}");
        assert_eq!(report.hash, None);
    }
    assert_eq!(vendor.asked_plain(), 0);
}

#[tokio::test]
async fn a_built_download_is_not_redirected_to_plain_http() {
    let vendor = Vendor::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::new(dir.path());
    let built = vendor.setup(|config| {
        config.download_url_template = Some(vendor.at("/moved/{version}.zip"));
    });
    // The vendor's own answer named this one, so the host's permission counts.
    let selected = vendor.setup(|config| config.download_url_selector = Some("$.url".to_owned()));
    let download = Download {
        url: Some(vendor.at("/moved/1.0.zip")),
        hash: Some(hex(&Sha256::digest(PACKAGE))),
        ..Download::default()
    };
    let ids = (
        uuid::Uuid::new_v4().to_string(),
        uuid::Uuid::new_v4().to_string(),
    );
    let ids = (ids.0.as_str(), ids.1.as_str());
    let fetcher = vendor.fetcher();
    let refused = fetcher.fetch(&built, &download, &store, 1024, ids).await;
    assert!(
        matches!(refused, Err(CheckError::Net(NetError::Blocked(_)))),
        "{refused:?}"
    );
    assert_eq!(vendor.asked_plain(), 0);
    let stored = fetcher.fetch(&selected, &download, &store, 1024, ids).await;
    assert_eq!(stored.unwrap().size, PACKAGE.len() as u64);
}
