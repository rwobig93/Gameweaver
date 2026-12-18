//! `EmailOutboxRepo` and `EmailStateRepo` conformance on every available backend.
#![allow(clippy::expect_used)]

#[path = "harness.rs"]
mod harness;

use gw_db::repo::email_outbox::{
    EmailOutboxRepo, EmailOutboxRow, EmailStateRepo, EmailStateRow, FAILED, OutboxCounts, QUEUED,
    SENT, SqlEmailOutboxRepo, SqlEmailStateRepo,
};
use gw_db::repo::secrets::{SecretRepo, SecretRow, SqlSecretRepo};
use gw_db::{Db, DbError, new_id};

const T0: &str = "2026-01-01T00:00:00.000Z";
const T1: &str = "2026-01-01T00:01:00.000Z";
const T2: &str = "2026-01-01T00:02:00.000Z";
const T3: &str = "2026-01-01T00:03:00.000Z";

fn secret() -> SecretRow {
    SecretRow {
        id: new_id(),
        key_id: "key".into(),
        wrapped_dek: vec![1],
        nonce: vec![2],
        ciphertext: vec![3],
        aad_hash: vec![4],
    }
}

fn row(to: &str, due: &str, secret_id: Option<&str>) -> EmailOutboxRow {
    EmailOutboxRow {
        id: new_id(),
        to_address: to.to_owned(),
        template: "test".into(),
        payload_json: "{}".into(),
        secret_id: secret_id.map(str::to_owned),
        status: QUEUED.into(),
        attempts: 0,
        next_attempt_at: due.to_owned(),
        last_error: None,
        created_at: T0.to_owned(),
        sent_at: None,
    }
}

repo_suite!(email_outbox_repo_suite, |db: Db| async move {
    let repo = SqlEmailOutboxRepo::new(db.clone());
    let secrets = SqlSecretRepo::new(db.clone());

    // Due messages come oldest first and only once they are due.
    let (a, b, later) = (
        row("a@example.com", T1, None),
        row("b@example.com", T0, None),
        row("c@example.com", T3, None),
    );
    for item in [&a, &b, &later] {
        repo.insert(item).await.expect("insert");
    }
    let due = repo.list_due(T2, 10).await.expect("due");
    let ids: Vec<_> = due.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, [b.id.as_str(), a.id.as_str()]);
    assert_eq!(repo.list_due(T2, 1).await.expect("limit").len(), 1);
    assert_eq!(repo.get(&a.id).await.expect("get"), Some(a.clone()));
    assert_eq!(repo.get("missing").await.expect("get"), None);

    // A claim pushes the due time out, so a second claim and the due list skip the row.
    assert!(repo.claim(&b.id, T2, T3).await.expect("claim"));
    assert!(!repo.claim(&b.id, T2, T3).await.expect("claim again"));
    assert!(!repo.claim(&later.id, T2, T3).await.expect("not due"));
    assert_eq!(repo.list_due(T2, 10).await.expect("due").len(), 1);

    // A retry keeps the message queued with its error and one more attempt.
    repo.mark_retry(&a.id, T3, "421 try later")
        .await
        .expect("retry");
    let retried = repo.get(&a.id).await.expect("get").expect("row");
    assert_eq!(
        (
            retried.attempts,
            retried.status.as_str(),
            retried.last_error.as_deref()
        ),
        (1, QUEUED, Some("421 try later"))
    );
    assert_eq!(retried.next_attempt_at, T3);

    // Finishing a message drops its secret reference; the secret is the caller's to delete.
    let sealed = secret();
    secrets.insert(&sealed).await.expect("secret");
    let with_secret = row("d@example.com", T0, Some(&sealed.id));
    repo.insert(&with_secret).await.expect("insert");
    let sent_id = with_secret.id.clone();
    let repo_tx = repo.clone();
    db.tx(move |tx| Box::pin(async move { repo_tx.mark_sent_in(tx, &sent_id, T2).await }))
        .await
        .expect("sent");
    let sent = repo.get(&with_secret.id).await.expect("get").expect("row");
    assert_eq!(
        (sent.status.as_str(), sent.attempts, sent.sent_at.as_deref()),
        (SENT, 1, Some(T2))
    );
    assert_eq!(sent.secret_id, None);
    secrets.delete(&sealed.id).await.expect("delete secret");
    // A finished message cannot be finished twice.
    let (repo_tx, again) = (repo.clone(), with_secret.id.clone());
    let result = db
        .tx(move |tx| Box::pin(async move { repo_tx.mark_failed_in(tx, &again, "late").await }))
        .await;
    assert!(matches!(result, Err(DbError::NotFound)), "{result:?}");

    // Failing for good also clears the reference.
    let sealed = secret();
    secrets.insert(&sealed).await.expect("secret");
    let doomed = row("e@example.com", T0, Some(&sealed.id));
    repo.insert(&doomed).await.expect("insert");
    let (repo_tx, doomed_id) = (repo.clone(), doomed.id.clone());
    db.tx(move |tx| {
        Box::pin(async move {
            repo_tx
                .mark_failed_in(tx, &doomed_id, "550 no such user")
                .await
        })
    })
    .await
    .expect("failed");
    let failed = repo.get(&doomed.id).await.expect("get").expect("row");
    assert_eq!((failed.status.as_str(), failed.attempts), (FAILED, 1));
    assert_eq!(failed.secret_id, None);

    // Listing, counts and the delivery window.
    assert_eq!(repo.list(None, 50).await.expect("list").len(), 5);
    let listed = repo.list(Some(FAILED), 50).await.expect("failed");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, doomed.id);
    assert_eq!(
        repo.counts().await.expect("counts"),
        OutboxCounts {
            queued: 3,
            sent: 1,
            failed: 1
        }
    );
    assert_eq!(repo.count_sent_since(T1).await.expect("window"), 1);
    assert_eq!(repo.count_sent_since(T3).await.expect("window"), 0);

    // Retention removes old finished messages and keeps queued ones.
    let removed = repo
        .delete_finished_before(T3, "2025-01-01T00:00:00.000Z")
        .await
        .expect("delete");
    assert_eq!(removed, 1);
    assert_eq!(repo.counts().await.expect("counts").sent, 0);
    assert_eq!(repo.counts().await.expect("counts").failed, 1);
    let removed = repo.delete_finished_before(T0, T3).await.expect("delete");
    assert_eq!(removed, 1);
    assert_eq!(repo.counts().await.expect("counts").queued, 3);
});

repo_suite!(email_state_repo_suite, |db: Db| async move {
    let repo = SqlEmailStateRepo::new(db.clone());
    let secrets = SqlSecretRepo::new(db.clone());
    assert_eq!(repo.get("validated").await.expect("get"), None);

    let (first, second) = (secret(), secret());
    secrets.insert(&first).await.expect("secret");
    secrets.insert(&second).await.expect("secret");
    for (kind, secret_id, at) in [
        ("validated", &first.id, T0),
        ("verified", &first.id, T1),
        ("validated", &second.id, T2),
    ] {
        let (repo, row) = (
            repo.clone(),
            EmailStateRow {
                kind: kind.into(),
                secret_id: secret_id.clone(),
                at: at.into(),
            },
        );
        db.tx(move |tx| Box::pin(async move { repo.upsert_in(tx, &row).await }))
            .await
            .expect("upsert");
    }
    let validated = repo.get("validated").await.expect("get").expect("row");
    assert_eq!(
        (validated.secret_id, validated.at),
        (second.id.clone(), T2.into())
    );
    let verified = repo.get("verified").await.expect("get").expect("row");
    assert_eq!(verified.secret_id, first.id);

    // The sealed digest cannot be deleted while a status row points at it.
    let result = secrets.delete(&first.id).await;
    assert!(result.is_err(), "the digest is still referenced");
});
