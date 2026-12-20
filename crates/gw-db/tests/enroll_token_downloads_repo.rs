//! `EnrollTokenDownloadRepo` conformance on every available backend.
#![allow(clippy::expect_used)]

#[path = "harness.rs"]
mod harness;

use gw_db::repo::enroll_token_downloads::{
    EnrollTokenDownloadRepo, Refusal, SqlEnrollTokenDownloadRepo,
};
use gw_db::repo::enroll_tokens::{EnrollTokenRepo, EnrollTokenRow, SqlEnrollTokenRepo};
use gw_db::repo::users::{SqlUserRepo, UserKind, UserRepo, UserRow};
use gw_db::{Db, new_id};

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

async fn token(db: &Db, user: &str, byte: u8, expires_at: &str) -> String {
    let row = EnrollTokenRow {
        id: new_id(),
        token_hash: vec![byte; 32],
        created_by: user.to_owned(),
        label: String::new(),
        created_at: T0.to_owned(),
        expires_at: expires_at.to_owned(),
        used_at: None,
        used_by_host: None,
    };
    let (repo, insert) = (SqlEnrollTokenRepo::new(db.clone()), row.clone());
    db.tx(move |tx| Box::pin(async move { repo.insert_in(tx, &insert).await }))
        .await
        .expect("insert token");
    row.id
}

async fn admit(
    db: &Db,
    byte: u8,
    now: &'static str,
    cap: i64,
) -> Result<gw_db::repo::enroll_token_downloads::Admitted, Refusal> {
    let repo = SqlEnrollTokenDownloadRepo::new(db.clone());
    db.tx(move |tx| Box::pin(async move { repo.admit_in(tx, &[byte; 32], now, cap).await }))
        .await
        .expect("admit")
}

repo_suite!(download_admission_suite, |db: Db| async move {
    let repo = SqlEnrollTokenDownloadRepo::new(db.clone());
    let owner = account(&db, "owner").await;
    let id = token(&db, &owner, 1, T2).await;

    // Admitted up to the cap, counted, and the token itself stays unused.
    for n in 1..=3 {
        let admitted = admit(&db, 1, T0, 3).await.expect("admitted");
        assert_eq!(admitted.token_id, id);
        assert_eq!(admitted.created_by, owner);
        assert_eq!(admitted.attempts, n);
    }
    assert_eq!(admit(&db, 1, T0, 3).await, Err(Refusal::OverCap));
    assert_eq!(repo.attempts(&id).await.expect("attempts"), Some(3));
    let tokens = SqlEnrollTokenRepo::new(db.clone());
    assert_eq!(tokens.get(&id).await.expect("token").used_at, None);
    let consumed = db
        .tx(move |tx| Box::pin(async move { tokens.consume_in(tx, &[1; 32], T0).await }))
        .await
        .expect("consume");
    assert!(
        consumed.is_some(),
        "the download check must not use up the token"
    );
    assert_eq!(admit(&db, 1, T0, 32).await, Err(Refusal::Used));

    // Unknown and expired tokens are refused without a count.
    assert_eq!(admit(&db, 9, T0, 32).await, Err(Refusal::Unknown));
    let late = token(&db, &owner, 2, T1).await;
    assert_eq!(admit(&db, 2, T1, 32).await, Err(Refusal::Expired));
    assert_eq!(repo.attempts(&late).await.expect("attempts"), None);

    // A disabled creator's tokens are refused.
    let other = account(&db, "other").await;
    token(&db, &other, 3, T2).await;
    let users = SqlUserRepo::new(db.clone());
    let disable = other.clone();
    db.tx(move |tx| Box::pin(async move { users.set_disabled_in(tx, &disable, true, T0).await }))
        .await
        .expect("disable");
    assert_eq!(admit(&db, 3, T0, 32).await, Err(Refusal::DisabledCreator));

    // The cleanup of expired unused tokens removes their counts.
    let short = token(&db, &owner, 4, T1).await;
    admit(&db, 4, T0, 32).await.expect("admitted");
    assert_eq!(repo.attempts(&short).await.expect("attempts"), Some(1));
    let tokens = SqlEnrollTokenRepo::new(db.clone());
    assert!(tokens.delete_expired_unused(T1).await.expect("cleanup") >= 1);
    assert_eq!(repo.attempts(&short).await.expect("attempts"), None);
});
