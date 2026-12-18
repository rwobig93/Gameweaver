//! Woven reports its inventory and host metrics to a real in-process server: the inventory
//! when the session starts and again on `inventory_refresh`, averaged metrics while it is up.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../../gw-server/tests/support/auth.rs"]
mod auth_support;
#[path = "../../gw-server/tests/support/authz.rs"]
mod authz;
#[path = "../../gw-db/tests/harness.rs"]
mod harness;
mod support;
#[path = "../../gw-server/tests/support/woven.rs"]
mod woven_support;

use std::sync::Arc;
use std::time::Duration;

use auth_support::Call;
use authz::{Who, World};
use axum::http::StatusCode;
use gw_db::repo::commands as states;
use gw_protocol::command::CommandKind;
use gw_server::audit::AuditActor;
use gw_server::woven::commands::{CommandActor, NewCommand};
use gw_woven::conn::client::{self, ConnState};
use gw_woven::exec::{Exec, ExecConfig, HandlerRegistry, Link};
use gw_woven::inventory::{INSTALL_KIND_FILE, InventoryCollector, RefreshHandler};
use gw_woven::keystore::Principal;
use gw_woven::metrics::{self, Timing};
use gw_woven::state::StateStore;
use harness::with_each_backend;
use serde_json::Value;
use support::{WAIT, enroll, fast, keystore, serve, stop_server};
use tokio_util::sync::CancellationToken;
use woven_support::rig;

async fn detail(world: &World, id: &str) -> Value {
    let cookie = world.session_for(Who::Admin).await.unwrap();
    let reply = world
        .app
        .send(
            Call::get(&format!("/api/v1/hosts/{id}"))
                .cookie(&cookie)
                .build(),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{reply:?}");
    reply.body
}

async fn detail_when(world: &World, id: &str, done: impl Fn(&Value) -> bool) -> Value {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let body = detail(world, id).await;
        if done(&body) {
            return body;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "never reached: {body}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn woven_reports_inventory_and_metrics_and_answers_a_refresh() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let (port, handle) = serve(&world).await;
        let dir = tempfile::tempdir().unwrap();
        let server = enroll(&world, port, &keystore(dir.path())).await;
        let marker = dir.path().join(INSTALL_KIND_FILE);
        std::fs::write(&marker, "tarball\n").unwrap();
        let collector = InventoryCollector::new().with_install_kind_paths(vec![marker]);

        let state = StateStore::open(&dir.path().join("state"), Principal::CurrentUser)
            .await
            .unwrap();
        let stop = CancellationToken::new();
        let mut connection = client::start(
            keystore(dir.path()),
            fast(dir.path().join(client::STATUS_FILE_NAME)),
            stop.clone(),
        );
        let mut registry = HandlerRegistry::new();
        registry.register(
            "inventory_refresh",
            Arc::new(RefreshHandler::new(collector.clone())),
        );
        let exec = Exec::start(
            state.clone(),
            registry,
            Arc::new(connection.sender.clone()) as Arc<dyn Link>,
            ExecConfig::default(),
            &stop,
        )
        .await
        .unwrap();
        let reporter = tokio::spawn(metrics::run(
            exec.outbox().clone(),
            state.clone(),
            collector,
            connection.state.clone(),
            Timing {
                sample_interval: Duration::from_millis(100),
                samples_per_report: 2,
            },
            stop.clone(),
        ));
        let mut events = connection.events;
        let exec_stop = stop.clone();
        let exec_task = tokio::spawn(async move { exec.run(&mut events, &exec_stop).await });
        tokio::time::timeout(
            WAIT,
            connection
                .state
                .wait_for(|s| matches!(s, ConnState::Connected { .. })),
        )
        .await
        .unwrap()
        .unwrap();

        let id = server.host_id.clone();
        let body = detail_when(&world, &id, |b| {
            !b["inventory"].is_null() && !b["metrics"].is_null()
        })
        .await;
        assert_eq!(body["install_kind"], "tarball");
        assert_ne!(body["target"].as_str().unwrap(), "");
        assert_eq!(body["inventory"]["woven_build"]["install_kind"], "tarball");
        assert!(body["inventory"]["memory_total_bytes"].as_u64().unwrap() > 0);
        assert!(body["inventory"]["os"]["name"].is_string());
        let json = body["inventory"].to_string().to_lowercase();
        assert!(!json.contains("mac"), "{json}");
        assert_ne!(body["woven_version"].as_str().unwrap(), "");
        let metrics = &body["metrics"];
        assert!(metrics["memory_total_bytes"].as_u64().unwrap() > 0);
        assert!(metrics["net_rx_bytes_per_sec"].as_u64().is_some());
        assert!(metrics["cpu_percent"].as_f64().unwrap() >= 0.0);

        // A refresh makes Woven read the host again.
        let first = body["inventory_at"].as_str().unwrap().to_owned();
        tokio::time::sleep(Duration::from_millis(20)).await;
        let command = world
            .app
            .state
            .woven()
            .unwrap()
            .commands()
            .enqueue(NewCommand::new(
                &id,
                CommandKind::InventoryRefresh,
                CommandActor::User(AuditActor::User {
                    id: world.admin.0.id.clone(),
                    username: world.admin.0.username.clone(),
                }),
            ))
            .await
            .unwrap();
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let row = world
                .app
                .state
                .woven()
                .unwrap()
                .commands()
                .get(&command.id)
                .await
                .unwrap()
                .unwrap();
            if !states::OPEN.contains(&row.state.as_str()) {
                assert_eq!(row.state, states::SUCCEEDED, "{row:?}");
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "{row:?}");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        detail_when(&world, &id, |b| {
            b["inventory_at"].as_str().is_some_and(|at| at != first)
        })
        .await;

        stop.cancel();
        tokio::time::timeout(WAIT, exec_task)
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(WAIT, reporter).await.unwrap().unwrap();
        tokio::time::timeout(WAIT, connection.task)
            .await
            .unwrap()
            .unwrap();
        state.close().await;
        stop_server(&world, handle).await;
    })
    .await;
}
