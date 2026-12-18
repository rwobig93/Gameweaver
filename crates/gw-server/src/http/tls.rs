//! TLS termination for browsers: certificate loading, a generated self-signed fallback and an
//! accept loop that performs handshakes off the serve loop.
//!
//! The crypto provider is aws-lc-rs and is always passed to rustls explicitly.

use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use axum::serve::Listener;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, mpsc};
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;

use crate::config::TlsConfig;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_PENDING_HANDSHAKES: usize = 256;
const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_secs(1);
const SELF_SIGNED_DIR: &str = "tls";
const SELF_SIGNED_CERT: &str = "self-signed.crt";
const SELF_SIGNED_KEY: &str = "self-signed.key";

/// Install aws-lc-rs as the process default provider; a no-op when one is already installed.
pub fn install_provider() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

/// Build the rustls server config (TLS 1.2 and 1.3, HTTP/1.1 ALPN) from `tls`.
///
/// Without configured files, a self-signed certificate valid for `localhost`, the loopback
/// addresses and `extra_names` is created under `data_dir` on first use and reused afterwards.
pub fn server_config(
    tls: &TlsConfig,
    data_dir: &Path,
    extra_names: &[String],
) -> Result<Arc<rustls::ServerConfig>> {
    let (chain, key) = match (&tls.cert_file, &tls.key_file) {
        (Some(cert), Some(key)) => load_pem(cert, key)?,
        _ => self_signed(data_dir, extra_names)?,
    };
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .context("selecting TLS protocol versions")?
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .context("certificate and key do not match or are unusable")?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

fn load_pem(
    cert_file: &Path,
    key_file: &Path,
) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)> {
    let chain = CertificateDer::pem_file_iter(cert_file)
        .with_context(|| format!("cannot read http.tls.cert_file {}", cert_file.display()))?
        .collect::<Result<Vec<_>, _>>()
        .with_context(|| format!("invalid certificate PEM in {}", cert_file.display()))?;
    if chain.is_empty() {
        bail!("no certificate found in {}", cert_file.display());
    }
    let key = PrivateKeyDer::from_pem_file(key_file)
        .with_context(|| format!("cannot read http.tls.key_file {}", key_file.display()))?;
    Ok((chain, key))
}

fn self_signed(
    data_dir: &Path,
    extra_names: &[String],
) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)> {
    let dir = data_dir.join(SELF_SIGNED_DIR);
    let cert_path = dir.join(SELF_SIGNED_CERT);
    let key_path = dir.join(SELF_SIGNED_KEY);
    if cert_path.is_file() && key_path.is_file() {
        return load_pem(&cert_path, &key_path);
    }
    let mut names: Vec<String> = ["localhost", "127.0.0.1", "::1"].map(str::to_owned).into();
    for name in extra_names {
        if !names.contains(name) {
            names.push(name.clone());
        }
    }
    let certified = KeygenThread::run(move || rcgen::generate_simple_self_signed(names))?
        .context("generating a self-signed certificate")?;
    std::fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    write_private(&key_path, certified.signing_key.serialize_pem().as_bytes())?;
    std::fs::write(&cert_path, certified.cert.pem())
        .with_context(|| format!("cannot write {}", cert_path.display()))?;
    tracing::warn!(
        cert = %cert_path.display(),
        "generated a self-signed TLS certificate; browsers will warn until it is replaced via http.tls.cert_file and key_file"
    );
    load_pem(&cert_path, &key_path)
}

type KeygenJob = Box<dyn FnOnce() + Send>;

/// One thread, alive until the process exits, that runs work drawing from aws-lc's random
/// generator outside TLS handshakes.
///
/// aws-lc keeps generator state per thread. On Windows a thread that used it can abort the
/// process (`0xC0000409`) when it exits while other threads exit or the process shuts down
/// (see aws/aws-lc#3818), and callers such as test threads or tokio's blocking pool exit at
/// arbitrary times. This thread never exits, so its state is only torn down with the process.
struct KeygenThread;

impl KeygenThread {
    /// Run `work` on the keygen thread and wait for its result.
    fn run<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T> {
        static JOBS: OnceLock<Option<std_mpsc::Sender<KeygenJob>>> = OnceLock::new();
        let jobs = JOBS
            .get_or_init(|| {
                let (sender, receiver) = std_mpsc::channel::<KeygenJob>();
                std::thread::Builder::new()
                    .name("gw-keygen".into())
                    .spawn(move || {
                        // A panicking job drops its reply sender; the thread keeps serving.
                        for job in receiver {
                            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
                        }
                    })
                    .ok()
                    .map(|_| sender)
            })
            .as_ref()
            .context("cannot start the key generation thread")?;
        let (reply, result) = std_mpsc::sync_channel(1);
        jobs.send(Box::new(move || {
            let _ = reply.send(work());
        }))
        .map_err(|_| anyhow::anyhow!("the key generation thread stopped"))?;
        result
            .recv()
            .map_err(|_| anyhow::anyhow!("key generation failed"))
    }
}

/// Write a secret file readable only by its owner where the platform supports modes.
fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .with_context(|| format!("cannot create {}", path.display()))?;
    file.write_all(bytes)
        .with_context(|| format!("cannot write {}", path.display()))
}

/// Host names for the self-signed certificate taken from the public URL.
pub fn names_from_public_url(public_url: Option<&str>) -> Vec<String> {
    let Some(rest) = public_url.and_then(|u| u.split_once("://")).map(|(_, r)| r) else {
        return Vec::new();
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""),
        None => authority.split(':').next().unwrap_or(""),
    };
    let valid = !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':'));
    if valid {
        vec![host.to_owned()]
    } else {
        Vec::new()
    }
}

/// A [`Listener`] that completes TLS handshakes in background tasks and yields established
/// streams; failed or slow handshakes never block other connections.
#[derive(Debug)]
pub struct TlsListener {
    accepted: mpsc::Receiver<(TlsStream<TcpStream>, SocketAddr)>,
    local: SocketAddr,
    task: JoinHandle<()>,
}

impl TlsListener {
    /// Start accepting on `tcp` with `config`.
    pub fn new(tcp: TcpListener, config: Arc<rustls::ServerConfig>) -> io::Result<Self> {
        let local = tcp.local_addr()?;
        let (tx, accepted) = mpsc::channel(64);
        let task = tokio::spawn(accept_loop(tcp, TlsAcceptor::from(config), tx));
        Ok(Self {
            accepted,
            local,
            task,
        })
    }
}

impl Drop for TlsListener {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Listener for TlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.accepted.recv().await {
            Some(connection) => connection,
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        Ok(self.local)
    }
}

async fn accept_loop(
    tcp: TcpListener,
    acceptor: TlsAcceptor,
    tx: mpsc::Sender<(TlsStream<TcpStream>, SocketAddr)>,
) {
    let slots = Arc::new(Semaphore::new(MAX_PENDING_HANDSHAKES));
    loop {
        let (stream, peer) = match tcp.accept().await {
            Ok(accepted) => accepted,
            Err(error) => {
                tracing::warn!(%error, "tcp accept failed");
                tokio::time::sleep(ACCEPT_ERROR_BACKOFF).await;
                continue;
            }
        };
        let Ok(permit) = Arc::clone(&slots).try_acquire_owned() else {
            tracing::debug!(%peer, "dropping connection: too many pending TLS handshakes");
            continue;
        };
        let acceptor = acceptor.clone();
        let tx = tx.clone();
        tokio::spawn(async move {
            match tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
                Ok(Ok(tls)) => {
                    drop(permit);
                    let _ = tx.send((tls, peer)).await;
                }
                Ok(Err(error)) => tracing::debug!(%peer, %error, "TLS handshake failed"),
                Err(_) => tracing::debug!(%peer, "TLS handshake timed out"),
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_come_from_the_public_url_host() {
        assert_eq!(
            names_from_public_url(Some("https://gw.example.com:8443/x")),
            ["gw.example.com"]
        );
        assert_eq!(names_from_public_url(Some("https://[::1]:8443")), ["::1"]);
        assert_eq!(
            names_from_public_url(Some("https://a b")),
            Vec::<String>::new()
        );
        assert_eq!(names_from_public_url(None), Vec::<String>::new());
    }

    #[test]
    fn missing_certificate_file_is_an_error() {
        install_provider();
        let dir = tempfile::tempdir().unwrap();
        let config = TlsConfig {
            cert_file: Some(dir.path().join("no.crt")),
            key_file: Some(dir.path().join("no.key")),
        };
        assert!(server_config(&config, dir.path(), &[]).is_err());
    }
}
