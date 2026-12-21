//! Direct TLS termination: a handshake against a certificate generated at test time.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use gw_server::app::{AppState, serve_listener};
use gw_server::config::{ServerConfig, TlsConfig};
use gw_server::http::tls;
use rustls::pki_types::{CertificateDer, ServerName, pem::PemObject};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsConnector;

fn client_config(cert_pem: &std::path::Path) -> rustls::ClientConfig {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut roots = rustls::RootCertStore::empty();
    for cert in CertificateDer::pem_file_iter(cert_pem).unwrap() {
        roots.add(cert.unwrap()).unwrap();
    }
    rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth()
}

async fn get_over_tls(port: u16, cert_pem: &std::path::Path, path: &str) -> String {
    let tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let connector = TlsConnector::from(Arc::new(client_config(cert_pem)));
    let mut stream = connector
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await
        .unwrap();
    let request = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    let _ = stream.read_to_string(&mut response).await;
    response
}

/// Lives here rather than in the library tests: generating the key is the process's first draw
/// from aws-lc's random generator, and on Windows its CPU jitter entropy start-up can abort the
/// process while the library's CPU-heavy tests run alongside.
#[test]
fn self_signed_certificate_is_created_once_and_reused() {
    tls::install_provider();
    let dir = tempfile::tempdir().unwrap();
    let config = TlsConfig::default();
    tls::server_config(&config, dir.path(), &[]).unwrap();
    let cert = dir.path().join("tls").join("self-signed.crt");
    let first = std::fs::read(&cert).unwrap();
    tls::server_config(&config, dir.path(), &[]).unwrap();
    assert_eq!(first, std::fs::read(&cert).unwrap());
}

#[tokio::test]
async fn serves_https_with_a_generated_certificate() {
    tls::install_provider();
    let data = tempfile::tempdir().unwrap();
    let web = tempfile::tempdir().unwrap();
    std::fs::write(web.path().join("index.html"), "<html>ok</html>").unwrap();

    let mut config = ServerConfig::default();
    config.paths.data_dir = data.path().to_path_buf();
    config.http.web_dir = Some(web.path().to_path_buf());
    config.http.tls = Some(TlsConfig::default());

    let state = AppState::new(config);
    let shutdown = state.shutdown.clone();
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = tcp.local_addr().unwrap().port();
    let server = tokio::spawn(serve_listener(state, tcp));

    let cert = data.path().join("tls").join("self-signed.crt");
    let health = get_over_tls(port, &cert, "/healthz").await;
    assert!(health.starts_with("HTTP/1.1 200"), "{health}");
    let lower = health.to_ascii_lowercase();
    assert!(lower.contains("strict-transport-security: max-age=63072000"));
    assert!(lower.contains("upgrade-insecure-requests"));

    let index = get_over_tls(port, &cert, "/servers/1").await;
    assert!(index.contains("<html>ok</html>"), "{index}");

    shutdown.cancel();
    tokio::time::timeout(std::time::Duration::from_secs(10), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
