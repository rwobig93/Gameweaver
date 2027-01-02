//! `CommandRepo` conformance on every available backend: compare-and-set transitions, the
//! one-active-mutating-command index, per-server FIFO, leases, sealed fields and listing.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use gw_db::repo::commands::{
    self as states, ClaimOutcome, CommandFilter, CommandRepo, CommandRow, CommandSort,
    CommandVisibility, Finish, SqlCommandRepo,
};
use gw_db::repo::hosts::{HostRepo, HostRow, SqlHostRepo};
use gw_db::repo::secrets::{SecretRepo, SecretRow, SqlSecretRepo};
use gw_db::{Db, DbError, new_id};

const T0: &str = "2026-01-01T00:00:00.000Z";
const T1: &str = "2026-01-01T00:01:00.000Z";
const T2: &str = "2026-01-01T00:02:00.000Z";
const T3: &str = "2026-01-01T00:03:00.000Z";

pub(crate) async fn host(db: &Db) -> String {
    let row = HostRow {
        id: new_id(),
        name: "box".into(),
        owner_id: None,
        enabled: true,
        os: "linux".into(),
        arch: "x86_64".into(),
        woven_version: "0.1.0".into(),
        last_seen_at: None,
        created_at: T0.into(),
    };
    let (repo, insert) = (SqlHostRepo::new(db.clone()), row.clone());
    db.tx(move |tx| Box::pin(async move { repo.create_in(tx, &insert).await }))
        .await
        .expect("host");
    row.id
}

pub(crate) fn command(
    host_id: &str,
    server_id: Option<&str>,
    kind: &str,
    mutating: bool,
) -> CommandRow {
    CommandRow {
        id: new_id(),
        host_id: host_id.to_owned(),
        server_id: server_id.map(str::to_owned),
        kind: kind.to_owned(),
        mutating,
        payload_json: format!(r#"{{"kind":"{kind}"}}"#),
        actor_id: None,
        target_id: None,
        state: states::QUEUED.to_owned(),
        attempt: 0,
        max_attempts: 3,
        lease_until: None,
        expires_at: None,
        expect_version: None,
        phase: None,
        percent: None,
        message: None,
        error_code: None,
        result_json: None,
        completed_after_expiry: false,
        created_at: T0.to_owned(),
        started_at: None,
        finished_at: None,
        updated_at: T0.to_owned(),
    }
}

pub(crate) async fn insert(db: &Db, row: &CommandRow) -> Result<(), DbError> {
    let (repo, row) = (SqlCommandRepo::new(db.clone()), row.clone());
    db.tx(move |tx| Box::pin(async move { repo.insert_in(tx, &row).await }))
        .await
}

pub(crate) async fn finish(
    db: &Db,
    id: &str,
    from: &'static [&'static str],
    state: &'static str,
) -> bool {
    let (repo, id) = (SqlCommandRepo::new(db.clone()), id.to_owned());
    let finish = Finish {
        state,
        at: T2.to_owned(),
        error_code: None,
        message: None,
        result_json: None,
        completed_after_expiry: false,
    };
    db.tx(move |tx| Box::pin(async move { repo.finish_in(tx, &id, from, &finish).await }))
        .await
        .expect("finish")
}

pub(crate) fn ids(rows: &[CommandRow]) -> Vec<String> {
    rows.iter().map(|r| r.id.clone()).collect()
}

repo_suite!(
    racing_dispatches_activate_one_mutating_command_per_server,
    |db: Db| async move {
        let repo = SqlCommandRepo::new(db.clone());
        let host = host(&db).await;
        let server = new_id();
        let a = command(&host, Some(&server), "server_start", true);
        let b = command(&host, Some(&server), "server_stop", true);
        let read = command(&host, Some(&server), "file_list", false);
        for row in [&a, &b, &read] {
            insert(&db, row).await.expect("insert");
        }
        let (first, second) = tokio::join!(
            repo.claim(&a.id, T1, T2, None),
            repo.claim(&b.id, T1, T2, None)
        );
        let mut outcomes = [first.expect("claim a"), second.expect("claim b")];
        outcomes.sort_by_key(|o| format!("{o:?}"));
        assert_eq!(outcomes, [ClaimOutcome::Busy, ClaimOutcome::Claimed]);
        // The loser stays queued with its attempt uncounted.
        let loser = if repo.get(&a.id).await.unwrap().unwrap().state == states::QUEUED {
            &a
        } else {
            &b
        };
        let loser = repo.get(&loser.id).await.unwrap().unwrap();
        assert_eq!((loser.state.as_str(), loser.attempt), (states::QUEUED, 0));
        // Non-mutating commands are never held back by the index.
        assert_eq!(
            repo.claim(&read.id, T1, T2, None).await.unwrap(),
            ClaimOutcome::Claimed
        );
        // A second claim of the same command loses the compare-and-set.
        assert_eq!(
            repo.claim(&read.id, T1, T2, None).await.unwrap(),
            ClaimOutcome::Lost
        );
    }
);

repo_suite!(
    mutating_commands_wait_in_fifo_order_per_server,
    |db: Db| async move {
        let repo = SqlCommandRepo::new(db.clone());
        let host = host(&db).await;
        let (s1, s2) = (new_id(), new_id());
        let a1 = command(&host, Some(&s1), "server_start", true);
        let a2 = command(&host, Some(&s1), "server_stop", true);
        let b1 = command(&host, Some(&s2), "server_start", true);
        let console = command(&host, Some(&s1), "console_input", false);
        let update = command(&host, None, "woven_update", true);
        for row in [&a1, &a2, &b1, &console, &update] {
            insert(&db, row).await.expect("insert");
        }
        let heads = repo.queued_heads(&host, 10).await.unwrap();
        assert_eq!(ids(&heads), vec![a1.id.clone(), b1.id.clone()]);
        let free = repo.queued_unserialized(&host, 10).await.unwrap();
        assert_eq!(ids(&free), vec![console.id.clone(), update.id.clone()]);

        assert_eq!(
            repo.claim(&a1.id, T1, T2, None).await.unwrap(),
            ClaimOutcome::Claimed
        );
        // The server's next command waits for the active one; other servers go on.
        let heads = repo.queued_heads(&host, 10).await.unwrap();
        assert_eq!(ids(&heads), vec![b1.id.clone()]);
        assert!(finish(&db, &a1.id, states::RESULT_FROM, states::SUCCEEDED).await);
        let heads = repo.queued_heads(&host, 10).await.unwrap();
        assert_eq!(ids(&heads), vec![a2.id.clone(), b1.id.clone()]);
    }
);

repo_suite!(transitions_are_compare_and_set, |db: Db| async move {
    let repo = SqlCommandRepo::new(db.clone());
    let host = host(&db).await;
    let other = new_id();
    let row = command(&host, Some(&new_id()), "server_install", true);
    insert(&db, &row).await.expect("insert");
    assert!(
        !repo.ack(&row.id, &host, T2, T1).await.unwrap(),
        "not dispatched yet"
    );
    assert_eq!(
        repo.claim(&row.id, T0, T1, None).await.unwrap(),
        ClaimOutcome::Claimed
    );
    // Another host cannot touch the command.
    assert!(!repo.ack(&row.id, &other, T2, T1).await.unwrap());
    assert!(
        !repo
            .progress(&row.id, &other, "x", None, "", T2, T1)
            .await
            .unwrap()
    );
    assert!(repo.ack(&row.id, &host, T2, T1).await.unwrap());
    assert!(
        repo.progress(
            &row.id,
            &host,
            "downloading",
            Some(40),
            "4 of 10 GB",
            T2,
            T1
        )
        .await
        .unwrap()
    );
    let running = repo.get(&row.id).await.unwrap().unwrap();
    assert_eq!(
        (
            running.state.as_str(),
            running.phase.as_deref(),
            running.percent
        ),
        (states::RUNNING, Some("downloading"), Some(40))
    );
    assert_eq!(running.attempt, 1);

    // Heartbeats extend leases of their own host's active commands only.
    assert_eq!(
        repo.extend_leases(&other, std::slice::from_ref(&row.id), T3, T2)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        repo.extend_leases(&host, std::slice::from_ref(&row.id), T3, T2)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        repo.get(&row.id)
            .await
            .unwrap()
            .unwrap()
            .lease_until
            .as_deref(),
        Some(T3)
    );
    assert_eq!(repo.lapsed(T2, 10).await.unwrap().len(), 0);
    assert_eq!(
        ids(&repo.lapsed("2026-01-01T00:04:00.000Z", 10).await.unwrap()),
        vec![row.id.clone()]
    );

    // Requeue keeps the attempt; release undoes one.
    let (r, id) = (repo.clone(), row.id.clone());
    assert!(
        db.tx(move |tx| Box::pin(async move { r.requeue_in(tx, &id, states::ACTIVE, T2).await }))
            .await
            .unwrap()
    );
    let queued = repo.get(&row.id).await.unwrap().unwrap();
    assert_eq!((queued.state.as_str(), queued.attempt), (states::QUEUED, 1));
    assert_eq!(queued.lease_until, None);
    assert_eq!(
        repo.claim(&row.id, T2, T3, None).await.unwrap(),
        ClaimOutcome::Claimed
    );
    assert!(repo.release(&row.id, T2).await.unwrap());
    assert_eq!(repo.get(&row.id).await.unwrap().unwrap().attempt, 1);

    // A final state is written once; a duplicate result changes nothing.
    assert!(finish(&db, &row.id, states::RESULT_FROM, states::SUCCEEDED).await);
    assert!(!finish(&db, &row.id, states::RESULT_FROM, states::FAILED).await);
    assert_eq!(
        repo.get(&row.id).await.unwrap().unwrap().state,
        states::SUCCEEDED
    );
});

repo_suite!(attempts_and_deadlines_bound_dispatch, |db: Db| async move {
    let repo = SqlCommandRepo::new(db.clone());
    let host = host(&db).await;
    let mut once = command(&host, None, "woven_update", true);
    once.max_attempts = 1;
    insert(&db, &once).await.expect("insert");
    assert_eq!(
        repo.claim(&once.id, T0, T1, Some(T1)).await.unwrap(),
        ClaimOutcome::Claimed
    );
    // A lease never passes the deadline.
    assert!(repo.ack(&once.id, &host, T3, T0).await.unwrap());
    assert_eq!(
        repo.get(&once.id)
            .await
            .unwrap()
            .unwrap()
            .lease_until
            .as_deref(),
        Some(T1)
    );
    // No attempts left: neither requeue nor a second claim.
    let (r, id) = (repo.clone(), once.id.clone());
    assert!(
        !db.tx(move |tx| Box::pin(async move { r.requeue_in(tx, &id, states::ACTIVE, T2).await }))
            .await
            .unwrap()
    );
    // Queued commands past their deadline are lapsed too.
    let mut code = command(&host, Some(&new_id()), "steam_guard_code", false);
    code.expires_at = Some(T1.to_owned());
    insert(&db, &code).await.expect("insert");
    let lapsed = ids(&repo.lapsed(T2, 10).await.unwrap());
    assert!(lapsed.contains(&code.id) && lapsed.contains(&once.id));
});

repo_suite!(sealed_fields_go_with_their_command, |db: Db| async move {
    let repo = SqlCommandRepo::new(db.clone());
    let secrets = SqlSecretRepo::new(db.clone());
    let host = host(&db).await;
    let secret = |marker: u8| SecretRow {
        id: new_id(),
        key_id: "k".into(),
        wrapped_dek: vec![marker; 60],
        nonce: vec![marker; 12],
        ciphertext: vec![marker; 24],
        aad_hash: vec![marker; 32],
    };
    let mut rows = Vec::new();
    for marker in [1u8, 2] {
        let row = command(&host, Some(&new_id()), "rcon_command", false);
        let sealed = secret(marker);
        let (r, s, insert_row, insert_secret) =
            (repo.clone(), secrets.clone(), row.clone(), sealed.clone());
        db.tx(move |tx| {
            Box::pin(async move {
                s.insert_in(tx, &insert_secret).await?;
                r.insert_in(tx, &insert_row).await?;
                r.insert_secret_in(tx, &insert_row.id, 0, &insert_secret.id)
                    .await
            })
        })
        .await
        .expect("insert");
        assert_eq!(
            repo.secret_ids(&row.id).await.unwrap(),
            vec![(0, sealed.id.clone())]
        );
        rows.push((row, sealed));
    }
    // Dropping the references removes the secrets.
    let (r, id) = (repo.clone(), rows[0].0.id.clone());
    db.tx(move |tx| Box::pin(async move { r.drop_secrets_in(tx, &id).await }))
        .await
        .expect("drop");
    assert!(matches!(
        secrets.get(&rows[0].1.id).await,
        Err(DbError::NotFound)
    ));
    // Deleting the host removes its commands and their secrets.
    let (h, id) = (SqlHostRepo::new(db.clone()), host.clone());
    db.tx(move |tx| Box::pin(async move { h.delete_in(tx, &id).await }))
        .await
        .expect("delete host");
    assert_eq!(repo.get(&rows[1].0.id).await.unwrap(), None);
    assert!(matches!(
        secrets.get(&rows[1].1.id).await,
        Err(DbError::NotFound)
    ));
});

repo_suite!(finished_commands_are_purged_by_age, |db: Db| async move {
    let repo = SqlCommandRepo::new(db.clone());
    let secrets = SqlSecretRepo::new(db.clone());
    let host = host(&db).await;
    let mut finished = Vec::new();
    for state in [
        states::SUCCEEDED,
        states::FAILED,
        states::CANCELED,
        states::EXPIRED,
    ] {
        let row = command(&host, Some(&new_id()), "server_start", true);
        insert(&db, &row).await.expect("insert");
        assert!(finish(&db, &row.id, &[states::QUEUED], state).await);
        finished.push(row);
    }
    // One finished command still holds a sealed field; it goes with the command.
    let sealed = SecretRow {
        id: new_id(),
        key_id: "k".into(),
        wrapped_dek: vec![1; 60],
        nonce: vec![1; 12],
        ciphertext: vec![1; 24],
        aad_hash: vec![1; 32],
    };
    let (r, s, id, secret) = (
        repo.clone(),
        secrets.clone(),
        finished[0].id.clone(),
        sealed.clone(),
    );
    db.tx(move |tx| {
        Box::pin(async move {
            s.insert_in(tx, &secret).await?;
            r.insert_secret_in(tx, &id, 0, &secret.id).await
        })
    })
    .await
    .expect("secret");

    let open = [
        command(&host, Some(&new_id()), "server_start", true),
        command(&host, Some(&new_id()), "server_start", true),
    ];
    for row in &open {
        insert(&db, row).await.expect("insert");
    }
    assert_eq!(
        repo.claim(&open[1].id, T0, T3, None).await.unwrap(),
        ClaimOutcome::Claimed
    );

    // Nothing finished before the cutoff: nothing goes.
    assert_eq!(repo.delete_finished_before(T1).await.unwrap(), 0);
    assert_eq!(repo.delete_finished_before(T2).await.unwrap(), 0);
    assert_eq!(repo.delete_finished_before(T3).await.unwrap(), 4);
    for row in &finished {
        assert_eq!(repo.get(&row.id).await.unwrap(), None);
    }
    assert!(matches!(
        secrets.get(&sealed.id).await,
        Err(DbError::NotFound)
    ));
    for row in &open {
        assert!(repo.get(&row.id).await.unwrap().is_some(), "{}", row.id);
    }
    assert_eq!(repo.delete_finished_before("9999").await.unwrap(), 0);
});

repo_suite!(
    a_finished_command_with_an_open_cancellation_is_kept,
    |db: Db| async move {
        let repo = SqlCommandRepo::new(db.clone());
        let host = host(&db).await;
        let target = command(&host, Some(&new_id()), "server_install", true);
        insert(&db, &target).await.expect("insert");
        let mut cancel = command(&host, target.server_id.as_deref(), "cancel", false);
        cancel.target_id = Some(target.id.clone());
        insert(&db, &cancel).await.expect("cancel");
        assert!(finish(&db, &target.id, &[states::QUEUED], states::SUCCEEDED).await);
        assert_eq!(repo.delete_finished_before(T3).await.unwrap(), 0);
        assert!(finish(&db, &cancel.id, &[states::QUEUED], states::SUCCEEDED).await);
        // Deleting the target removes its cancellation with it.
        assert!(repo.delete_finished_before(T3).await.unwrap() >= 1);
        assert_eq!(repo.get(&target.id).await.unwrap(), None);
        assert_eq!(repo.get(&cancel.id).await.unwrap(), None);
    }
);

repo_suite!(one_cancellation_per_command, |db: Db| async move {
    let repo = SqlCommandRepo::new(db.clone());
    let host = host(&db).await;
    let target = command(&host, Some(&new_id()), "server_install", true);
    insert(&db, &target).await.expect("insert");
    let mut cancel = command(&host, target.server_id.as_deref(), "cancel", false);
    cancel.target_id = Some(target.id.clone());
    insert(&db, &cancel).await.expect("cancel");
    let mut again = command(&host, target.server_id.as_deref(), "cancel", false);
    again.target_id = Some(target.id.clone());
    assert!(matches!(insert(&db, &again).await, Err(DbError::Conflict)));
    assert_eq!(
        repo.cancel_of(&target.id).await.unwrap().map(|r| r.id),
        Some(cancel.id)
    );
});

repo_suite!(lists_only_what_the_caller_may_see, |db: Db| async move {
    let repo = SqlCommandRepo::new(db.clone());
    let (h1, h2) = (host(&db).await, host(&db).await);
    let (s1, s2) = (new_id(), new_id());
    let on_s1 = command(&h1, Some(&s1), "server_start", true);
    let on_s2 = command(&h2, Some(&s2), "server_start", true);
    let mut failed = command(&h2, Some(&s2), "file_list", false);
    failed.message = Some("disk 100% full".into());
    let host_wide = command(&h1, None, "woven_update", true);
    for row in [&on_s1, &on_s2, &failed, &host_wide] {
        insert(&db, row).await.expect("insert");
    }
    let page = |visibility: CommandVisibility| CommandFilter {
        visibility,
        server_id: None,
        host_id: None,
        states: Vec::new(),
        since: None,
        kind: None,
        exclude_kinds: Vec::new(),
        q: None,
        sort: CommandSort::Created,
        descending: false,
        offset: 0,
        limit: 50,
    };
    let (rows, total) = repo
        .list(&page(CommandVisibility::default()))
        .await
        .unwrap();
    assert!(rows.is_empty() && total == 0);

    let viewer = CommandVisibility {
        servers: vec![s1.clone()],
        ..CommandVisibility::default()
    };
    let (rows, total) = repo.list(&page(viewer)).await.unwrap();
    assert_eq!((ids(&rows), total), (vec![on_s1.id.clone()], 1));

    let host_viewer = CommandVisibility {
        server_hosts: vec![h2.clone()],
        hosts: vec![h1.clone()],
        ..CommandVisibility::default()
    };
    let (rows, _) = repo.list(&page(host_viewer)).await.unwrap();
    assert_eq!(
        ids(&rows),
        vec![on_s2.id.clone(), failed.id.clone(), host_wide.id.clone()]
    );

    let everything = CommandVisibility {
        all_server_commands: true,
        all_host_commands: true,
        ..CommandVisibility::default()
    };
    let mut filter = page(everything.clone());
    filter.limit = 2;
    filter.offset = 2;
    filter.descending = true;
    let (rows, total) = repo.list(&filter).await.unwrap();
    assert_eq!(total, 4);
    assert_eq!(ids(&rows), vec![on_s2.id.clone(), on_s1.id.clone()]);

    let mut filter = page(everything.clone());
    filter.server_id = Some(s2.clone());
    filter.kind = Some("file_list".into());
    assert_eq!(
        ids(&repo.list(&filter).await.unwrap().0),
        vec![failed.id.clone()]
    );

    let mut filter = page(everything.clone());
    filter.q = Some("100%".into());
    assert_eq!(
        ids(&repo.list(&filter).await.unwrap().0),
        vec![failed.id.clone()]
    );
    filter.q = Some("1_0".into());
    assert_eq!(repo.list(&filter).await.unwrap().0.len(), 0);

    let mut filter = page(everything.clone());
    filter.states = vec![states::RUNNING.into()];
    assert_eq!(repo.list(&filter).await.unwrap().0.len(), 0);
    filter.states = vec![states::RUNNING.into(), states::QUEUED.into()];
    assert_eq!(repo.list(&filter).await.unwrap().1, 4);

    let mut filter = page(everything.clone());
    filter.since = Some(T0.into());
    assert_eq!(repo.list(&filter).await.unwrap().1, 4);
    filter.since = Some(T1.into());
    assert_eq!(repo.list(&filter).await.unwrap().1, 0);

    let mut filter = page(everything);
    filter.exclude_kinds = vec!["file_list".into(), "woven_update".into()];
    let (rows, total) = repo.list(&filter).await.unwrap();
    assert_eq!((ids(&rows), total), (vec![on_s1.id, on_s2.id], 2));
});
