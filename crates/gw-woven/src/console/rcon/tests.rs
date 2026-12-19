//! The RCON client against an in-process fixture server speaking Source RCON.

use std::net::SocketAddr;
use std::sync::Mutex;

use gw_protocol::limits::MAX_RCON_REPLY_BYTES;
use tokio::net::TcpListener;

use super::*;
use crate::runtime::launch::{LaunchValueSource, LaunchValues};
use crate::state::ServerRecord;

/// How the fixture behaves after a successful login.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Source: an empty reply before the login answer, and the end marker echoed.
    Source,
    /// Minecraft: no empty reply before the login answer; the end marker gets "Unknown request".
    Minecraft,
    /// Never answers the end marker; the client ends on silence.
    Silent,
    /// Never answers the command.
    Mute,
    /// Answers the command with a packet whose size is far over the cap.
    Oversize,
}

/// The fixture's password; any value that is not a real credential.
fn fixture_password() -> String {
    format!("fixture-{}", Uuid::new_v4().simple())
}

/// Reply chunks for the fixture's commands.
fn replies(command: &str) -> Vec<String> {
    match command {
        "list" => vec!["There are 0 of a max of 20 players online".to_owned()],
        "multi" => vec!["a".repeat(4096), "b".repeat(4096), "c".repeat(100)],
        "huge" => (0..20).map(|_| "h".repeat(4096)).collect(),
        "dirty" => vec!["one\u{7}\u{202E}two\r\nthree\u{1B}]0;x\u{7}\n".to_owned()],
        _ => vec![String::new()],
    }
}

/// Starts a fixture RCON server on loopback; returns its address and the commands it ran.
async fn fixture(password: String, mode: Mode) -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let password = password.clone();
            let log = Arc::clone(&log);
            tokio::spawn(async move {
                let _ = serve(&mut stream, &password, mode, &log).await;
            });
        }
    });
    (addr, seen)
}

async fn serve(
    stream: &mut TcpStream,
    password: &str,
    mode: Mode,
    log: &Mutex<Vec<String>>,
) -> Result<(), RconError> {
    let login = read_packet(stream).await?;
    assert_eq!(login.kind, SERVERDATA_AUTH);
    if mode != Mode::Minecraft {
        write_packet(stream, login.id, SERVERDATA_RESPONSE_VALUE, "").await?;
    }
    if login.body != password.as_bytes() {
        write_packet(stream, -1, SERVERDATA_AUTH_RESPONSE, "").await?;
        return Ok(());
    }
    write_packet(stream, login.id, SERVERDATA_AUTH_RESPONSE, "").await?;
    loop {
        let packet = read_packet(stream).await?;
        match packet.kind {
            SERVERDATA_EXECCOMMAND => {
                let command = String::from_utf8(packet.body).unwrap();
                log.lock().unwrap().push(command.clone());
                match mode {
                    Mode::Mute => {}
                    Mode::Oversize => {
                        stream
                            .write_all(&i32::MAX.to_le_bytes())
                            .await
                            .map_err(|_| RconError::Protocol("write"))?;
                    }
                    _ => {
                        for chunk in replies(&command) {
                            write_packet(stream, packet.id, SERVERDATA_RESPONSE_VALUE, &chunk)
                                .await?;
                        }
                    }
                }
            }
            _ => match mode {
                Mode::Source => {
                    write_packet(stream, packet.id, SERVERDATA_RESPONSE_VALUE, "").await?;
                    write_packet(stream, packet.id, SERVERDATA_RESPONSE_VALUE, "\u{1}").await?;
                }
                Mode::Minecraft => {
                    let text = format!("Unknown request {:x}", packet.kind);
                    write_packet(stream, packet.id, SERVERDATA_RESPONSE_VALUE, &text).await?;
                }
                _ => {}
            },
        }
    }
}

fn quick() -> RconLimits {
    RconLimits {
        deadline: Duration::from_secs(2),
        quiet: Duration::from_millis(200),
    }
}

#[tokio::test]
async fn logs_in_and_runs_a_command_on_source_and_minecraft_servers() {
    for mode in [Mode::Source, Mode::Minecraft] {
        let secret = fixture_password();
        let (addr, seen) = fixture(secret.clone(), mode).await;
        let reply = exchange(addr, &RconPassword::new(secret), "list", quick())
            .await
            .unwrap();
        assert_eq!(reply.text, "There are 0 of a max of 20 players online");
        assert!(!reply.truncated);
        assert_eq!(*seen.lock().unwrap(), ["list"]);
    }
}

#[tokio::test]
async fn a_wrong_password_fails_without_running_the_command() {
    for mode in [Mode::Source, Mode::Minecraft] {
        let (addr, seen) = fixture(fixture_password(), mode).await;
        let error = exchange(addr, &RconPassword::new("wrong"), "list", quick())
            .await
            .unwrap_err();
        assert_eq!(error, RconError::AuthFailed);
        assert_eq!(error.code(), "rcon_auth_failed");
        assert!(seen.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn multi_packet_replies_are_joined_with_or_without_the_end_marker() {
    for mode in [Mode::Source, Mode::Minecraft, Mode::Silent] {
        let secret = fixture_password();
        let (addr, _) = fixture(secret.clone(), mode).await;
        let reply = exchange(addr, &RconPassword::new(secret), "multi", quick())
            .await
            .unwrap();
        let expected = format!(
            "{}{}{}",
            "a".repeat(4096),
            "b".repeat(4096),
            "c".repeat(100)
        );
        assert_eq!(reply.text, expected, "{mode:?}");
    }
}

#[tokio::test]
async fn long_replies_are_cut_and_text_is_cleaned() {
    let secret = fixture_password();
    let (addr, _) = fixture(secret.clone(), Mode::Source).await;
    let password = RconPassword::new(secret);
    let reply = exchange(addr, &password, "huge", quick()).await.unwrap();
    assert!(reply.truncated);
    assert_eq!(reply.text.len(), MAX_RCON_REPLY_BYTES);

    let reply = exchange(addr, &password, "dirty", quick()).await.unwrap();
    assert_eq!(reply.text, "onetwo\nthree");
}

#[tokio::test]
async fn silence_oversized_packets_and_closed_ports_fail_within_bounds() {
    let secret = fixture_password();
    let (mute, _) = fixture(secret.clone(), Mode::Mute).await;
    let password = RconPassword::new(secret.clone());
    let started = Instant::now();
    let limits = RconLimits {
        deadline: Duration::from_millis(400),
        quiet: Duration::from_millis(100),
    };
    assert_eq!(
        exchange(mute, &password, "list", limits).await,
        Err(RconError::Timeout)
    );
    assert!(started.elapsed() < Duration::from_secs(2));

    let (oversize, _) = fixture(secret, Mode::Oversize).await;
    assert_eq!(
        exchange(oversize, &password, "list", quick()).await,
        Err(RconError::Protocol("packet size out of range"))
    );

    let closed = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap()
    };
    // Windows retries a refused connection for about two seconds before reporting it.
    let patient = RconLimits {
        deadline: Duration::from_secs(8),
        ..quick()
    };
    let error = exchange(closed, &password, "list", patient)
        .await
        .unwrap_err();
    assert_eq!(error.code(), "rcon_unreachable");
}

#[tokio::test]
async fn bad_input_and_remote_addresses_are_refused_before_connecting() {
    let password = RconPassword::new("unused");
    let remote: SocketAddr = "192.0.2.1:27015".parse().unwrap();
    assert_eq!(
        exchange(remote, &password, "list", quick()).await,
        Err(RconError::InvalidInput("RCON connects to loopback only"))
    );
    let local: SocketAddr = "127.0.0.1:9".parse().unwrap();
    for command in ["", "say a\nstop", "nul\0", &"x".repeat(MAX_BODY_BYTES + 1)] {
        let error = exchange(local, &password, command, quick())
            .await
            .unwrap_err();
        assert_eq!(error.code(), "invalid_input", "{command:?}");
    }
}

#[test]
fn the_password_never_shows_in_debug_output() {
    let secret = fixture_password();
    let target = RconTarget {
        port: 25575,
        password: RconPassword::new(secret.clone()),
    };
    let shown = format!("{target:?}");
    assert!(!shown.contains(&secret));
    assert!(shown.contains("redacted"));
}

/// A value source holding fixed values.
#[derive(Debug)]
struct Values(Option<u16>, Option<String>);

impl LaunchValueSource for Values {
    fn values<'a>(
        &'a self,
        server: &'a ServerRecord,
        _definition: &'a gw_gamedef::Definition,
    ) -> BoxFuture<'a, Result<LaunchValues, String>> {
        let mut values = LaunchValues::for_install_dir(&server.install_dir);
        if let Some(port) = self.0 {
            values = values.with_port(PortRole::Rcon, port);
        }
        if let Some(password) = &self.1 {
            values.placeholders = values.placeholders.with_rcon_password(password.clone());
        }
        Box::pin(std::future::ready(Ok(values)))
    }
}

#[tokio::test]
async fn the_client_reads_port_and_password_from_the_launch_values() {
    let dir = tempfile::tempdir().unwrap();
    let state = StateStore::open(dir.path(), crate::keystore::Principal::CurrentUser)
        .await
        .unwrap();
    let server = Uuid::new_v4();
    state
        .servers
        .upsert(&ServerRecord {
            server_id: server.to_string(),
            game_id: "test".to_owned(),
            install_dir: dir.path().to_string_lossy().into_owned(),
            desired_state: "running".to_owned(),
            actual_state: "running".to_owned(),
            build_version: None,
            definition_json: serde_json::json!({
                "schema_version": gw_gamedef::SCHEMA_VERSION,
                "launch": [{"key": "server", "executable": "bin/game"}],
                "stop": {"method": "rcon", "command": "stop", "graceful_timeout_secs": 1},
            })
            .to_string(),
            config_hash: String::new(),
            updated_at: 1,
        })
        .await
        .unwrap();
    let secret = fixture_password();
    let (addr, seen) = fixture(secret.clone(), Mode::Source).await;

    let client = |values: Values| {
        RconClient::new(Arc::new(LaunchValueTargets::new(
            state.clone(),
            Arc::new(values),
        )))
        .with_limits(quick())
    };
    let ready = client(Values(Some(addr.port()), Some(secret.clone())));
    let reply = ready.execute(server, "list").await.unwrap();
    assert!(reply.text.starts_with("There are 0"));
    RconStop::send(&ready, server, "stop").await.unwrap();
    assert_eq!(*seen.lock().unwrap(), ["list", "stop"]);

    let no_port = client(Values(None, Some(secret.clone())));
    assert_eq!(
        no_port.execute(server, "list").await,
        Err(RconError::NotConfigured("no RCON port"))
    );
    let no_password = client(Values(Some(addr.port()), None));
    assert_eq!(
        no_password.execute(server, "list").await,
        Err(RconError::NotConfigured("no RCON password"))
    );
    assert_eq!(
        ready.execute(Uuid::new_v4(), "list").await,
        Err(RconError::UnknownServer)
    );
    let refused = client(Values(Some(addr.port()), Some("wrong".to_owned())));
    let error = RconStop::send(&refused, server, "stop").await.unwrap_err();
    assert!(!error.contains("wrong") && !error.contains(&secret));
    state.close().await;
}
