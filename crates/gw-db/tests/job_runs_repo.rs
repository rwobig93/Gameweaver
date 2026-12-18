//! `JobRunRepo` conformance on every available backend.
#![allow(clippy::expect_used)]

#[path = "harness.rs"]
mod harness;

use gw_db::repo::job_runs::{
    JobRunRepo, JobRunRow, JobSettingRow, SqlJobRunRepo, outcome, trigger,
};
use gw_db::{DbError, new_id};

const T0: &str = "2026-01-01T00:00:00.000Z";
const T1: &str = "2026-01-01T01:00:00.000Z";
const T2: &str = "2026-01-01T02:00:00.000Z";
const T3: &str = "2026-01-01T03:00:00.000Z";

fn run(job: &str, started: &str) -> JobRunRow {
    JobRunRow {
        id: new_id(),
        job: job.to_owned(),
        started_at: started.to_owned(),
        finished_at: None,
        outcome: outcome::RUNNING.to_owned(),
        message: String::new(),
        trigger_kind: trigger::SCHEDULE.to_owned(),
    }
}

repo_suite!(
    runs_are_recorded_listed_and_pruned,
    |db: gw_db::Db| async move {
        let repo = SqlJobRunRepo::new(db);
        let old = run("a.job", T0);
        let mid = run("a.job", T1);
        let other = run("b.job", T2);
        for row in [&old, &mid, &other] {
            repo.insert_run(row).await.expect("insert");
        }
        assert_eq!(
            repo.last_run("a.job").await.expect("last"),
            Some(mid.clone())
        );
        repo.finish_run(&mid.id, T2, outcome::FAILED, "boom")
            .await
            .expect("finish");
        let last = repo.last_run("a.job").await.expect("last").expect("row");
        assert_eq!(
            (
                last.outcome.as_str(),
                last.message.as_str(),
                last.finished_at.as_deref()
            ),
            (outcome::FAILED, "boom", Some(T2))
        );
        let listed = repo.list_runs("a.job", 10).await.expect("list");
        assert_eq!(
            listed.iter().map(|r| r.id.clone()).collect::<Vec<_>>(),
            vec![mid.id.clone(), old.id.clone()]
        );
        assert_eq!(repo.list_runs("a.job", 1).await.expect("list").len(), 1);
        assert_eq!(repo.last_run("none").await.expect("last"), None);
        assert!(matches!(
            repo.finish_run("missing", T2, outcome::SUCCESS, "").await,
            Err(DbError::NotFound)
        ));

        assert_eq!(repo.prune_runs(T1).await.expect("prune"), 1);
        assert_eq!(repo.list_runs("a.job", 10).await.expect("list").len(), 1);
        assert_eq!(repo.prune_runs(T1).await.expect("prune"), 0);
    }
);

repo_suite!(
    settings_are_stored_and_replaced,
    |db: gw_db::Db| async move {
        let repo = SqlJobRunRepo::new(db);
        assert_eq!(repo.get_setting("a.job").await.expect("get"), None);
        let mut setting = JobSettingRow {
            job: "a.job".into(),
            enabled: false,
            schedule_override: Some("every 5m".into()),
            updated_at: T0.into(),
        };
        repo.upsert_setting(&setting).await.expect("upsert");
        assert_eq!(
            repo.get_setting("a.job").await.expect("get"),
            Some(setting.clone())
        );
        setting.enabled = true;
        setting.schedule_override = None;
        setting.updated_at = T1.into();
        repo.upsert_setting(&setting).await.expect("upsert");
        assert_eq!(
            repo.get_setting("a.job").await.expect("get"),
            Some(setting.clone())
        );
        assert_eq!(repo.list_settings().await.expect("list"), vec![setting]);
    }
);

repo_suite!(
    a_lease_admits_one_holder_until_it_ends,
    |db: gw_db::Db| async move {
        let repo = SqlJobRunRepo::new(db);
        assert!(
            repo.acquire_lease("a.job", "one", T0, T2)
                .await
                .expect("acquire")
        );
        // Another holder is refused while the lease runs, a different job is independent.
        assert!(
            !repo
                .acquire_lease("a.job", "two", T1, T3)
                .await
                .expect("acquire")
        );
        assert!(
            repo.acquire_lease("b.job", "two", T1, T3)
                .await
                .expect("acquire")
        );
        // The holder renews its own lease.
        assert!(
            repo.acquire_lease("a.job", "one", T1, T3)
                .await
                .expect("renew")
        );
        // After the lease ended another holder takes over.
        assert!(
            repo.acquire_lease("a.job", "two", T3, "2026-01-01T04:00:00.000Z")
                .await
                .expect("take over")
        );
        // Only the holder releases.
        repo.release_lease("a.job", "one").await.expect("release");
        assert!(
            !repo
                .acquire_lease("a.job", "one", T3, T3)
                .await
                .expect("still held")
        );
        repo.release_lease("a.job", "two").await.expect("release");
        assert!(
            repo.acquire_lease("a.job", "one", T3, T3)
                .await
                .expect("free")
        );
    }
);

repo_suite!(
    orphaned_runs_are_interrupted_unless_leased,
    |db: gw_db::Db| async move {
        let repo = SqlJobRunRepo::new(db);
        let orphan = run("a.job", T0);
        let leased = run("b.job", T0);
        let done = run("c.job", T0);
        for row in [&orphan, &leased, &done] {
            repo.insert_run(row).await.expect("insert");
        }
        repo.finish_run(&done.id, T1, outcome::SUCCESS, "ok")
            .await
            .expect("finish");
        assert!(
            repo.acquire_lease("b.job", "other", T0, T3)
                .await
                .expect("acquire")
        );
        assert_eq!(repo.interrupt_orphans(T2).await.expect("interrupt"), 1);
        let orphan = repo.last_run("a.job").await.expect("last").expect("row");
        assert_eq!(
            (orphan.outcome.as_str(), orphan.finished_at.as_deref()),
            (outcome::INTERRUPTED, Some(T2))
        );
        let leased = repo.last_run("b.job").await.expect("last").expect("row");
        assert_eq!(leased.outcome, outcome::RUNNING);
        let done = repo.last_run("c.job").await.expect("last").expect("row");
        assert_eq!(done.outcome, outcome::SUCCESS);
    }
);
