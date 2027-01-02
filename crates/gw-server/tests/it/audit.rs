//! The durable audit trail: what is stored for password changes, secrets and refusals, the
//! query API, retention and the authorization of the route.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness};

use std::sync::Arc;

use auth_support::{Call, password};
use authz::Relation::Own;
use authz::Who::{Admin, Anonymous, Disabled, Operator, Owner, Unrelated};
use authz::{Case, Who, World, authz_cases, case};
use axum::http::{Method, StatusCode};
use gw_db::repo::audit::{AuditQuery, AuditRepo, AuditRow, SqlAuditRepo};
use gw_server::audit::diff::diff;
use gw_server::audit::retention::AuditRetention;
use gw_server::audit::{AuditActor, AuditEvent, AuditOutcome, AuditSink, DbAuditSink};
use gw_server::jobs::registry::{self, JobDeps};
use gw_server::jobs::{Job, JobContext, TokioClock};
use harness::with_each_backend;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

/// A world whose audit events are stored in the database.
async fn stored_world(db: gw_db::Db) -> (World, Arc<DbAuditSink>) {
    let sink = DbAuditSink::spawn(db.clone());
    let mut world = World::new(db).await;
    world.app.state = world.app.state.clone().with_audit(sink.clone());
    (world, sink)
}

async fn rows(world: &World, action: &str) -> Vec<AuditRow> {
    SqlAuditRepo::new(world.db().clone())
        .query(&AuditQuery {
            action: Some(action.to_owned()),
            limit: 100,
            ..AuditQuery::default()
        })
        .await
        .unwrap()
}

async fn get(world: &World, who: Who, uri: &str) -> (StatusCode, Value) {
    let mut call = Call::get(uri).ip(90);
    if let Some(cookie) = world.session_for(who).await {
        call = call.cookie(&cookie);
    }
    let reply = world.app.send(call.build()).await;
    (reply.status, reply.body)
}

#[tokio::test(flavor = "multi_thread")]
async fn password_change_is_stored_without_any_hash() {
    with_each_backend(|db, _| async move {
        let (world, sink) = stored_world(db).await;
        let (user, old_password) = world.owner.clone();
        let (_, cookie) = world.app.login(&user.username, &old_password, 5).await;
        let new_password = password();
        let reply = world
            .app
            .send(
                Call::post("/api/v1/me/password")
                    .cookie(&cookie.unwrap())
                    .ip(5)
                    .json(json!({
                        "current_password": old_password,
                        "new_password": new_password,
                    }))
                    .build(),
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
        sink.flush().await;

        let stored = rows(&world, "user.password_change").await;
        assert_eq!(stored.len(), 1);
        let row = &stored[0];
        assert_eq!(row.actor_type, "user");
        assert_eq!(row.actor_id.as_deref(), Some(user.id.as_str()));
        assert_eq!(row.outcome, "success");
        assert_eq!(row.ip.as_deref(), Some("192.0.2.5"));
        assert!(row.request_id.is_some(), "the request id is attached");
        let changes = row.changes.as_deref().unwrap();
        assert!(changes.contains("[redacted]"), "{changes}");
        let hash = user.password_hash.as_deref().unwrap();
        for leaked in [hash, "argon2", old_password.as_str(), new_password.as_str()] {
            assert!(!changes.contains(leaked), "{changes}");
            assert!(!row.summary.contains(leaked));
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn rcon_password_change_is_stored_redacted() {
    with_each_backend(|db, _| async move {
        let (world, sink) = stored_world(db).await;
        let (old, new) = (password(), password());
        let changes = diff(
            "server",
            &json!({ "name": "s", "rcon_password": old }),
            &json!({ "name": "s", "rcon_password": new }),
        );
        world.app.state.auth.audit(
            AuditEvent::new("server.edit", AuditActor::System { name: "test" })
                .target("server", "srv-1")
                .changes(changes),
        );
        // A caller that skipped `diff` is still covered by the sink's last-resort scrub.
        world.app.state.auth.audit(
            AuditEvent::new("server.create", AuditActor::System { name: "test" })
                .changes(json!({ "rcon_password": { "after": new } })),
        );
        sink.flush().await;
        for action in ["server.edit", "server.create"] {
            let stored = rows(&world, action).await;
            let changes = stored[0].changes.as_deref().unwrap();
            assert!(changes.contains("[redacted]"), "{changes}");
            assert!(
                !changes.contains(&old) && !changes.contains(&new),
                "{changes}"
            );
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn denied_authorization_is_stored_as_denied() {
    with_each_backend(|db, _| async move {
        let (world, sink) = stored_world(db).await;
        let (status, _) = get(&world, Who::Unrelated, "/api/v1/audit").await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        sink.flush().await;

        let stored = rows(&world, "authz.denied").await;
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].outcome, "denied");
        assert_eq!(
            stored[0].actor_id.as_deref(),
            Some(world.unrelated.0.id.as_str())
        );
        assert!(stored[0].summary.contains("GET /api/v1/audit"));
        assert_eq!(stored[0].ip.as_deref(), Some("192.0.2.90"));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn control_characters_are_escaped_when_stored() {
    with_each_backend(|db, _| async move {
        let (world, sink) = stored_world(db).await;
        world.app.state.auth.audit(
            AuditEvent::new(
                "auth.login",
                AuditActor::User {
                    id: "u1".into(),
                    username: "eve\nforged line".into(),
                },
            )
            .outcome(AuditOutcome::Denied)
            .summary("a\r\nb"),
        );
        sink.flush().await;
        let stored = rows(&world, "auth.login").await;
        assert_eq!(stored[0].actor_display, "eve\\nforged line");
        assert_eq!(stored[0].summary, "a\\r\\nb");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn query_filters_and_cursor_paging() {
    with_each_backend(|db, _| async move {
        let (world, sink) = stored_world(db).await;
        let actor = |id: &str| AuditActor::User {
            id: id.to_owned(),
            username: format!("name-{id}"),
        };
        let record = |action: &'static str, who: &str, target: (&'static str, &str)| {
            sink.record(AuditEvent::new(action, actor(who)).target(target.0, target.1));
        };
        record("role.create", "a1", ("role", "r1"));
        record("role.delete", "b2", ("role", "r2"));
        record("grant.create", "a1", ("grant", "g1"));
        record("role.create", "a1", ("role", "r3"));
        sink.record(
            AuditEvent::new("role.update", actor("c3"))
                .target("role", "r4")
                .outcome(AuditOutcome::Denied)
                .request_id("req-lookup-1"),
        );
        sink.flush().await;

        let items = |body: &Value| -> Vec<String> {
            body["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| i["target_id"].as_str().unwrap().to_owned())
                .collect()
        };
        let query = |q: &str| format!("/api/v1/audit?{q}");
        let list = |q: String| {
            let world = &world;
            async move {
                let (status, body) = get(world, Who::Admin, &q).await;
                assert_eq!(status, StatusCode::OK, "{q}: {body}");
                body
            }
        };
        assert_eq!(items(&list(query("actor=a1")).await), ["r3", "g1", "r1"]);
        assert_eq!(items(&list(query("actor=name-b2")).await), ["r2"]);
        assert_eq!(
            items(&list(query("action=role.create")).await),
            ["r3", "r1"]
        );
        assert_eq!(
            items(&list(query("target_type=role&target_id=r2")).await),
            ["r2"]
        );
        assert_eq!(items(&list(query("outcome=denied")).await), ["r4"]);
        assert_eq!(items(&list(query("request_id=req-lookup-1")).await), ["r4"]);
        assert_eq!(items(&list(query("request_id=nothing")).await).len(), 0);
        let future = list(query("from=2999-01-01T00:00:00Z")).await;
        assert_eq!(items(&future).len(), 0);
        let all = list(query("to=2999-01-01T00:00:00Z&actor=a1")).await;
        assert_eq!(items(&all).len(), 3);

        let page1 = list(query("actor=a1&limit=2")).await;
        assert_eq!(items(&page1), ["r3", "g1"]);
        let cursor = page1["next_cursor"].as_str().unwrap();
        let page2 = list(query(&format!("actor=a1&limit=2&cursor={cursor}"))).await;
        assert_eq!(items(&page2), ["r1"]);
        assert!(page2["next_cursor"].is_null());

        // The shape of one item.
        let first = &page1["items"][0];
        assert_eq!(first["actor_type"], "user");
        assert_eq!(first["outcome"], "success");
        assert!(first["at"].as_str().unwrap().ends_with('Z'));

        for bad in ["from=yesterday", "cursor=nope", "limit=x", "unknown=1"] {
            let (status, _) = get(&world, Who::Admin, &query(bad)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn retention_deletes_old_events_and_zero_keeps_everything() {
    with_each_backend(|db, _| async move {
        let (world, sink) = stored_world(db.clone()).await;
        sink.record(AuditEvent::new("role.create", AuditActor::LocalCli));
        sink.flush().await;
        let later = gw_server::auth::now() + time::Duration::days(400);

        let deps = JobDeps::new(
            db,
            Arc::clone(&world.app.state.config),
            Arc::clone(&world.app.state.auth),
        )
        .unwrap();
        let ctx = JobContext {
            run_id: "test".into(),
            cancel: CancellationToken::new(),
            progress: gw_server::jobs::Progress::detached(),
            input: serde_json::Value::Null,
            clock: Arc::new(TokioClock::starting_at(
                jiff::Timestamp::from_nanosecond(later.unix_timestamp_nanos()).unwrap(),
            )),
        };
        let job = AuditRetention::new(&deps);
        assert_eq!(job.name(), "audit.retention");
        assert_eq!(deps.config.audit.retention_days, 365);

        let keep = AuditRetention::new(&deps).with_days(0);
        assert_eq!(
            keep.run(&ctx).await.unwrap().message,
            "0 audit events removed"
        );
        let recent = AuditRetention::new(&deps).with_days(500);
        assert_eq!(
            recent.run(&ctx).await.unwrap().message,
            "0 audit events removed"
        );

        let report = job.run(&ctx).await.unwrap();
        assert_ne!(report.message, "0 audit events removed");
        sink.flush().await;
        assert_eq!(rows(&world, "role.create").await.len(), 0);
        let purge = rows(&world, "audit.purge").await;
        assert_eq!(purge.len(), 1);
        assert_eq!(purge[0].actor_type, "system");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn both_retention_jobs_are_registered() {
    with_each_backend(|db, _| async move {
        let world = World::new(db.clone()).await;
        let deps = JobDeps::new(
            db,
            Arc::clone(&world.app.state.config),
            Arc::clone(&world.app.state.auth),
        )
        .unwrap();
        let names: Vec<_> = registry::build(&deps)
            .unwrap()
            .iter()
            .map(|job| job.name())
            .collect();
        assert!(names.contains(&"audit.retention"), "{names:?}");
        assert!(names.contains(&"notifications.retention"), "{names:?}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn audit_route_allow_deny_and_404() {
    with_each_backend(|db, _| async move {
        let (world, _sink) = stored_world(db).await;

        let rows: Vec<Case> = vec![
            case(
                Method::GET,
                "/api/v1/audit",
                Anonymous,
                Own,
                StatusCode::UNAUTHORIZED,
            ),
            case(Method::GET, "/api/v1/audit", Admin, Own, StatusCode::OK),
            case(
                Method::GET,
                "/api/v1/audit",
                Operator,
                Own,
                StatusCode::FORBIDDEN,
            ),
            case(
                Method::GET,
                "/api/v1/audit",
                Owner,
                Own,
                StatusCode::FORBIDDEN,
            ),
            case(
                Method::GET,
                "/api/v1/audit",
                Unrelated,
                Own,
                StatusCode::FORBIDDEN,
            ),
            case(
                Method::GET,
                "/api/v1/audit",
                Disabled,
                Own,
                StatusCode::UNAUTHORIZED,
            ),
            case(
                Method::GET,
                "/api/v1/audit/{user}",
                Admin,
                Own,
                StatusCode::NOT_FOUND,
            ),
            case(
                Method::POST,
                "/api/v1/audit",
                Admin,
                Own,
                StatusCode::METHOD_NOT_ALLOWED,
            ),
        ];
        authz_cases(&world, &rows).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_settings_change_names_its_request() {
    with_each_backend(|db, _| async move {
        let sink = DbAuditSink::spawn(db.clone());
        let (mut world, _) = crate::woven_support::rig(db).await;
        world.app.state = world.app.state.clone().with_audit(sink.clone());
        let cookie = world.session_for(Admin).await.unwrap();
        let reply = (world.app)
            .send(
                Call::new(Method::PATCH, "/api/v1/settings")
                    .ip(90)
                    .cookie(&cookie)
                    .json(json!({ "catalog.auto_add": false }))
                    .build(),
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        sink.flush().await;
        let stored = rows(&world, "setting.update").await;
        let request = stored[0].request_id.as_deref().unwrap();
        assert_eq!(request, reply.headers["x-request-id"]);
    })
    .await;
}
