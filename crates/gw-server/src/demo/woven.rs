//! The fake hosts of the demo: enrollment through the real Woven listener and sessions that
//! report inventory, server states, console output, file listings and metrics for as long as they
//! run. The reported figures are constant, so two captures show the same values.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use gw_db::Db;
use gw_protocol::command::CommandKind;
use gw_protocol::envelope::{Body, Hello};
use gw_protocol::event::{
    CommandResult, ConsoleLine, ConsoleStream, Event, Outcome, ResultData, ServerRunState,
};
use gw_protocol::files::{DirEntry, FileKind};
use gw_protocol::inventory::{InstallKind, InstalledServer, Inventory, Nic, OsInfo, WovenBuild};
use gw_protocol::listener::{ENROLL_PATH, EnrollRequest, EnrollResponse};
use gw_protocol::metrics::{DiskUsage, HostMetrics, ServerMetrics};
use gw_protocol::version::{MIN_PROTOCOL_VERSION, PROTOCOL_VERSION};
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

use super::clock::DemoClock;
use super::data::{DemoServer, HostRef, World};
use super::{LISTENER_WAIT, RELEASE, WOVEN_ADDRESS, enroll_token};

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
    /// Woven version the host runs.
    pub woven: &'static str,
    /// CPU load in percent.
    pub cpu_percent: f32,
    /// Memory in use in GiB.
    pub memory_used_gib: u16,
    /// Free disk space in GiB of 1000.
    pub disk_free_gib: u64,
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
        woven: RELEASE,
        cpu_percent: 31.0,
        memory_used_gib: 27,
        disk_free_gib: 612,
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
        woven: RELEASE,
        cpu_percent: 24.0,
        memory_used_gib: 17,
        disk_free_gib: 448,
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
        woven: "1.3.2",
        cpu_percent: 18.0,
        memory_used_gib: 7,
        disk_free_gib: 203,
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

impl EnrolledHost {
    pub(super) fn reference(&self) -> HostRef {
        HostRef {
            id: self.id.clone(),
            index: self.index,
        }
    }
}

/// A connected fake host.
pub(super) struct Session {
    fake: FakeWoven,
    index: usize,
    heartbeat: Duration,
    servers: Vec<DemoServer>,
    clock: DemoClock,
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
            woven_version: spec.woven.to_owned(),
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
        woven_version: spec.woven.to_owned(),
        protocol_min: MIN_PROTOCOL_VERSION,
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
            clock: world.clock,
        });
    }
    Ok(sessions)
}

fn disk(spec: &HostSpec) -> DiskUsage {
    DiskUsage {
        mount: "/".into(),
        fs: Some("ext4".into()),
        total_bytes: 1000 * GIB,
        free_bytes: spec.disk_free_gib * GIB,
    }
}

fn inventory(spec: &HostSpec, servers: &[DemoServer]) -> Inventory {
    Inventory {
        cpu_cores: spec.cores,
        cpu_model: spec.cpu_model.into(),
        memory_total_bytes: spec.memory_gib * GIB,
        disks: vec![disk(spec)],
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

const MINECRAFT_LOG: [&str; 34] = [
    "[Server thread/INFO]: Starting minecraft server version 1.21.4",
    "[Server thread/INFO]: Loading properties",
    "[Server thread/INFO]: Default game type: SURVIVAL",
    "[Server thread/INFO]: Generating keypair",
    "[Server thread/INFO]: Starting Minecraft server on *:25565",
    "[Server thread/INFO]: Preparing level \"world\"",
    "[Server thread/INFO]: Preparing start region for dimension minecraft:overworld",
    "[Worker-Main-1/INFO]: Preparing spawn area: 18%",
    "[Worker-Main-2/INFO]: Preparing spawn area: 57%",
    "[Worker-Main-1/INFO]: Preparing spawn area: 100%",
    "[Server thread/INFO]: Time elapsed: 4210 ms",
    "[Server thread/INFO]: Done (6.482s)! For help, type \"help\"",
    "[Server thread/INFO]: Starting remote control listener",
    "[User Authenticator #1/INFO]: UUID of player alex is 00000000-0000-4000-8000-000000000001",
    "[Server thread/INFO]: alex joined the game",
    "[Server thread/INFO]: <alex> anyone up for the mine tonight?",
    "[Server thread/INFO]: jamie joined the game",
    "[Server thread/INFO]: <jamie> on my way, bringing torches",
    "[Server thread/INFO]: noor joined the game",
    "[Server thread/INFO]: alex has made the advancement [Stone Age]",
    "[Server thread/INFO]: Saving the game (this may take a moment!)",
    "[Server thread/INFO]: Saved the game",
    "[Server thread/INFO]: <noor> the bridge is finished",
    "[Server thread/INFO]: jamie has made the advancement [Acquire Hardware]",
    "[Server thread/INFO]: sam joined the game",
    "[Server thread/INFO]: <sam> nice work on the harbor",
    "[Server thread/WARN]: Can't keep up! Is the server overloaded? Running 2014ms behind",
    "[Server thread/INFO]: Saving the game (this may take a moment!)",
    "[Server thread/INFO]: Saved the game",
    "[Server thread/INFO]: alex has made the advancement [Isn't It Iron Pick]",
    "[Server thread/INFO]: <alex> diamonds at level -58",
    "[Server thread/INFO]: Automatic saving is now disabled",
    "[Server thread/INFO]: Saved the game",
    "[Server thread/INFO]: Automatic saving is now enabled",
];

const GENERIC_LOG: [&str; 20] = [
    "[boot] Dedicated server starting",
    "[config] Loaded server.cfg",
    "[content] Mounting game data",
    "[content] 1284 assets ready",
    "[world] Loading save slot 1",
    "[world] Save loaded in 2.8 s",
    "[net] Listening for players",
    "[net] Query port open",
    "[ready] Server is ready",
    "[join] alex connected (1 player online)",
    "[join] jamie connected (2 players online)",
    "[chat] alex: meet at the north gate",
    "[join] noor connected (3 players online)",
    "[world] Autosave started",
    "[world] Autosave finished in 0.4 s",
    "[chat] noor: supplies are in the store room",
    "[join] sam connected (4 players online)",
    "[match] Round 3 started",
    "[world] Autosave started",
    "[world] Autosave finished in 0.3 s",
];

/// The console of a running server, the last line a few seconds before the anchor.
fn console_lines(server: &DemoServer, clock: DemoClock) -> Vec<ConsoleLine> {
    let log: &[&str] = if server.minecraft {
        &MINECRAFT_LOG
    } else {
        &GENERIC_LOG
    };
    let count = i64::try_from(log.len()).unwrap_or_default();
    log.iter()
        .zip(0_i64..)
        .map(|(text, index)| ConsoleLine {
            at: clock.millis_ago((count - index) * 47),
            stream: ConsoleStream::Stdout,
            text: (*text).to_owned(),
        })
        .collect()
}

/// What a directory of a server holds: name, size of a file (`None` for a directory) and age
/// in minutes.
fn listing(server: &DemoServer, path: &str) -> &'static [(&'static str, Option<u64>, i64)] {
    match (server.minecraft, path) {
        (true, "") => &[
            ("logs", None, 4),
            ("plugins", None, 2900),
            ("world", None, 6),
            ("banned-players.json", Some(2), 8600),
            ("eula.txt", Some(158), 8640),
            ("ops.json", Some(183), 4300),
            ("server.jar", Some(57_264_102), 1800),
            ("server.properties", Some(1_468), 310),
            ("usercache.json", Some(612), 55),
            ("whitelist.json", Some(331), 1450),
        ],
        (false, "") => &[
            ("logs", None, 4),
            ("saves", None, 6),
            ("content", None, 2900),
            ("license.txt", Some(3_204), 8640),
            ("server.cfg", Some(742), 310),
        ],
        (_, "logs") => &[
            ("latest.log", Some(48_213), 1),
            ("2026-01-02-1.log.gz", Some(9_870), 1500),
            ("2026-01-01-1.log.gz", Some(11_024), 2900),
        ],
        (_, "world") => &[
            ("data", None, 6),
            ("playerdata", None, 12),
            ("region", None, 6),
            ("level.dat", Some(2_411), 6),
            ("session.lock", Some(3), 540),
        ],
        _ => &[],
    }
}

fn directory(server: &DemoServer, path: &str, clock: DemoClock) -> ResultData {
    let entries = listing(server, path)
        .iter()
        .map(|(name, size, minutes)| DirEntry {
            name: (*name).to_owned(),
            kind: if size.is_some() {
                FileKind::File
            } else {
                FileKind::Dir
            },
            size_bytes: size.unwrap_or_default(),
            modified_at: Some(clock.millis_ago(minutes * 60)),
        })
        .collect();
    ResultData::DirListing {
        entries,
        truncated: false,
        skipped: 0,
    }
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
                        lines: console_lines(server, self.clock),
                        step: None,
                    }))
                    .await;
            }
        }
        self.servers = servers;
    }

    async fn report(&mut self) {
        let spec = self.host();
        let host = HostMetrics {
            cpu_percent: spec.cpu_percent,
            memory_used_bytes: u64::from(spec.memory_used_gib) * GIB,
            memory_total_bytes: spec.memory_gib * GIB,
            disks: vec![disk(spec)],
            net_rx_bytes_per_sec: 180_000,
            net_tx_bytes_per_sec: 420_000,
            uptime_secs: 9 * 86_400,
            load_average: Some([0.8, 0.7, 0.6]),
        };
        self.fake.send(Body::Event(Event::HostMetrics(host))).await;
        for server in &self.servers {
            if server.state != ServerRunState::Running {
                continue;
            }
            let Ok(server_id) = Uuid::parse_str(&server.id) else {
                continue;
            };
            let metrics = ServerMetrics {
                server_id,
                cpu_percent: server.cpu,
                memory_bytes: server.memory_bytes(),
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
    }

    async fn run(mut self) -> anyhow::Result<()> {
        self.announce().await;
        let mut report = tokio::time::interval(REPORT_EVERY);
        let mut beat = tokio::time::interval(self.heartbeat);
        loop {
            tokio::select! {
                _ = report.tick() => self.report().await,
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
            let data = match &command.kind {
                CommandKind::FileList { server_id, path } => self
                    .servers
                    .iter()
                    .find(|s| s.id == server_id.to_string())
                    .map(|server| directory(server, path, self.clock)),
                _ => None,
            };
            self.fake
                .send(Body::Result(CommandResult {
                    command_id: command.command_id,
                    outcome: Outcome::Succeeded,
                    data,
                }))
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
