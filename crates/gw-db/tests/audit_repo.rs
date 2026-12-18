//! `AuditRepo` conformance on every available backend: filters, paging, idempotent insert,
//! retention and the append-only guard.
#![allow(clippy::expect_used)]

#[path = "harness.rs"]
mod harness;

use gw_db::Db;
use gw_db::repo::audit::{AuditQuery, AuditRepo, AuditRow, SqlAuditRepo};
use harness::{Backend, with_each_backend};

fn row(n: u8, at: &str, actor: &str, action: &str, target: Option<(&str, &str)>) -> AuditRow {
    AuditRow {
        id: format!("00000000-0000-7000-8000-0000000000{n:02}"),
        at: at.to_owned(),
        actor_type: "user".to_owned(),
        actor_id: Some(actor.to_owned()),
        actor_display: format!("name-{actor}"),
        action: action.to_owned(),
        target_type: target.map(|t| t.0.to_owned()),
        target_id: target.map(|t| t.1.to_owned()),
        outcome: "success".to_owned(),
        ip: Some("192.0.2.1".to_owned()),
        request_id: None,
        summary: String::new(),
        changes: Some("{}".to_owned()),
    }
}

fn query(limit: u32) -> AuditQuery {
    AuditQuery {
        limit,
        ..AuditQuery::default()
    }
}

fn ids(rows: &[AuditRow]) -> Vec<u8> {
    rows.iter()
        .map(|r| r.id[r.id.len() - 2..].parse().expect("number"))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn audit_repo_suite() {
    with_each_backend(|db: Db, backend: Backend| async move {
        let repo = SqlAuditRepo::new(db.clone());
        repo.insert_batch(&[
            row(
                1,
                "2026-01-01T00:00:00.000Z",
                "a",
                "role.create",
                Some(("role", "r1")),
            ),
            row(
                2,
                "2026-01-02T00:00:00.000Z",
                "b",
                "role.delete",
                Some(("role", "r2")),
            ),
            row(3, "2026-01-03T00:00:00.000Z", "a", "grant.create", None),
            row(
                4,
                "2026-01-04T00:00:00.000Z",
                "a",
                "role.create",
                Some(("role", "r3")),
            ),
        ])
        .await
        .expect("insert");
        // Re-appending an existing id is skipped, not an error.
        repo.insert_batch(&[row(1, "2026-01-01T00:00:00.000Z", "z", "dup", None)])
            .await
            .expect("idempotent insert");

        let all = repo.query(&query(10)).await.expect("all");
        assert_eq!(ids(&all), vec![4, 3, 2, 1], "{backend:?}");
        assert_eq!(all[3].actor_id.as_deref(), Some("a"));

        let by = |f: fn(&mut AuditQuery)| {
            let repo = repo.clone();
            async move {
                let mut q = query(10);
                f(&mut q);
                ids(&repo.query(&q).await.expect("query"))
            }
        };
        assert_eq!(by(|q| q.actor = Some("a".into())).await, vec![4, 3, 1]);
        assert_eq!(by(|q| q.actor = Some("name-b".into())).await, vec![2]);
        assert_eq!(
            by(|q| q.action = Some("role.create".into())).await,
            vec![4, 1]
        );
        assert_eq!(
            by(|q| q.target_type = Some("role".into())).await,
            vec![4, 2, 1]
        );
        assert_eq!(by(|q| q.target_id = Some("r2".into())).await, vec![2]);
        assert_eq!(
            by(|q| {
                q.from = Some("2026-01-02T00:00:00.000Z".into());
                q.to = Some("2026-01-04T00:00:00.000Z".into());
            })
            .await,
            vec![3, 2]
        );

        let page1 = repo.query(&query(2)).await.expect("page 1");
        assert_eq!(ids(&page1), vec![4, 3]);
        let mut next = query(2);
        next.before_id = Some(page1[1].id.clone());
        assert_eq!(ids(&repo.query(&next).await.expect("page 2")), vec![2, 1]);

        // The trail has no update path: the database refuses it too.
        let refused = match &db {
            Db::Sqlite(p) => sqlx::query("UPDATE audit_events SET summary = 'x'")
                .execute(&p.writer)
                .await
                .is_err(),
            Db::Postgres(p) => sqlx::query("UPDATE audit_events SET summary = 'x'")
                .execute(&p.pool)
                .await
                .is_err(),
        };
        assert!(refused, "update must be refused on {backend:?}");

        assert_eq!(
            repo.purge_before("2026-01-03T00:00:00.000Z")
                .await
                .expect("purge"),
            2
        );
        assert_eq!(
            ids(&repo.query(&query(10)).await.expect("rest")),
            vec![4, 3]
        );
    })
    .await;
}
