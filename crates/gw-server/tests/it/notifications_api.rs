//! Notifications over REST: authorization rows, paging, read state, isolation between
//! accounts, validation and retention.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness};

use std::sync::Arc;

use auth_support::Call;
use authz::{Relation::*, Who::*, World, authz_cases, case};
use axum::http::{Method, StatusCode};
use gw_db::repo::notifications::{NotificationRepo, NotificationRow, SqlNotificationRepo};
use gw_protocol::browser::NotificationLevel;
use gw_server::jobs::clock::SystemClock;
use gw_server::jobs::registry::JobDeps;
use gw_server::jobs::{Job, JobContext};
use gw_server::notifications::retention::NotificationRetention;
use gw_server::notifications::{NewNotification, NotifyError};
use harness::with_each_backend;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

const LIST: &str = "/api/v1/notifications";
const READ_ALL: &str = "/api/v1/notifications/read-all";
const READ_ONE: &str = "/api/v1/notifications/{user}/read";

#[tokio::test(flavor = "multi_thread")]
async fn routes_allow_signed_in_accounts_and_hide_other_peoples_notifications() {
    with_each_backend(|db, _| async move {
        let world = World::new(db).await;
        let ok = StatusCode::OK;
        let (unauth, hidden) = (StatusCode::UNAUTHORIZED, StatusCode::NOT_FOUND);
        let mut cases = Vec::new();
        // A service account reads its own notifications with its API token.
        for who in [Admin, Operator, Owner, Unrelated, ServiceAccount] {
            cases.push(case(Method::GET, LIST, who, Own, ok));
            cases.push(case(
                Method::GET,
                "/api/v1/notifications?unread=true&limit=5",
                who,
                Own,
                ok,
            ));
            cases.push(case(Method::POST, READ_ALL, who, Own, ok));
            // The id of a notification that does not exist, or that belongs to someone else.
            cases.push(case(Method::POST, READ_ONE, who, Own, hidden));
            cases.push(case(Method::POST, READ_ONE, who, Other, hidden));
        }
        for who in [Anonymous, Disabled, Woven] {
            cases.push(case(Method::GET, LIST, who, Own, unauth));
            cases.push(case(Method::POST, READ_ALL, who, Own, unauth));
            cases.push(case(Method::POST, READ_ONE, who, Own, unauth));
        }
        authz_cases(&world, &cases).await;
    })
    .await;
}

fn page(body: &Value) -> (Vec<String>, Option<String>, u64) {
    let titles = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["title"].as_str().unwrap().to_owned())
        .collect();
    (
        titles,
        body["next_before"].as_str().map(str::to_owned),
        body["unread"].as_u64().unwrap(),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn listing_pages_newest_first_and_read_state_is_per_account() {
    with_each_backend(|db, _| async move {
        let world = World::new(db).await;
        let notifier = world.app.state.notifier().unwrap();
        let (a, b) = (
            world.account(Owner).unwrap().0.id.clone(),
            world.account(Unrelated).unwrap().0.id.clone(),
        );
        let (cookie_a, cookie_b) = (
            world.session_for(Owner).await.unwrap(),
            world.session_for(Unrelated).await.unwrap(),
        );
        let mut first = None;
        for n in 0..7 {
            let created = notifier
                .notify(NewNotification::new(
                    &a,
                    NotificationLevel::Info,
                    format!("a{n}"),
                ))
                .await
                .unwrap();
            first.get_or_insert(created.id);
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        notifier
            .notify(NewNotification::new(&b, NotificationLevel::Error, "b0").body("private"))
            .await
            .unwrap();

        let get = |cookie: &str, query: &str| {
            let call = Call::get(&format!("{LIST}{query}")).cookie(cookie).build();
            world.app.send(call)
        };
        let reply = get(&cookie_a, "?limit=3").await;
        assert_eq!(reply.status, StatusCode::OK);
        let (titles, next, unread) = page(&reply.body);
        assert_eq!(titles, ["a6", "a5", "a4"]);
        assert_eq!(unread, 7);
        let next = next.expect("more pages");
        let reply = get(&cookie_a, &format!("?limit=3&before={next}")).await;
        let (titles, next, _) = page(&reply.body);
        assert_eq!(titles, ["a3", "a2", "a1"]);
        let reply = get(&cookie_a, &format!("?limit=3&before={}", next.unwrap())).await;
        let (titles, next, _) = page(&reply.body);
        assert_eq!(titles, ["a0"]);
        assert_eq!(next, None);

        // Accounts see only their own.
        let (titles, _, unread) = page(&get(&cookie_b, "").await.body);
        assert_eq!((titles, unread), (vec!["b0".to_owned()], 1));
        let body = get(&cookie_b, "").await.body;
        assert_eq!(body["items"][0]["body"], "private");
        assert_eq!(body["items"][0]["level"], "error");

        // Marking one read; another account cannot touch it.
        let first = first.unwrap();
        let path = format!("{LIST}/{first}/read");
        let foreign = world
            .app
            .send(Call::post(&path).cookie(&cookie_b).build())
            .await;
        assert_eq!(foreign.status, StatusCode::NOT_FOUND);
        let (_, _, unread) = page(&get(&cookie_a, "").await.body);
        assert_eq!(unread, 7);
        let own = world
            .app
            .send(Call::post(&path).cookie(&cookie_a).build())
            .await;
        assert_eq!(own.status, StatusCode::NO_CONTENT);
        let again = world
            .app
            .send(Call::post(&path).cookie(&cookie_a).build())
            .await;
        assert_eq!(
            again.status,
            StatusCode::NO_CONTENT,
            "reading twice is idempotent"
        );
        let (titles, _, unread) = page(&get(&cookie_a, "?unread=true").await.body);
        assert_eq!((titles.len(), unread), (6, 6));
        assert!(!titles.contains(&"a0".to_owned()));

        // Read all.
        let reply = world
            .app
            .send(Call::post(READ_ALL).cookie(&cookie_a).build())
            .await;
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.body["marked"], 6);
        let (titles, next, unread) = page(&get(&cookie_a, "?unread=true").await.body);
        assert_eq!((titles.len(), next, unread), (0, None, 0));
        assert_eq!(
            page(&get(&cookie_b, "").await.body).2,
            1,
            "others stay unread"
        );

        // State-changing calls need the CSRF header like every other API call.
        let reply = world
            .app
            .send(
                Call::post(READ_ALL)
                    .cookie(&cookie_a)
                    .without_csrf()
                    .build(),
            )
            .await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN);

        // Bad queries are validation errors.
        for query in [
            "?limit=abc",
            "?unread=maybe",
            &format!("?before={}", "x".repeat(65)),
        ] {
            let reply = get(&cookie_a, query).await;
            assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{query}");
        }
        // Page sizes are clamped.
        let reply = get(&cookie_a, "?limit=100000").await;
        assert_eq!(reply.status, StatusCode::OK);
        let reply = get(&cookie_a, "?limit=0").await;
        assert_eq!(page(&reply.body).0.len(), 1);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn invalid_notifications_and_unknown_recipients_are_refused() {
    with_each_backend(|db, _| async move {
        let world = World::new(db).await;
        let notifier = world.app.state.notifier().unwrap();
        let me = world.account(Owner).unwrap().0.id.clone();
        let bad = notifier
            .notify(
                NewNotification::new(&me, NotificationLevel::Info, "t")
                    .link("https://evil.example"),
            )
            .await;
        assert!(matches!(bad, Err(NotifyError::Invalid(_))));
        let missing = notifier
            .notify(NewNotification::new(
                "no-such-user",
                NotificationLevel::Info,
                "t",
            ))
            .await;
        assert!(matches!(missing, Err(NotifyError::UnknownRecipient)));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_retention_job_deletes_notifications_past_ninety_days() {
    with_each_backend(|db, _| async move {
        let world = World::new(db.clone()).await;
        let me = world.account(Owner).unwrap().0.id.clone();
        let repo = SqlNotificationRepo::new(db.clone());
        let row = |age_days: i64, title: &str| {
            let at = gw_server::auth::now() - time::Duration::days(age_days);
            NotificationRow {
                id: gw_db::new_id(),
                user_id: me.clone(),
                level: "info".into(),
                title: title.into(),
                body: String::new(),
                link: None,
                created_at: gw_server::auth::timestamp(at),
                read_at: None,
            }
        };
        for (age, title) in [(120, "old"), (91, "just past"), (89, "kept"), (0, "new")] {
            repo.insert(&row(age, title)).await.unwrap();
        }

        let deps = JobDeps::new(
            db.clone(),
            Arc::clone(&world.app.state.config),
            Arc::clone(&world.app.state.auth),
        )
        .unwrap();
        let job = NotificationRetention::new(&deps);
        let ctx = JobContext {
            run_id: "test".into(),
            cancel: CancellationToken::new(),
            progress: gw_server::jobs::Progress::detached(),
            input: serde_json::Value::Null,
            clock: Arc::new(SystemClock),
        };
        let report = job.run(&ctx).await.unwrap();
        assert_eq!(report.message, "2 notifications removed");
        let left = repo.list_for_user(&me, false, None, 50).await.unwrap();
        let mut titles: Vec<_> = left.iter().map(|r| r.title.as_str()).collect();
        titles.sort_unstable();
        assert_eq!(titles, ["kept", "new"]);
        assert_eq!(job.name(), "notifications.retention");
    })
    .await;
}
