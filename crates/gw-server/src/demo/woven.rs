//! The fake hosts of the demo: enrollment through the real Woven listener and sessions that
//! report inventory, server states, console output and metrics for as long as they run.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use gw_db::Db;
use gw_protocol::envelope::{Body, Hello};
use gw_protocol::event::{ConsoleLine, ConsoleStream, Event, Outcome, ServerRunState};
use gw_protocol::inventory::{InstallKind, InstalledServer, Inventory, Nic, OsInfo, WovenBuild};
use gw_protocol::listener::{ENROLL_PATH, EnrollRequest, EnrollResponse};
use gw_protocol::metrics::{DiskUsage, HostMetrics, ServerMetrics};
use gw_protocol::version::PROTOCOL_VERSION;
use gw_testkit::fake_woven::{Credentials, FakeWoven, Handshake, Received};
use gw_testkit::pki::Leaf;
use rcgen::{CertificateParams, KeyPair, PKCS_ECDSA_P256_SHA256};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::task::JoinSet;
use tokio_rustls::TlsConnector;
use uuid::Uuid;

use super::data::{DemoServer, World};
use super::{LISTENER_WAIT, WOVEN_ADDRESS, enroll_token};

const GIB: u64 = 1024 * 1024 * 1024;
/// How often the live hosts send metrics.
const REPORT_EVERY: Duration = Duration::from_secs(5);

/// What a fake host says about itself.
pub(super) struct HostSpec {
    /// Name shown in the UI, carried by the enrollment token.
    pub name: &'static str,
    /// Host name reported by the operating system.
    pub hostname: &'static str,
    /// CPU model text.
    pub cpu_model: &'static str,
    /// Logical cores.
    pub cores: u32,
    /// Installed memory in GiB.
    pub memory_gib: u64,
    /// Operating system name and version.
    pub os: (&'static str, &'static str),
    /// How the fake Woven claims to be installed.
    pub install: InstallKind,
    /// Address shown for the network interface.
    pub address: &'static str,
}

/// The three hosts of the demo.
pub(super) const HOSTS: [HostSpec; 3] = [
    HostSpec {
        name: "Rack 1",
        hostname: "rack-1",
        cpu_model: "Demo Cores 5800 (8 cores)",
        cores: 16,
        memory_gib: 64,
        os: ("Ubuntu", "24.04 LTS"),
        install: InstallKind::Deb,
        address: "192.0.2.11",
    },
    HostSpec {
        name: "Rack 2",
        hostname: "rack-2",
        cpu_model: "Demo Cores 3700 (8 cores)",
        cores: 16,
        memory_gib: 32,
        os: ("Ubuntu", "24.04 LTS"),
        install: InstallKind::Tarball,
        address: "192.0.2.12",
    },
    HostSpec {
        name: "Garage Box",
        hostname: "garage-box",
        cpu_model: "Demo Cores 1200 (4 cores)",
        cores: 8,
        memory_gib: 16,
        os: ("Debian", "13"),
        install: InstallKind::Tarball,
        address: "192.0.2.13",
    },
];

/// A host that went through enrollment.
pub(super) struct EnrolledHost {
    /// Row id of the host.
    pub id: String,
    /// Which of [`HOSTS`] it is.
    pub index: usize,
    credentials: Credentials,
}

/// A connected fake host.
pub(super) struct Session {
    fake: FakeWoven,
    index: usize,
    heartbeat: Duration,
    servers: Vec<DemoServer>,
}

impl Session {
    /// The description of the host this session speaks for.
    pub(super) fn host(&self) -> &'static HostSpec {
        &HOSTS[self.index]
    }
}

#[derive(Debug)]
struct AcceptAny;

impl ServerCertVerifier for AcceptAny {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::aws_lc_rs::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// One enrollment request over TLS on the loopback address. The listener certificate is not
/// checked because the CA is not known yet; the address is always local.
async fn post_enroll(port: u16, request: &EnrollRequest) -> anyhow::Result<EnrollResponse> {
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13])?
    .dangerous()
    .with_custom_certificate_verifier(Arc::new(AcceptAny))
    .with_no_client_auth();
    let tcp = TcpStream::connect((WOVEN_ADDRESS, port)).await?;
    let mut tls = TlsConnector::from(Arc::new(config))
        .connect(ServerName::try_from("localhost")?, tcp)
        .await?;
    let body = serde_json::to_vec(request)?;
    let head = format!(
        "POST {ENROLL_PATH} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    tls.write_all(head.as_bytes()).await?;
    tls.write_all(&body).await?;
    tls.flush().await?;
    let mut reply = Vec::new();
    // The server may close without a TLS close notification; what arrived is still the answer.
    let _ = tls.read_to_end(&mut reply).await;
    let text = String::from_utf8_lossy(&reply);
    let (head, body) = text
        .split_once("\r\n\r\n")
        .context("the enroll answer is not HTTP")?;
    if !head.starts_with("HTTP/1.1 200") {
        bail!(
            "enrollment was refused: {}",
            head.lines().next().unwrap_or_default()
        );
    }
    serde_json::from_str(body).context("the enroll answer is not valid")
}

/// Enroll every host of [`HOSTS`], waiting for the listener to come up first.
pub(super) async fn enroll_hosts(
    db: &Db,
    port: u16,
    admin_id: &str,
) -> anyhow::Result<Vec<EnrolledHost>> {
    wait_for_listener(port).await?;
    let mut hosts = Vec::new();
    for (index, spec) in HOSTS.iter().enumerate() {
        let token = enroll_token(db, admin_id, spec.name).await?;
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
        let csr = CertificateParams::default()
            .serialize_request(&key)?
            .pem()?;
        let request = EnrollRequest {
            token: token.to_string(),
            csr_pem: csr,
            hostname: spec.hostname.to_owned(),
            os: "linux".to_owned(),
            arch: "x86_64".to_owned(),
            woven_version: env!("CARGO_PKG_VERSION").to_owned(),
        };
        let reply = post_enroll(port, &request).await?;
        let cert = CertificateDer::from_pem_slice(reply.cert_pem.as_bytes())
            .context("the enrolled certificate is not PEM")?;
        let client = Leaf::from_parts(cert, key.serialize_der());
        hosts.push(EnrolledHost {
            id: reply.host_id,
            index,
            credentials: Credentials::from_bundle_pem(&reply.ca_bundle_pem).with_client(client),
        });
    }
    Ok(hosts)
}

async fn wait_for_listener(port: u16) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + LISTENER_WAIT;
    loop {
        if TcpStream::connect((WOVEN_ADDRESS, port)).await.is_ok() {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            bail!("the Woven listener on port {port} did not come up");
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

fn hello(spec: &HostSpec) -> Hello {
    Hello {
        woven_version: env!("CARGO_PKG_VERSION").to_owned(),
        protocol_min: 1,
        protocol_max: PROTOCOL_VERSION,
        os: "linux".into(),
        arch: "x86_64".into(),
        hostname: spec.hostname.into(),
        capabilities: Vec::new(),
        update_outcome: None,
        failed_versions: Vec::new(),
    }
}

/// Open a session for every enrolled host.
pub(super) async fn connect(
    port: u16,
    hosts: Vec<EnrolledHost>,
    world: &World,
) -> anyhow::Result<Vec<Session>> {
    let mut sessions = Vec::new();
    for host in hosts {
        let mut fake = FakeWoven::dial(port, &host.credentials)
            .await
            .map_err(|e| anyhow::anyhow!("a fake host cannot connect: {e:?}"))?;
        let Handshake::Welcome(welcome) = fake.handshake(hello(&HOSTS[host.index])).await else {
            bail!("the server refused a fake host");
        };
        sessions.push(Session {
            fake,
            index: host.index,
            heartbeat: Duration::from_secs(u64::from(welcome.heartbeat_secs.max(1))),
            servers: world.servers_on(&host.id),
        });
    }
    Ok(sessions)
}

fn inventory(spec: &HostSpec, servers: &[DemoServer]) -> Inventory {
    let disk = DiskUsage {
        mount: "/".into(),
        fs: Some("ext4".into()),
        total_bytes: 1000 * GIB,
        free_bytes: 640 * GIB,
    };
    Inventory {
        cpu_cores: spec.cores,
        cpu_model: spec.cpu_model.into(),
        memory_total_bytes: spec.memory_gib * GIB,
        disks: vec![disk],
        servers: servers
            .iter()
            .filter(|s| s.state != ServerRunState::NotInstalled)
            .filter_map(|s| {
                Some(InstalledServer {
                    server_id: Uuid::parse_str(&s.id).ok()?,
                    game_id: s.game_id.clone(),
                    version: Some(s.build.into()),
                    size_bytes: s.size_gib * GIB,
                    launch_values_hash: None,
                })
            })
            .collect(),
        os: Some(OsInfo {
            name: spec.os.0.into(),
            version: spec.os.1.into(),
            kernel: "6.8.0".into(),
            arch: "x86_64".into(),
            hostname: spec.hostname.into(),
        }),
        nics: vec![Nic {
            name: "eth0".into(),
            addresses: vec![spec.address.into()],
        }],
        woven_build: Some(WovenBuild {
            sha: None,
            target: "x86_64-unknown-linux-gnu".into(),
            install_kind: spec.install,
        }),
        warnings: Vec::new(),
    }
}

fn console_lines(server: &DemoServer) -> Vec<ConsoleLine> {
    let base = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis()),
    )
    .unwrap_or(0);
    [
        "Starting the server",
        "Loading world data",
        "Preparing spawn area: 42%",
        "Preparing spawn area: 100%",
        "Server started and listening",
        "A player joined the game",
        "Saving the world",
    ]
    .iter()
    .zip(0_i64..)
    .map(|(text, offset)| ConsoleLine {
        at: base - (7 - offset) * 4000,
        stream: ConsoleStream::Stdout,
        text: format!("[{}] {text}", server.name),
    })
    .collect()
}

impl Session {
    async fn announce(&mut self) {
        let inventory = inventory(self.host(), &self.servers);
        self.fake
            .send(Body::Event(Event::Inventory(inventory)))
            .await;
        let servers = std::mem::take(&mut self.servers);
        for server in &servers {
            let Ok(server_id) = Uuid::parse_str(&server.id) else {
                continue;
            };
            let crashed = server.state == ServerRunState::Crashed;
            self.fake
                .send(Body::Event(Event::ServerState {
                    server_id,
                    state: server.state,
                    detail: crashed.then(|| "the process exited unexpectedly".to_owned()),
                    exit_code: crashed.then_some(137),
                    config_hash: None,
                    console_tail: Vec::new(),
                    degraded_steps: Vec::new(),
                }))
                .await;
            if server.state == ServerRunState::Running {
                self.fake
                    .send(Body::Event(Event::ConsoleLines {
                        server_id,
                        from_seq: 1,
                        lines: console_lines(server),
                        step: None,
                    }))
                    .await;
            }
        }
        self.servers = servers;
    }

    async fn report(&mut self, tick: u32) {
        let wave = |scale: f32, offset: f32| {
            #[allow(clippy::cast_precision_loss)]
            let phase = tick as f32 / 6.0;
            (phase.sin() * 0.5 + 0.5) * scale + offset
        };
        let spec = self.host();
        let memory_total = spec.memory_gib * GIB;
        let host = HostMetrics {
            cpu_percent: wave(18.0, 22.0),
            memory_used_bytes: memory_total / 10 * 4,
            memory_total_bytes: memory_total,
            disks: vec![DiskUsage {
                mount: "/".into(),
                fs: Some("ext4".into()),
                total_bytes: 1000 * GIB,
                free_bytes: 640 * GIB,
            }],
            net_rx_bytes_per_sec: 180_000,
            net_tx_bytes_per_sec: 420_000,
            uptime_secs: 9 * 86_400,
            load_average: Some([0.8, 0.7, 0.6]),
        };
        self.fake.send(Body::Event(Event::HostMetrics(host))).await;
        let servers = std::mem::take(&mut self.servers);
        for server in servers
            .iter()
            .filter(|s| s.state == ServerRunState::Running)
        {
            let Ok(server_id) = Uuid::parse_str(&server.id) else {
                continue;
            };
            let metrics = ServerMetrics {
                server_id,
                cpu_percent: wave(40.0, 12.0),
                memory_bytes: server.size_gib * GIB / 2 + 1500 * 1024 * 1024,
                uptime_secs: 3 * 3600,
                players: server.players,
                max_players: Some(server.max_players),
                net_rx_bytes_per_sec: None,
                net_tx_bytes_per_sec: None,
            };
            self.fake
                .send(Body::Event(Event::ServerMetrics(metrics)))
                .await;
        }
        self.servers = servers;
    }

    async fn run(mut self) -> anyhow::Result<()> {
        self.announce().await;
        let mut report = tokio::time::interval(REPORT_EVERY);
        let mut beat = tokio::time::interval(self.heartbeat);
        let mut tick = 0_u32;
        loop {
            tokio::select! {
                _ = report.tick() => {
                    tick = tick.wrapping_add(1);
                    self.report(tick).await;
                }
                _ = beat.tick() => self.fake.heartbeat(Vec::new()).await,
                frame = self.fake.receive(Duration::from_secs(3600)) => match frame {
                    Received::Closed { code, reason } => {
                        bail!("the server closed the session of {} ({code:?} {reason})", self.host().name);
                    }
                    Received::Frame(frame) => self.finish_work(frame.body).await,
                    Received::Silent => {}
                },
            }
        }
    }

    /// Takes any command the server hands out and reports it as done, so no work stays queued.
    async fn finish_work(&mut self, body: Body) {
        if let Body::Command(command) = body {
            self.fake.ack(command.command_id).await;
            self.fake
                .result(command.command_id, Outcome::Succeeded)
                .await;
        }
    }
}

/// Run every session until the process is interrupted or one session ends.
pub(super) async fn hold(sessions: Vec<Session>) -> anyhow::Result<()> {
    let mut tasks = JoinSet::new();
    for session in sessions {
        tasks.spawn(session.run());
    }
    tokio::select! {
        _ = tokio::signal::ctrl_c() => Ok(()),
        ended = tasks.join_next() => match ended {
            Some(Ok(result)) => result,
            Some(Err(error)) => Err(error.into()),
            None => Ok(()),
        },
    }
}
