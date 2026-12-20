//! `UpdateRepo` conformance on every available backend: restore bookkeeping, carried-over
//! audit rows, the Woven replay notice and the facts the self-update pre-check reads.
#![allow(clippy::expect_used)]

#[path = "harness.rs"]
mod harness;

use gw_db::new_id;
use gw_db::repo::audit::{AuditRepo, AuditRow, SqlAuditRepo};
use gw_db::repo::updates::{DbRestoreRow, SOURCE_ROLLBACK, SqlUpdateRepo, UpdateRepo};
use harness::{Backend, with_each_backend};

const T0: &str = "2026-01-01T00:00:00.000Z";
const T1: &str = "2026-01-01T01:00:00.000Z";

fn audit(at: &str) -> AuditRow {
    AuditRow {
        id: new_id(),
        at: at.to_owned(),
        actor_type: "system".into(),
        actor_id: None,
        actor_display: "test".into(),
        action: "role.assign".into(),
        target_type: None,
        target_id: None,
        outcome: "success".into(),
        ip: None,
        request_id: None,
        summary: String::new(),
        changes: None,
    }
}

fn restore(sha: &str, at: &str) -> DbRestoreRow {
    DbRestoreRow {
        id: new_id(),
        snapshot_sha256: sha.to_owned(),
        restored_at: at.to_owned(),
        source: SOURCE_ROLLBACK.to_owned(),
        from_version: Some("1.3.0".into()),
        to_version: Some("1.2.0".into()),
        carried_over: 1,
        sessions_revoked: 2,
        tokens_revoked: 0,
        undone: "[]".into(),
        dismissed_at: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn restores_are_recorded_once_and_noticed_per_host() {
    with_each_backend(|db, backend| async move {
        let repo = SqlUpdateRepo::new(db.clone());
        assert!(repo.migration_level().await.expect("level").is_some());
        assert_eq!(repo.newest_audit_at().await.expect("newest"), None);
        assert!(!repo.take_restore_notice("host-a").await.expect("notice"));
        assert_eq!(
            repo.pg_facts().await.expect("facts").is_some(),
            backend == Backend::Postgres
        );

        let rows = vec![audit(T0), audit(T1)];
        SqlAuditRepo::new(db.clone())
            .insert_batch(&rows)
            .await
            .expect("audit");
        assert_eq!(
            repo.newest_audit_at().await.expect("newest").as_deref(),
            Some(T1)
        );

        let first = restore(&"a".repeat(64), T0);
        repo.record_restore(&first, &[rows[1].id.clone()])
            .await
            .expect("record");
        assert!(repo.is_carried_over(&rows[1].id).await.expect("carried"));
        assert!(!repo.is_carried_over(&rows[0].id).await.expect("carried"));
        // The snapshot hash is unique: a second record of it fails.
        assert!(
            repo.record_restore(&restore(&"a".repeat(64), T1), &[])
                .await
                .is_err()
        );
        let found = repo
            .restore_by_snapshot(&"a".repeat(64))
            .await
            .expect("by sha")
            .expect("present");
        assert_eq!(found, first);

        assert!(repo.take_restore_notice("host-a").await.expect("notice"));
        assert!(!repo.take_restore_notice("host-a").await.expect("notice"));
        let second = restore(&"b".repeat(64), T1);
        repo.record_restore(&second, &[]).await.expect("record");
        assert_eq!(
            repo.latest_restore()
                .await
                .expect("latest")
                .expect("one")
                .id,
            second.id
        );
        assert!(repo.take_restore_notice("host-a").await.expect("notice"));
        assert!(repo.take_restore_notice("host-b").await.expect("notice"));

        assert_eq!(repo.open_restores().await.expect("open").len(), 2);
        assert!(repo.dismiss_restore(&first.id, T1).await.expect("dismiss"));
        assert!(!repo.dismiss_restore(&first.id, T1).await.expect("dismiss"));
        assert!(!repo.dismiss_restore(&new_id(), T1).await.expect("dismiss"));
        let open = repo.open_restores().await.expect("open");
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].id, second.id);

        assert_eq!(repo.delete_all_sessions().await.expect("sessions"), 0);
        assert_eq!(
            repo.revoke_tokens(&[new_id()], T1).await.expect("tokens"),
            0
        );
    })
    .await;
}
