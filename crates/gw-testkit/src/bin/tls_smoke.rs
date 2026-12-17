//! Toolchain smoke test for the release targets.
//!
//! Pins the aws-lc-rs crypto provider, generates a throwaway CA with a server and a client
//! certificate, completes an in-process mutual TLS 1.3 handshake over an in-memory pipe,
//! checks that a client without a certificate is rejected, and opens an in-memory SQLite
//! database from the bundled library. Exits 0 when every check passes, 1 otherwise.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose,
};
use rustls::crypto::{CryptoProvider, aws_lc_rs};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use rustls::server::WebPkiClientVerifier;
use rustls::version::TLS13;
use rustls::{ClientConfig, NamedGroup, ProtocolVersion, RootCertStore, ServerConfig};
use sqlx::Connection;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};
use tokio_rustls::{TlsAcceptor, TlsConnector};

const SERVER_NAME: &str = "gw-smoke.invalid";
const CLIENT_NAME: &str = "woven-smoke.invalid";
const PING: &[u8; 4] = b"ping";
const PONG: &[u8; 4] = b"pong";
const PIPE_CAPACITY: usize = 64 * 1024;
const STEP_TIMEOUT: Duration = Duration::from_secs(30);

fn main() {
    if let Err(error) = run() {
        eprintln!("tls_smoke: FAILED: {error:#}");
        std::process::exit(1);
    }
    println!("tls_smoke: ok");
}

fn run() -> Result<()> {
    // Fail closed: rustls is built with custom-provider, so nothing is selected implicitly.
    aws_lc_rs::default_provider()
        .install_default()
        .map_err(|_| anyhow!("a crypto provider was already installed"))?;
    // The installed default serves libraries that build their own configs; rustls 0.23.49
    // deprecates the implicit builders, so this binary passes the same provider explicitly.
    let provider =
        Arc::clone(CryptoProvider::get_default().context("crypto provider missing after install")?);
    println!(
        "tls_smoke: provider aws-lc-rs installed (fips mode: {})",
        provider.fips()
    );

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("building the tokio runtime")?;
    runtime.block_on(async {
        let pki = SmokePki::generate(provider).context("generating the smoke PKI")?;
        pki.check_mutual_tls()
            .await
            .context("mutual TLS handshake")?;
        pki.check_client_without_certificate_rejected()
            .await
            .context("client without certificate")?;
        check_sqlite().await.context("bundled SQLite")
    })
}

/// Leaf certificate chain and its PKCS#8 private key.
struct Leaf {
    chain: Vec<CertificateDer<'static>>,
    key: PrivatePkcs8KeyDer<'static>,
}

impl Leaf {
    fn private_key(&self) -> PrivateKeyDer<'static> {
        PrivateKeyDer::Pkcs8(self.key.clone_key())
    }
}

/// A CA that exists only for this process plus one server and one client certificate it signed.
struct SmokePki {
    provider: Arc<CryptoProvider>,
    ca: CertificateDer<'static>,
    server: Leaf,
    client: Leaf,
}

impl SmokePki {
    fn generate(provider: Arc<CryptoProvider>) -> Result<Self> {
        let ca_key = KeyPair::generate()?;
        let mut ca_params = CertificateParams::new(Vec::<String>::new())?;
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        ca_params
            .distinguished_name
            .push(DnType::CommonName, "Gameweaver smoke CA");
        ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let ca = ca_params.self_signed(&ca_key)?.der().clone();
        let issuer = Issuer::new(ca_params, ca_key);

        Ok(Self {
            provider,
            ca,
            server: Self::leaf(&issuer, SERVER_NAME, ExtendedKeyUsagePurpose::ServerAuth)?,
            client: Self::leaf(&issuer, CLIENT_NAME, ExtendedKeyUsagePurpose::ClientAuth)?,
        })
    }

    fn leaf(
        issuer: &Issuer<'_, KeyPair>,
        name: &str,
        usage: ExtendedKeyUsagePurpose,
    ) -> Result<Leaf> {
        let key = KeyPair::generate()?;
        let mut params = CertificateParams::new(vec![name.to_owned()])?;
        params.distinguished_name.push(DnType::CommonName, name);
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![usage];
        params.use_authority_key_identifier_extension = true;
        let cert = params.signed_by(&key, issuer)?;
        Ok(Leaf {
            chain: vec![cert.der().clone()],
            key: PrivatePkcs8KeyDer::from(key.serialize_der()),
        })
    }

    fn roots(&self) -> Result<Arc<RootCertStore>> {
        let mut roots = RootCertStore::empty();
        roots.add(self.ca.clone())?;
        Ok(Arc::new(roots))
    }

    /// TLS 1.3 only, client certificate required and verified against the smoke CA.
    fn server_config(&self) -> Result<Arc<ServerConfig>> {
        let verifier =
            WebPkiClientVerifier::builder_with_provider(self.roots()?, Arc::clone(&self.provider))
                .build()?;
        let config = ServerConfig::builder_with_provider(Arc::clone(&self.provider))
            .with_protocol_versions(&[&TLS13])?
            .with_client_cert_verifier(verifier)
            .with_single_cert(self.server.chain.clone(), self.server.private_key())?;
        Ok(Arc::new(config))
    }

    fn client_config(&self, present_certificate: bool) -> Result<Arc<ClientConfig>> {
        let builder = ClientConfig::builder_with_provider(Arc::clone(&self.provider))
            .with_protocol_versions(&[&TLS13])?
            .with_root_certificates(self.roots()?);
        let config = if present_certificate {
            builder.with_client_auth_cert(self.client.chain.clone(), self.client.private_key())?
        } else {
            builder.with_no_client_auth()
        };
        Ok(Arc::new(config))
    }

    fn endpoints(
        &self,
        present_certificate: bool,
    ) -> Result<(TlsAcceptor, TlsConnector, DuplexStream, DuplexStream)> {
        let (server_io, client_io) = duplex(PIPE_CAPACITY);
        Ok((
            TlsAcceptor::from(self.server_config()?),
            TlsConnector::from(self.client_config(present_certificate)?),
            server_io,
            client_io,
        ))
    }

    async fn check_mutual_tls(&self) -> Result<()> {
        let (acceptor, connector, server_io, client_io) = self.endpoints(true)?;
        let expected_client = self.client.chain[0].clone();

        let server = async move {
            let mut tls = acceptor.accept(server_io).await?;
            let mut request = [0_u8; 4];
            tls.read_exact(&mut request).await?;
            ensure!(&request == PING, "server received {request:?}");
            tls.write_all(PONG).await?;
            tls.flush().await?;
            let peer = tls
                .get_ref()
                .1
                .peer_certificates()
                .and_then(<[_]>::first)
                .cloned();
            ensure!(
                peer.as_ref() == Some(&expected_client),
                "server saw a different client certificate"
            );
            Ok(())
        };

        let client = async move {
            let name = ServerName::try_from(SERVER_NAME)?;
            let mut tls = connector.connect(name, client_io).await?;
            tls.write_all(PING).await?;
            tls.flush().await?;
            let mut reply = [0_u8; 4];
            tls.read_exact(&mut reply).await?;
            ensure!(&reply == PONG, "client received {reply:?}");
            let session = tls.get_ref().1;
            Ok((
                session.protocol_version(),
                session
                    .negotiated_key_exchange_group()
                    .map(rustls::crypto::SupportedKxGroup::name),
            ))
        };

        let (server, client) = tokio::join!(with_timeout(server), with_timeout(client));
        server.context("server side")?;
        let (version, group) = client.context("client side")?;
        ensure!(
            version == Some(ProtocolVersion::TLSv1_3),
            "negotiated {version:?}"
        );
        // The aws-lc-rs provider offers the hybrid post-quantum group first.
        ensure!(
            group == Some(NamedGroup::X25519MLKEM768),
            "key exchange {group:?}"
        );
        println!("tls_smoke: mutual TLS ok ({version:?}, {group:?})");
        Ok(())
    }

    async fn check_client_without_certificate_rejected(&self) -> Result<()> {
        let (acceptor, connector, server_io, client_io) = self.endpoints(false)?;

        let server = async move { Ok(acceptor.accept(server_io).await.map(|_| ())) };
        let client = async move {
            let name = ServerName::try_from(SERVER_NAME)?;
            // In TLS 1.3 the client may finish its side before the server rejects it; the
            // result is irrelevant, only the server's verdict counts.
            let _ = connector.connect(name, client_io).await;
            Ok(())
        };

        let (server, client) = tokio::join!(with_timeout(server), with_timeout(client));
        client?;
        match server? {
            Ok(()) => bail!("server accepted a client without a certificate"),
            Err(error) => {
                println!("tls_smoke: client without certificate rejected ({error})");
                Ok(())
            }
        }
    }
}

async fn with_timeout<T>(step: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(STEP_TIMEOUT, step)
        .await
        .map_err(|_| anyhow!("timed out after {STEP_TIMEOUT:?}"))?
}

async fn check_sqlite() -> Result<()> {
    let options = SqliteConnectOptions::new().in_memory(true);
    let mut connection = SqliteConnection::connect_with(&options).await?;
    let version: String = sqlx::query_scalar("SELECT sqlite_version()")
        .fetch_one(&mut connection)
        .await?;
    sqlx::query("CREATE TABLE smoke (value INTEGER NOT NULL)")
        .execute(&mut connection)
        .await?;
    sqlx::query("INSERT INTO smoke (value) VALUES (?1), (?2)")
        .bind(20_i64)
        .bind(22_i64)
        .execute(&mut connection)
        .await?;
    let total: i64 = sqlx::query_scalar("SELECT SUM(value) FROM smoke")
        .fetch_one(&mut connection)
        .await?;
    connection.close().await?;
    ensure!(total == 42, "SQLite returned {total}");
    println!("tls_smoke: in-memory SQLite {version} ok");
    Ok(())
}
