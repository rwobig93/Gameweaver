//! `EmailTokenRepo` conformance on every available backend.
#![allow(clippy::expect_used)]

#[path = "harness.rs"]
mod harness;

use gw_db::repo::email_tokens::{
    CHANGE_EMAIL, EmailTokenRepo, EmailTokenRow, SqlEmailTokenRepo, VERIFY,
};
use gw_db::repo::users::{SqlUserRepo, UserKind, UserRepo, UserRow};
use gw_db::{Db, DbError, new_id};

const T0: &str = "2026-01-01T00:00:00.000Z";
const T1: &str = "2026-01-01T01:00:00.000Z";
const T2: &str = "2026-01-01T02:00:00.000Z";

async fn account(db: &Db, name: &str) -> String {
    let row = UserRow {
        id: new_id(),
        username: name.to_owned(),
        email: Some(format!("{name}@example.com")),
        email_verified_at: None,
        display_name: name.to_owned(),
        kind: UserKind::User,
        disabled: false,
        password_hash: None,
        created_at: T0.to_owned(),
        updated_at: T0.to_owned(),
    };
    let (repo, insert) = (SqlUserRepo::new(db.clone()), row.clone());
    db.tx(move |tx| Box::pin(async move { repo.create_in(tx, &insert).await }))
        .await
        .expect("create user");
    row.id
}

fn token(user_id: &str, purpose: &str, byte: u8, expires_at: &str) -> EmailTokenRow {
    EmailTokenRow {
        id: new_id(),
        user_id: user_id.to_owned(),
        purpose: purpose.to_owned(),
        token_hash: vec![byte; 32],
        target_email: "target@example.com".into(),
        created_by: user_id.to_owned(),
        created_at: T0.to_owned(),
        expires_at: expires_at.to_owned(),
    }
}

repo_suite!(email_token_repo_suite, |db: Db| async move {
    let repo = SqlEmailTokenRepo::new(db.clone());
    let (alice, bob) = (account(&db, "alice").await, account(&db, "bob").await);

    let rows = [
        token(&alice, VERIFY, 1, T1),
        token(&alice, CHANGE_EMAIL, 2, T1),
        token(&bob, VERIFY, 3, T1),
        token(&bob, VERIFY, 4, T0),
    ];
    let (r, insert) = (repo.clone(), rows.to_vec());
    db.tx(move |tx| {
        Box::pin(async move {
            for row in &insert {
                r.insert_in(tx, row).await?;
            }
            Ok(())
        })
    })
    .await
    .expect("insert");

    // A hash is unique, and a purpose outside the two known ones is refused.
    let (r, dup) = (repo.clone(), token(&bob, VERIFY, 1, T1));
    let clash = db
        .tx(move |tx| Box::pin(async move { r.insert_in(tx, &dup).await }))
        .await;
    assert!(matches!(clash, Err(DbError::Conflict)));
    let (r, odd) = (repo.clone(), token(&bob, "reset", 9, T1));
    let refused = db
        .tx(move |tx| Box::pin(async move { r.insert_in(tx, &odd).await }))
        .await;
    assert!(matches!(refused, Err(DbError::Conflict)));

    let take = |hash: Vec<u8>, now: &'static str| {
        let (db, repo) = (db.clone(), repo.clone());
        async move {
            db.tx(move |tx| Box::pin(async move { repo.take_in(tx, &hash, now).await }))
                .await
                .expect("take")
        }
    };

    // A token is taken once; an expired one is gone but not returned.
    let first = take(vec![1; 32], T0).await.expect("first take");
    assert_eq!(
        (first.user_id.as_str(), first.purpose.as_str()),
        (alice.as_str(), VERIFY)
    );
    assert_eq!(first.target_email, "target@example.com");
    assert_eq!(take(vec![1; 32], T0).await, None);
    assert_eq!(take(vec![4; 32], T1).await, None);
    assert_eq!(take(vec![4; 32], T0).await, None);
    assert_eq!(take(vec![99; 32], T0).await, None);

    // Deleting by user and purpose leaves the rest.
    let (r, id) = (repo.clone(), alice.clone());
    let removed = db
        .tx(move |tx| Box::pin(async move { r.delete_for_user_in(tx, &id, Some(VERIFY)).await }))
        .await
        .expect("delete purpose");
    assert_eq!(removed, 0);
    assert_eq!(repo.list_for_user(&alice).await.expect("list").len(), 1);
    let (r, id) = (repo.clone(), alice.clone());
    let removed = db
        .tx(move |tx| Box::pin(async move { r.delete_for_user_in(tx, &id, None).await }))
        .await
        .expect("delete all");
    assert_eq!(removed, 1);
    assert_eq!(repo.list_for_user(&alice).await.expect("list").len(), 0);
    assert_eq!(repo.list_for_user(&bob).await.expect("list").len(), 1);

    // Expired tokens go in bulk, and removing the account removes its tokens.
    let (r, late) = (repo.clone(), token(&bob, VERIFY, 5, T0));
    db.tx(move |tx| Box::pin(async move { r.insert_in(tx, &late).await }))
        .await
        .expect("insert late");
    assert_eq!(repo.delete_expired(T1).await.expect("sweep"), 2);
    assert_eq!(repo.delete_expired(T2).await.expect("sweep"), 0);
    assert_eq!(repo.list_for_user(&bob).await.expect("list").len(), 0);
    assert!(!format!("{first:?}").contains("token_hash"));
});
