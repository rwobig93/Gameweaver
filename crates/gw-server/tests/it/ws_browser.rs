//! The browser WebSocket on a real listener: handshake checks, per-topic authorization,
//! live role and grant changes, session revocation, resume, backpressure and limits.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness, ws_support};

use std::sync::Arc;
use std::time::{Duration, Instant};

use auth_support::{Call, Reply};
use authz::{Who, World};
use axum::http::{Method, StatusCode};
use gw_db::Db;
use gw_db::repo::ip_rules::{IpRuleRepo, IpRuleRow, SqlIpRuleRepo};
use gw_db::repo::job_runs::SqlJobRunRepo;
use gw_db::repo::roles::{RoleRepo, SqlRoleRepo, USER_ROLE_ID};
use gw_db::repo::sessions::{SessionRepo, SqlSessionRepo};
use gw_protocol::browser::{
    ClientMessage, ErrorCode, EventPayload, NotificationLevel, ServerMessage, UnsubscribeReason,
    close_code,
};
use gw_server::auth::OpaqueToken;
use gw_server::auth::session::{SessionKey, SessionRevoked, Sessions};
use gw_server::client_ip::{ClientIpResolver, IpNet};
use gw_server::events::{EventBus, Topic};
use gw_server::jobs::{
    Audience, Job, JobContext, JobFuture, JobReport, JobScheduler, Schedule, SchedulerOptions,
    SystemClock,
};
use gw_server::notifications::NewNotification;
use gw_server::rbac::cache::{GrantCache, Invalidation};
use gw_server::rbac::{EntityLookups, RbacState, Verb};
use gw_server::ws::{SocketHub, SocketLimits};
use harness::with_each_backend;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use ws_support::{Client, Incoming, Live, PATIENCE, PERIODIC_PATIENCE};

fn note(text: &str) -> EventPayload {
    EventPayload::System {
        message: text.into(),
    }
}

async fn serve_with(db: Db, bus: EventBus, limits: SocketLimits) -> (World, Live) {
    let mut world = World::new(db).await;
    world.app.state = world
        .app
        .state
        .clone()
        .with_realtime(bus, SocketHub::new(limits));
    let live = Live::start(world.app.state.clone()).await;
    (world, live)
}

async fn serve(db: Db) -> (World, Live) {
    serve_with(db, EventBus::new(), SocketLimits::default()).await
}

async fn rest(
    world: &World,
    cookie: &str,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> Reply {
    let mut call = Call::new(method, path).cookie(cookie);
    if let Some(body) = body {
        call = call.json(body);
    }
    world.app.send(call.build()).await
}

async fn cookie(world: &World, who: Who) -> String {
    world
        .session_for(who)
        .await
        .expect("account with a session")
}

fn user_id(world: &World, who: Who) -> String {
    world.account(who).expect("account").0.id.clone()
}

fn forbidden(topic: &str) -> ServerMessage {
    ServerMessage::Error {
        code: ErrorCode::Forbidden,
        message: "you cannot subscribe to this topic".into(),
        topic: Some(topic.into()),
    }
}

fn is_subscribed(message: &ServerMessage, topic: &str) -> bool {
    matches!(message, ServerMessage::Subscribed { topic: t, .. } if t == topic)
}

#[tokio::test(flavor = "multi_thread")]
async fn handshake_needs_a_session_cookie_and_the_servers_origin() {
    with_each_backend(|db, _| async move {
        let (world, live) = serve(db).await;
        let owner = cookie(&world, Who::Owner).await;
        let origin = live.origin();

        let mut ok = Client::connect(live.addr, Some(&owner), Some(&origin))
            .await
            .expect("same origin is accepted");
        ok.send(&ClientMessage::Ping).await;
        assert_eq!(ok.expect_message().await, ServerMessage::Pong);

        for (label, cookie, origin, expect) in [
            (
                "cross-origin",
                Some(&owner),
                Some("http://evil.example"),
                403,
            ),
            (
                "another port",
                Some(&owner),
                Some("http://127.0.0.1:1"),
                403,
            ),
            ("null origin", Some(&owner), Some("null"), 403),
            ("no origin", Some(&owner), None, 403),
            ("no session", None, Some(origin.as_str()), 401),
        ] {
            let refused = Client::connect(live.addr, cookie.map(String::as_str), origin)
                .await
                .err();
            assert_eq!(refused, Some(expect), "{label}");
        }

        // The session id is never read from the URL.
        for query in [format!("?session={owner}"), format!("?gw_session={owner}")] {
            let refused =
                Client::connect_to(live.addr, &format!("/api/ws{query}"), None, Some(&origin))
                    .await
                    .err();
            assert_eq!(refused, Some(401), "{query}");
        }

        let disabled = cookie(&world, Who::Disabled).await;
        let refused = Client::connect(live.addr, Some(&disabled), Some(&origin))
            .await
            .err();
        assert_eq!(refused, Some(401), "disabled accounts have no session");

        ok.close().await;
        live.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_origin_must_equal_the_configured_public_url() {
    with_each_backend(|db, _| async move {
        let app = auth_support::TestApp::with_config(db, |config| {
            config.http.public_url = Some("https://gw.example.test".into());
        });
        let (user, password) = app.user("pub-user", true).await;
        let _ = user;
        let (_, session) = app.login("pub-user", &password, 7).await;
        let session = session.expect("session cookie");
        let live = Live::start(app.state.clone()).await;
        // The Host header matches the listener, but only the public URL's origin is allowed.
        for origin in [live.origin(), "http://gw.example.test".into()] {
            let refused = Client::connect(live.addr, Some(&session), Some(&origin))
                .await
                .err();
            assert_eq!(refused, Some(403), "{origin}");
        }
        let accepted = Client::connect(
            live.addr,
            Some(&session),
            Some("https://GW.example.test:443"),
        )
        .await;
        assert!(accepted.is_ok());
        live.stop().await;
    })
    .await;
}

/// Reports a line and waits until it is canceled.
struct Reporting(&'static str, Audience);

impl Job for Reporting {
    fn name(&self) -> &'static str {
        self.0
    }
    fn description(&self) -> &'static str {
        "test"
    }
    fn schedule(&self) -> Schedule {
        Schedule::Interval(Duration::from_hours(1))
    }
    fn audience(&self) -> Audience {
        self.1
    }
    fn run<'a>(&'a self, ctx: &'a JobContext) -> JobFuture<'a> {
        Box::pin(async {
            ctx.cancel.cancelled().await;
            ctx.progress.info("stopping");
            Ok(JobReport::default())
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_run_is_live_for_the_people_who_may_read_it() {
    with_each_backend(|db, _| async move {
        let mut world = World::new(db.clone()).await;
        for (name, verb) in [("jobs", Verb::JobsManage), ("games", Verb::GameManage)] {
            world.add_user(name, &[USER_ROLE_ID], &[verb]).await;
        }
        let bus = EventBus::new();
        let state = world
            .app
            .state
            .clone()
            .with_realtime(bus, SocketHub::new(SocketLimits::default()));
        let token = CancellationToken::new();
        let jobs = Arc::new(JobScheduler::new(
            vec![
                Arc::new(Reporting("test.games", Audience::GameManagers)),
                Arc::new(Reporting("test.server", Audience::Operators)),
            ],
            Arc::new(SqlJobRunRepo::new(db)),
            Arc::new(SystemClock),
            jiff::tz::TimeZone::UTC,
            token.clone(),
            SchedulerOptions::default(),
        ));
        jobs.publish_to(Arc::clone(&state.events));
        world.app.state = state.with_jobs(Arc::clone(&jobs));
        let live = Live::start(world.app.state.clone()).await;

        let of_games = jobs.trigger("test.games").await.unwrap();
        let of_server = jobs.trigger("test.server").await.unwrap();
        let topic = |run: &str| format!("job:{run}");
        let missing = topic("missing");

        let mut operator = live
            .connect(&cookie(&world, Who::Named("jobs")).await)
            .await;
        for topic in [topic(&of_games), topic(&of_server)] {
            operator.subscribe(&topic).await;
            assert!(is_subscribed(&operator.expect_message().await, &topic));
        }
        operator.subscribe(&missing).await;
        assert_eq!(operator.expect_message().await, forbidden(&missing));

        let mut games = live
            .connect(&cookie(&world, Who::Named("games")).await)
            .await;
        for topic in [topic(&of_server), missing, "jobs".to_owned()] {
            games.subscribe(&topic).await;
            assert_eq!(games.expect_message().await, forbidden(&topic));
        }
        let run = topic(&of_games);
        games.subscribe(&run).await;
        assert!(is_subscribed(&games.expect_message().await, &run));
        let mut stranger = live.connect(&cookie(&world, Who::Unrelated).await).await;
        stranger.subscribe(&run).await;
        assert_eq!(stranger.expect_message().await, forbidden(&run));

        jobs.cancel(&of_games).await.unwrap();
        let mut lines = Vec::new();
        loop {
            match games.expect_message().await {
                ServerMessage::Event {
                    payload: EventPayload::JobLog { lines: new },
                    ..
                } => lines.extend(new.into_iter().map(|line| line.text)),
                ServerMessage::Event {
                    payload: EventPayload::JobRun { run },
                    ..
                } if run.outcome == "canceled" => break,
                ServerMessage::Event { .. } => {}
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(lines, ["stopping", "canceled by an operator"]);
        token.cancel();
        jobs.join().await;
        live.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn subscriptions_follow_the_topics_access_rules() {
    with_each_backend(|db, _| async move {
        let (world, live) = serve(db).await;
        let e = world.entities.clone();
        let me = |who| user_id(&world, who);

        // Owner: sees its own entities and notifications, not others' or jobs.
        let mut owner = live.connect(&cookie(&world, Who::Owner).await).await;
        for topic in [
            format!("server:{}", e.server_own),
            format!("host:{}", e.host_own),
            format!("notifications:{}", me(Who::Owner)),
            "system".to_owned(),
        ] {
            owner.subscribe(&topic).await;
            assert!(
                is_subscribed(&owner.expect_message().await, &topic),
                "{topic}"
            );
        }
        for topic in [
            format!("server:{}", e.server_other),
            format!("host:{}", e.host_other),
            format!("notifications:{}", me(Who::Unrelated)),
            "jobs".to_owned(),
        ] {
            owner.subscribe(&topic).await;
            assert_eq!(owner.expect_message().await, forbidden(&topic), "{topic}");
        }

        // Unrelated sees nothing of someone else's server, and a missing server looks the
        // same as a forbidden one.
        let mut stranger = live.connect(&cookie(&world, Who::Unrelated).await).await;
        for topic in [
            format!("server:{}", e.server_own),
            format!("server:{}", gw_db::new_id()),
        ] {
            stranger.subscribe(&topic).await;
            assert_eq!(
                stranger.expect_message().await,
                forbidden(&topic),
                "{topic}"
            );
        }

        // A view grant on one server does not reach its host.
        let mut viewer = live
            .connect(&cookie(&world, Who::Granted(gw_server::rbac::Level::View)).await)
            .await;
        let server_topic = format!("server:{}", e.server_own);
        viewer.subscribe(&server_topic).await;
        assert!(is_subscribed(&viewer.expect_message().await, &server_topic));
        let host_topic = format!("host:{}", e.host_own);
        viewer.subscribe(&host_topic).await;
        assert_eq!(viewer.expect_message().await, forbidden(&host_topic));

        // Admin holds every verb globally, but notifications stay private to their owner.
        let mut admin = live.connect(&cookie(&world, Who::Admin).await).await;
        for topic in ["jobs".to_owned(), format!("server:{}", e.server_other)] {
            admin.subscribe(&topic).await;
            assert!(
                is_subscribed(&admin.expect_message().await, &topic),
                "{topic}"
            );
        }
        let private = format!("notifications:{}", me(Who::Owner));
        admin.subscribe(&private).await;
        assert_eq!(admin.expect_message().await, forbidden(&private));

        // The runs of a job are for operators. Without a job scheduler no run is known.
        let run = format!("job:{}", gw_db::new_id());
        admin.subscribe(&run).await;
        assert_eq!(admin.expect_message().await, forbidden(&run));

        // Malformed and unknown topics are validation errors.
        for topic in ["", "server", "server:", "nope:1", "jobs:1", "server:../x"] {
            owner.subscribe(topic).await;
            match owner.expect_message().await {
                ServerMessage::Error { code, .. } => {
                    assert_eq!(code, ErrorCode::Validation, "{topic:?}");
                }
                other => panic!("{topic:?}: {other:?}"),
            }
        }
        owner.send_text("{not json").await;
        assert!(matches!(
            owner.expect_message().await,
            ServerMessage::Error {
                code: ErrorCode::Validation,
                ..
            }
        ));
        owner.send_text(r#"{"type":"nope"}"#).await;
        assert!(matches!(
            owner.expect_message().await,
            ServerMessage::Error {
                code: ErrorCode::Validation,
                ..
            }
        ));
        // Errors leave the connection open.
        owner.send(&ClientMessage::Ping).await;
        assert_eq!(owner.expect_message().await, ServerMessage::Pong);
        live.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn events_arrive_in_order_and_stop_after_unsubscribe() {
    with_each_backend(|db, _| async move {
        let (world, live) = serve(db).await;
        let mut client = live.connect(&cookie(&world, Who::Unrelated).await).await;
        client.subscribe("system").await;
        let ServerMessage::Subscribed { seq, epoch, .. } = client.expect_message().await else {
            panic!("expected subscribed");
        };
        assert_eq!(seq, 0);
        assert_eq!(epoch, live.state.events.epoch());
        let bus = &live.state.events;
        for n in 1..=3 {
            bus.publish(&Topic::system(), note(&n.to_string())).unwrap();
        }
        for n in 1..=3u64 {
            assert_eq!(
                client.expect_message().await,
                ServerMessage::Event {
                    topic: "system".into(),
                    seq: n,
                    payload: note(&n.to_string())
                }
            );
        }
        client
            .send(&ClientMessage::Unsubscribe {
                topic: "system".into(),
            })
            .await;
        client.send(&ClientMessage::Ping).await;
        assert_eq!(client.expect_message().await, ServerMessage::Pong);
        bus.publish(&Topic::system(), note("after")).unwrap();
        client.expect_silence(Duration::from_millis(300)).await;
        live.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reconnecting_client_resumes_or_is_told_to_resync() {
    with_each_backend(|db, _| async move {
        let (world, live) = serve(db).await;
        let bus = &live.state.events;
        for n in 1..=3 {
            bus.publish(&Topic::system(), note(&n.to_string())).unwrap();
        }
        let epoch = bus.epoch().to_owned();
        let resume = |since_seq, epoch: &str| ClientMessage::Subscribe {
            topic: "system".into(),
            since_seq: Some(since_seq),
            epoch: Some(epoch.to_owned()),
        };
        let mut client = live.connect(&cookie(&world, Who::Unrelated).await).await;

        client.send(&resume(1, &epoch)).await;
        assert!(matches!(
            client.expect_message().await,
            ServerMessage::Subscribed { seq: 3, .. }
        ));
        for n in [2, 3] {
            assert!(matches!(
                client.expect_message().await,
                ServerMessage::Event { seq, .. } if seq == n
            ));
        }
        bus.publish(&Topic::system(), note("live")).unwrap();
        assert!(matches!(
            client.expect_message().await,
            ServerMessage::Event { seq: 4, .. }
        ));

        for (label, message) in [
            ("sequence from another run", resume(2, "another-run")),
            ("sequence ahead of the topic", resume(99, &epoch)),
        ] {
            client.send(&message).await;
            assert!(
                matches!(
                    client.expect_message().await,
                    ServerMessage::Subscribed { .. }
                ),
                "{label}"
            );
            assert!(
                matches!(
                    client.expect_message().await,
                    ServerMessage::ResyncRequired { seq: 4, .. }
                ),
                "{label}"
            );
        }
        // Without an epoch the sequence cannot be trusted either.
        client
            .send(&ClientMessage::Subscribe {
                topic: "system".into(),
                since_seq: Some(1),
                epoch: None,
            })
            .await;
        let _subscribed = client.expect_message().await;
        assert!(matches!(
            client.expect_message().await,
            ServerMessage::ResyncRequired { .. }
        ));
        live.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_consumer_gets_resync_required_instead_of_a_backlog() {
    with_each_backend(|db, _| async move {
        // A small ring and queue so that falling behind is visible; the client below stops
        // reading while far more data is published than the socket buffers hold.
        let limits = SocketLimits {
            queue: 4,
            write_timeout: Duration::from_secs(60),
            ..SocketLimits::default()
        };
        let (world, live) = serve_with(db, EventBus::with_capacity(8, 0), limits).await;
        let mut client = live.connect(&cookie(&world, Who::Unrelated).await).await;
        client.subscribe("system").await;
        assert!(matches!(
            client.expect_message().await,
            ServerMessage::Subscribed { .. }
        ));

        let bus = Arc::clone(&live.state.events);
        let filler = "x".repeat(30_000);
        let published = 4000u64;
        for n in 0..published {
            bus.publish(&Topic::system(), note(&format!("{n}{filler}")))
                .unwrap();
            if n % 8 == 0 {
                tokio::task::yield_now().await;
            }
        }

        let mut delivered = 0u64;
        let mut resync_at = None;
        let deadline = Instant::now() + Duration::from_secs(20);
        while resync_at.is_none() && Instant::now() < deadline {
            match client.next_within(Duration::from_secs(5)).await {
                Incoming::Message(ServerMessage::Event { .. }) => delivered += 1,
                Incoming::Message(ServerMessage::ResyncRequired { topic, seq }) => {
                    assert_eq!(topic, "system");
                    resync_at = Some(seq);
                }
                other => panic!("unexpected {other:?} after {delivered} events"),
            }
        }
        let seq = resync_at.expect("a resync_required message");
        assert!(seq <= published && seq > 0, "{seq}");
        assert!(
            delivered < published,
            "skipped events are dropped, not buffered: {delivered} of {published}"
        );

        // The subscription continues after the resync.
        // The forwarder can still be behind the ring when a marker is published (it may have
        // been re-seated while the burst was running), in which case it skips the marker and
        // reports another resync. A fresh marker published once it caught up must arrive.
        let mut seen = false;
        for _ in 0..20 {
            bus.publish(&Topic::system(), note("after")).unwrap();
            let quiet = Instant::now() + Duration::from_secs(2);
            while Instant::now() < quiet {
                match client.next_within(Duration::from_secs(2)).await {
                    Incoming::Message(ServerMessage::Event { payload, .. })
                        if payload == note("after") =>
                    {
                        seen = true;
                        break;
                    }
                    Incoming::Message(
                        ServerMessage::Event { .. } | ServerMessage::ResyncRequired { .. },
                    )
                    | Incoming::Silence => {}
                    other => panic!("{other:?}"),
                }
            }
            if seen {
                break;
            }
        }
        assert!(seen, "the subscription continues after a resync");
        live.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sign_out_closes_that_sessions_sockets_within_a_second() {
    with_each_backend(|db, _| async move {
        let (world, live) = serve(db).await;
        let me = cookie(&world, Who::Owner).await;
        let other_tab = cookie(&world, Who::Owner).await;
        let mut socket = live.connect(&me).await;
        let mut sibling = live.connect(&other_tab).await;
        let mut other_user = live.connect(&cookie(&world, Who::Unrelated).await).await;
        for client in [&mut socket, &mut sibling, &mut other_user] {
            client.send(&ClientMessage::Ping).await;
            assert_eq!(client.expect_message().await, ServerMessage::Pong);
        }

        let started = Instant::now();
        let reply = rest(&world, &me, Method::POST, "/api/v1/auth/logout", None).await;
        assert!(reply.status.is_success(), "{:?}", reply.status);
        let code = socket.expect_close(Duration::from_secs(1)).await;
        assert_eq!(code, Some(close_code::SESSION_ENDED));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );

        // Another session of the same user and other users are untouched.
        sibling.send(&ClientMessage::Ping).await;
        assert_eq!(sibling.expect_message().await, ServerMessage::Pong);

        // Signing out everywhere closes the remaining sockets of that user only.
        let reply = rest(&world, &other_tab, Method::DELETE, "/api/v1/sessions", None).await;
        assert!(reply.status.is_success(), "{:?}", reply.status);
        assert_eq!(
            sibling.expect_close(Duration::from_secs(1)).await,
            Some(close_code::SESSION_ENDED)
        );
        other_user.send(&ClientMessage::Ping).await;
        assert_eq!(other_user.expect_message().await, ServerMessage::Pong);
        live.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rotated_session_keeps_its_socket_and_the_new_id_controls_it() {
    with_each_backend(|db, _| async move {
        let (world, live) = serve(db).await;
        let old = cookie(&world, Who::Owner).await;
        let mut socket = live.connect(&old).await;
        let sessions = Sessions::new(world.db(), &world.app.state.auth);
        let current = sessions.authenticate(&old).await.unwrap();
        let issued = sessions.rotate(&current).await.unwrap();
        socket.send(&ClientMessage::Ping).await;
        assert_eq!(socket.expect_message().await, ServerMessage::Pong);
        sessions.revoke(&current.user.id, issued.key).await.unwrap();
        assert_eq!(
            socket.expect_close(Duration::from_secs(1)).await,
            Some(close_code::SESSION_ENDED)
        );
        live.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_check_that_outruns_the_rotation_notice_does_not_end_the_socket() {
    with_each_backend(|db, _| async move {
        let limits = SocketLimits {
            recheck_interval: Duration::from_millis(100),
            ..SocketLimits::default()
        };
        let (world, live) = serve_with(db, EventBus::new(), limits).await;
        let old = cookie(&world, Who::Owner).await;
        let mut socket = live.connect(&old).await;
        let sessions = Sessions::new(world.db(), &world.app.state.auth);
        let current = sessions.authenticate(&old).await.unwrap();

        // The database changes first and the notice follows later, as in a real rotation.
        let new_key = SessionKey(OpaqueToken::generate().unwrap().hash());
        let repo = SqlSessionRepo::new(world.db().clone());
        let (from, to) = (current.key.0, new_key.0);
        world
            .db()
            .tx(move |tx| {
                Box::pin(
                    async move { repo.rotate_in(tx, &from, &to, "2030-01-01T00:00:00Z").await },
                )
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(250)).await;
        world.app.state.auth.hub.publish(SessionRevoked::Rotated {
            user_id: current.user.id.clone(),
            from: current.key,
            to: new_key,
        });

        socket.send(&ClientMessage::Ping).await;
        assert_eq!(socket.expect_message().await, ServerMessage::Pong);
        live.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn role_and_grant_changes_apply_to_open_sockets_without_signing_out() {
    with_each_backend(|db, _| async move {
        let mut world = World::new(db).await;
        world.app.state = world
            .app
            .state
            .clone()
            .with_realtime(EventBus::new(), SocketHub::default());
        let live = Live::start(world.app.state.clone()).await;
        let (member, _) = world.add_user("w-live", &[USER_ROLE_ID], &[]).await;
        let member_cookie = cookie(&world, Who::Named("w-live")).await;
        let admin = cookie(&world, Who::Admin).await;

        let reply = rest(
            &world,
            &admin,
            Method::POST,
            "/api/v1/roles",
            Some(json!({"name": "job-watchers", "verbs": ["jobs.manage"]})),
        )
        .await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
        let role = reply.body["id"].as_str().unwrap().to_owned();
        let assign = format!("/api/v1/users/{}/roles/{role}", member.id);
        let status = rest(&world, &admin, Method::PUT, &assign, None)
            .await
            .status;
        assert_eq!(status, StatusCode::NO_CONTENT);

        let mut socket = live.connect(&member_cookie).await;
        for topic in ["jobs", "system"] {
            socket.subscribe(topic).await;
            assert!(is_subscribed(&socket.expect_message().await, topic));
        }
        let bus = &live.state.events;
        bus.publish(&Topic::jobs(), note("job one")).unwrap();
        assert!(matches!(
            socket.expect_message().await,
            ServerMessage::Event { ref topic, .. } if topic == "jobs"
        ));

        // The role is taken away while the socket is open.
        let status = rest(&world, &admin, Method::DELETE, &assign, None)
            .await
            .status;
        assert_eq!(status, StatusCode::NO_CONTENT);
        bus.publish(&Topic::jobs(), note("job two")).unwrap();
        loop {
            match socket.expect_message().await {
                ServerMessage::Unsubscribed { topic, reason } => {
                    assert_eq!(
                        (topic.as_str(), reason),
                        ("jobs", UnsubscribeReason::Forbidden)
                    );
                    break;
                }
                // Only the event published before the change can still be in flight.
                ServerMessage::Event { payload, .. } => {
                    assert_eq!(payload, note("job one"));
                }
                other => panic!("{other:?}"),
            }
        }
        // No event of the lost topic follows, other topics keep flowing, and the user is
        // still signed in.
        bus.publish(&Topic::jobs(), note("job three")).unwrap();
        bus.publish(&Topic::system(), note("still here")).unwrap();
        assert!(matches!(
            socket.expect_message().await,
            ServerMessage::Event { ref topic, .. } if topic == "system"
        ));
        socket.expect_silence(Duration::from_millis(200)).await;
        let session = rest(&world, &member_cookie, Method::GET, "/api/v1/session", None).await;
        assert_eq!(session.status, StatusCode::OK);
        socket.subscribe("jobs").await;
        assert_eq!(socket.expect_message().await, forbidden("jobs"));

        // Giving the role back applies just as live.
        let status = rest(&world, &admin, Method::PUT, &assign, None)
            .await
            .status;
        assert_eq!(status, StatusCode::NO_CONTENT);
        socket.subscribe("jobs").await;
        assert!(is_subscribed(&socket.expect_message().await, "jobs"));
        live.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revoked_entity_grant_ends_only_that_subscription() {
    with_each_backend(|db, _| async move {
        let (mut world, live) = serve(db).await;
        let (member, _) = world.add_user("w-sharee", &[USER_ROLE_ID], &[]).await;
        let sharee = cookie(&world, Who::Named("w-sharee")).await;
        let admin = cookie(&world, Who::Admin).await;
        let server = world.entities.server_own.clone();
        let topic = format!("server:{server}");

        let mut socket = live.connect(&sharee).await;
        socket.subscribe(&topic).await;
        assert_eq!(socket.expect_message().await, forbidden(&topic));

        let reply = rest(
            &world,
            &admin,
            Method::POST,
            "/api/v1/grants",
            Some(json!({
                "principal_type": "user", "principal_id": member.id,
                "permission": "level:view", "scope_type": "server", "scope_id": server,
            })),
        )
        .await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
        let grant = reply.body["id"].as_str().unwrap().to_owned();
        socket.subscribe(&topic).await;
        assert!(is_subscribed(&socket.expect_message().await, &topic));
        socket.subscribe("system").await;
        assert!(is_subscribed(&socket.expect_message().await, "system"));
        live.state
            .events
            .publish(&Topic::server(&server), note("up"))
            .unwrap();
        assert!(matches!(
            socket.expect_message().await,
            ServerMessage::Event { .. }
        ));

        let path = format!("/api/v1/grants/{grant}");
        let status = rest(&world, &admin, Method::DELETE, &path, None)
            .await
            .status;
        assert_eq!(status, StatusCode::NO_CONTENT);
        live.state
            .events
            .publish(&Topic::server(&server), note("down"))
            .unwrap();
        assert_eq!(
            socket.expect_message().await,
            ServerMessage::Unsubscribed {
                topic: topic.clone(),
                reason: UnsubscribeReason::Forbidden
            }
        );
        live.state
            .events
            .publish(&Topic::system(), note("ok"))
            .unwrap();
        assert!(matches!(
            socket.expect_message().await,
            ServerMessage::Event { ref topic, .. } if topic == "system"
        ));
        live.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn changes_announced_to_the_bus_reach_open_sockets() {
    with_each_backend(|db, _| async move {
        let (mut world, live) = serve(db).await;
        let (member, _) = world.add_user("w-announced", &[USER_ROLE_ID], &[]).await;
        let session = cookie(&world, Who::Named("w-announced")).await;
        let admin = cookie(&world, Who::Admin).await;
        let role = {
            let reply = rest(
                &world,
                &admin,
                Method::POST,
                "/api/v1/roles",
                Some(json!({"name": "announced", "verbs": ["jobs.manage"]})),
            )
            .await;
            reply.body["id"].as_str().unwrap().to_owned()
        };
        let roles = SqlRoleRepo::new(world.db().clone());
        let (user, role_id) = (member.id.clone(), role.clone());
        let at = "2026-01-01T00:00:00.000Z";
        let assigning = roles.clone();
        let (u, r) = (user.clone(), role_id.clone());
        world
            .db()
            .tx(move |tx| Box::pin(async move { assigning.assign_in(tx, &u, &r, at).await }))
            .await
            .unwrap();
        world.app.state.events.access_changed(
            &world.app.state.rbac.cache,
            &Invalidation::User(user.clone()),
        );

        let mut socket = live.connect(&session).await;
        socket.subscribe("jobs").await;
        assert!(is_subscribed(&socket.expect_message().await, "jobs"));

        // Another process removes the role in the database and announces it.
        world
            .db()
            .tx(move |tx| Box::pin(async move { roles.unassign_in(tx, &user, &role_id).await }))
            .await
            .unwrap();
        live.state
            .events
            .access_changed(&live.state.rbac.cache, &Invalidation::All);
        assert_eq!(
            socket.expect_message().await,
            ServerMessage::Unsubscribed {
                topic: "jobs".into(),
                reason: UnsubscribeReason::Forbidden
            }
        );
        live.stop().await;
    })
    .await;
}

/// Recheck interval of the periodic-check tests: short, so they finish quickly, but longer than
/// a check takes in a loaded run. The socket loop serves a due recheck ahead of client frames,
/// so a check slower than the interval would leave every ping unanswered.
const PERIODIC_RECHECK: Duration = Duration::from_millis(500);

#[tokio::test(flavor = "multi_thread")]
async fn revocations_made_in_another_process_are_found_by_the_periodic_check() {
    with_each_backend(|db, _| async move {
        let limits = SocketLimits {
            recheck_interval: PERIODIC_RECHECK,
            ..SocketLimits::default()
        };
        let mut world = World::new(db).await;
        // Short-lived cached grants, so a change written straight to the database shows up
        // at the next periodic check.
        world.app.state.rbac = Arc::new(RbacState {
            cache: GrantCache::new(Duration::from_millis(50)),
            entities: EntityLookups::default(),
        });
        world.app.state = world
            .app
            .state
            .clone()
            .with_realtime(EventBus::new(), SocketHub::new(limits));
        let live = Live::start(world.app.state.clone()).await;
        let (member, _) = world.add_user("w-remote", &[USER_ROLE_ID], &[]).await;
        let session = cookie(&world, Who::Named("w-remote")).await;
        let other = cookie(&world, Who::Unrelated).await;
        let mut socket = live.connect(&session).await;
        let mut bystander = live.connect(&other).await;

        // The recovery CLI deletes the session directly: nothing is published in this process.
        let sessions = SqlSessionRepo::new(world.db().clone());
        let owned = sessions.list_for_user(&member.id).await.unwrap();
        assert_eq!(owned.len(), 1);
        assert!(sessions.delete(&owned[0].id_hash).await.unwrap());
        assert_eq!(
            socket.expect_close(PERIODIC_PATIENCE).await,
            Some(close_code::SESSION_ENDED)
        );
        bystander.send(&ClientMessage::Ping).await;
        assert_eq!(
            bystander.expect_message_within(PERIODIC_PATIENCE).await,
            ServerMessage::Pong
        );
        live.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rule_that_refuses_an_open_sockets_address_closes_it() {
    with_each_backend(|db, _| async move {
        let limits = SocketLimits {
            recheck_interval: PERIODIC_RECHECK,
            ..SocketLimits::default()
        };
        let mut world = World::new(db).await;
        world.app.state.client_ip = Arc::new(ClientIpResolver::new(vec![IpNet::host(
            "127.0.0.1".parse().unwrap(),
        )]));
        world.app.state = world
            .app
            .state
            .clone()
            .with_realtime(EventBus::new(), SocketHub::new(limits));
        let live = Live::start(world.app.state.clone()).await;
        let session = cookie(&world, Who::Owner).await;
        let other = cookie(&world, Who::Unrelated).await;
        let origin = live.origin();
        let from = |address: &'static str| {
            let (session, origin, addr) = (session.clone(), origin.clone(), live.addr);
            async move {
                Client::connect_with(
                    addr,
                    "/api/ws",
                    Some(&session),
                    Some(&origin),
                    &[("x-forwarded-for", address)],
                )
                .await
                .expect("websocket handshake")
            }
        };
        let mut remote = from("198.51.100.7").await;
        let mut elsewhere = from("203.0.113.9").await;
        let mut local = live.connect(&other).await;

        let row = IpRuleRow {
            id: gw_db::new_id(),
            cidr: "198.51.100.0/24".into(),
            action: "deny".into(),
            source: "manual".into(),
            reason: String::new(),
            expires_at: None,
            created_by: None,
            created_at: "2026-01-01T00:00:00.000Z".into(),
            hits: 0,
        };
        let repo = SqlIpRuleRepo::new(world.db().clone());
        world
            .db()
            .tx(move |tx| Box::pin(async move { repo.insert_in(tx, &row).await }))
            .await
            .unwrap();
        world.app.state.ip_filter.reload(world.db()).await.unwrap();

        assert_eq!(
            remote.expect_close(PERIODIC_PATIENCE).await,
            Some(close_code::POLICY)
        );
        for socket in [&mut elsewhere, &mut local] {
            socket.send(&ClientMessage::Ping).await;
            assert_eq!(
                socket.expect_message_within(PERIODIC_PATIENCE).await,
                ServerMessage::Pong
            );
        }
        live.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn idle_connections_are_closed_and_pings_keep_them_open() {
    with_each_backend(|db, _| async move {
        let limits = SocketLimits {
            idle_timeout: Duration::from_millis(500),
            ..SocketLimits::default()
        };
        let (world, live) = serve_with(db, EventBus::new(), limits).await;
        let session = cookie(&world, Who::Unrelated).await;
        let mut quiet = live.connect(&session).await;
        let mut chatty = live.connect(&session).await;
        for _ in 0..6 {
            chatty.send(&ClientMessage::Ping).await;
            assert_eq!(chatty.expect_message().await, ServerMessage::Pong);
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        assert_eq!(
            quiet.expect_close(Duration::from_secs(2)).await,
            Some(close_code::IDLE_TIMEOUT)
        );
        chatty.send(&ClientMessage::Ping).await;
        assert_eq!(chatty.expect_message().await, ServerMessage::Pong);
        live.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn message_and_subscription_limits_hold() {
    with_each_backend(|db, _| async move {
        let (world, live) = serve(db).await;
        let admin = cookie(&world, Who::Admin).await;

        // At most 64 subscriptions; the 65th is refused and the connection stays open.
        let mut client = live.connect(&admin).await;
        for n in 0..64 {
            client.subscribe(&format!("server:s{n}")).await;
            assert!(is_subscribed(
                &client.expect_message().await,
                &format!("server:s{n}")
            ));
        }
        client.subscribe("server:s64").await;
        assert!(matches!(
            client.expect_message().await,
            ServerMessage::Error {
                code: ErrorCode::LimitExceeded,
                ..
            }
        ));
        // Subscribing again to a held topic is not a new subscription.
        client.subscribe("server:s0").await;
        assert!(is_subscribed(&client.expect_message().await, "server:s0"));
        client.close().await;

        // Binary frames and oversized messages end the connection.
        let mut binary = live.connect(&admin).await;
        binary.send_binary(vec![1, 2, 3]).await;
        assert_eq!(
            binary.expect_close(PATIENCE).await,
            Some(close_code::POLICY)
        );
        let mut big = live.connect(&admin).await;
        big.send_text(&"x".repeat(70 * 1024)).await;
        big.expect_close(PATIENCE).await;

        // Flooding is cut off.
        let mut flood = live.connect(&admin).await;
        for _ in 0..400 {
            flood.send(&ClientMessage::Ping).await;
        }
        assert_eq!(
            flood.expect_close(PATIENCE).await,
            Some(close_code::RATE_LIMITED)
        );
        live.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn connections_are_capped_per_account_and_released_on_close() {
    with_each_backend(|db, _| async move {
        let limits = SocketLimits {
            max_per_user: 2,
            max_connections: 3,
            ..SocketLimits::default()
        };
        let (world, live) = serve_with(db, EventBus::new(), limits).await;
        let owner = cookie(&world, Who::Owner).await;
        let one = live.connect(&owner).await;
        let _two = live.connect(&owner).await;
        let refused = Client::connect(live.addr, Some(&owner), Some(&live.origin()))
            .await
            .err();
        assert_eq!(refused, Some(429));
        // Another account is still admitted until the server-wide cap.
        let admin = cookie(&world, Who::Admin).await;
        let _three = live.connect(&admin).await;
        let unrelated = cookie(&world, Who::Unrelated).await;
        let refused = Client::connect(live.addr, Some(&unrelated), Some(&live.origin()))
            .await
            .err();
        assert_eq!(refused, Some(429));

        one.close().await;
        let deadline = Instant::now() + PATIENCE;
        loop {
            if Client::connect(live.addr, Some(&owner), Some(&live.origin()))
                .await
                .is_ok()
            {
                break;
            }
            assert!(Instant::now() < deadline, "the slot was never released");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        live.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn notifications_are_pushed_to_the_recipients_sockets_only() {
    with_each_backend(|db, _| async move {
        let (world, live) = serve(db).await;
        let owner_id = user_id(&world, Who::Owner);
        let owner_cookie = cookie(&world, Who::Owner).await;
        let mut owner = live.connect(&owner_cookie).await;
        let mut stranger = live.connect(&cookie(&world, Who::Unrelated).await).await;
        owner.subscribe(&format!("notifications:{owner_id}")).await;
        let _ = owner.expect_message().await;
        stranger.subscribe("system").await;
        let _ = stranger.expect_message().await;

        let notifier = live.state.notifier().unwrap();
        let created = notifier
            .notify(
                NewNotification::new(&owner_id, NotificationLevel::Warning, "Disk is full")
                    .body("The backup volume is at 98%")
                    .link("/servers/abc"),
            )
            .await
            .unwrap();
        match owner.expect_message().await {
            ServerMessage::Event {
                topic,
                seq,
                payload,
            } => {
                assert_eq!(topic, format!("notifications:{owner_id}"));
                assert_eq!(seq, 1);
                assert_eq!(
                    payload,
                    EventPayload::Notification {
                        notification: created.clone()
                    }
                );
            }
            other => panic!("{other:?}"),
        }

        // Marking it read tells every tab.
        let path = format!("/api/v1/notifications/{}/read", created.id);
        let status = rest(&world, &owner_cookie, Method::POST, &path, None)
            .await
            .status;
        assert_eq!(status, StatusCode::NO_CONTENT);
        match owner.expect_message().await {
            ServerMessage::Event { payload, .. } => {
                assert_eq!(payload, EventPayload::NotificationRead { id: created.id });
            }
            other => panic!("{other:?}"),
        }
        stranger.expect_silence(Duration::from_millis(200)).await;
        live.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn server_shutdown_closes_sockets_with_going_away() {
    with_each_backend(|db, _| async move {
        let (world, live) = serve(db).await;
        let mut client = live.connect(&cookie(&world, Who::Owner).await).await;
        client.send(&ClientMessage::Ping).await;
        assert_eq!(client.expect_message().await, ServerMessage::Pong);
        live.state.shutdown.cancel();
        assert_eq!(
            client.expect_close(PATIENCE).await,
            Some(close_code::GOING_AWAY)
        );
        live.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_periodic_check_slower_than_its_interval_does_not_starve_client_frames() {
    with_each_backend(|db, _| async move {
        // Every check takes far longer than the interval, so one is always running.
        let stall = Duration::from_secs(3);
        let limits = SocketLimits {
            recheck_interval: Duration::from_millis(200),
            recheck_stall: stall,
            ..SocketLimits::default()
        };
        let (mut world, live) = serve_with(db, EventBus::new(), limits).await;
        let (member, _) = world.add_user("w-slow", &[USER_ROLE_ID], &[]).await;
        let session = cookie(&world, Who::Named("w-slow")).await;
        let mut socket = live.connect(&session).await;

        let started = Instant::now();
        while started.elapsed() < stall + Duration::from_secs(1) {
            socket.send(&ClientMessage::Ping).await;
            assert_eq!(
                socket.expect_message_within(Duration::from_secs(2)).await,
                ServerMessage::Pong,
                "a ping is answered while a check is running"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        let sessions = SqlSessionRepo::new(world.db().clone());
        let owned = sessions.list_for_user(&member.id).await.unwrap();
        assert_eq!(owned.len(), 1);
        assert!(sessions.delete(&owned[0].id_hash).await.unwrap());
        assert_eq!(
            socket.expect_close(PERIODIC_PATIENCE).await,
            Some(close_code::SESSION_ENDED)
        );
        live.stop().await;
    })
    .await;
}
