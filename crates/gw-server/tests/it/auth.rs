//! Local sign-in, sessions, CSRF, throttling, setup and password flows on every backend.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, harness};

use std::time::Duration;

use auth_support::{Call, TestApp, all_sessions, password, set_all_sessions};
use axum::http::{StatusCode, header};
use futures_util::future::join_all;
use gw_db::repo::roles::{ADMIN_ROLE_ID, RoleRepo, SqlRoleRepo};
use gw_db::repo::sessions::{SessionRepo, SqlSessionRepo};
use gw_server::app::{AppState, build_router};
use gw_server::audit::{AuditActor, AuditOutcome};
use gw_server::auth::accounts::Accounts;
use gw_server::auth::session::SessionRevoked;
use gw_server::auth::throttle::Limit;
use gw_server::auth::{OpaqueToken, now, timestamp};
use gw_server::config::ServerConfig;
use harness::with_each_backend;
use serde_json::json;
use tower::ServiceExt;

#[tokio::test(flavor = "multi_thread")]
async fn unknown_user_and_wrong_password_cost_the_same_and_answer_alike() {
    with_each_backend(|db, _| async move {
        let app = TestApp::new(db);
        let (alice, _) = app.user("alice", false).await;
        // The password hash dominates the time of a refusal, so both must compute exactly one.
        let passwords = &app.state.auth.passwords;
        passwords.warm_up().await;
        for i in 0..5_u8 {
            let before = passwords.runs();
            let (reply, _) = app.login(&alice.username, &password(), 10 + i).await;
            assert_eq!(passwords.runs() - before, 1, "wrong password");
            assert_eq!(reply.status, StatusCode::UNAUTHORIZED);

            let before = passwords.runs();
            let (reply_unknown, _) = app.login(&format!("ghost{i}"), &password(), 20 + i).await;
            assert_eq!(passwords.runs() - before, 1, "unknown user");
            assert_eq!(reply_unknown.status, StatusCode::UNAUTHORIZED);
            // Identical bodies apart from the request id.
            assert_eq!(reply.body["code"], reply_unknown.body["code"]);
            assert_eq!(reply.body["message"], reply_unknown.body["message"]);
        }
        let denied = app
            .audit
            .events()
            .into_iter()
            .filter(|e| e.action == "auth.login" && e.outcome == AuditOutcome::Denied)
            .count();
        assert_eq!(denied, 10);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sixth_rapid_attempt_from_one_ip_gets_429_with_retry_after() {
    with_each_backend(|db, _| async move {
        let app = TestApp::new(db);
        let (alice, pw) = app.user("alice", false).await;
        for _ in 0..5 {
            let (reply, _) = app.login(&alice.username, &password(), 7).await;
            assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
        }
        // Even the right password is refused while the address is throttled.
        let (reply, cookie) = app.login(&alice.username, &pw, 7).await;
        assert_eq!(reply.status, StatusCode::TOO_MANY_REQUESTS);
        assert!(cookie.is_none());
        let retry: u64 = reply.headers[header::RETRY_AFTER]
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        assert!(retry >= 1);
        assert_eq!(reply.body["code"], "rate_limited");
        // Another address is not affected.
        let (reply, _) = app.login(&alice.username, &pw, 8).await;
        assert_eq!(reply.status, StatusCode::OK);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_wrong_passwords_from_many_addresses_stop_at_the_account_limit() {
    with_each_backend(|db, _| async move {
        let app = TestApp::new(db);
        let (alice, pw) = app.user("alice", false).await;
        let burst = Limit::PER_ACCOUNT.burst as usize;
        let guesses: Vec<String> = (0..burst * 4).map(|_| password()).collect();
        // Every guess comes from its own address, so only the per-account limit applies, and
        // all of them are in flight before any password check finishes.
        let replies = join_all(guesses.iter().zip(100_u8..).map(|(guess, ip)| {
            app.send(
                Call::post("/api/v1/auth/login")
                    .ip(ip)
                    .json(json!({ "username": alice.username, "password": guess }))
                    .build(),
            )
        }))
        .await;
        let checked = replies
            .iter()
            .filter(|r| r.status == StatusCode::UNAUTHORIZED)
            .count();
        let limited = replies
            .iter()
            .filter(|r| r.status == StatusCode::TOO_MANY_REQUESTS)
            .count();
        assert_eq!(
            checked, burst,
            "only the account limit may reach the password check"
        );
        assert_eq!(limited, replies.len() - burst);
        let denied = app
            .audit
            .events()
            .into_iter()
            .filter(|e| e.action == "auth.login" && e.outcome == AuditOutcome::Denied)
            .count();
        assert_eq!(denied, burst);
        // The account backs off for every address, even with the right password.
        let (reply, _) = app.login(&alice.username, &pw, 99).await;
        assert_eq!(reply.status, StatusCode::TOO_MANY_REQUESTS);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_wrong_current_passwords_stop_at_the_account_limit() {
    with_each_backend(|db, _| async move {
        let app = TestApp::new(db);
        let (alice, pw) = app.user("alice", false).await;
        let (_, cookie) = app.login(&alice.username, &pw, 1).await;
        let cookie = cookie.unwrap();
        let burst = Limit::PER_ACCOUNT.burst as usize;
        let guesses: Vec<String> = (0..burst * 3).map(|_| password()).collect();
        let replies = join_all(guesses.iter().map(|guess| {
            app.send(
                Call::post("/api/v1/me/password")
                    .cookie(&cookie)
                    .json(json!({ "current_password": guess, "new_password": password() }))
                    .build(),
            )
        }))
        .await;
        let checked = replies
            .iter()
            .filter(|r| r.status == StatusCode::BAD_REQUEST)
            .count();
        assert_eq!(
            checked, burst,
            "only the account limit may reach the password check"
        );
        assert!(replies.iter().all(|r| matches!(
            r.status,
            StatusCode::BAD_REQUEST | StatusCode::TOO_MANY_REQUESTS
        )));
    })
    .await;
}

#[tokio::test]
async fn post_without_csrf_header_is_403() {
    let app = build_router(AppState::new(ServerConfig::default()));
    for uri in ["/api/v1/auth/login", "/api/v1/setup", "/api/v1/me/password"] {
        let request = Call::post(uri)
            .without_csrf()
            .json(json!({ "username": "a", "password": "b" }))
            .build();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{uri}");
    }
    let request = Call::delete("/api/v1/sessions").without_csrf().build();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[tokio::test(flavor = "multi_thread")]
async fn cross_origin_post_is_403() {
    with_each_backend(|db, _| async move {
        let app = TestApp::with_config(db, |c| {
            c.http.public_url = Some("https://gw.example.com".into());
        });
        let (alice, pw) = app.user("alice", false).await;
        let mut request = Call::post("/api/v1/auth/login")
            .json(json!({ "username": alice.username, "password": pw }))
            .build();
        request
            .headers_mut()
            .insert(header::ORIGIN, "https://evil.example".parse().unwrap());
        assert_eq!(app.send(request).await.status, StatusCode::FORBIDDEN);
        let mut request = Call::post("/api/v1/auth/login")
            .json(json!({ "username": alice.username, "password": pw }))
            .build();
        request
            .headers_mut()
            .insert(header::ORIGIN, "https://gw.example.com".parse().unwrap());
        assert_eq!(app.send(request).await.status, StatusCode::OK);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn login_rotates_the_session_id() {
    with_each_backend(|db, _| async move {
        let app = TestApp::new(db);
        let (alice, pw) = app.user("alice", false).await;
        let (reply, first) = app.login(&alice.username, &pw, 1).await;
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.body["user"]["username"], "alice");
        let first = first.unwrap();
        let set_cookie = reply.headers[header::SET_COOKIE].to_str().unwrap();
        assert!(set_cookie.starts_with("__Host-gw_session="), "{set_cookie}");
        assert!(set_cookie.contains("HttpOnly") && set_cookie.contains("Secure"));

        // Signing in again while holding a session replaces it.
        let request = Call::post("/api/v1/auth/login")
            .cookie(&first)
            .json(json!({ "username": "alice@example.com", "password": pw }))
            .build();
        let reply = app.send(request).await;
        assert_eq!(reply.status, StatusCode::OK);
        let second = reply.session_cookie().unwrap();
        assert_ne!(first, second);
        assert_eq!(app.session_status(&first).await, StatusCode::UNAUTHORIZED);
        assert_eq!(app.session_status(&second).await, StatusCode::OK);
        assert_eq!(all_sessions(&app.db).await.len(), 1);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn session_reports_user_permissions_and_csrf() {
    with_each_backend(|db, _| async move {
        let app = TestApp::new(db);
        let (admin, pw) = app.user("root", true).await;
        let (_, cookie) = app.login(&admin.username, &pw, 1).await;
        let reply = app
            .send(
                Call::get("/api/v1/session")
                    .cookie(&cookie.unwrap())
                    .build(),
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.body["user"]["id"], admin.id.as_str());
        assert_eq!(reply.body["permissions"]["admin"], true);
        assert_eq!(reply.body["csrf"]["header"], "x-gw-csrf");
        assert_eq!(reply.body["insecure_cookie"], false);
        assert_eq!(reply.body["session"]["mfa_satisfied"], true);
        assert!(reply.body["user"].get("password_hash").is_none());
        assert_eq!(
            app.send(Call::get("/api/v1/session").build()).await.status,
            StatusCode::UNAUTHORIZED
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn plain_http_uses_an_unprefixed_cookie_and_flags_it() {
    with_each_backend(|db, _| async move {
        let app = TestApp::with_config(db, |c| {
            c.http.public_url = Some("http://127.0.0.1:8080".into());
        });
        let (alice, pw) = app.user("alice", false).await;
        let (reply, cookie) = app.login(&alice.username, &pw, 1).await;
        let set_cookie = reply.headers[header::SET_COOKIE].to_str().unwrap();
        assert!(set_cookie.starts_with("gw_session="), "{set_cookie}");
        assert!(!set_cookie.contains("Secure"));
        let mut request = Call::get("/api/v1/session").build();
        request.headers_mut().insert(
            header::COOKIE,
            format!("gw_session={}", cookie.unwrap()).parse().unwrap(),
        );
        let reply = app.send(request).await;
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.body["insecure_cookie"], true);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn idle_and_absolute_expired_sessions_get_401() {
    with_each_backend(|db, _| async move {
        let app = TestApp::new(db);
        let (alice, pw) = app.user("alice", false).await;

        let (_, cookie) = app.login(&alice.username, &pw, 1).await;
        let cookie = cookie.unwrap();
        assert_eq!(app.session_status(&cookie).await, StatusCode::OK);
        let idle_since = timestamp(now() - Duration::from_mins(31));
        set_all_sessions(&app.db, "last_seen_at", &idle_since).await;
        assert_eq!(app.session_status(&cookie).await, StatusCode::UNAUTHORIZED);
        assert!(
            all_sessions(&app.db).await.is_empty(),
            "expired row removed"
        );

        let (_, cookie) = app.login(&alice.username, &pw, 1).await;
        let cookie = cookie.unwrap();
        set_all_sessions(&app.db, "absolute_expiry", &timestamp(now())).await;
        assert_eq!(app.session_status(&cookie).await, StatusCode::UNAUTHORIZED);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn password_change_revokes_other_sessions_and_rotates_the_current_one() {
    with_each_backend(|db, _| async move {
        let app = TestApp::new(db);
        let (alice, pw) = app.user("alice", false).await;
        let (bob, bob_pw) = app.user("bob", false).await;
        let (_, current) = app.login(&alice.username, &pw, 1).await;
        let (_, other) = app.login(&alice.username, &pw, 2).await;
        let (_, bobs) = app.login(&bob.username, &bob_pw, 3).await;
        let (current, other, bobs) = (current.unwrap(), other.unwrap(), bobs.unwrap());
        let mut events = app.state.auth.hub.subscribe();

        let new_pw = password();
        let wrong = app
            .send(
                Call::post("/api/v1/me/password")
                    .cookie(&current)
                    .json(json!({ "current_password": password(), "new_password": new_pw }))
                    .build(),
            )
            .await;
        assert_eq!(wrong.status, StatusCode::BAD_REQUEST);
        assert_eq!(app.session_status(&other).await, StatusCode::OK);

        let short = app
            .send(
                Call::post("/api/v1/me/password")
                    .cookie(&current)
                    .json(json!({ "current_password": pw, "new_password": "short" }))
                    .build(),
            )
            .await;
        assert_eq!(short.status, StatusCode::BAD_REQUEST);

        let reply = app
            .send(
                Call::post("/api/v1/me/password")
                    .cookie(&current)
                    .json(json!({ "current_password": pw, "new_password": new_pw }))
                    .build(),
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK);
        let rotated = reply.session_cookie().unwrap();
        assert_ne!(rotated, current);
        assert_eq!(app.session_status(&rotated).await, StatusCode::OK);
        assert_eq!(app.session_status(&current).await, StatusCode::UNAUTHORIZED);
        assert_eq!(app.session_status(&other).await, StatusCode::UNAUTHORIZED);
        assert_eq!(app.session_status(&bobs).await, StatusCode::OK);

        let mut seen = Vec::new();
        while let Ok(event) = events.try_recv() {
            seen.push(event);
        }
        assert!(seen.iter().any(|e| matches!(
            e,
            SessionRevoked::User { user_id, keep: Some(_) } if *user_id == alice.id
        )));
        assert!(seen.iter().any(|e| matches!(
            e,
            SessionRevoked::Rotated { user_id, .. } if *user_id == alice.id
        )));

        let (old, _) = app.login(&alice.username, &pw, 4).await;
        assert_eq!(old.status, StatusCode::UNAUTHORIZED);
        let (new, _) = app.login(&alice.username, &new_pw, 4).await;
        assert_eq!(new.status, StatusCode::OK);
        assert!(app.audit.actions().contains(&"user.password_change"));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn disabling_a_user_revokes_their_sessions() {
    with_each_backend(|db, _| async move {
        let app = TestApp::new(db);
        let (alice, pw) = app.user("alice", false).await;
        let (_, a) = app.login(&alice.username, &pw, 1).await;
        let (_, b) = app.login(&alice.username, &pw, 2).await;
        let mut events = app.state.auth.hub.subscribe();

        Accounts::new(&app.db, &app.state.auth)
            .set_disabled(&alice.id, true, AuditActor::LocalCli)
            .await
            .unwrap();
        assert_eq!(
            app.session_status(&a.unwrap()).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            app.session_status(&b.unwrap()).await,
            StatusCode::UNAUTHORIZED
        );
        let left = SqlSessionRepo::new(app.db.clone())
            .list_for_user(&alice.id)
            .await
            .unwrap();
        assert_eq!(left.len(), 0);
        assert_eq!(
            events.try_recv().unwrap(),
            SessionRevoked::User {
                user_id: alice.id.clone(),
                keep: None
            }
        );
        // The right password no longer signs in, with the same generic error.
        let (reply, _) = app.login(&alice.username, &pw, 3).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
        assert_eq!(reply.body["message"], "invalid username or password");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn database_stores_only_session_id_hashes() {
    with_each_backend(|db, _| async move {
        let app = TestApp::new(db);
        let (alice, pw) = app.user("alice", false).await;
        let (_, cookie) = app.login(&alice.username, &pw, 1).await;
        let cookie = cookie.unwrap();
        let token = OpaqueToken::parse(&cookie).unwrap();
        let rows = all_sessions(&app.db).await;
        assert_eq!(rows.len(), 1);
        let (id_hash, _, ip, ua) = &rows[0];
        assert_eq!(id_hash.as_slice(), token.hash().as_slice());
        let hex_hash = gw_server::auth::hex(id_hash);
        assert_ne!(hex_hash, cookie);
        for text in [ip.as_deref(), ua.as_deref()].into_iter().flatten() {
            assert!(!text.contains(&cookie));
        }
        // The raw id bytes never appear either.
        let raw = (0..32)
            .map(|i| u8::from_str_radix(&cookie[i * 2..i * 2 + 2], 16).unwrap())
            .collect::<Vec<u8>>();
        assert_ne!(id_hash, &raw);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn logout_and_logout_everywhere() {
    with_each_backend(|db, _| async move {
        let app = TestApp::new(db);
        let (alice, pw) = app.user("alice", false).await;
        let (_, a) = app.login(&alice.username, &pw, 1).await;
        let (_, b) = app.login(&alice.username, &pw, 2).await;
        let (_, c) = app.login(&alice.username, &pw, 3).await;
        let (a, b, c) = (a.unwrap(), b.unwrap(), c.unwrap());

        let reply = app
            .send(Call::post("/api/v1/auth/logout").cookie(&a).build())
            .await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT);
        assert_eq!(reply.session_cookie().as_deref(), Some(""));
        assert_eq!(app.session_status(&a).await, StatusCode::UNAUTHORIZED);
        assert_eq!(app.session_status(&b).await, StatusCode::OK);

        let reply = app
            .send(Call::delete("/api/v1/sessions").cookie(&b).build())
            .await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT);
        assert_eq!(app.session_status(&b).await, StatusCode::UNAUTHORIZED);
        assert_eq!(app.session_status(&c).await, StatusCode::UNAUTHORIZED);

        // Logging out without a session is harmless.
        let reply = app.send(Call::post("/api/v1/auth/logout").build()).await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn first_run_setup_creates_one_admin_with_the_token() {
    with_each_backend(|db, _| async move {
        let app = TestApp::new(db);
        app.state.auth.start(&app.db).await.unwrap();
        let token_file = app.dir.path().join("setup-token");
        let token = std::fs::read_to_string(&token_file).unwrap();
        let token = token.trim().to_owned();
        assert_eq!(token.len(), 64);

        let status = app.send(Call::get("/api/v1/setup").build()).await;
        assert_eq!(status.body["required"], true);

        let body = |token: &str, username: &str| {
            json!({
                "token": token,
                "username": username,
                "email": format!("{username}@example.com"),
                "password": password(),
            })
        };
        let wrong = OpaqueToken::generate().unwrap().to_hex().to_string();
        let reply = app
            .send(
                Call::post("/api/v1/setup")
                    .json(body(&wrong, "admin"))
                    .build(),
            )
            .await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN);

        // Two racing requests with the valid token: exactly one creates an admin.
        let (first, second) = tokio::join!(
            app.send(
                Call::post("/api/v1/setup")
                    .ip(2)
                    .json(body(&token, "admin"))
                    .build()
            ),
            app.send(
                Call::post("/api/v1/setup")
                    .ip(3)
                    .json(body(&token, "other"))
                    .build()
            ),
        );
        let mut statuses = [first.status, second.status];
        statuses.sort();
        assert_eq!(statuses[0], StatusCode::CREATED, "{statuses:?}");
        assert!(
            matches!(statuses[1], StatusCode::CONFLICT | StatusCode::FORBIDDEN),
            "{statuses:?}"
        );
        let winner = if first.status == StatusCode::CREATED {
            first
        } else {
            second
        };
        let cookie = winner.session_cookie().unwrap();
        let session = app
            .send(Call::get("/api/v1/session").cookie(&cookie).build())
            .await;
        assert_eq!(session.body["permissions"]["admin"], true);
        assert_eq!(session.status, StatusCode::OK);
        let roles = SqlRoleRepo::new(app.db.clone());
        assert_eq!(roles.count_enabled_holders(ADMIN_ROLE_ID).await.unwrap(), 1);
        assert!(!token_file.exists(), "token deleted after setup");

        let again = app
            .send(
                Call::post("/api/v1/setup")
                    .ip(4)
                    .json(body(&token, "late"))
                    .build(),
            )
            .await;
        assert_eq!(again.status, StatusCode::CONFLICT);
        let status = app.send(Call::get("/api/v1/setup").build()).await;
        assert_eq!(status.body["required"], false);

        // A restart after setup issues no new token.
        app.state.auth.start(&app.db).await.unwrap();
        assert!(!token_file.exists());
        assert!(app.audit.actions().contains(&"auth.setup"));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn admin_reset_link_works_once_and_revokes_sessions() {
    with_each_backend(|db, _| async move {
        let app = TestApp::with_config(db, |c| {
            c.http.public_url = Some("https://gw.example.com/".into());
        });
        let (admin, admin_pw) = app.user("root", true).await;
        let (alice, pw) = app.user("alice", false).await;
        let (_, admin_cookie) = app.login(&admin.username, &admin_pw, 1).await;
        let (_, alice_cookie) = app.login(&alice.username, &pw, 2).await;
        let (admin_cookie, alice_cookie) = (admin_cookie.unwrap(), alice_cookie.unwrap());

        let reply = app
            .send(
                Call::post(&format!("/api/v1/users/{}/password-reset", alice.id))
                    .cookie(&admin_cookie)
                    .build(),
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK);
        let token = reply.body["token"].as_str().unwrap().to_owned();
        let url = reply.body["url"].as_str().unwrap();
        assert_eq!(
            url,
            format!("https://gw.example.com/reset-password#token={token}")
        );
        assert_eq!(
            app.session_status(&alice_cookie).await,
            StatusCode::UNAUTHORIZED
        );

        let new_pw = password();
        let redeem = || {
            Call::post("/api/v1/auth/reset")
                .ip(5)
                .json(json!({ "token": token, "password": new_pw }))
                .build()
        };
        assert_eq!(app.send(redeem()).await.status, StatusCode::NO_CONTENT);
        assert_eq!(app.send(redeem()).await.status, StatusCode::BAD_REQUEST);
        let (reply, _) = app.login(&alice.username, &new_pw, 6).await;
        assert_eq!(reply.status, StatusCode::OK);
        let actions = app.audit.actions();
        assert!(actions.contains(&"user.password_reset_issued"));
        assert!(actions.contains(&"user.password_reset"));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn register_is_404_until_enabled() {
    with_each_backend(|db, _| async move {
        let app = TestApp::new(db);
        let reply = app
            .send(Call::post("/api/v1/auth/register").json(json!({})).build())
            .await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn expired_sessions_are_swept() {
    with_each_backend(|db, _| async move {
        let app = TestApp::new(db);
        let (alice, pw) = app.user("alice", false).await;
        let (_, cookie) = app.login(&alice.username, &pw, 1).await;
        assert!(cookie.is_some());
        set_all_sessions(&app.db, "absolute_expiry", &timestamp(now())).await;
        let swept = gw_server::auth::session::Sessions::new(&app.db, &app.state.auth)
            .sweep_expired()
            .await
            .unwrap();
        assert_eq!(swept, 1);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn setup_status_says_whether_the_browser_address_and_cookie_work() {
    with_each_backend(|db, _| async move {
        let uri = |origin: &str| format!("/api/v1/setup?origin={origin}");
        let app = TestApp::with_config(db.clone(), |c| {
            c.http.public_url = Some("http://games.lan:8080".into());
        });
        let own = app
            .send(Call::get(&uri("http://games.lan:8080")).build())
            .await;
        assert_eq!(own.body["origin_allowed"], true);
        assert_eq!(own.body["secure_cookie"], false);
        for other in [
            "http://192.0.2.7:8080",
            "https://games.lan:8080",
            "null",
            "",
        ] {
            let reply = app.send(Call::get(&uri(other)).build()).await;
            assert_eq!(reply.body["origin_allowed"], false, "{other}");
            // The configured address is not disclosed.
            assert!(!reply.body.to_string().contains("games.lan"));
        }
        let plain = app.send(Call::get("/api/v1/setup").build()).await;
        assert_eq!(plain.body["origin_allowed"], true);

        let app = TestApp::with_config(db, |c| {
            c.http.public_url = None;
            c.security.cookie_secure = true;
        });
        let mut request = Call::get(&uri("http://games.lan:8080")).build();
        request
            .headers_mut()
            .insert(header::HOST, "games.lan:8080".parse().unwrap());
        let reply = app.send(request).await;
        assert_eq!(reply.body["origin_allowed"], true);
        assert_eq!(reply.body["secure_cookie"], true);
    })
    .await;
}
