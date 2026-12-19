//! `SteamImportFailureRepo` conformance on every available backend.
#![allow(clippy::expect_used)]

#[path = "harness.rs"]
mod harness;

use gw_db::repo::steam_import_failures::{
    FailureQuery, FailureSort, SqlSteamImportFailureRepo, SteamImportFailureRepo,
    SteamImportFailureRow,
};
use harness::with_each_backend;

const T0: &str = "2026-01-01T00:00:00.000Z";
const T1: &str = "2026-01-02T00:00:00.000Z";
const T2: &str = "2026-01-03T00:00:00.000Z";

fn row(app_id: i64, reason: &str, excluded: bool, recheck: Option<&str>) -> SteamImportFailureRow {
    SteamImportFailureRow {
        app_id,
        name: format!("App {app_id}"),
        reason: reason.to_owned(),
        failure_count: 1,
        last_attempt_at: T0.to_owned(),
        next_recheck_at: recheck.map(str::to_owned),
        excluded,
    }
}

fn query() -> FailureQuery {
    FailureQuery {
        reason: None,
        excluded: None,
        sort: FailureSort::AppId,
        descending: false,
        offset: 0,
        limit: 50,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn failures_upsert_skip_list_and_clear() {
    with_each_backend(|db, _| async move {
        let repo = SqlSteamImportFailureRepo::new(db);
        repo.upsert(&row(10, "not_game", true, None))
            .await
            .expect("insert");
        repo.upsert(&row(20, "no_server", true, Some(T1)))
            .await
            .expect("insert");
        repo.upsert(&row(30, "error", false, Some(T1)))
            .await
            .expect("insert");

        let mut again = row(30, "error", false, Some(T1));
        again.failure_count = 3;
        again.excluded = true;
        again.next_recheck_at = Some(T2.to_owned());
        repo.upsert(&again).await.expect("replace");
        assert_eq!(repo.get(30).await.expect("get"), Some(again));
        assert_eq!(repo.get(99).await.expect("get"), None);

        let mut skipped = repo.skipped_ids(T0).await.expect("skipped");
        skipped.sort_unstable();
        assert_eq!(skipped, vec![10, 20, 30]);
        // Rechecks that have passed are no longer skipped; unset ones never lapse.
        let mut later = repo.skipped_ids(T1).await.expect("skipped");
        later.sort_unstable();
        assert_eq!(later, vec![10, 30]);

        let (rows, total) = repo.list(&query()).await.expect("list");
        assert_eq!((rows.len(), total), (3, 3));
        let filtered = FailureQuery {
            reason: Some("no_server".into()),
            ..query()
        };
        let (rows, total) = repo.list(&filtered).await.expect("list");
        assert_eq!((rows.len(), total), (1, 1));
        let open = FailureQuery {
            excluded: Some(false),
            ..query()
        };
        assert_eq!(repo.list(&open).await.expect("list").1, 0);

        assert!(repo.clear(10).await.expect("clear"));
        assert!(!repo.clear(10).await.expect("clear"));
    })
    .await;
}
