//! Racing first-run setup requests: exactly one creates the first Admin.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::auth_support::{Call, TestApp, password};
use crate::harness::with_each_backend;

use std::sync::Arc;

use axum::http::StatusCode;
use gw_db::repo::roles::{ADMIN_ROLE_ID, RoleRepo, SqlRoleRepo};
use gw_db::repo::users::{SqlUserRepo, UserRepo};
use serde_json::json;
use tokio::sync::Barrier;

const RACERS: u8 = 8;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn racing_setup_requests_create_exactly_one_admin() {
    with_each_backend(|db, _| async move {
        let app = Arc::new(TestApp::new(db));
        app.state.auth.start(&app.db).await.unwrap();
        let token = std::fs::read_to_string(app.dir.path().join("setup-token"))
            .unwrap()
            .trim()
            .to_owned();

        // Every request carries the valid token, from its own address and with its own
        // username, and all are released together from separate tasks.
        let gate = Arc::new(Barrier::new(usize::from(RACERS)));
        let mut racers = Vec::new();
        for n in 0..RACERS {
            let (app, gate, token) = (Arc::clone(&app), Arc::clone(&gate), token.clone());
            racers.push(tokio::spawn(async move {
                let name = format!("racer{n}");
                let body = json!({
                    "token": token,
                    "username": name,
                    "email": format!("{name}@example.com"),
                    "password": password(),
                });
                let request = Call::post("/api/v1/setup").ip(10 + n).json(body).build();
                gate.wait().await;
                app.send(request).await
            }));
        }
        let mut replies = Vec::new();
        for racer in racers {
            replies.push(racer.await.unwrap());
        }

        let created: Vec<_> = replies
            .iter()
            .filter(|r| r.status == StatusCode::CREATED)
            .collect();
        assert_eq!(
            created.len(),
            1,
            "{:?}",
            replies.iter().map(|r| r.status).collect::<Vec<_>>()
        );
        for reply in replies.iter().filter(|r| r.status != StatusCode::CREATED) {
            assert!(
                matches!(reply.status, StatusCode::CONFLICT | StatusCode::FORBIDDEN),
                "a losing request must be refused, got {} {}",
                reply.status,
                reply.body
            );
            assert!(reply.session_cookie().is_none(), "a loser was signed in");
        }

        let roles = SqlRoleRepo::new(app.db.clone());
        assert_eq!(roles.count_enabled_holders(ADMIN_ROLE_ID).await.unwrap(), 1);
        let users = SqlUserRepo::new(app.db.clone());
        let mut accounts = 0;
        for n in 0..RACERS {
            if users
                .find_by_username(&format!("racer{n}"))
                .await
                .unwrap()
                .is_some()
            {
                accounts += 1;
            }
        }
        assert_eq!(accounts, 1, "a losing request left an account behind");
        assert!(!app.dir.path().join("setup-token").exists());
        let status = app.send(Call::get("/api/v1/setup").build()).await;
        assert_eq!(status.body["required"], false);
    })
    .await;
}
