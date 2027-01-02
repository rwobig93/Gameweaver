//! `InstallWaitRepo` conformance on every available backend: a waiting install is held back from
//! dispatch until it goes on or ends.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use gw_db::repo::commands::{self as states, ClaimOutcome, CommandRepo, SqlCommandRepo};
use gw_db::repo::install_waits::{
    DONE, FAILED, InstallWaitRepo, InstallWaitRow, PHASE_DOWNLOADING, PHASE_WAITING,
    SqlInstallWaitRepo,
};
use gw_db::{Db, DbError, new_id};

use crate::commands_repo::{command, finish, host, ids, insert};

const T0: &str = "2026-01-01T00:00:00.000Z";
const T1: &str = "2026-01-01T00:01:00.000Z";
const T2: &str = "2026-01-01T00:02:00.000Z";

fn wait(command_id: &str, server_id: &str, game_id: &str, os: &str) -> InstallWaitRow {
    InstallWaitRow {
        command_id: command_id.to_owned(),
        server_id: server_id.to_owned(),
        game_id: game_id.to_owned(),
        os: os.to_owned(),
        has_file: false,
        wait_until: T2.into(),
        outcome: None,
        created_at: T0.into(),
    }
}

async fn hold(db: &Db, row: &InstallWaitRow) -> Result<(), DbError> {
    let (repo, row) = (SqlInstallWaitRepo::new(db.clone()), row.clone());
    db.tx(move |tx| Box::pin(async move { repo.create_in(tx, &row).await }))
        .await
}

async fn resume(db: &Db, id: &str, payload: &'static str) -> Result<(), DbError> {
    let (repo, id) = (SqlInstallWaitRepo::new(db.clone()), id.to_owned());
    db.tx(move |tx| Box::pin(async move { repo.resume_in(tx, &id, payload, T1).await }))
        .await
}

async fn settle(db: &Db, game: &str, os: Option<&'static str>, outcome: &'static str) -> u64 {
    let (repo, game) = (SqlInstallWaitRepo::new(db.clone()), game.to_owned());
    db.tx(move |tx| Box::pin(async move { repo.settle_in(tx, &game, os, outcome).await }))
        .await
        .expect("settle")
}

repo_suite!(
    a_waiting_install_is_not_dispatched_until_it_goes_on,
    |db: Db| async move {
        let (repo, waits) = (
            SqlCommandRepo::new(db.clone()),
            SqlInstallWaitRepo::new(db.clone()),
        );
        let (host, server) = (host(&db).await, new_id());
        let install = command(&host, Some(&server), "server_install", true);
        let start = command(&host, Some(&server), "server_start", true);
        insert(&db, &install).await.unwrap();
        insert(&db, &start).await.unwrap();
        let row = wait(&install.id, &server, "game", "linux");
        hold(&db, &row).await.unwrap();
        assert_eq!(waits.list().await.unwrap(), vec![row.clone()]);
        assert_eq!(waits.of_server(&server).await.unwrap(), Some(row));
        assert_eq!(waits.of_server("other").await.unwrap(), None);

        // Neither the install nor the command behind it goes out.
        assert_eq!(repo.queued_heads(&host, 10).await.unwrap().len(), 0);
        let claimed = repo.claim(&install.id, T1, T2, None).await.unwrap();
        assert_ne!(claimed, ClaimOutcome::Claimed);
        assert_eq!(
            repo.get(&install.id).await.unwrap().unwrap().state,
            states::QUEUED
        );

        resume(&db, &install.id, r#"{"kind":"planned"}"#)
            .await
            .unwrap();
        let after = repo.get(&install.id).await.unwrap().unwrap();
        assert_eq!(after.payload_json, r#"{"kind":"planned"}"#);
        assert_eq!((after.phase, after.percent), (None, None));
        assert_eq!(waits.list().await.unwrap().len(), 0);
        let heads = repo.queued_heads(&host, 10).await.unwrap();
        assert_eq!(ids(&heads), vec![install.id.clone()]);
        // A second process that planned it too is told, and its transaction is undone.
        let again = resume(&db, &install.id, "{}").await;
        assert!(matches!(again, Err(DbError::NotFound)));
    }
);

repo_suite!(
    a_server_waits_once_and_an_end_clears_it,
    |db: Db| async move {
        let waits = SqlInstallWaitRepo::new(db.clone());
        let (host, server) = (host(&db).await, new_id());
        let first = command(&host, Some(&server), "server_install", true);
        let second = command(&host, Some(&server), "server_install", true);
        insert(&db, &first).await.unwrap();
        insert(&db, &second).await.unwrap();
        hold(&db, &wait(&first.id, &server, "game", "linux"))
            .await
            .unwrap();
        let twice = hold(&db, &wait(&second.id, &server, "game", "linux")).await;
        assert!(matches!(twice, Err(DbError::Conflict)));

        assert!(finish(&db, &first.id, &[states::QUEUED], states::CANCELED).await);
        assert_eq!(waits.of_server(&server).await.unwrap(), None);
        let late = resume(&db, &first.id, "{}").await;
        assert!(matches!(late, Err(DbError::NotFound)));
        hold(&db, &wait(&second.id, &server, "game", "linux"))
            .await
            .unwrap();
    }
);

repo_suite!(
    an_outcome_and_progress_reach_the_right_installs,
    |db: Db| async move {
        let (repo, waits) = (
            SqlCommandRepo::new(db.clone()),
            SqlInstallWaitRepo::new(db.clone()),
        );
        let host = host(&db).await;
        let mut ids = Vec::new();
        for (game, os) in [("a", "linux"), ("a", "windows"), ("b", "linux")] {
            let server = new_id();
            let mut row = command(&host, Some(&server), "server_install", true);
            row.phase = Some(PHASE_WAITING.into());
            insert(&db, &row).await.unwrap();
            hold(&db, &wait(&row.id, &server, game, os)).await.unwrap();
            ids.push(row.id);
        }
        let shown = waits
            .show("a", Some("linux"), PHASE_DOWNLOADING, Some(40), T1)
            .await
            .unwrap();
        assert_eq!(shown, 1);
        let phase = async |id: &str| {
            let row = repo.get(id).await.unwrap().unwrap();
            (row.phase.unwrap(), row.percent)
        };
        assert_eq!(phase(&ids[0]).await, (PHASE_DOWNLOADING.into(), Some(40)));
        assert_eq!(phase(&ids[1]).await, (PHASE_WAITING.into(), None));
        assert_eq!(phase(&ids[2]).await, (PHASE_WAITING.into(), None));

        assert_eq!(settle(&db, "a", Some("linux"), DONE).await, 1);
        // The first outcome of a system stays.
        assert_eq!(settle(&db, "a", None, FAILED).await, 1);
        let outcomes: Vec<_> = (waits.list().await.unwrap().into_iter())
            .map(|wait| wait.outcome)
            .collect();
        assert_eq!(outcomes, [Some(DONE.into()), Some(FAILED.into()), None]);
    }
);
