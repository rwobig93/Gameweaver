//! Negative tests of the Woven trust model over the real listener: enrollment abuse,
//! certificate misuse, revocation, cross-host frames, frame limits, floods and version
//! spoofing. Each test drives the server with the fake Woven from `gw_testkit::fake_woven`.
//!
//! Protections proven elsewhere, so not repeated here:
//!
//! - Used, expired, wrong and malformed enrollment tokens get the same 401 body:
//!   `hosts_enroll.rs` `used_expired_wrong_and_malformed_tokens_get_the_same_401`.
//! - The 21st enrollment attempt a minute from one address gets 429, others are unaffected:
//!   `hosts_enroll.rs` `enrollment_is_throttled_per_address_and_bodies_are_capped`.
//! - A client certificate of a foreign CA fails the TLS handshake:
//!   `woven_listener.rs` `a_certificate_from_another_ca_is_refused`.
//! - Disabled hosts and hosts with revoked certificates get `reject` `revoked` on reconnect:
//!   `woven_listener.rs` `disabled_and_revoked_hosts_get_reject_revoked`.
//! - An old protocol or release gets `update_required` through `HubConfig::negotiate`:
//!   `woven_listener.rs` `a_protocol_mismatch_gets_update_required`.
//! - Woven refuses a listener certificate that does not chain to the pinned CA:
//!   `gw-woven/tests/server_trust.rs`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness, woven_session, woven_support};

use std::sync::Arc;
use std::time::{Duration, Instant};

use auth_support::Call;
use authz::{StaticEntities, World};
use axum::http::StatusCode;
use gw_db::repo::commands as states;
use gw_protocol::command::CommandKind;
use gw_protocol::envelope::{Body, RejectReason};
use gw_protocol::event::{Event, LogLevel, Outcome, ServerRunState};
use gw_protocol::limits::MAX_FRAME_BYTES;
use gw_protocol::version::PROTOCOL_VERSION;
use gw_server::audit::AuditActor;
use gw_server::auth::{now, timestamp};
use gw_server::rbac::scope::ScopeKind;
use gw_server::woven::ca::ClientCertId;
use gw_server::woven::commands::{CommandActor, CommandService, NewCommand};
use gw_server::woven::enroll::ENROLL_PATH;
use gw_server::woven::hosts::authenticate_peer;
use gw_server::woven::hub::{ErrorStage, HubConfig, PresenceChange, WovenHub};
use gw_server::woven::listener::ListenerHandle;
use gw_testkit::fake_woven::{Credentials, DialError, Handshake, Received, hello_range, open_tls};
use gw_testkit::pki::Leaf;
use harness::with_each_backend;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::broadcast;
use uuid::Uuid;
use woven_session::{FakeWoven, Identity, WAIT, hello, serve, stop};
use woven_support::{admin_token, csr, enroll_body, exec, rig, woven};

/// A world with its Woven listener running.
struct Rig {
    world: World,
    port: u16,
    handle: ListenerHandle,
}

impl Rig {
    async fn new(db: gw_db::Db) -> Self {
        let (world, _) = rig(db).await;
        let (port, handle) = serve(&world).await;
        Self {
            world,
            port,
            handle,
        }
    }

    fn hub(&self) -> Arc<WovenHub> {
        Arc::clone(self.world.app.state.woven().unwrap().hub())
    }

    fn commands(&self) -> Arc<CommandService> {
        Arc::clone(self.world.app.state.woven().unwrap().commands())
    }

    /// Enroll a host from `ip` and start its session.
    async fn woven(&self, ip: u8) -> (Identity, FakeWoven) {
        let identity = Identity::enroll(&self.world, ip).await;
        let fake = FakeWoven::connect(self.port, &identity, hello("0.1.0")).await;
        (identity, fake)
    }

    /// Credentials that trust the listener and present no client certificate.
    fn anonymous(&self) -> Credentials {
        Credentials::from_bundle_pem(&self.world.app.state.woven().unwrap().ca().bundle_pem())
    }

    async fn stop(self) {
        stop(&self.world, self.handle).await;
    }
}

/// The next time `host` goes offline; returns the reason.
async fn offline(rx: &mut broadcast::Receiver<PresenceChange>, host: &str) -> &'static str {
    tokio::time::timeout(WAIT, async {
        loop {
            let change = rx.recv().await.unwrap();
            if change.host_id == host && !change.online {
                return change.reason.unwrap_or_default();
            }
        }
    })
    .await
    .expect("the host did not go offline")
}

fn log_event(message: &str) -> Body {
    Body::Event(Event::Log {
        level: LogLevel::Info,
        message: message.into(),
        server_id: None,
    })
}

/// Prove the session of `fake` is alive and handling frames: a log event is receipted.
async fn handles_frames(fake: &mut FakeWoven) {
    let id = fake.send_frame(log_event("still here")).await;
    fake.receipted(&[id]).await;
}

/// Rounds of the measurement; each round times one refusal of every token class.
const ROUNDS: usize = 60;

/// How far the relative refusal times of two classes may differ when neither is consistently
/// first or last. Every refusal opens the CA key, signs and runs one conditional update, so
/// quiet machines keep classes within a few percent; a class that skipped the key and the
/// signing would be a quarter or more faster.
const ALLOWED_SPREAD: f64 = 0.15;

/// Rounds in which a class must be the fastest, or the slowest, to be consistently so. By
/// chance each class is the fastest in a third of the rounds, however loaded the machine.
const CONSISTENT_ROUNDS: usize = ROUNDS * 3 / 5;

/// Refusal times of one token class.
struct ClassTimes {
    name: &'static str,
    /// Interquartile mean of its time relative to the mean of its round.
    relative: f64,
    /// Rounds in which it was the fastest.
    fastest: usize,
    /// Rounds in which it was the slowest.
    slowest: usize,
}

/// Time `ROUNDS` refusals of every class after a warm-up attempt each. Comparing within a
/// round cancels drift in machine load, the rotated order keeps a class from always following
/// the same one, and the interquartile mean drops rounds that preemption distorted.
async fn refusal_times(world: &World, classes: &[(&'static str, &[String])]) -> Vec<ClassTimes> {
    let count = classes.len();
    // Attempts spread over enough addresses that the per-address limit never answers.
    let attempt = |token: &str, n: usize| {
        let body = enroll_body(token, &csr());
        let ip = u8::try_from(100 + n % 150).unwrap();
        async move {
            let started = Instant::now();
            let reply = woven(world, ENROLL_PATH, &body, ip, None).await;
            (started.elapsed().as_secs_f64(), reply)
        }
    };
    for (class, (_, tokens)) in classes.iter().enumerate() {
        attempt(&tokens[0], class).await;
    }
    let mut timings = vec![Vec::with_capacity(ROUNDS); count];
    let mut bodies = Vec::new();
    for round in 0..ROUNDS {
        for offset in 0..count {
            let class = (round + offset) % count;
            let token = &classes[class].1[round + 1];
            let (took, reply) = attempt(token, (round + 1) * count + offset).await;
            assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{reply:?}");
            bodies.push(reply.body);
            timings[class].push(took);
        }
    }
    assert!(bodies.windows(2).all(|w| w[0] == w[1]), "{bodies:?}");

    let per_round = f64::from(u32::try_from(count).unwrap());
    let in_round = |round: usize| timings.iter().map(move |times| times[round]).enumerate();
    let mut fastest = vec![0; count];
    let mut slowest = vec![0; count];
    let mut round_means = Vec::with_capacity(ROUNDS);
    for round in 0..ROUNDS {
        let by_time = |a: &(usize, f64), b: &(usize, f64)| a.1.total_cmp(&b.1);
        fastest[in_round(round).min_by(by_time).unwrap().0] += 1;
        slowest[in_round(round).max_by(by_time).unwrap().0] += 1;
        round_means.push(in_round(round).map(|(_, took)| took).sum::<f64>() / per_round);
    }
    classes
        .iter()
        .enumerate()
        .map(|(class, (name, _))| {
            let mut relative: Vec<f64> = timings[class]
                .iter()
                .zip(&round_means)
                .map(|(took, mean)| took / mean)
                .collect();
            relative.sort_by(f64::total_cmp);
            let middle = &relative[ROUNDS / 4..ROUNDS - ROUNDS / 4];
            ClassTimes {
                name,
                relative: middle.iter().sum::<f64>()
                    / f64::from(u32::try_from(middle.len()).unwrap()),
                fastest: fastest[class],
                slowest: slowest[class],
            }
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn refused_tokens_cost_the_same_time() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        let mut used = Vec::new();
        let mut expired = Vec::new();
        for i in 0..=ROUNDS {
            let (token, _) = admin_token(&world).await;
            let ip = u8::try_from(i).unwrap() + 1;
            let reply = woven(&world, ENROLL_PATH, &enroll_body(&token, &csr()), ip, None).await;
            assert_eq!(reply.status, StatusCode::OK, "{reply:?}");
            used.push(token);
            let (token, created) = admin_token(&world).await;
            exec(
                &db,
                "UPDATE enroll_tokens SET expires_at = ? WHERE id = ?",
                "UPDATE enroll_tokens SET expires_at = $1 WHERE id = $2",
                &timestamp(now() - time::Duration::minutes(1)),
                created["id"].as_str().unwrap(),
            )
            .await;
            expired.push(token);
        }
        let wrong: Vec<String> = (0..=ROUNDS)
            .map(|_| Uuid::new_v4().simple().to_string().repeat(2))
            .collect();
        let classes: [(&str, &[String]); 3] =
            [("used", &used), ("expired", &expired), ("wrong", &wrong)];

        let times = refusal_times(&world, &classes).await;
        let by_relative = |a: &&ClassTimes, b: &&ClassTimes| a.relative.total_cmp(&b.relative);
        let quickest = times.iter().min_by(by_relative).unwrap();
        let slowest = times.iter().max_by(by_relative).unwrap();
        // Load on a shared machine can stretch the spread but favors no class, so a class
        // that takes another path is both further off and consistently first or last.
        let spread = slowest.relative / quickest.relative - 1.0;
        let consistent =
            quickest.fastest >= CONSISTENT_ROUNDS || slowest.slowest >= CONSISTENT_ROUNDS;
        assert!(
            spread <= ALLOWED_SPREAD || !consistent,
            "refusal times differ by class: {:?}",
            times
                .iter()
                .map(|t| format!(
                    "{} {:.3} relative, fastest in {} and slowest in {} rounds",
                    t.name, t.relative, t.fastest, t.slowest
                ))
                .collect::<Vec<_>>()
        );
    })
    .await;
}

/// POST an empty enrollment from 127.0.0.1 claiming to come from `forwarded`; returns the
/// status line.
async fn enroll_claiming(rig: &Rig, forwarded: &str) -> String {
    let mut stream = open_tls(rig.port, &rig.anonymous()).await.unwrap();
    let request = format!(
        "POST {ENROLL_PATH} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nX-Forwarded-For: {forwarded}\r\nX-Real-IP: {forwarded}\r\nForwarded: for={forwarded}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    let _ = tokio::time::timeout(WAIT, stream.read_to_string(&mut response)).await;
    response.lines().next().unwrap_or_default().to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn forwarded_headers_do_not_reset_the_enrollment_limit() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db).await;
        for i in 0..20 {
            let status = enroll_claiming(&rig, &format!("203.0.113.{i}")).await;
            assert!(status.starts_with("HTTP/1.1 400"), "{status}");
        }
        let status = enroll_claiming(&rig, "203.0.113.99").await;
        assert!(status.starts_with("HTTP/1.1 429"), "{status}");
        rig.stop().await;
    })
    .await;
}

fn hex_decode(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_self_signed_copy_of_a_host_certificate_is_refused_at_tls() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db).await;
        let host = Identity::enroll(&rig.world, 1).await;
        let real = ClientCertId::parse(host.client().unwrap().cert.as_ref()).unwrap();
        let forged =
            Leaf::self_signed_client(&real.host_id, Some(&hex_decode(&real.serial))).unwrap();
        // The forgery carries the real name and serial, so the database check alone would
        // admit it; only chain verification during the handshake stands in the way.
        assert_eq!(
            ClientCertId::parse(forged.cert.as_ref()),
            Some(real.clone())
        );
        assert!(
            authenticate_peer(rig.world.db(), forged.cert.as_ref(), now())
                .await
                .is_ok()
        );

        let result = FakeWoven::dial(rig.port, &host.with_client(forged)).await;
        let error = result.expect_err("a self-signed certificate was accepted");
        assert!(
            !matches!(error, DialError::Http(_)),
            "refused after TLS: {error:?}"
        );
        let hub = rig.hub();
        assert!(!hub.is_online(&real.host_id));
        // The unverified certificate cannot write diagnostics for the host it names.
        assert_eq!(hub.last_error(&real.host_id), None);
        assert!(
            hub.unattributed_errors()
                .iter()
                .any(|f| f.reason.starts_with("TLS handshake failed")),
            "{:?}",
            hub.unattributed_errors()
        );
        rig.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn disabling_a_host_ends_its_session_within_a_second_and_bars_reconnects() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db).await;
        let (host, mut fake) = rig.woven(2).await;
        let cookie = rig.world.session_for(authz::Who::Admin).await.unwrap();

        let started = Instant::now();
        let reply = rig
            .world
            .app
            .send(
                Call::post(&format!("/api/v1/hosts/{}/disable", host.host_id))
                    .cookie(&cookie)
                    .build(),
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{reply:?}");
        let mut rejected = false;
        let close = loop {
            match fake.receive(Duration::from_secs(1)).await {
                Received::Frame(frame) => {
                    rejected |= matches!(frame.body, Body::Reject(ref r) if r.reason == RejectReason::Revoked);
                }
                Received::Closed { code, reason } => break (code, reason),
                Received::Silent => panic!("the session outlived the disable"),
            }
        };
        let took = started.elapsed();
        assert!(took <= Duration::from_secs(1), "closed after {took:?}");
        assert!(rejected, "no reject revoked before the close");
        assert_eq!(close, (Some(1008), "host revoked".to_owned()));
        // Another task than the one that sends the close frame drops the session from the registry.
        let hub = rig.hub();
        tokio::time::timeout(Duration::from_secs(5), async {
            while hub.is_online(&host.host_id) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the closed session stayed registered");

        let mut again = FakeWoven::dial(rig.port, &host).await.unwrap();
        assert_eq!(
            again.handshake(hello("0.1.0")).await,
            Handshake::Reject(RejectReason::Revoked)
        );

        let reply = rig
            .world
            .app
            .send(
                Call::delete(&format!("/api/v1/hosts/{}", host.host_id))
                    .cookie(&cookie)
                    .build(),
            )
            .await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{reply:?}");
        assert_eq!(
            FakeWoven::dial(rig.port, &host).await.err(),
            Some(DialError::Http(401))
        );
        rig.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_cannot_answer_for_or_report_on_another_hosts_work() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db).await;
        let (a, mut host_a) = rig.woven(3).await;
        let (b, mut host_b) = rig.woven(4).await;
        let (server_a, server_b) = (gw_db::new_id(), gw_db::new_id());
        let (id_a, id_b) = (
            Uuid::parse_str(&server_a).unwrap(),
            Uuid::parse_str(&server_b).unwrap(),
        );
        rig.world.app.state.rbac.entities.register(
            ScopeKind::Server,
            Arc::new(StaticEntities::new(
                ScopeKind::Server,
                &[
                    (server_a.as_str(), Some(a.host_id.as_str())),
                    (server_b.as_str(), Some(b.host_id.as_str())),
                ],
            )),
        );
        let admin = &rig.world.admin.0;
        let actor = CommandActor::User(AuditActor::User {
            id: admin.id.clone(),
            username: admin.username.clone(),
        });
        let command = rig
            .commands()
            .enqueue(NewCommand::new(
                &b.host_id,
                CommandKind::FileList {
                    server_id: id_b,
                    path: "saves".into(),
                },
                actor,
            ))
            .await
            .unwrap();
        let command_id = Uuid::parse_str(&command.id).unwrap();
        assert_eq!(host_b.command().await.command_id, command_id);

        let state = |server_id| {
            Body::Event(Event::ServerState {
                server_id,
                state: ServerRunState::Stopped,
                detail: None,
                exit_code: None,
                config_hash: None,
                console_tail: Vec::new(),
                degraded_steps: Vec::new(),
            })
        };
        let forged = vec![
            host_a
                .send_frame(Body::Result(gw_protocol::event::CommandResult {
                    command_id,
                    outcome: Outcome::Failed {
                        code: "forged".into(),
                        message: "from the wrong host".into(),
                    },
                    data: None,
                }))
                .await,
            host_a.send_frame(state(id_b)).await,
            host_a.send_frame(state(id_a)).await,
        ];
        // Ignored frames are receipted, so Woven stops sending them.
        host_a.receipted(&forged).await;
        let own = host_b.send_frame(state(id_b)).await;
        host_b.receipted(&[own]).await;

        let audit = rig.world.app.audit.events();
        let rejected = |action: &str| {
            audit
                .iter()
                .filter(|e| e.action == action)
                .collect::<Vec<_>>()
        };
        let results = rejected("woven.command_rejected");
        assert_eq!(results.len(), 1, "{audit:?}");
        assert!(matches!(&results[0].actor, AuditActor::Woven { id } if *id == a.host_id));
        let reports = rejected("woven.server_state_rejected");
        assert_eq!(reports.len(), 1, "{audit:?}");
        assert!(matches!(&reports[0].actor, AuditActor::Woven { id } if *id == a.host_id));
        assert_eq!(reports[0].target, Some(("server", server_b.clone())));

        // Host B is unaffected: its command is still open and its own result counts.
        let row = rig.commands().get(&command.id).await.unwrap().unwrap();
        assert_eq!(row.state, states::DISPATCHED);
        host_b.result(command_id, Outcome::Succeeded).await;
        let deadline = tokio::time::Instant::now() + WAIT;
        while rig
            .commands()
            .get(&command.id)
            .await
            .unwrap()
            .unwrap()
            .state
            != states::SUCCEEDED
        {
            assert!(
                tokio::time::Instant::now() < deadline,
                "B's result was not applied"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let hub = rig.hub();
        assert!(hub.is_online(&a.host_id) && hub.is_online(&b.host_id));

        host_a.close().await;
        host_b.close().await;
        rig.stop().await;
    })
    .await;
}

/// A frame of a type the protocol does not have.
fn unknown_type(fake: &mut FakeWoven) -> String {
    let frame = fake.envelope(log_event("x"));
    let mut value = serde_json::to_value(&frame).unwrap();
    value["body"] = serde_json::json!({ "type": "shell_exec", "data": { "line": "id" } });
    value.to_string()
}

/// A frame only the server sends.
fn misdirected(fake: &mut FakeWoven) -> String {
    let frame = fake.envelope(Body::Receipt(gw_protocol::event::Receipt {
        ids: vec![Uuid::new_v4()],
    }));
    frame.encode().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_frames_end_only_the_sending_session() {
    with_each_backend(|db, _| {
        Box::pin(async move {
            let rig = Rig::new(db).await;
            let hub = rig.hub();
            let max_bad = hub.config().max_bad_frames;
            let mut presence = hub.subscribe_presence();
            let (a, mut host_a) = rig.woven(5).await;
            let (b, mut host_b) = rig.woven(6).await;

            // Unknown and server-only types are dropped up to the limit, then end the session.
            for i in 0..max_bad {
                let text = if i % 2 == 0 {
                    unknown_type(&mut host_a)
                } else {
                    misdirected(&mut host_a)
                };
                host_a.try_send_text(text).await.unwrap();
            }
            handles_frames(&mut host_a).await;
            let text = unknown_type(&mut host_a);
            host_a.try_send_text(text).await.unwrap();
            assert_eq!(
                host_a.closed(WAIT).await,
                Some((Some(1008), "protocol violation".to_owned()))
            );
            assert_eq!(
                offline(&mut presence, &a.host_id).await,
                "protocol violation"
            );

            // A binary frame ends the session at once.
            let mut host_a = FakeWoven::connect(rig.port, &a, hello("0.1.0")).await;
            host_a.try_send_binary(vec![0; 16]).await.unwrap();
            assert!(host_a.closed(WAIT).await.is_some());
            assert_eq!(
                offline(&mut presence, &a.host_id).await,
                "protocol violation"
            );

            // A frame over 1 MiB fails the connection before it is read whole.
            let mut host_a = FakeWoven::connect(rig.port, &a, hello("0.1.0")).await;
            let oversized = format!("{{\"pad\":\"{}\"}}", "x".repeat(MAX_FRAME_BYTES));
            // The server may cut the connection while the frame is still being written.
            let _ = host_a.try_send_text(oversized).await;
            assert!(host_a.closed(WAIT).await.is_some());
            assert_eq!(offline(&mut presence, &a.host_id).await, "connection lost");
            let error = hub.last_error(&a.host_id).unwrap();
            assert_eq!(error.stage, ErrorStage::Session);

            // The server carries on: host B never noticed and host A can come back.
            assert!(hub.is_online(&b.host_id));
            handles_frames(&mut host_b).await;
            let mut host_a = FakeWoven::connect(rig.port, &a, hello("0.1.0")).await;
            handles_frames(&mut host_a).await;

            host_a.close().await;
            host_b.close().await;
            rig.stop().await;
        })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_flood_disconnects_only_the_flooding_host() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db).await;
        let hub = rig.hub();
        hub.set_config(HubConfig {
            inbound_rate: 20,
            inbound_burst: 20,
            abuse_after: Duration::from_millis(300),
            ..HubConfig::default()
        });
        let mut presence = hub.subscribe_presence();
        let (a, mut host_a) = rig.woven(7).await;
        let (b, mut host_b) = rig.woven(8).await;

        let mut sent = 0;
        for _ in 0..400 {
            let frame = host_a.envelope(Body::Heartbeat(gw_protocol::event::Heartbeat {
                running: Vec::new(),
            }));
            if host_a.try_send_text(frame.encode().unwrap()).await.is_err() {
                break;
            }
            sent += 1;
        }
        assert!(sent > 20, "only {sent} frames went out");
        assert!(host_a.closed(WAIT).await.is_some());
        // The close frame can be lost to a reset while unread frames remain, so the
        // reason is read on the server side.
        assert_eq!(
            offline(&mut presence, &a.host_id).await,
            "inbound rate limit exceeded"
        );
        let error = hub.last_error(&a.host_id).unwrap();
        assert_eq!(error.stage, ErrorStage::Session);
        assert_eq!(error.reason, "inbound rate limit exceeded");

        assert!(hub.is_online(&b.host_id));
        assert_eq!(hub.last_error(&b.host_id), None);
        handles_frames(&mut host_b).await;

        host_b.close().await;
        rig.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_spoofed_release_does_not_pass_an_old_protocol() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db).await;
        let host = Identity::enroll(&rig.world, 9).await;
        let hub = rig.hub();
        hub.set_config(HubConfig {
            protocol_min: PROTOCOL_VERSION + 1,
            protocol_max: PROTOCOL_VERSION + 1,
            min_woven_version: "0.2.0".into(),
            ..HubConfig::default()
        });
        let update = Handshake::Reject(RejectReason::UpdateRequired {
            min_version: "0.2.0".into(),
        });
        for claimed in ["99.0.0", "0.2.0"] {
            let mut fake = FakeWoven::dial(rig.port, &host).await.unwrap();
            let answer = fake
                .handshake(hello_range(1, PROTOCOL_VERSION, claimed))
                .await;
            assert_eq!(answer, update, "claimed {claimed}");
            assert!(fake.closed(WAIT).await.is_some());
        }
        // A pre-release of the floor sorts below it.
        hub.set_config(HubConfig {
            min_woven_version: "0.2.0".into(),
            ..HubConfig::default()
        });
        let mut fake = FakeWoven::dial(rig.port, &host).await.unwrap();
        assert_eq!(fake.handshake(hello("0.2.0-rc.9")).await, update);
        assert!(!hub.is_online(&host.host_id));
        rig.stop().await;
    })
    .await;
}

#[test]
fn unknown_type_frames_do_not_decode() {
    // Guards the premise of `bad_frames_end_only_the_sending_session`: the protocol has
    // no such type, so the frame can only be counted as bad.
    let mut value: Value = serde_json::json!({
        "v": 1, "id": Uuid::new_v4(), "seq": 1, "sent_at": 0,
        "body": { "type": "shell_exec", "data": { "line": "id" } }
    });
    assert!(gw_protocol::envelope::Envelope::decode(&value.to_string()).is_err());
    value["body"] = serde_json::json!({ "type": "heartbeat", "data": { "running": [] } });
    assert!(gw_protocol::envelope::Envelope::decode(&value.to_string()).is_ok());
}
