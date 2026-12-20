//! IP allow and deny rules: enforcement before routing, trusted-proxy address resolution,
//! automatic blocks, the lockout guard, the routes with their authorization rows and the
//! recovery CLI against a running server.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/auth.rs"]
mod auth_support;
#[path = "support/authz.rs"]
mod authz;
#[path = "../../gw-db/tests/harness.rs"]
mod harness;

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use auth_support::{Call, Reply, TestApp};
use authz::{Case, Ctx, Relation, Who, World, authz_cases, case};
use axum::http::{HeaderValue, Method, StatusCode};
use gw_db::Db;
use gw_db::repo::ip_rules::{IpRuleRepo, IpRuleRow, SqlIpRuleRepo};
use gw_db::repo::roles::USER_ROLE_ID;
use gw_server::cli_ip_rules::IpRulesCli;
use gw_server::http::ipfilter::{self, IpFilter};
use gw_server::jobs::clock::TokioClock;
use gw_server::rbac::catalog::Verb;
use harness::with_each_backend;
use serde_json::{Value, json};

const RULES: &str = "/api/v1/ip-rules";
const KNOWN_RULE: &str = "00000000-0000-7000-8000-0000000001a1";
const KNOWN_RULE_PATH: &str = "/api/v1/ip-rules/00000000-0000-7000-8000-0000000001a1";
const UNKNOWN_RULE_PATH: &str = "/api/v1/ip-rules/00000000-0000-7000-8000-0000000001ff";

fn ip(text: &str) -> IpAddr {
    text.parse().unwrap()
}

async fn add_rule(db: &Db, id: &str, cidr: &str, action: &str) {
    let row = IpRuleRow {
        id: id.to_owned(),
        cidr: cidr.to_owned(),
        action: action.to_owned(),
        source: "manual".into(),
        reason: String::new(),
        expires_at: None,
        created_by: None,
        created_at: "2026-01-01T00:00:00.000Z".into(),
        hits: 0,
    };
    let repo = SqlIpRuleRepo::new(db.clone());
    db.tx(move |tx| Box::pin(async move { repo.insert_in(tx, &row).await }))
        .await
        .unwrap();
}

/// Store a rule directly and apply it, as the API does after a change.
async fn rule(app: &TestApp, cidr: &str, action: &str) {
    add_rule(&app.db, &gw_db::new_id(), cidr, action).await;
    app.state.ip_filter.reload(&app.db).await.unwrap();
}

async fn health_from(app: &TestApp, from: &str) -> StatusCode {
    app.send(Call::get("/healthz").ip_addr(ip(from)).build())
        .await
        .status
}

async fn admin_session(app: &TestApp, from: u8) -> String {
    let (row, password) = app.user("boss", true).await;
    let (reply, cookie) = app.login(&row.username, &password, from).await;
    assert_eq!(reply.status, StatusCode::OK, "{reply:?}");
    cookie.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deny_range_blocks_before_routing_with_a_generic_403() {
    with_each_backend(|db, _| async move {
        let app = TestApp::new(db);
        rule(&app, "198.51.100.0/24", "deny").await;
        for from in ["198.51.100.7", "::ffff:198.51.100.7"] {
            let reply = app
                .send(Call::get("/api/v1/nope").ip_addr(ip(from)).build())
                .await;
            assert_eq!(reply.status, StatusCode::FORBIDDEN, "{from}");
            assert_eq!(reply.body["code"], "forbidden");
            assert_eq!(reply.body["message"], "forbidden");
            // The SPA fallback is refused too.
            let page = app.send(Call::get("/").ip_addr(ip(from)).build()).await;
            assert_eq!(page.status, StatusCode::FORBIDDEN);
        }
        assert_eq!(health_from(&app, "192.0.2.1").await, StatusCode::OK);
        // A refused sign-in never reaches the handler, so it is not audited as a failure.
        let reply = app
            .send(
                Call::post("/api/v1/auth/login")
                    .ip_addr(ip("198.51.100.8"))
                    .json(json!({ "username": "x", "password": "y" }))
                    .build(),
            )
            .await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN);
        assert_eq!(app.audit.actions().len(), 0);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn allowlist_mode_blocks_others_but_not_loopback() {
    with_each_backend(|db, _| async move {
        let app = TestApp::new(db);
        rule(&app, "192.0.2.0/24", "allow").await;
        assert_eq!(health_from(&app, "192.0.2.44").await, StatusCode::OK);
        assert_eq!(
            health_from(&app, "203.0.113.9").await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            health_from(&app, "2001:db8::9").await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(health_from(&app, "127.0.0.1").await, StatusCode::OK);
        assert_eq!(health_from(&app, "::1").await, StatusCode::OK);
        assert_eq!(health_from(&app, "::ffff:127.0.0.1").await, StatusCode::OK);
        // Loopback is exempt from deny rules too, which keeps the host a recovery path.
        rule(&app, "0.0.0.0/0", "deny").await;
        assert_eq!(health_from(&app, "127.0.0.1").await, StatusCode::OK);
        assert_eq!(health_from(&app, "192.0.2.44").await, StatusCode::FORBIDDEN);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_spoofed_forwarded_header_from_an_untrusted_peer_is_ignored() {
    with_each_backend(|db, _| async move {
        let app = TestApp::new(db);
        rule(&app, "198.51.100.0/24", "deny").await;
        rule(&app, "192.0.2.50", "allow").await;
        let spoofed = |from: &str, header: &'static str, value: &'static str| {
            let mut request = Call::get("/healthz").ip_addr(ip(from)).build();
            request
                .headers_mut()
                .insert(header, HeaderValue::from_static(value));
            request
        };
        // A denied peer cannot claim an allowed address.
        for (header, value) in [
            ("x-forwarded-for", "192.0.2.50"),
            ("forwarded", "for=192.0.2.50"),
        ] {
            let reply = app.send(spoofed("198.51.100.7", header, value)).await;
            assert_eq!(reply.status, StatusCode::FORBIDDEN, "{header}");
            let reply = app.send(spoofed("203.0.113.9", header, value)).await;
            assert_eq!(reply.status, StatusCode::FORBIDDEN, "{header}");
        }
        assert!(app.state.client_ip.proxy_misconfigured());
        // A remote peer cannot claim to be local either.
        let reply = app
            .send(spoofed("203.0.113.9", "x-forwarded-for", "127.0.0.1"))
            .await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_trusted_proxy_forwards_the_client_address() {
    with_each_backend(|db, _| async move {
        let app = TestApp::with_config(db.clone(), |config| {
            config.http.trusted_proxies = vec!["10.0.0.5".parse().unwrap()];
        });
        rule(&app, "192.0.2.0/24", "allow").await;
        let via_proxy = |client: &'static str| {
            let mut request = Call::get("/healthz").ip_addr(ip("10.0.0.5")).build();
            request
                .headers_mut()
                .insert("x-forwarded-for", HeaderValue::from_static(client));
            request
        };
        assert_eq!(
            app.send(via_proxy("192.0.2.7")).await.status,
            StatusCode::OK
        );
        assert_eq!(
            app.send(via_proxy("203.0.113.7")).await.status,
            StatusCode::FORBIDDEN
        );
        // A loopback client behind the proxy is not local: the header was present.
        assert_eq!(
            app.send(via_proxy("127.0.0.1")).await.status,
            StatusCode::FORBIDDEN
        );
        assert!(!app.state.client_ip.proxy_misconfigured());
    })
    .await;
}

async fn failed_login(app: &TestApp, from: &str, username: &str) -> StatusCode {
    app.send(
        Call::post("/api/v1/auth/login")
            .ip_addr(ip(from))
            .json(json!({ "username": username, "password": auth_support::password() }))
            .build(),
    )
    .await
    .status
}

/// Runs on the current-thread runtime so tokio's clock can be paused.
#[tokio::test]
async fn the_21st_failure_blocks_the_address_until_the_block_expires() {
    with_each_backend(|db, _| async move {
        let mut app = TestApp::new(db.clone());
        app.state.ip_filter = Arc::new(
            IpFilter::new().with_clock(Arc::new(TokioClock::starting_at(jiff::Timestamp::now()))),
        );
        let (victim, _) = app.user("victim", false).await;
        let attacker = "198.51.100.23";
        let repo = SqlIpRuleRepo::new(db.clone());
        for attempt in 1..=20 {
            let status = failed_login(&app, attacker, &victim.username).await;
            assert!(
                matches!(
                    status,
                    StatusCode::UNAUTHORIZED | StatusCode::TOO_MANY_REQUESTS
                ),
                "attempt {attempt}: {status}"
            );
        }
        assert!(repo.list().await.unwrap().is_empty(), "blocked too early");
        let status = failed_login(&app, attacker, &victim.username).await;
        assert!(matches!(
            status,
            StatusCode::UNAUTHORIZED | StatusCode::TOO_MANY_REQUESTS
        ));

        let rules = repo.list().await.unwrap();
        assert_eq!(rules.len(), 1, "{rules:?}");
        let block = &rules[0].rule;
        assert_eq!(
            (
                block.cidr.as_str(),
                block.action.as_str(),
                block.source.as_str()
            ),
            ("198.51.100.23/32", "deny", "auto")
        );
        let created: jiff::Timestamp = block.created_at.parse().unwrap();
        let expires: jiff::Timestamp = block.expires_at.as_deref().unwrap().parse().unwrap();
        assert_eq!(
            expires.duration_since(created),
            jiff::SignedDuration::from_hours(1)
        );
        assert!(app.audit.actions().contains(&"ip_rule.auto_block"));

        assert_eq!(health_from(&app, attacker).await, StatusCode::FORBIDDEN);
        assert_eq!(health_from(&app, "198.51.100.24").await, StatusCode::OK);

        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(3599)).await;
        assert_eq!(health_from(&app, attacker).await, StatusCode::FORBIDDEN);
        tokio::time::advance(Duration::from_secs(2)).await;
        assert_eq!(health_from(&app, attacker).await, StatusCode::OK);
        tokio::time::resume();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn allowed_and_local_addresses_are_never_blocked_automatically() {
    with_each_backend(|db, _| async move {
        let app = TestApp::new(db.clone());
        rule(&app, "192.0.2.0/24", "allow").await;
        for _ in 0..25 {
            failed_login(&app, "192.0.2.9", "nobody").await;
            failed_login(&app, "127.0.0.1", "nobody").await;
        }
        let rules = SqlIpRuleRepo::new(db).list().await.unwrap();
        assert!(rules.iter().all(|e| e.rule.source == "manual"), "{rules:?}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn rejected_registrations_count_as_failures() {
    with_each_backend(|db, _| async move {
        let app = TestApp::new(db.clone());
        // Registration is closed here: the 404 does not count.
        for _ in 0..25 {
            let status = app
                .send(
                    Call::post("/api/v1/auth/register")
                        .ip_addr(ip("203.0.113.40"))
                        .json(json!({ "username": "x" }))
                        .build(),
                )
                .await
                .status;
            assert_eq!(status, StatusCode::NOT_FOUND);
        }
        assert_eq!(SqlIpRuleRepo::new(db).list().await.unwrap().len(), 0);
    })
    .await;
}

async fn create(app: &TestApp, cookie: &str, from: &str, body: Value) -> Reply {
    app.send(
        Call::post(RULES)
            .ip_addr(ip(from))
            .cookie(cookie)
            .json(body)
            .build(),
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_that_locks_out_the_caller_needs_confirmation() {
    with_each_backend(|db, _| async move {
        let app = TestApp::new(db.clone());
        let cookie = admin_session(&app, 10).await;
        let me = "192.0.2.10";

        let other = json!({ "cidr": "198.51.100.0/24", "action": "allow" });
        let reply = create(&app, &cookie, me, other.clone()).await;
        assert_eq!(reply.status, StatusCode::CONFLICT, "{reply:?}");
        assert_eq!(reply.body["code"], "ip_rule_locks_out_caller");
        assert!(reply.body["message"].as_str().unwrap().contains(me));
        assert_eq!(
            SqlIpRuleRepo::new(db.clone()).list().await.unwrap().len(),
            0
        );

        // Including the caller needs no confirmation.
        let mine = create(
            &app,
            &cookie,
            me,
            json!({ "cidr": "192.0.2.0/28", "action": "allow", "reason": "office" }),
        )
        .await;
        assert_eq!(mine.status, StatusCode::CREATED, "{mine:?}");
        assert_eq!(mine.body["cidr"], "192.0.2.0/28");
        assert_eq!(mine.body["created_by_name"], "boss");
        let reply = create(&app, &cookie, me, other).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{reply:?}");

        // Removing the only allow rule covering the caller would lock them out.
        let path = format!("{RULES}/{}", mine.body["id"].as_str().unwrap());
        let reply = app
            .send(Call::delete(&path).ip_addr(ip(me)).cookie(&cookie).build())
            .await;
        assert_eq!(reply.status, StatusCode::CONFLICT);
        assert_eq!(reply.body["code"], "ip_rule_locks_out_caller");

        // A deny over the caller needs confirmation too; confirmed, it applies at once.
        let deny = json!({ "cidr": "::ffff:192.0.2.10", "action": "deny" });
        let reply = create(&app, &cookie, me, deny.clone()).await;
        assert_eq!(reply.status, StatusCode::CONFLICT);
        let mut confirmed = deny;
        confirmed["confirm_lockout"] = json!(true);
        let reply = create(&app, &cookie, me, confirmed).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{reply:?}");
        assert_eq!(reply.body["cidr"], "192.0.2.10/32");
        let session = app
            .send(
                Call::get("/api/v1/session")
                    .ip_addr(ip(me))
                    .cookie(&cookie)
                    .build(),
            )
            .await;
        assert_eq!(session.status, StatusCode::FORBIDDEN);

        // From the host itself every change goes through without confirmation.
        let local = app
            .send(
                Call::get(RULES)
                    .ip_addr(ip("127.0.0.1"))
                    .cookie(&cookie)
                    .build(),
            )
            .await;
        assert_eq!(local.status, StatusCode::OK);
        assert_eq!(local.body["your_ip"], "127.0.0.1");
        assert_eq!(local.body["your_ip_local"], true);
        assert!(local.body["local_bypassed_last_hour"].as_u64().unwrap() >= 1);
        assert_eq!(local.body["allowlist_mode"], true);
        assert_eq!(local.body["rules"].as_array().unwrap().len(), 3);
        let reply = app
            .send(
                Call::delete(&path)
                    .ip_addr(ip("127.0.0.1"))
                    .cookie(&cookie)
                    .build(),
            )
            .await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT);

        let events = app.audit.events();
        let created: Vec<_> = events
            .iter()
            .filter(|e| e.action == "ip_rule.create")
            .collect();
        assert_eq!(created.len(), 3);
        assert!(created[2].summary.contains("confirmed"));
        assert!(events.iter().any(|e| e.action == "ip_rule.delete"));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn rule_input_is_validated() {
    with_each_backend(|db, _| async move {
        let app = TestApp::new(db);
        let cookie = admin_session(&app, 10).await;
        let me = "192.0.2.10";
        for body in [
            json!({ "cidr": "not-an-ip", "action": "deny" }),
            json!({ "cidr": "10.0.0.0/33", "action": "deny" }),
            json!({ "cidr": "fe80::1%eth0", "action": "deny" }),
            json!({ "cidr": "10.0.0.0/8", "action": "block" }),
            json!({ "cidr": "10.0.0.0/8", "action": "deny", "reason": "a\nb" }),
            json!({ "cidr": "10.0.0.0/8", "action": "deny", "reason": "x".repeat(257) }),
            json!({ "cidr": "10.0.0.0/8", "action": "deny", "expires_in_secs": 5 }),
            json!({ "cidr": "10.0.0.0/8", "action": "deny", "extra": 1 }),
        ] {
            let reply = create(&app, &cookie, me, body.clone()).await;
            assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{body}: {reply:?}");
        }
        let body = json!({ "cidr": "10.9.9.9/8", "action": "deny", "expires_in_secs": 3600 });
        let reply = create(&app, &cookie, me, body.clone()).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{reply:?}");
        assert_eq!(reply.body["cidr"], "10.0.0.0/8");
        assert!(reply.body["expires_at"].is_string());
        let reply = create(&app, &cookie, me, body).await;
        assert_eq!(reply.status, StatusCode::CONFLICT);
        assert_eq!(reply.body["code"], "ip_rule_exists");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_cli_clear_applies_while_the_server_runs() {
    with_each_backend(|db, _| async move {
        let mut app = TestApp::new(db.clone());
        app.state.ip_filter = Arc::new(IpFilter::new().with_refresh(Duration::from_millis(50)));
        add_rule(&db, &gw_db::new_id(), "198.51.100.0/24", "deny").await;
        let task = ipfilter::start(&app.state).await.unwrap();
        assert_eq!(
            health_from(&app, "198.51.100.9").await,
            StatusCode::FORBIDDEN
        );

        let cli = IpRulesCli::new(db.clone(), app.audit.clone());
        let out = cli.clear(false).await.unwrap();
        assert!(out.contains("deleted 1 IP rules"), "{out}");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while health_from(&app, "198.51.100.9").await != StatusCode::OK {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the running server kept the cleared rule"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(app.audit.actions().contains(&"ip_rule.clear"));
        app.state.shutdown.cancel();
        task.await.unwrap();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_cli_allow_lifts_automatic_blocks_and_warns() {
    with_each_backend(|db, _| async move {
        let repo = SqlIpRuleRepo::new(db.clone());
        let auto = IpRuleRow {
            id: gw_db::new_id(),
            cidr: "198.51.100.23/32".into(),
            action: "deny".into(),
            source: "auto".into(),
            reason: String::new(),
            expires_at: Some("2999-01-01T00:00:00.000Z".into()),
            created_by: None,
            created_at: "2026-01-01T00:00:00.000Z".into(),
            hits: 0,
        };
        assert!(repo.upsert_auto(&auto).await.unwrap());
        add_rule(&db, &gw_db::new_id(), "198.51.100.0/25", "deny").await;
        let app = TestApp::new(db.clone());
        let cli = IpRulesCli::new(db.clone(), app.audit.clone());
        let out = cli.allow("198.51.100.0/24", "my office").await.unwrap();
        assert!(
            out.contains("added an allow rule for 198.51.100.0/24"),
            "{out}"
        );
        assert!(out.contains("lifted 1 automatic blocks"), "{out}");
        assert!(out.contains("198.51.100.0/25"), "{out}");
        assert!(out.contains("allowlist mode is now on"), "{out}");
        let rules = repo.list().await.unwrap();
        assert!(rules.iter().all(|e| e.rule.source == "manual"));
        assert_eq!(rules.len(), 2);
        let again = cli.allow("198.51.100.0/24", "").await.unwrap();
        assert!(again.contains("already has an allow rule"), "{again}");
        assert!(cli.allow("nope", "").await.is_err());
        assert!(cli.clear(true).await.unwrap().contains("deleted 0"));
        assert!(cli.list().await.unwrap().contains("198.51.100.0/24"));
    })
    .await;
}

fn deny_body(_: &Ctx) -> Value {
    json!({ "cidr": "203.0.113.0/24", "action": "deny" })
}

fn route_cases() -> Vec<Case> {
    use Relation::Own;
    use Who::{Admin, Anonymous, Named, Operator, ServiceAccount, Unrelated};
    let (ok, created, gone, unauth, forbidden, hidden) = (
        StatusCode::OK,
        StatusCode::CREATED,
        StatusCode::NO_CONTENT,
        StatusCode::UNAUTHORIZED,
        StatusCode::FORBIDDEN,
        StatusCode::NOT_FOUND,
    );
    vec![
        case(Method::GET, RULES, Anonymous, Own, unauth),
        case(Method::GET, RULES, Unrelated, Own, forbidden),
        case(Method::GET, RULES, Operator, Own, forbidden),
        case(Method::GET, RULES, ServiceAccount, Own, forbidden),
        case(Method::GET, RULES, Named("rulemgr"), Own, ok),
        case(Method::GET, RULES, Admin, Own, ok),
        case(Method::POST, RULES, Anonymous, Own, unauth).with_body(deny_body),
        case(Method::POST, RULES, Unrelated, Own, forbidden).with_body(deny_body),
        case(Method::POST, RULES, Operator, Own, forbidden).with_body(deny_body),
        case(Method::POST, RULES, Admin, Own, created).with_body(deny_body),
        case(Method::DELETE, KNOWN_RULE_PATH, Anonymous, Own, unauth),
        case(Method::DELETE, KNOWN_RULE_PATH, Unrelated, Own, forbidden),
        case(Method::DELETE, UNKNOWN_RULE_PATH, Unrelated, Own, forbidden),
        case(Method::DELETE, UNKNOWN_RULE_PATH, Admin, Own, hidden),
        case(Method::DELETE, KNOWN_RULE_PATH, Named("rulemgr"), Own, gone),
        case(Method::DELETE, KNOWN_RULE_PATH, Admin, Own, hidden),
    ]
}

#[tokio::test(flavor = "multi_thread")]
async fn ip_rule_routes_allow_deny_and_hide() {
    with_each_backend(|db, _| async move {
        let mut world = World::new(db.clone()).await;
        world
            .add_user("rulemgr", &[USER_ROLE_ID], &[Verb::SettingsManage])
            .await;
        add_rule(&db, KNOWN_RULE, "198.51.100.0/24", "deny").await;
        world.app.state.ip_filter.reload(&db).await.unwrap();
        authz_cases(&world, &route_cases()).await;
    })
    .await;
}
