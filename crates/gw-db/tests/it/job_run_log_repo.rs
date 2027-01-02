//! `JobRunLogRepo` conformance on every available backend.
#![allow(clippy::expect_used)]

use gw_db::new_id;
use gw_db::repo::job_run_log::{
    JobLogRow, JobProgressRow, JobRunLogRepo, LOG_HEAD, LOG_TAIL, SqlJobRunLogRepo, dropped, level,
};
use gw_db::repo::job_runs::{JobRunRepo, JobRunRow, SqlJobRunRepo, outcome, trigger};

const T0: &str = "2026-01-01T00:00:00.000Z";
const T1: &str = "2026-01-01T01:00:00.000Z";

async fn started(db: &gw_db::Db) -> (SqlJobRunRepo, SqlJobRunLogRepo, String) {
    let runs = SqlJobRunRepo::new(db.clone());
    let run = JobRunRow {
        id: new_id(),
        job: "a.job".to_owned(),
        started_at: T0.to_owned(),
        outcome: outcome::RUNNING.to_owned(),
        trigger_kind: trigger::MANUAL.to_owned(),
        started_by: Some("somebody who is gone".to_owned()),
        ..JobRunRow::default()
    };
    runs.insert_run(&run).await.expect("insert");
    let log = runs.log();
    (runs, log, run.id)
}

fn lines(from: i64, to: i64) -> Vec<JobLogRow> {
    (from..=to)
        .map(|seq| JobLogRow {
            seq,
            at: T0.to_owned(),
            level: level::INFO.to_owned(),
            text: format!("line {seq}"),
        })
        .collect()
}

fn progress(log_lines: i64) -> JobProgressRow {
    JobProgressRow {
        stage: "reading".to_owned(),
        done: 3,
        total: Some(58),
        message: "app 3".to_owned(),
        counters: r#"{"added":2}"#.to_owned(),
        log_lines,
        at: T1.to_owned(),
    }
}

repo_suite!(
    progress_is_stored_with_the_run_while_it_works,
    |db: gw_db::Db| async move {
        let (runs, log, id) = started(&db).await;
        assert!(
            log.save(&id, &progress(2), &lines(1, 2))
                .await
                .expect("save")
        );
        // The answer got lost and the same lines come again.
        assert!(
            log.save(&id, &progress(3), &lines(1, 3))
                .await
                .expect("save")
        );
        let run = runs.get_run(&id).await.expect("get").expect("row");
        assert_eq!(
            (
                run.stage.as_str(),
                run.done,
                run.total,
                run.message.as_str()
            ),
            ("reading", 3, Some(58), "app 3")
        );
        assert_eq!(
            (
                run.counters.as_str(),
                run.log_lines,
                run.log_dropped,
                run.progress_at.as_deref()
            ),
            (r#"{"added":2}"#, 3, 0, Some(T1))
        );
        assert_eq!(
            (run.started_by.as_deref(), run.started_by_name),
            (Some("somebody who is gone"), None)
        );
        assert_eq!(log.lines(&id, 0, 100).await.expect("lines"), lines(1, 3));
        assert_eq!(log.lines(&id, 1, 1).await.expect("lines"), lines(2, 2));

        assert!(
            runs.finish_run(&id, T1, outcome::SUCCESS, "ok")
                .await
                .expect("finish")
        );
        assert!(
            !log.save(&id, &progress(4), &lines(4, 4))
                .await
                .expect("save")
        );
        assert!(!log.interrupt(&id, T1, "gone").await.expect("interrupt"));
        assert_eq!(log.lines(&id, 0, 100).await.expect("lines").len(), 3);
        let run = runs.get_run(&id).await.expect("get").expect("row");
        assert_eq!(
            (run.outcome.as_str(), run.message.as_str()),
            (outcome::SUCCESS, "ok")
        );
    }
);

repo_suite!(
    a_long_log_keeps_its_start_and_its_end,
    |db: gw_db::Db| async move {
        let (runs, log, id) = started(&db).await;
        let mut last = 0;
        for size in [1000, 1, 250, 1000] {
            let new = lines(last + 1, last + size);
            last += size;
            assert!(log.save(&id, &progress(last), &new).await.expect("save"));
            let kept = log.lines(&id, 0, 5000).await.expect("lines");
            assert_eq!(kept.len(), 1000);
            let mut expected = lines(1, LOG_HEAD);
            expected.extend(lines(last - LOG_TAIL + 1, last));
            assert_eq!(kept, expected);
            let run = runs.get_run(&id).await.expect("get").expect("row");
            assert_eq!((run.log_lines, run.log_dropped), (last, last - 1000));
            assert_eq!(dropped(last), last - 1000);
        }
        assert!(log.interrupt(&id, T1, "the end").await.expect("interrupt"));
        let run = runs.get_run(&id).await.expect("get").expect("row");
        assert_eq!((run.log_lines, run.log_dropped), (last + 1, last - 999));
        assert_eq!(log.lines(&id, 0, 5000).await.expect("lines").len(), 1000);
    }
);

repo_suite!(
    an_interrupted_run_says_so_at_the_end_of_its_log,
    |db: gw_db::Db| async move {
        let (runs, log, id) = started(&db).await;
        assert!(
            log.save(&id, &progress(2), &lines(1, 2))
                .await
                .expect("save")
        );
        assert!(log.interrupt(&id, T1, "gone").await.expect("interrupt"));
        let run = runs.get_run(&id).await.expect("get").expect("row");
        assert_eq!(
            (
                run.outcome.as_str(),
                run.message.as_str(),
                run.finished_at.as_deref()
            ),
            (outcome::INTERRUPTED, "gone", Some(T1))
        );
        let written = log.lines(&id, 2, 100).await.expect("lines");
        assert_eq!(
            written,
            vec![JobLogRow {
                seq: 3,
                at: T1.to_owned(),
                level: level::ERROR.to_owned(),
                text: "gone".to_owned(),
            }]
        );

        // A run that reported nothing gets no log for it.
        let (runs, log, id) = started(&db).await;
        assert!(log.interrupt(&id, T1, "gone").await.expect("interrupt"));
        let run = runs.get_run(&id).await.expect("get").expect("row");
        assert_eq!((run.message.as_str(), run.log_lines), ("gone", 0));
        assert_eq!(log.lines(&id, 0, 100).await.expect("lines").len(), 0);
    }
);

repo_suite!(a_log_goes_with_its_run, |db: gw_db::Db| async move {
    let (runs, log, id) = started(&db).await;
    assert!(
        log.save(&id, &progress(2), &lines(1, 2))
            .await
            .expect("save")
    );
    assert_eq!(runs.prune_runs(T1).await.expect("prune"), 1);
    assert_eq!(log.lines(&id, 0, 100).await.expect("lines").len(), 0);
});
