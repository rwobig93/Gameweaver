//! One table over every route of the Woven listener, called over real TLS with no client
//! certificate, another host's certificate and the right host's certificate.
//!
//! The table lists the router's paths and the test fails when the listener serves a path the
//! table does not name, so a new Woven route cannot ship without rows here.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{authz, harness, woven_support};

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::http::StatusCode;
use gw_protocol::files::TRANSFER_PATH;
use gw_protocol::listener::{ENROLL_PATH, INSTALL_PS1_PATH, INSTALL_SH_PATH, RENEW_PATH, WS_PATH};
use gw_protocol::steam::STEAM_SOURCE_PATH;
use gw_server::http::tls;
use gw_server::servers::files::Staged;
use gw_server::woven::downloads::FILES_PATH;
use gw_server::woven::install::INSTALL_FILES_PATH;
use gw_server::woven::listener::{self, ListenerHandle};
use gw_server::woven::updates::UPDATES_PATH;
use harness::with_each_backend;
use rcgen::{CertificateParams, KeyPair, PKCS_ECDSA_P256_SHA256};
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsConnector;
use uuid::Uuid;
use woven_support::{admin_token, enroll_body, leaf, provider, rig, roots, woven};

const WAIT: Duration = Duration::from_secs(10);

/// A host enrolled through the enroll route, with its key.
struct Enrolled {
    host_id: String,
    cert: CertificateDer<'static>,
    key: Vec<u8>,
    roots: Arc<RootCertStore>,
}

async fn enroll(world: &authz::World, ip: u8) -> Enrolled {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let csr = CertificateParams::default()
        .serialize_request(&key)
        .unwrap()
        .pem()
        .unwrap();
    let (token, _) = admin_token(world).await;
    let reply = woven(world, ENROLL_PATH, &enroll_body(&token, &csr), ip, None).await;
    assert_eq!(reply.status, StatusCode::OK, "{reply:?}");
    Enrolled {
        host_id: reply.body["host_id"].as_str().unwrap().to_owned(),
        cert: leaf(reply.body["cert_pem"].as_str().unwrap()),
        key: key.serialize_der(),
        roots: roots(reply.body["ca_bundle_pem"].as_str().unwrap()),
    }
}

/// What a client presents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Presents {
    /// No client certificate.
    Nothing,
    /// The certificate of a host the request does not concern.
    OtherHost,
    /// The certificate of the host the request concerns.
    OwnHost,
}

/// One route of the listener: what each client gets.
struct Row {
    /// The route as the router matches it.
    pattern: &'static str,
    method: &'static str,
    /// The concrete path to request.
    path: String,
    body: Option<Value>,
    /// Accepted statuses when no certificate, another host's and the right host's is presented.
    nothing: &'static [u16],
    other: &'static [u16],
    own: &'static [u16],
}

fn rows(transfer: Uuid, unknown: Uuid) -> Vec<Row> {
    let uuid = unknown.hyphenated().to_string();
    let transfer_path = TRANSFER_PATH.replace("{transfer_id}", &transfer.hyphenated().to_string());
    let unknown_transfer = TRANSFER_PATH.replace("{transfer_id}", &uuid);
    let token = ["x"; 64].concat();
    let refused: &[u16] = &[401];
    vec![
        Row {
            pattern: WS_PATH,
            method: "GET",
            path: WS_PATH.into(),
            body: None,
            nothing: refused,
            // A certificate is admitted, and a plain request is not an upgrade.
            other: &[400, 426],
            own: &[400, 426],
        },
        // Enrollment and renewal-less routes are gated by a token, not a certificate.
        Row {
            pattern: ENROLL_PATH,
            method: "POST",
            path: ENROLL_PATH.into(),
            body: Some(enroll_body(&token, &woven_support::csr())),
            nothing: refused,
            other: refused,
            own: refused,
        },
        Row {
            pattern: RENEW_PATH,
            method: "POST",
            path: RENEW_PATH.into(),
            body: Some(json!({})),
            nothing: refused,
            other: &[400, 422],
            own: &[400, 422],
        },
        Row {
            pattern: FILES_PATH,
            method: "GET",
            path: FILES_PATH.replace("{file_id}", &uuid),
            body: None,
            nothing: refused,
            other: &[403, 404],
            own: &[403, 404],
        },
        Row {
            pattern: INSTALL_FILES_PATH,
            method: "GET",
            path: INSTALL_FILES_PATH.replace("{name}", "woven-bundle.json"),
            body: None,
            nothing: refused,
            // Gated by the enrollment token, which none of these carries.
            other: refused,
            own: refused,
        },
        // The install scripts are public; this world has no verified bundle to serve them from.
        Row {
            pattern: INSTALL_SH_PATH,
            method: "GET",
            path: INSTALL_SH_PATH.into(),
            body: None,
            nothing: &[503],
            other: &[503],
            own: &[503],
        },
        Row {
            pattern: INSTALL_PS1_PATH,
            method: "GET",
            path: INSTALL_PS1_PATH.into(),
            body: None,
            nothing: &[503],
            other: &[503],
            own: &[503],
        },
        Row {
            pattern: UPDATES_PATH,
            method: "GET",
            path: UPDATES_PATH
                .replace("{version}", "1.0.0")
                .replace("{artifact_key}", "linux-x86_64"),
            body: None,
            // Every refusal looks like a missing update.
            nothing: &[404],
            other: &[404],
            own: &[404],
        },
        Row {
            pattern: STEAM_SOURCE_PATH,
            method: "POST",
            path: STEAM_SOURCE_PATH.into(),
            body: Some(json!({ "command_id": uuid })),
            nothing: refused,
            other: &[403],
            own: &[403],
        },
        // A transfer staged for the right host: another host sees nothing.
        Row {
            pattern: TRANSFER_PATH,
            method: "GET",
            path: transfer_path,
            body: None,
            nothing: refused,
            other: &[404],
            own: &[200],
        },
        Row {
            pattern: TRANSFER_PATH,
            method: "GET",
            path: unknown_transfer.clone(),
            body: None,
            nothing: refused,
            other: &[404],
            own: &[404],
        },
        Row {
            pattern: TRANSFER_PATH,
            method: "PUT",
            path: format!("{unknown_transfer}?offset=0&size=0&modified_at=0&eof=true"),
            body: Some(Value::Null),
            nothing: refused,
            other: &[404],
            own: &[404],
        },
    ]
}

fn client_config(roots: &Arc<RootCertStore>, identity: Option<&Enrolled>) -> rustls::ClientConfig {
    let builder = rustls::ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_root_certificates(Arc::clone(roots));
    match identity {
        Some(host) => builder
            .with_client_auth_cert(
                vec![host.cert.clone()],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(host.key.clone())),
            )
            .unwrap(),
        None => builder.with_no_client_auth(),
    }
}

/// Send one request over TLS and return the status.
async fn status_of(port: u16, config: rustls::ClientConfig, row: &Row) -> u16 {
    let tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let mut stream = TlsConnector::from(Arc::new(config))
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await
        .unwrap();
    let body = match &row.body {
        Some(json) if !json.is_null() => json.to_string().into_bytes(),
        _ => Vec::new(),
    };
    let request = format!(
        "{} {} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        row.method,
        row.path,
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    stream.write_all(&body).await.unwrap();
    let mut response = Vec::new();
    let _ = tokio::time::timeout(WAIT, stream.read_to_end(&mut response)).await;
    let text = String::from_utf8_lossy(&response);
    text.split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or_else(|| panic!("no status line for {} {}: {text}", row.method, row.path))
}

async fn serve(world: &authz::World) -> (u16, ListenerHandle) {
    tls::install_provider();
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let handle = listener::start(world.app.state.clone(), tcp).unwrap();
    (handle.local_addr().port(), handle)
}

#[tokio::test(flavor = "multi_thread")]
async fn every_woven_listener_route_checks_the_client_certificate() {
    with_each_backend(|db, _| async move {
        let (mut world, _) = rig(db).await;
        world.app.state = gw_server::servers::start(world.app.state.clone()).unwrap();
        let own = enroll(&world, 1).await;
        let other = enroll(&world, 2).await;
        let transfer = world
            .app
            .state
            .servers()
            .unwrap()
            .files
            .open_inbound(&own.host_id, Staged::Memory(Bytes::from_static(b"content")))
            .unwrap();
        let rows = rows(transfer.id(), Uuid::new_v4());

        let served = authz::router_paths(&listener::router(world.app.state.clone()));
        let listed: BTreeSet<String> = rows.iter().map(|r| r.pattern.to_owned()).collect();
        assert!(served.contains(WS_PATH), "could not read the listener's paths: {served:?}");
        assert_eq!(
            served, listed,
            "the Woven listener serves routes the table does not name, or the table names routes it does not serve"
        );

        let (port, handle) = serve(&world).await;
        let mut failures = Vec::new();
        for row in &rows {
            for (presents, accepted) in [
                (Presents::Nothing, row.nothing),
                (Presents::OtherHost, row.other),
                (Presents::OwnHost, row.own),
            ] {
                let identity = match presents {
                    Presents::Nothing => None,
                    Presents::OtherHost => Some(&other),
                    Presents::OwnHost => Some(&own),
                };
                let status = status_of(port, client_config(&own.roots, identity), row).await;
                if !accepted.contains(&status) {
                    failures.push(format!(
                        "{} {} with {presents:?}: got {status}, accepted {accepted:?}",
                        row.method, row.path
                    ));
                }
            }
        }
        world.app.state.shutdown.cancel();
        tokio::time::timeout(WAIT, handle.join()).await.unwrap();
        assert!(failures.is_empty(), "{failures:#?}");
    })
    .await;
}
