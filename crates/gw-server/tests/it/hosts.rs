//! Host status and telemetry: the list, the detail with what a Woven reported, metric
//! rollups and history, edits, and the authorization of the host read routes.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness, woven_session, woven_support};

use std::sync::Arc;
use std::time::Duration;

use auth_support::Call;
use authz::{Relation, Who, World, authz_cases, case};
use axum::http::{Method, StatusCode};
use gw_db::repo::grants::{GrantRepo, SqlGrantRepo};
use gw_db::repo::host_metrics::{HostMetricsRepo, HostMetricsRow, SqlHostMetricsRepo};
use gw_db::repo::hosts::{HostRepo, HostTelemetryRepo, SqlHostRepo};
use gw_protocol::envelope::Body;
use gw_protocol::event::Event;
use gw_protocol::inventory::{InstallKind, Inventory, WovenBuild};
use gw_protocol::metrics::HostMetrics;
use gw_server::auth::{now, timestamp};
use gw_server::jobs::{Job, JobContext, JobDeps, SystemClock};
use gw_server::woven::telemetry::{HostMetricsRetention, minute_of};
use gw_server::woven::update_target::ServerVersionTargets;
use harness::with_each_backend;
use serde_json::{Value, json};
use woven_session::{FakeWoven, Identity, WAIT, hello, serve, stop};
use woven_support::rig;

const HOSTS: &str = "/api/v1/hosts";

#[tokio::test(flavor = "multi_thread")]
async fn host_read_and_edit_routes_follow_the_route_policy() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let get = Method::GET;
        let patch = Method::PATCH;
        let one = "/api/v1/hosts/{host}";
        let history = "/api/v1/hosts/{host}/metrics";
        let rename = |ctx: &authz::Ctx| json!({ "name": format!("renamed {}", ctx.unique) });
        let mut cases = vec![
            case(
                get.clone(),
                HOSTS,
                Who::Admin,
                Relation::Own,
                StatusCode::OK,
            ),
            case(
                get.clone(),
                HOSTS,
                Who::Owner,
                Relation::Own,
                StatusCode::OK,
            ),
            case(
                get.clone(),
                HOSTS,
                Who::Unrelated,
                Relation::Own,
                StatusCode::OK,
            ),
            case(
                get.clone(),
                HOSTS,
                Who::Anonymous,
                Relation::Own,
                StatusCode::UNAUTHORIZED,
            ),
            case(
                get.clone(),
                HOSTS,
                Who::Disabled,
                Relation::Own,
                StatusCode::UNAUTHORIZED,
            ),
            case(
                get.clone(),
                HOSTS,
                Who::Woven,
                Relation::Own,
                StatusCode::UNAUTHORIZED,
            ),
        ];
        for path in [one, history] {
            cases.extend([
                case(get.clone(), path, Who::Admin, Relation::Own, StatusCode::OK),
                case(
                    get.clone(),
                    path,
                    Who::Admin,
                    Relation::Other,
                    StatusCode::OK,
                ),
                case(
                    get.clone(),
                    path,
                    Who::Operator,
                    Relation::Own,
                    StatusCode::OK,
                ),
                case(get.clone(), path, Who::Owner, Relation::Own, StatusCode::OK),
                case(
                    get.clone(),
                    path,
                    Who::ServiceAccount,
                    Relation::Own,
                    StatusCode::OK,
                ),
                case(
                    get.clone(),
                    path,
                    Who::Owner,
                    Relation::Other,
                    StatusCode::NOT_FOUND,
                ),
                case(
                    get.clone(),
                    path,
                    Who::Unrelated,
                    Relation::Own,
                    StatusCode::NOT_FOUND,
                ),
                case(
                    get.clone(),
                    path,
                    Who::Admin,
                    Relation::Unknown,
                    StatusCode::NOT_FOUND,
                ),
                case(
                    get.clone(),
                    path,
                    Who::Anonymous,
                    Relation::Own,
                    StatusCode::UNAUTHORIZED,
                ),
                case(
                    get.clone(),
                    path,
                    Who::Disabled,
                    Relation::Own,
                    StatusCode::UNAUTHORIZED,
                ),
                case(
                    get.clone(),
                    path,
                    Who::Woven,
                    Relation::Own,
                    StatusCode::UNAUTHORIZED,
                ),
            ]);
        }
        cases.extend([
            case(
                patch.clone(),
                one,
                Who::Operator,
                Relation::Own,
                StatusCode::FORBIDDEN,
            )
            .with_body(rename),
            case(
                patch.clone(),
                one,
                Who::ServiceAccount,
                Relation::Own,
                StatusCode::FORBIDDEN,
            )
            .with_body(rename),
            case(
                patch.clone(),
                one,
                Who::Unrelated,
                Relation::Own,
                StatusCode::NOT_FOUND,
            )
            .with_body(rename),
            case(
                patch.clone(),
                one,
                Who::Owner,
                Relation::Other,
                StatusCode::NOT_FOUND,
            )
            .with_body(rename),
            case(
                patch.clone(),
                one,
                Who::Admin,
                Relation::Unknown,
                StatusCode::NOT_FOUND,
            )
            .with_body(rename),
            case(
                patch.clone(),
                one,
                Who::Anonymous,
                Relation::Own,
                StatusCode::UNAUTHORIZED,
            )
            .with_body(rename),
            case(
                patch.clone(),
                one,
                Who::Owner,
                Relation::Own,
                StatusCode::OK,
            )
            .with_body(rename),
            case(
                patch.clone(),
                one,
                Who::Admin,
                Relation::Other,
                StatusCode::OK,
            )
            .with_body(rename),
        ]);
        authz_cases(&world, &cases).await;
    })
    .await;
}

async fn list(world: &World, who: Who, query: &str) -> Value {
    let cookie = world.session_for(who).await.unwrap();
    let reply = world
        .app
        .send(
            Call::get(&format!("{HOSTS}{query}"))
                .cookie(&cookie)
                .build(),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{reply:?}");
    reply.body
}

fn ids(page: &Value) -> Vec<String> {
    page["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["id"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_list_excludes_hosts_the_caller_cannot_view() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let (own, other) = (
            world.entities.host_own.clone(),
            world.entities.host_other.clone(),
        );
        let owner = list(&world, Who::Owner, "").await;
        assert_eq!(ids(&owner), vec![own.clone()]);
        assert_eq!(owner["total"], 1);
        assert_eq!(
            ids(&list(&world, Who::Unrelated, "").await),
            Vec::<String>::new()
        );
        let admin = ids(&list(&world, Who::Admin, "").await);
        assert!(admin.contains(&own) && admin.contains(&other), "{admin:?}");

        let by_owner = list(
            &world,
            Who::Admin,
            &format!("?filter%5Bowner%5D={}", world.other_owner.0.id),
        )
        .await;
        assert_eq!(ids(&by_owner), vec![other.clone()]);
        let offline = list(
            &world,
            Who::Admin,
            "?filter%5Bstatus%5D=offline&sort=created_at&dir=desc",
        )
        .await;
        assert_eq!(offline["total"], 2);
        let online = list(&world, Who::Admin, "?filter%5Bstatus%5D=online").await;
        assert_eq!(online["total"], 0);
        let paged = list(&world, Who::Admin, "?per_page=1&page=2").await;
        assert_eq!(paged["items"].as_array().unwrap().len(), 1);
        assert_eq!(paged["total"], 2);
        let first = &admin_item(&owner, &own);
        assert_eq!(first["status"], "offline");
        assert_eq!(first["update"]["state"], "unavailable");
        assert_eq!(first["update_available"], false);
        let cookie = world.session_for(Who::Admin).await.unwrap();
        let bad = world
            .app
            .send(
                Call::get(&format!("{HOSTS}?filter%5Bstatus%5D=asleep"))
                    .cookie(&cookie)
                    .build(),
            )
            .await;
        assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    })
    .await;
}

fn admin_item(page: &Value, id: &str) -> Value {
    page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["id"] == id)
        .unwrap()
        .clone()
}

async fn detail(world: &World, id: &str) -> Value {
    let cookie = world.session_for(Who::Admin).await.unwrap();
    let reply = world
        .app
        .send(Call::get(&format!("{HOSTS}/{id}")).cookie(&cookie).build())
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{reply:?}");
    reply.body
}

/// Poll the detail of `id` until `done` accepts it.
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
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn inventory(kind: Option<InstallKind>) -> Inventory {
    Inventory {
        cpu_cores: 8,
        cpu_model: "Test CPU".into(),
        memory_total_bytes: 16 << 30,
        woven_build: kind.map(|install_kind| WovenBuild {
            sha: Some("abc1234".into()),
            target: "x86_64-unknown-linux-gnu".into(),
            install_kind,
        }),
        ..Inventory::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_detail_shows_what_woven_reported() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        world
            .app
            .state
            .woven()
            .unwrap()
            .set_update_targets(Arc::new(ServerVersionTargets::new("1.2.0")));
        let (port, handle) = serve(&world).await;
        let identity = Identity::enroll(&world, 40).await;
        let id = identity.host_id.clone();
        let mut woven = FakeWoven::connect(port, &identity, hello("1.1.0")).await;

        // The version in hello is stored at once; an inventory without build info is an
        // older Woven's and leaves the install kind unknown.
        let body = detail_when(&world, &id, |b| b["woven_version"] == "1.1.0").await;
        assert_eq!(body["status"], "online");
        assert_eq!(body["protocol"], gw_protocol::version::PROTOCOL_VERSION);
        assert_eq!(body["inventory"], Value::Null);
        assert_eq!(body["update"]["state"], "unavailable");
        woven
            .send(Body::Event(Event::Inventory(inventory(None))))
            .await;
        let body = detail_when(&world, &id, |b| !b["inventory"].is_null()).await;
        assert_eq!(body["install_kind"], "");
        assert_eq!(body["inventory"]["cpu_cores"], 8);
        assert_eq!(body["update_available"], false);

        // A managed install is behind the server version.
        woven
            .send(Body::Event(Event::Inventory(inventory(Some(
                InstallKind::Deb,
            )))))
            .await;
        let body = detail_when(&world, &id, |b| b["install_kind"] == "deb").await;
        assert_eq!(body["target"], "x86_64-unknown-linux-gnu");
        assert_eq!(body["update"]["state"], "available");
        assert_eq!(body["update"]["version"], "1.2.0");
        assert_eq!(body["update"]["source"], "server");
        assert_eq!(body["update"]["fallback"], false);
        assert_eq!(body["update_available"], true);
        assert_eq!(body["inventory"]["woven_build"]["install_kind"], "deb");

        // Without an install-kind file Woven reports unmanaged.
        woven
            .send(Body::Event(Event::Inventory(inventory(Some(
                InstallKind::Unmanaged,
            )))))
            .await;
        let body = detail_when(&world, &id, |b| b["install_kind"] == "unmanaged").await;
        assert_eq!(body["update"]["state"], "unavailable");
        assert!(!body["update"]["reason"].is_null());

        woven
            .send(Body::Event(Event::HostMetrics(HostMetrics {
                cpu_percent: 42.5,
                memory_used_bytes: 4 << 30,
                memory_total_bytes: 16 << 30,
                net_rx_bytes_per_sec: 1234,
                net_tx_bytes_per_sec: 56,
                uptime_secs: 99,
                ..HostMetrics::default()
            })))
            .await;
        let body = detail_when(&world, &id, |b| !b["metrics"].is_null()).await;
        assert!((body["metrics"]["cpu_percent"].as_f64().unwrap() - 42.5).abs() < 0.01);
        assert_eq!(body["metrics"]["net_rx_bytes_per_sec"], 1234);
        let listed = list(&world, Who::Admin, "").await;
        assert_eq!(admin_item(&listed, &id)["status"], "online");

        woven.close().await;
        let body = detail_when(&world, &id, |b| b["status"] == "offline").await;
        assert_eq!(body["metrics"], Value::Null);
        assert_eq!(body["protocol"], Value::Null);
        // The stored values outlive the session.
        assert_eq!(body["woven_version"], "1.1.0");
        assert_eq!(body["install_kind"], "unmanaged");
        stop(&world, handle).await;
    })
    .await;
}

fn sample(cpu: f32) -> HostMetrics {
    HostMetrics {
        cpu_percent: cpu,
        memory_used_bytes: 1_000,
        net_rx_bytes_per_sec: 100,
        net_tx_bytes_per_sec: 10,
        ..HostMetrics::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn four_samples_per_minute_make_one_rollup_row_per_minute() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        let host = world.entities.host_own.clone();
        let telemetry = Arc::clone(world.app.state.woven().unwrap().telemetry().unwrap());
        // Minutes in the future, so the background flush of past minutes never drains them early.
        let start = now()
            .replace_second(0)
            .unwrap()
            .replace_nanosecond(0)
            .unwrap()
            + time::Duration::minutes(10);
        let at = |minute: i64, second: i64| {
            start + time::Duration::minutes(minute) + time::Duration::seconds(second)
        };
        let repo = SqlHostMetricsRepo::new(db.clone());
        let mut written = 0;
        for minute in 0..2 {
            for (cpu, second) in [(10.0, 0), (20.0, 15), (30.0, 30), (40.0, 45)] {
                written += telemetry
                    .record_metrics(&host, &sample(cpu), at(minute, second))
                    .await
                    .unwrap();
            }
        }
        // Minute 0 is complete once minute 1 starts; minute 1 is still open.
        assert_eq!(written, 1);
        let rows = repo
            .range(
                &host,
                &minute_of(start),
                &minute_of(start + time::Duration::minutes(5)),
            )
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert!((rows[0].cpu_avg - 25.0).abs() < 1e-9);
        assert_eq!(rows[0].ram_avg, 1_000);
        assert_eq!(rows[0].rx_avg, 100);
        assert_eq!(rows[0].minute, minute_of(start));
        assert!(telemetry.pending(&host).is_some());

        // The quiet host's open minute is written once its minute is over.
        assert_eq!(telemetry.flush(at(1, 59)).await.unwrap(), 0);
        assert_eq!(telemetry.flush(at(2, 1)).await.unwrap(), 1);
        let rows = repo
            .range(
                &host,
                &minute_of(start),
                &minute_of(start + time::Duration::minutes(5)),
            )
            .await
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert!(telemetry.pending(&host).is_none());
        // Re-recording the same minute does not add a row.
        telemetry
            .record_metrics(&host, &sample(1.0), at(1, 5))
            .await
            .unwrap();
        assert_eq!(telemetry.flush_all().await.unwrap(), 1);
        assert_eq!(
            repo.range(
                &host,
                &minute_of(start),
                &minute_of(start + time::Duration::minutes(5))
            )
            .await
            .unwrap()
            .len(),
            2
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn metric_history_follows_the_requested_range() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        let host = world.entities.host_own.clone();
        let cookie = world.session_for(Who::Owner).await.unwrap();
        let base = now()
            .replace_second(0)
            .unwrap()
            .replace_nanosecond(0)
            .unwrap();
        let rows: Vec<_> = [(3, 10.0), (2, 30.0), (400, 99.0)]
            .into_iter()
            .map(|(minutes_ago, cpu)| HostMetricsRow {
                host_id: host.clone(),
                minute: timestamp(base - time::Duration::minutes(minutes_ago)),
                cpu_avg: cpu,
                ram_avg: 500,
                rx_avg: 5,
                tx_avg: 1,
            })
            .collect();
        SqlHostMetricsRepo::new(db).upsert(&rows).await.unwrap();
        let get = |range: &str| {
            let call = Call::get(&format!("{HOSTS}/{host}/metrics?range={range}")).cookie(&cookie);
            world.app.send(call.build())
        };
        let five = get("5m").await;
        assert_eq!(five.status, StatusCode::OK, "{five:?}");
        assert_eq!(five.body["step_secs"], 60);
        assert_eq!(five.body["points"].as_array().unwrap().len(), 2);
        assert_eq!(five.body["points"][0]["cpu_percent"], 10.0);
        let day = get("24h").await;
        assert_eq!(day.body["step_secs"], 300);
        // The two recent minutes share one 5-minute step unless a step boundary falls between them.
        let points = day.body["points"].as_array().unwrap();
        assert!((2..=3).contains(&points.len()), "{points:?}");
        assert_eq!(points[0]["cpu_percent"], 99.0);
        let default = get("1h").await;
        assert_eq!(default.body["points"].as_array().unwrap().len(), 2);
        assert_eq!(get("1y").await.status, StatusCode::BAD_REQUEST);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_is_renamed_and_its_port_ranges_and_owner_change() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let host = world.entities.host_own.clone();
        let cookie = world.session_for(Who::Owner).await.unwrap();
        let patch = |body: Value| {
            let call = Call::new(Method::PATCH, &format!("{HOSTS}/{host}"))
                .cookie(&cookie)
                .json(body);
            world.app.send(call.build())
        };
        let ok = patch(json!({ "name": "  Rack 3  ", "port_ranges": "27015-27050, 7777" })).await;
        assert_eq!(ok.status, StatusCode::OK, "{ok:?}");
        assert_eq!(ok.body["name"], "Rack 3");
        assert_eq!(ok.body["port_ranges"], "27015-27050,7777");
        for bad in [
            json!({}),
            json!({ "name": "" }),
            json!({ "name": "bad\u{7}name" }),
            json!({ "port_ranges": "70000" }),
            json!({ "port_ranges": "9-1" }),
            json!({ "unknown": 1 }),
        ] {
            assert_eq!(
                patch(bad.clone()).await.status,
                StatusCode::BAD_REQUEST,
                "{bad}"
            );
        }
        let cleared = patch(json!({ "port_ranges": "" })).await;
        assert_eq!(cleared.body["port_ranges"], "");

        // Ownership moves to another account and the old owner loses the host.
        let new_owner = world.unrelated.0.id.clone();
        let moved = patch(json!({ "owner_id": new_owner })).await;
        assert_eq!(moved.status, StatusCode::OK, "{moved:?}");
        assert_eq!(moved.body["owner_id"], new_owner.as_str());
        let after = patch(json!({ "name": "again" })).await;
        assert_eq!(after.status, StatusCode::NOT_FOUND);
        let unknown = world
            .app
            .send(
                Call::new(Method::PATCH, &format!("{HOSTS}/{host}"))
                    .cookie(&world.session_for(Who::Admin).await.unwrap())
                    .json(json!({ "owner_id": "no-such-account" }))
                    .build(),
            )
            .await;
        assert!(
            unknown.status == StatusCode::NOT_FOUND || unknown.status == StatusCode::BAD_REQUEST,
            "{unknown:?}"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_transfer_applies_as_a_whole_or_not_at_all() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        let host = world.entities.host_own.clone();
        let owner = world.owner.0.id.clone();
        let (left, right) = (world.unrelated.0.id.clone(), world.other_owner.0.id.clone());
        let cookie = world.session_for(Who::Admin).await.unwrap();
        let owner_cookie = world.session_for(Who::Owner).await.unwrap();
        let patch_as = |cookie: &str, body: Value| {
            let call = Call::new(Method::PATCH, &format!("{HOSTS}/{host}"))
                .cookie(cookie)
                .json(body);
            world.app.send(call.build())
        };
        let patch = |body: Value| patch_as(&cookie, body);
        let (hosts, grants) = (SqlHostRepo::new(db.clone()), SqlGrantRepo::new(db.clone()));
        let owned_by = async || {
            let (row, grant) = (
                hosts.get(&host).await.unwrap(),
                grants.owner_of("host", &host).await.unwrap(),
            );
            assert_eq!(
                row.owner_id, grant,
                "the host row and the owner grant agree"
            );
            grant.expect("an owner")
        };
        let recorded = |action: &str| {
            let actions = world.app.audit.actions();
            actions.iter().filter(|a| **a == action).count()
        };
        let named = patch(json!({ "name": "Before" })).await;
        assert_eq!(named.status, StatusCode::OK, "{named:?}");
        let (transfers, updates) = (recorded("grant.owner_transfer"), recorded("host.update"));

        // A failure after the grant moved leaves the name and the owner.
        let before = grants.for_scope("host", &host).await.unwrap();
        authz::refuse_owner_changes(&db, "hosts").await;
        let failed = patch(json!({ "name": "After", "owner_id": left })).await;
        assert_eq!(failed.status, StatusCode::INTERNAL_SERVER_ERROR);
        authz::allow_owner_changes(&db, "hosts").await;
        assert_eq!(grants.for_scope("host", &host).await.unwrap(), before);
        assert_eq!(owned_by().await, owner);
        assert_eq!(hosts.get(&host).await.unwrap().name, "Before");

        // Naming the current owner changes and records nothing.
        let same = patch(json!({ "owner_id": owner })).await;
        assert_eq!(same.status, StatusCode::OK, "{same:?}");
        assert_eq!(grants.for_scope("host", &host).await.unwrap(), before);
        assert_eq!(recorded("grant.owner_transfer"), transfers);
        assert_eq!(recorded("host.update"), updates);

        // Unless the host row names somebody else than the grant: then it is corrected.
        let (write, id, other) = (hosts.clone(), host.clone(), left.clone());
        db.tx(move |tx| Box::pin(async move { write.set_owner_in(tx, &id, &other).await }))
            .await
            .unwrap();
        let corrected = patch(json!({ "owner_id": owner })).await;
        assert_eq!(corrected.body["owner_id"], owner.as_str(), "{corrected:?}");
        assert_eq!(grants.for_scope("host", &host).await.unwrap(), before);
        assert_eq!(owned_by().await, owner);
        let (transfers, updates) = (transfers + 1, updates + 1);
        assert_eq!(recorded("grant.owner_transfer"), transfers);
        assert_eq!(recorded("host.update"), updates);

        // The owner gives the host to two accounts at once: one gets it. The other request is
        // refused as a conflict, or as not allowed when it only starts after the first.
        let (one, two) = tokio::join!(
            patch_as(&owner_cookie, json!({ "owner_id": left, "name": "Left" })),
            patch_as(&owner_cookie, json!({ "owner_id": right, "name": "Right" })),
        );
        let (won, lost, winner, name) = if one.status == StatusCode::OK {
            (one, two, &left, "Left")
        } else {
            (two, one, &right, "Right")
        };
        assert_eq!(won.status, StatusCode::OK, "{won:?}");
        assert!(
            matches!(
                lost.status,
                StatusCode::CONFLICT | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
            ),
            "{lost:?}"
        );
        assert_eq!(&owned_by().await, winner);
        assert_eq!(hosts.get(&host).await.unwrap().name, name);
        assert_eq!(recorded("grant.owner_transfer"), transfers + 1);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_retention_job_prunes_old_rollups_and_the_setting_defaults_to_14_days() {
    with_each_backend(|db, _| async move {
        let (world, settings) = rig(db.clone()).await;
        assert_eq!(
            settings
                .get::<i64>(gw_server::woven::telemetry::RETENTION_SETTING)
                .unwrap(),
            14
        );
        let host = world.entities.host_own.clone();
        let base = now()
            .replace_second(0)
            .unwrap()
            .replace_nanosecond(0)
            .unwrap();
        let row = |days: i64| HostMetricsRow {
            host_id: host.clone(),
            minute: timestamp(base - time::Duration::days(days)),
            cpu_avg: 1.0,
            ram_avg: 1,
            rx_avg: 1,
            tx_avg: 1,
        };
        let repo = SqlHostMetricsRepo::new(db.clone());
        repo.upsert(&[row(20), row(15), row(13), row(1)])
            .await
            .unwrap();
        let deps = JobDeps::new(
            db.clone(),
            Arc::clone(&world.app.state.config),
            Arc::clone(&world.app.state.auth),
        )
        .unwrap()
        .with_settings(Some(Arc::clone(&settings)));
        let job = HostMetricsRetention::new(&deps);
        let ctx = JobContext {
            run_id: "test".into(),
            cancel: tokio_util::sync::CancellationToken::new(),
            progress: gw_server::jobs::Progress::detached(),
            input: serde_json::Value::Null,
            clock: Arc::new(SystemClock),
        };
        let report = job.run(&ctx).await.unwrap();
        assert!(report.message.starts_with("2 "), "{}", report.message);
        let left = repo
            .range(
                &host,
                &timestamp(base - time::Duration::days(30)),
                &timestamp(base),
            )
            .await
            .unwrap();
        assert_eq!(left.len(), 2);
        assert!(
            gw_server::jobs::registry::build(&deps)
                .unwrap()
                .iter()
                .any(|job| job.name() == "hosts.metrics_retention")
        );
    })
    .await;
}
