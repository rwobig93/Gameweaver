//! Runtime IPC hostile peers: malformed, truncated and out-of-order frames, a shim claiming
//! another server's launch, messages only Woven may send, and a squatter on the endpoint.
//! Every case ends with a legitimate shim attaching to the same endpoint, so a hostile peer
//! cannot take the service down or lock others out.
//!
//! The pid, unit, creation time, proof, unknown launch and oversized-frame rejections are
//! pinned next to the server code in `src/runtime/ipc_server.rs`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::assert_is_empty,
    clippy::err_expect,
    clippy::match_wild_err_arm
)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use gw_shim::ipc_client::{Backoff, ClientConfig, ClientError, dial, handshake};
use gw_shim::protocol::{
    ConsoleLine, ExitReason, ExitReport, Hex, Message, ProtocolPolicy, RejectReason, StopMode,
    Stream, generate_secret, nonce, read_message, write_message,
};
use gw_woven::keystore::Principal;
use gw_woven::runtime::ipc_auth::{self, PeerFacts, PeerLookup};
use gw_woven::runtime::ipc_server::{
    IpcHandle, IpcServerConfig, RuntimeIpc, ShimEvent, ShimEventSink,
};
use gw_woven::state::{RuntimeKind, RuntimeRecord, StateStore, unix_now};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeroize::Zeroizing;

const DEADLINE: Duration = Duration::from_secs(8);

#[derive(Debug, Default)]
struct Sink {
    events: Mutex<Vec<ShimEvent>>,
}

impl Sink {
    fn events(&self) -> Vec<ShimEvent> {
        self.events.lock().unwrap().clone()
    }
}

impl ShimEventSink for Sink {
    fn deliver(&self, _server_id: Uuid, event: ShimEvent) -> BoxFuture<'_, ()> {
        self.events.lock().unwrap().push(event);
        Box::pin(async {})
    }

    fn host_warning(&self, _server_id: Option<Uuid>, _message: String) {}
}

fn unit_of(server: Uuid) -> String {
    format!("gw-game@{server}.service")
}

/// Every pid is in the unit of one server; stands in for a systemd unit this test process
/// is not in.
#[derive(Debug)]
struct InUnitOf(Uuid);

impl PeerLookup for InUnitOf {
    fn facts(&self, _pid: u32) -> std::io::Result<PeerFacts> {
        Ok(PeerFacts {
            unit: Some(unit_of(self.0)),
            created_at: None,
        })
    }
}

fn record(server: Uuid, launch: Uuid) -> RuntimeRecord {
    let pid = i64::from(std::process::id());
    let kind = if cfg!(windows) {
        RuntimeKind::WindowsJob
    } else {
        RuntimeKind::Systemd
    };
    let mut record = RuntimeRecord::new(server.to_string(), launch.to_string(), kind, unix_now());
    if cfg!(windows) {
        record.shim_pid = Some(pid);
        #[cfg(windows)]
        {
            record.shim_created_at =
                Some(ipc_auth::process_created_at(std::process::id()).unwrap());
        }
    } else {
        record.unit_name = Some(unit_of(server));
        record.main_pid = Some(pid);
    }
    record
}

fn lookup(server: Uuid) -> Arc<dyn PeerLookup> {
    if cfg!(windows) {
        Arc::new(ipc_auth::OsPeerLookup)
    } else {
        Arc::new(InUnitOf(server))
    }
}

fn endpoint(dir: &std::path::Path) -> String {
    if cfg!(windows) {
        format!(r"\\.\pipe\gw-lifecycle-security-{}", Uuid::new_v4())
    } else {
        let sock = dir.join("run");
        std::fs::create_dir(&sock).unwrap();
        sock.join("runtime.sock").to_string_lossy().into_owned()
    }
}

struct Rig {
    _dir: tempfile::TempDir,
    endpoint: String,
    server: Uuid,
    launch: Uuid,
    other_server: Uuid,
    other_launch: Uuid,
    secret: Zeroizing<Vec<u8>>,
    sink: Arc<Sink>,
    handle: IpcHandle,
    stop: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

impl Rig {
    async fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let state = StateStore::open(&dir.path().join("state"), Principal::CurrentUser)
            .await
            .unwrap();
        let (server, launch) = (Uuid::new_v4(), Uuid::new_v4());
        let secret = generate_secret().unwrap();
        state
            .runtime
            .register_launch(&record(server, launch), &secret)
            .await
            .unwrap();
        // A second server with its own launch and secret, to claim as the wrong job.
        let (other_server, other_launch) = (Uuid::new_v4(), Uuid::new_v4());
        state
            .runtime
            .register_launch(
                &record(other_server, other_launch),
                &generate_secret().unwrap(),
            )
            .await
            .unwrap();
        let endpoint = endpoint(dir.path());
        let mut config = IpcServerConfig::new(endpoint.clone());
        config.handshake_timeout = Duration::from_secs(3);
        let sink = Arc::new(Sink::default());
        let ipc = RuntimeIpc::bind(
            config,
            state.runtime.clone(),
            lookup(server),
            Arc::clone(&sink) as Arc<dyn ShimEventSink>,
        )
        .unwrap();
        let handle = ipc.handle();
        let stop = CancellationToken::new();
        let task = tokio::spawn(ipc.serve(stop.clone()));
        Self {
            _dir: dir,
            endpoint,
            server,
            launch,
            other_server,
            other_launch,
            secret,
            sink,
            handle,
            stop,
            task,
        }
    }

    fn client(&self) -> ClientConfig {
        ClientConfig {
            endpoint: self.endpoint.clone(),
            server_id: self.server,
            launch_id: self.launch,
            secret: Arc::new(Zeroizing::new(self.secret.to_vec())),
            policy: ProtocolPolicy::default(),
            shim_version: "test".to_owned(),
            backoff: Backoff::default(),
        }
    }

    /// A shim with the right secret and identity attaches and is told what Woven has.
    async fn attach(&self) -> Result<Conn, ClientError> {
        let mut stream = dial_ready(&self.endpoint).await;
        handshake(&mut stream, &self.client()).await?;
        Ok(Conn(stream))
    }

    async fn until(&self, what: impl Fn(&Self) -> bool) {
        let end = tokio::time::Instant::now() + DEADLINE;
        while !what(self) {
            assert!(tokio::time::Instant::now() < end, "condition never held");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn shutdown(self) {
        self.stop.cancel();
        tokio::time::timeout(DEADLINE, self.task)
            .await
            .unwrap()
            .unwrap();
    }
}

#[cfg(unix)]
type Transport = tokio::net::UnixStream;
#[cfg(windows)]
type Transport = tokio::net::windows::named_pipe::NamedPipeClient;

struct Conn(Transport);

impl Conn {
    async fn read(&mut self) -> Message {
        tokio::time::timeout(DEADLINE, read_message(&mut self.0))
            .await
            .expect("Woven stayed silent")
            .expect("a frame")
    }

    async fn write(&mut self, message: &Message) {
        write_message(&mut self.0, message).await.unwrap();
    }
}

/// Writes `bytes` raw and waits until Woven closes the connection (end of stream or reset).
async fn closed_after(stream: &mut (impl AsyncRead + AsyncWrite + Unpin), bytes: &[u8]) {
    let _ = stream.write_all(bytes).await;
    let mut sink = [0_u8; 256];
    let end = tokio::time::Instant::now() + DEADLINE;
    loop {
        let left = end.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(left, stream.read(&mut sink)).await {
            Ok(Ok(0) | Err(_)) => return,
            Ok(Ok(_)) => {}
            Err(_) => panic!("Woven kept the connection open"),
        }
    }
}

fn frame(body: &[u8]) -> Vec<u8> {
    let mut out = u32::try_from(body.len()).unwrap().to_be_bytes().to_vec();
    out.extend_from_slice(body);
    out
}

fn hello(server: Uuid, launch: Uuid) -> Message {
    Message::Hello {
        protocol: 1,
        server_id: server,
        launch_id: launch,
        shim_version: "raw".to_owned(),
        pid: std::process::id(),
        nonce: nonce().unwrap(),
    }
}

#[tokio::test]
async fn malformed_and_misordered_first_frames_close_the_connection_and_woven_keeps_serving() {
    let rig = Rig::start().await;
    let long_name = "x".repeat(200);
    let bodies: Vec<Vec<u8>> = vec![
        frame(b"{not json"),
        frame(b"[]"),
        frame(b"null"),
        frame(b"\xff\xfe\x00\x01"),
        frame(format!(r#"{{"type":"{long_name}"}}"#).as_bytes()),
        // Not a Hello first.
        frame(&serde_json::to_vec(&Message::Welcome).unwrap()),
        frame(
            &serde_json::to_vec(&Message::Stdin {
                line: "op me".into(),
            })
            .unwrap(),
        ),
        frame(
            &serde_json::to_vec(&Message::Proof {
                proof: Hex::new(vec![0; 32]),
            })
            .unwrap(),
        ),
        // A zero-length frame, and a length with no body at all.
        0_u32.to_be_bytes().to_vec(),
        // The announced body never arrives in full: truncated, then the peer goes away.
        {
            let mut cut = frame(&[b'{'; 100]);
            cut.truncate(20);
            cut
        },
    ];
    for (index, bytes) in bodies.iter().enumerate() {
        let mut stream = dial_ready(&rig.endpoint).await;
        // The truncated frame leaves Woven waiting; the peer disconnects to end it.
        if index + 1 == bodies.len() {
            stream.write_all(bytes).await.unwrap();
            drop(stream);
        } else {
            closed_after(&mut stream, bytes).await;
        }
    }
    assert_eq!(rig.handle.stats().accepted, 0);

    // The service is unharmed: the real shim attaches and gets its replay request.
    let mut conn = rig.attach().await.unwrap();
    assert!(matches!(conn.read().await, Message::Replay { .. }));
    assert!(rig.handle.is_attached(rig.server));
    assert_eq!(rig.handle.stats().accepted, 1);
    rig.shutdown().await;
}

#[tokio::test]
async fn a_shim_claiming_another_servers_launch_is_rejected_with_a_generic_answer() {
    let rig = Rig::start().await;
    // The right server with a launch of nobody, a launch with another server, and a random pair.
    for (server, launch) in [
        (rig.server, rig.other_launch),
        (rig.other_server, rig.launch),
        (Uuid::new_v4(), rig.launch),
        (Uuid::new_v4(), Uuid::new_v4()),
    ] {
        let mut conn = Conn(dial_ready(&rig.endpoint).await);
        conn.write(&hello(server, launch)).await;
        assert_eq!(
            conn.read().await,
            Message::Rejected {
                reason: RejectReason::UnknownServer
            },
            "one answer for every unknown pair, whichever part was wrong"
        );
    }
    rig.until(|rig| rig.handle.stats().rejected_unknown_server >= 4)
        .await;
    assert_eq!(rig.handle.stats().accepted, 0);
    assert!(!rig.handle.is_attached(rig.server));
    rig.shutdown().await;
}

#[tokio::test]
async fn an_authenticated_shim_cannot_send_what_only_woven_sends_or_break_the_sequence() {
    let rig = Rig::start().await;
    let line = |seq: u64| ConsoleLine {
        seq,
        stream: Stream::Out,
        at_ms: 1,
        text: "x".into(),
    };
    let report = |signal: Option<i32>| {
        Message::Exited(ExitReport {
            code: Some(0),
            signal,
            at: 1,
            reason: ExitReason::Exited,
            last_seq: 0,
        })
    };
    let hostile = [
        Message::Welcome,
        Message::Stdin {
            line: "stop".into(),
        },
        Message::Stop {
            mode: StopMode::Kill,
        },
        Message::Replay { since_seq: 0 },
        // Out of order, a gap inside one batch, and a line over the cap.
        Message::ConsoleLines {
            from_seq: 1,
            lines: vec![line(1), line(3)],
        },
        Message::ConsoleLines {
            from_seq: 5,
            lines: vec![line(1)],
        },
        Message::ConsoleLines {
            from_seq: 1,
            lines: vec![ConsoleLine {
                text: "y".repeat(10_000),
                ..line(1)
            }],
        },
        report(Some(9999)),
    ];
    for (index, message) in hostile.iter().enumerate() {
        let mut conn = rig.attach().await.unwrap();
        assert!(matches!(conn.read().await, Message::Replay { .. }));
        conn.write(message).await;
        let detached = index + 1;
        rig.until(|rig| {
            rig.sink
                .events()
                .iter()
                .filter(|e| matches!(e, ShimEvent::Detached { .. }))
                .count()
                >= detached
        })
        .await;
        assert!(
            !rig.sink
                .events()
                .iter()
                .any(|e| matches!(e, ShimEvent::Console(_) | ShimEvent::Exited(_))),
            "{message:?} reached the console pipeline"
        );
    }
    // A bad session does not stop the next real one.
    let mut conn = rig.attach().await.unwrap();
    assert!(matches!(conn.read().await, Message::Replay { .. }));
    rig.shutdown().await;
}

/// A process that created the endpoint first answers the shim as Woven. It cannot prove
/// itself, so the shim must send it nothing derived from the per-launch secret.
#[tokio::test]
async fn a_squatter_on_the_endpoint_never_receives_a_proof_or_the_secret() {
    let dir = tempfile::tempdir().unwrap();
    let endpoint = endpoint(dir.path());
    let secret = generate_secret().unwrap();
    let (server, launch) = (Uuid::new_v4(), Uuid::new_v4());

    #[cfg(windows)]
    let squatter = {
        let pipe = tokio::net::windows::named_pipe::ServerOptions::new()
            .first_pipe_instance(true)
            .create(&endpoint)
            .unwrap();
        tokio::spawn(async move {
            pipe.connect().await.unwrap();
            squat(pipe).await
        })
    };
    #[cfg(unix)]
    let squatter = {
        let listener = tokio::net::UnixListener::bind(&endpoint).unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            squat(stream).await
        })
    };

    let config = ClientConfig {
        endpoint: endpoint.clone(),
        server_id: server,
        launch_id: launch,
        secret: Arc::new(Zeroizing::new(secret.to_vec())),
        policy: ProtocolPolicy::default(),
        shim_version: "test".to_owned(),
        backoff: Backoff::default(),
    };
    let mut stream = dial(&endpoint).await.unwrap();
    let error = tokio::time::timeout(DEADLINE, handshake(&mut stream, &config))
        .await
        .expect("the shim hung on a squatter")
        .err()
        .expect("the shim accepted a squatter");
    assert!(matches!(error, ClientError::ServerProofInvalid), "{error}");
    drop(stream);

    let received = tokio::time::timeout(DEADLINE, squatter)
        .await
        .unwrap()
        .unwrap();
    assert!(
        received.is_empty(),
        "the squatter received {} bytes after the hello",
        received.len()
    );
}

/// Answers a shim's hello with a challenge under the wrong secret, then collects every byte
/// the shim sends until it hangs up.
async fn squat<S: AsyncRead + AsyncWrite + Unpin>(mut stream: S) -> Vec<u8> {
    let first = read_message(&mut stream).await.unwrap();
    let Message::Hello {
        server_id,
        nonce: shim_nonce,
        ..
    } = first
    else {
        panic!("not a hello: {first:?}");
    };
    let wrong = vec![7_u8; 32];
    let woven_nonce = nonce().unwrap();
    let proof = gw_shim::protocol::proof(
        &wrong,
        gw_shim::protocol::ProofRole::Woven,
        server_id,
        &shim_nonce,
        &woven_nonce,
    );
    write_message(
        &mut stream,
        &Message::Challenge {
            protocol: 1,
            nonce: woven_nonce,
            proof,
        },
    )
    .await
    .unwrap();
    let mut rest = Vec::new();
    let _ = tokio::time::timeout(DEADLINE, stream.read_to_end(&mut rest)).await;
    rest
}

/// Dials the endpoint, waiting out the moment on Windows between one pipe instance being
/// taken and the next being created (`ERROR_PIPE_BUSY`).
async fn dial_ready(endpoint: &str) -> Transport {
    let end = tokio::time::Instant::now() + DEADLINE;
    loop {
        match dial(endpoint).await {
            Ok(stream) => return stream,
            Err(error) if error.raw_os_error() == Some(231) => {
                assert!(
                    tokio::time::Instant::now() < end,
                    "the endpoint stayed busy"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(error) => panic!("cannot dial the endpoint: {error}"),
        }
    }
}
