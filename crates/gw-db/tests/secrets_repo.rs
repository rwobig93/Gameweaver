//! `SecretRepo` conformance on every available backend.
#![allow(clippy::expect_used)]

#[path = "harness.rs"]
mod harness;

use gw_db::repo::secrets::{SecretRepo, SecretRow, SqlSecretRepo};
use gw_db::{DbError, new_id};

fn row(key_id: &str, marker: u8) -> SecretRow {
    SecretRow {
        id: new_id(),
        key_id: key_id.to_owned(),
        wrapped_dek: vec![marker; 60],
        nonce: vec![marker; 12],
        ciphertext: vec![marker; 24],
        aad_hash: vec![marker; 32],
    }
}

repo_suite!(secret_repo_suite, |db: gw_db::Db| async move {
    let repo = SqlSecretRepo::new(db.clone());

    let first = row("key-a", 1);
    repo.insert(&first).await.expect("insert");
    assert_eq!(repo.get(&first.id).await.expect("get"), first);
    assert!(matches!(repo.insert(&first).await, Err(DbError::Conflict)));
    assert!(matches!(repo.get("missing").await, Err(DbError::NotFound)));

    let second = row("key-a", 2);
    let tx_repo = repo.clone();
    let tx_row = second.clone();
    db.tx(move |tx| Box::pin(async move { tx_repo.insert_in(tx, &tx_row).await }))
        .await
        .expect("insert in tx");
    assert_eq!(repo.count_not_wrapped_by("key-a").await.expect("count"), 0);
    assert_eq!(repo.count_not_wrapped_by("key-b").await.expect("count"), 2);

    assert_eq!(repo.active_key_id().await.expect("active"), None);
    repo.set_active_key_id("key-a").await.expect("set active");
    repo.set_active_key_id("key-a")
        .await
        .expect("set active is idempotent");
    assert_eq!(
        repo.active_key_id().await.expect("active").as_deref(),
        Some("key-a")
    );

    let tx_repo = repo.clone();
    let (first_id, second_id) = (first.id.clone(), second.id.clone());
    let rewrapped = db
        .tx(move |tx| {
            Box::pin(async move {
                tx_repo.lock_in(tx).await?;
                let rows = tx_repo.list_in(tx).await?;
                let mut ids: Vec<String> = rows.iter().map(|r| r.id.clone()).collect();
                ids.sort();
                let mut expected = vec![first_id, second_id];
                expected.sort();
                assert_eq!(ids, expected);
                for r in &rows {
                    tx_repo
                        .rewrap_in(tx, &r.id, "key-a", "key-b", &[9; 60])
                        .await?;
                }
                tx_repo.set_active_key_id_in(tx, "key-b").await?;
                Ok(rows.len())
            })
        })
        .await
        .expect("rewrap");
    assert_eq!(rewrapped, 2);
    let after = repo.get(&first.id).await.expect("get rewrapped");
    assert_eq!(after.key_id, "key-b");
    assert_eq!(after.wrapped_dek, vec![9; 60]);
    assert_eq!(after.ciphertext, first.ciphertext);
    assert_eq!(
        repo.active_key_id().await.expect("active").as_deref(),
        Some("key-b")
    );

    // A rewrap from a key that no longer wraps the row is refused and rolls back.
    let tx_repo = repo.clone();
    let stale_id = first.id.clone();
    let stale = db
        .tx(move |tx| {
            Box::pin(async move {
                tx_repo.set_active_key_id_in(tx, "key-c").await?;
                tx_repo
                    .rewrap_in(tx, &stale_id, "key-a", "key-c", &[7; 60])
                    .await
            })
        })
        .await;
    assert!(matches!(stale, Err(DbError::VersionConflict)), "{stale:?}");
    assert_eq!(
        repo.active_key_id().await.expect("active").as_deref(),
        Some("key-b")
    );

    repo.delete(&first.id).await.expect("delete");
    assert!(matches!(
        repo.delete(&first.id).await,
        Err(DbError::NotFound)
    ));
    let tx_repo = repo.clone();
    let delete_id = second.id.clone();
    db.tx(move |tx| Box::pin(async move { tx_repo.delete_in(tx, &delete_id).await }))
        .await
        .expect("delete in tx");
    assert_eq!(repo.count_not_wrapped_by("other").await.expect("count"), 0);
});
