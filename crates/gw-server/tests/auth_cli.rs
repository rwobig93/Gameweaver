//! Host-local recovery CLI: works without SMTP and with the server stopped, ends sessions and
//! audits every action as `local-cli`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/auth.rs"]
mod auth_support;
#[path = "../../gw-db/tests/harness.rs"]
mod harness;

use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use auth_support::{Call, RecordingSink, TestApp, password};
use axum::http::StatusCode;
use gw_db::repo::audit::{AuditQuery, AuditRepo, SqlAuditRepo};
use gw_db::repo::roles::{ADMIN_ROLE_ID, RoleRepo, SqlRoleRepo};
use gw_db::repo::users::{SqlUserRepo, UserRepo};
use gw_server::audit::AuditActor;
use gw_server::auth::AuthError;
use gw_server::auth::accounts::Accounts;
use gw_server::cli_admin::AdminCli;
use gw_server::config::ServerConfig;
use harness::with_each_backend;
use secrecy::SecretString;
use serde_json::json;
use tokio::io::AsyncWriteExt;

fn cli(app: &TestApp) -> (AdminCli, Arc<RecordingSink>) {
    let sink = Arc::new(RecordingSink::default());
    let config = auth_support::test_config(app.dir.path());
    (AdminCli::new(&config, app.db.clone(), sink.clone()), sink)
}

fn all_local_cli(sink: &RecordingSink) -> bool {
    let events = sink.events();
    !events.is_empty() && events.iter().all(|e| e.actor == AuditActor::LocalCli)
}

#[tokio::test(flavor = "multi_thread")]
async fn reset_password_from_stdin_ends_sessions_and_is_audited() {
    with_each_backend(|db, _| async move {
        let app = TestApp::new(db);
        let (alice, pw) = app.user("alice", true).await;
        let (_, cookie) = app.login(&alice.username, &pw, 1).await;
        let (cli, sink) = cli(&app);

        let new_pw = password();
        let message = cli
            .reset_password("ALICE", Some(SecretString::from(new_pw.as_str())))
            .await
            .unwrap();
        assert!(message.contains("alice"), "{message}");
        assert_eq!(
            app.session_status(&cookie.unwrap()).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            app.login(&alice.username, &pw, 2).await.0.status,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            app.login(&alice.username, &new_pw, 2).await.0.status,
            StatusCode::OK
        );
        assert_eq!(sink.actions(), vec!["user.password_set"]);
        assert!(all_local_cli(&sink));

        assert!(
            cli.reset_password("alice", Some(SecretString::from("short")))
                .await
                .is_err()
        );
        assert!(cli.reset_password("nobody", None).await.is_err());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn reset_link_from_the_cli_is_redeemable_once() {
    with_each_backend(|db, _| async move {
        let app = TestApp::new(db);
        let (alice, _) = app.user("alice", false).await;
        let (cli, sink) = cli(&app);
        let message = cli.reset_password("alice", None).await.unwrap();
        let token = message
            .split("#token=")
            .nth(1)
            .unwrap()
            .chars()
            .take(64)
            .collect::<String>();
        let new_pw = password();
        let redeem = Call::post("/api/v1/auth/reset")
            .json(json!({ "token": token, "password": new_pw }))
            .build();
        assert_eq!(app.send(redeem).await.status, StatusCode::NO_CONTENT);
        assert_eq!(
            app.login(&alice.username, &new_pw, 3).await.0.status,
            StatusCode::OK
        );
        assert_eq!(sink.actions(), vec!["user.password_reset_issued"]);
        assert!(all_local_cli(&sink));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn enable_and_reset_mfa_end_sessions_and_are_audited() {
    with_each_backend(|db, _| async move {
        let app = TestApp::new(db);
        // A second Admin, so disabling alice does not remove the last one.
        app.user("root", true).await;
        let (alice, pw) = app.user("alice", true).await;
        let (cli, sink) = cli(&app);

        let (_, cookie) = app.login(&alice.username, &pw, 1).await;
        cli.reset_mfa("alice").await.unwrap();
        assert_eq!(
            app.session_status(&cookie.unwrap()).await,
            StatusCode::UNAUTHORIZED
        );

        Accounts::new(&app.db, &app.state.auth)
            .set_disabled(&alice.id, true, AuditActor::LocalCli)
            .await
            .unwrap();
        assert_eq!(
            app.login(&alice.username, &pw, 2).await.0.status,
            StatusCode::UNAUTHORIZED
        );
        cli.enable("alice").await.unwrap();
        assert_eq!(
            app.login(&alice.username, &pw, 2).await.0.status,
            StatusCode::OK
        );
        assert_eq!(sink.actions(), vec!["user.mfa_reset", "user.enable"]);
        assert!(all_local_cli(&sink));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn setup_token_is_refused_while_an_enabled_admin_exists() {
    with_each_backend(|db, _| async move {
        let app = TestApp::new(db);
        let (admin, _) = app.user("root", true).await;
        let (cli, sink) = cli(&app);
        let token_file = app.dir.path().join("setup-token");

        assert!(cli.setup_token().await.is_err());
        assert!(!token_file.exists());

        // Gameweaver refuses to disable the last enabled Admin...
        let refused = Accounts::new(&app.db, &app.state.auth)
            .set_disabled(&admin.id, true, AuditActor::LocalCli)
            .await;
        assert!(matches!(refused, Err(AuthError::LastAdmin)), "{refused:?}");
        // ...but a restore or a direct database edit can still leave none.
        let (users, id) = (SqlUserRepo::new(app.db.clone()), admin.id.clone());
        app.db
            .tx(move |tx| {
                Box::pin(async move {
                    users
                        .set_disabled_in(tx, &id, true, "2026-01-01T00:00:00.000Z")
                        .await
                })
            })
            .await
            .unwrap();
        let message = cli.setup_token().await.unwrap();
        let token = std::fs::read_to_string(&token_file).unwrap();
        assert!(message.contains(token.trim()));
        assert_eq!(sink.actions(), vec!["auth.setup_token"]);

        // The new token completes setup through the API.
        let reply = app
            .send(
                Call::post("/api/v1/setup")
                    .json(json!({
                        "token": token.trim(),
                        "username": "newroot",
                        "email": "newroot@example.com",
                        "password": password(),
                    }))
                    .build(),
            )
            .await;
        assert_eq!(reply.status, StatusCode::CREATED);
        let roles = SqlRoleRepo::new(app.db.clone());
        assert_eq!(roles.count_enabled_holders(ADMIN_ROLE_ID).await.unwrap(), 1);
    })
    .await;
}

/// The real binary against a stopped server: only the config file and the SQLite database in
/// the data directory are needed; no SMTP settings and no running server.
#[tokio::test(flavor = "multi_thread")]
async fn binary_resets_a_password_with_the_server_stopped() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let config_file = root.path().join("server.toml");
    let toml_path = |p: &std::path::Path| p.display().to_string().replace('\\', "/");
    std::fs::write(
        &config_file,
        format!(
            "[paths]\ndata_dir = \"{}\"\n\n[security]\npassword_memory_kib = 19456\npassword_iterations = 2\n",
            toml_path(&data)
        ),
    )
    .unwrap();
    let config = ServerConfig::load(Some(&config_file)).unwrap();
    let db = gw_server::database::open(&config).await.unwrap();
    let app = TestApp::new(db.clone());
    let (alice, _) = app.user("alice", true).await;
    db.close().await;

    let new_pw = password();
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_gw-server"))
        .args([
            "admin",
            "reset-password",
            "--user",
            "alice",
            "--password-stdin",
        ])
        .arg("--config")
        .arg(&config_file)
        .env_remove("GW_CONFIG")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin
        .write_all(format!("{new_pw}\n").as_bytes())
        .await
        .unwrap();
    drop(stdin);
    let output = tokio::time::timeout(Duration::from_secs(120), child.wait_with_output())
        .await
        .expect("the command finishes")
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("password of `alice` changed"), "{stdout}");
    assert!(
        stderr.contains("action=user.password_set")
            && stderr.contains("actor_type=local-cli")
            && stderr.contains(&alice.id),
        "{stderr}"
    );
    assert!(!stdout.contains(&new_pw) && !stderr.contains(&new_pw));

    let db = gw_server::database::open(&config).await.unwrap();
    // The command ran in its own process, yet its event is in the database.
    let stored = SqlAuditRepo::new(db.clone())
        .query(&AuditQuery {
            action: Some("user.password_set".to_owned()),
            limit: 10,
            ..AuditQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].actor_type, "system");
    assert_eq!(stored[0].actor_display, "local-cli");
    assert_eq!(stored[0].target_id.as_deref(), Some(alice.id.as_str()));
    assert!(stored[0].changes.as_deref().unwrap().contains("[redacted]"));
    let app = TestApp::new(db.clone());
    assert_eq!(
        app.login("alice", &new_pw, 1).await.0.status,
        StatusCode::OK
    );
    db.close().await;
}
