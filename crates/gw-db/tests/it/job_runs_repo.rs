//! `JobRunRepo` conformance on every available backend.
#![allow(clippy::expect_used)]

use gw_db::new_id;
use gw_db::repo::job_runs::{
    JobLeaseRow, JobRunQuery, JobRunRepo, JobRunRow, JobSettingRow, SqlJobRunRepo, outcome, trigger,
};

const T0: &str = "2026-01-01T00:00:00.000Z";
const T1: &str = "2026-01-01T01:00:00.000Z";
const T2: &str = "2026-01-01T02:00:00.000Z";

fn run(job: &str, started: &str) -> JobRunRow {
    JobRunRow {
        id: new_id(),
        job: job.to_owned(),
        started_at: started.to_owned(),
        outcome: outcome::RUNNING.to_owned(),
        trigger_kind: trigger::SCHEDULE.to_owned(),
        counters: "{}".to_owned(),
        ..JobRunRow::default()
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
        assert!(
            repo.finish_run(&mid.id, T2, outcome::FAILED, "boom")
                .await
                .expect("finish")
        );
        // A run ends once.
        assert!(
            !repo
                .finish_run(&mid.id, T2, outcome::SUCCESS, "late")
                .await
                .expect("finish again")
        );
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
        assert!(
            !repo
                .finish_run("missing", T2, outcome::SUCCESS, "")
                .await
                .expect("finish nothing")
        );
        assert_eq!(repo.get_run(&other.id).await.expect("get"), Some(other));
        assert_eq!(repo.get_run("missing").await.expect("get"), None);

        let mut query = JobRunQuery {
            job: "a.job".to_owned(),
            outcome: None,
            offset: 1,
            limit: 1,
        };
        let (rows, total) = repo.find_runs(&query).await.expect("find");
        assert_eq!((rows, total), (vec![old.clone()], 2));
        query.outcome = Some(outcome::FAILED.to_owned());
        query.offset = 0;
        let (rows, total) = repo.find_runs(&query).await.expect("find");
        assert_eq!((rows, total), (vec![last], 1));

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
    a_lease_belongs_to_one_run_until_it_is_removed,
    |db: gw_db::Db| async move {
        let repo = SqlJobRunRepo::new(db);
        let lease = |beat| JobLeaseRow {
            job: "a.job".to_owned(),
            holder: "one".to_owned(),
            run_id: "run-1".to_owned(),
            beat,
        };
        assert!(
            repo.claim_lease("a.job", "one", "run-1")
                .await
                .expect("claim")
        );
        // Nobody gets it twice, not even its holder; another job is independent.
        for (holder, run) in [("one", "run-2"), ("two", "run-3")] {
            assert!(!repo.claim_lease("a.job", holder, run).await.expect("claim"));
        }
        assert!(
            repo.claim_lease("b.job", "two", "run-3")
                .await
                .expect("claim")
        );
        let leases = repo.leases().await.expect("leases");
        assert_eq!((leases.len(), &leases[0]), (2, &lease(0)));

        assert!(repo.renew_lease("a.job", "run-1").await.expect("renew"));
        assert!(!repo.renew_lease("a.job", "run-2").await.expect("renew"));
        assert_eq!(repo.leases().await.expect("leases")[0], lease(1));

        // What was seen before the renewal says nothing about the lease now.
        assert!(!repo.remove_lease(&lease(0)).await.expect("remove"));
        assert!(repo.remove_lease(&lease(1)).await.expect("remove"));
        assert!(!repo.renew_lease("a.job", "run-1").await.expect("renew"));

        assert!(
            repo.claim_lease("a.job", "two", "run-4")
                .await
                .expect("claim")
        );
        // Only its run gives it up.
        repo.release_lease("a.job", "run-1").await.expect("release");
        assert!(
            !repo
                .claim_lease("a.job", "one", "run-5")
                .await
                .expect("claim")
        );
        repo.release_lease("a.job", "run-4").await.expect("release");
        assert!(
            repo.claim_lease("a.job", "one", "run-5")
                .await
                .expect("claim")
        );
    }
);

repo_suite!(one_of_many_claims_wins, |db: gw_db::Db| async move {
    let claims = (0..16).map(|n| {
        let repo = SqlJobRunRepo::new(db.clone());
        async move {
            repo.claim_lease("a.job", "holder", &format!("run-{n}"))
                .await
                .expect("claim")
        }
    });
    let won = claims.collect::<tokio::task::JoinSet<_>>().join_all().await;
    assert_eq!(won.iter().filter(|won| **won).count(), 1);
});

repo_suite!(
    running_runs_without_a_lease_are_found,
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
            repo.claim_lease("b.job", "other", &leased.id)
                .await
                .expect("claim")
        );
        assert_eq!(
            repo.running_without_lease().await.expect("find"),
            vec![orphan.clone()]
        );
        // The lease of a later run of the same job does not stand for an earlier one.
        repo.release_lease("b.job", &leased.id)
            .await
            .expect("release");
        assert!(
            repo.claim_lease("b.job", "other", "later")
                .await
                .expect("claim")
        );
        let found = repo.running_without_lease().await.expect("find");
        assert_eq!(found.len(), 2);
    }
);
