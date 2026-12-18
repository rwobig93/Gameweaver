//! Database wiring: the readiness probe and refusal to start on a newer schema.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../../gw-db/tests/harness.rs"]
mod harness;

use std::process::Stdio;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use gw_db::{Db, DbConfig};
use gw_server::app::{AppState, build_router};
use gw_server::config::ServerConfig;
use harness::with_each_backend;
use tower::ServiceExt;

async fn readyz(state: AppState) -> StatusCode {
    let request = Request::builder()
        .uri("/readyz")
        .body(Body::empty())
        .unwrap();
    build_router(state).oneshot(request).await.unwrap().status()
}

#[tokio::test(flavor = "multi_thread")]
async fn readyz_is_ready_while_the_database_answers() {
    with_each_backend(|db, _| async move {
        let state = AppState::new(ServerConfig::default()).with_db(db.clone());
        assert!(state.db().is_ok());
        assert_eq!(readyz(state).await, StatusCode::OK);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn readyz_is_not_ready_when_the_database_is_gone() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", dir.path().join("gw.db").display());
    let db = Db::connect(&DbConfig::new(url)).await.unwrap();
    let state = AppState::new(ServerConfig::default()).with_db(db.clone());
    db.close().await;
    assert_eq!(readyz(state).await, StatusCode::SERVICE_UNAVAILABLE);
}

#[test]
fn state_without_a_database_reports_an_internal_error() {
    let state = AppState::new(ServerConfig::default());
    assert!(state.db().is_err());
    assert!(state.secrets().is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn startup_refuses_a_database_from_a_newer_server() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    std::fs::create_dir(&data).unwrap();
    let db_file = data.join("gameweaver.db");
    let url = format!("sqlite://{}", db_file.display());
    let db = Db::connect(&DbConfig::new(url)).await.unwrap();
    db.migrate().await.unwrap();
    let Db::Sqlite(pools) = &db else {
        unreachable!()
    };
    sqlx::query("INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (99999999999999, 'future', TRUE, X'00', 0)")
        .execute(&pools.writer)
        .await
        .unwrap();
    db.close().await;

    let config = root.path().join("server.toml");
    let toml_path = |p: &std::path::Path| p.display().to_string().replace('\\', "/");
    std::fs::write(
        &config,
        format!(
            "[http]\nbind = \"127.0.0.1:0\"\n\n[paths]\ndata_dir = \"{}\"\n",
            toml_path(&data)
        ),
    )
    .unwrap();

    let child = tokio::process::Command::new(env!("CARGO_BIN_EXE_gw-server"))
        .arg("run")
        .arg("--config")
        .arg(&config)
        .env_remove("GW_CONFIG")
        .env_remove("CREDENTIALS_DIRECTORY")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let output = tokio::time::timeout(Duration::from_secs(60), child.wait_with_output())
        .await
        .expect("the server must exit instead of serving")
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("the database schema is newer than this server"),
        "{stderr}"
    );
    assert!(
        !stderr.contains("sqlite://"),
        "the URL is never printed: {stderr}"
    );
    assert!(
        !root.path().join("kek").exists() && !root.path().join("kek.dpapi").exists(),
        "no KEK is generated when the database cannot be opened"
    );
}
