//! `SessionRepo` conformance on every available backend.
#![allow(clippy::expect_used)]

#[path = "harness.rs"]
mod harness;

use gw_db::repo::sessions::{SessionRepo, SessionRow, SqlSessionRepo};
use gw_db::repo::users::{SqlUserRepo, UserKind, UserRepo, UserRow};
use gw_db::{Db, DbError, new_id};

const T0: &str = "2026-01-01T00:00:00.000Z";
const T1: &str = "2026-01-01T01:00:00.000Z";
const T2: &str = "2026-01-01T02:00:00.000Z";
const T9: &str = "2026-01-08T00:00:00.000Z";

async fn create_user(db: &Db, username: &str) -> String {
    let row = UserRow {
        id: new_id(),
        username: username.to_owned(),
        email: Some(format!("{username}@example.com")),
        email_verified_at: None,
        display_name: username.to_owned(),
        kind: UserKind::User,
        disabled: false,
        password_hash: None,
        created_at: T0.to_owned(),
        updated_at: T0.to_owned(),
    };
    let id = row.id.clone();
    let repo = SqlUserRepo::new(db.clone());
    db.tx(move |tx| Box::pin(async move { repo.create_in(tx, &row).await }))
        .await
        .expect("create user");
    id
}

fn session(user_id: &str, marker: u8, last_seen: &str) -> SessionRow {
    SessionRow {
        id_hash: vec![marker; 32],
        user_id: user_id.to_owned(),
        created_at: T0.to_owned(),
        last_seen_at: last_seen.to_owned(),
        absolute_expiry: T9.to_owned(),
        ip: Some("192.0.2.1".into()),
        user_agent: Some("test".into()),
        mfa_satisfied: true,
        mfa_enrollment_required: false,
        mfa_verified_at: None,
        reauthenticated_at: None,
    }
}

repo_suite!(session_repo_suite, |db: Db| async move {
    let repo = SqlSessionRepo::new(db.clone());
    let alice = create_user(&db, "alice").await;
    let bob = create_user(&db, "bob").await;

    let first = session(&alice, 1, T0);
    repo.insert(&first).await.expect("insert");
    assert_eq!(repo.get(&[1; 32]).await.expect("get"), Some(first.clone()));
    assert!(matches!(repo.insert(&first).await, Err(DbError::Conflict)));
    assert_eq!(repo.get(&[0; 32]).await.expect("get none"), None);

    // A short hash is rejected by the schema.
    let mut short = session(&alice, 2, T0);
    short.id_hash = vec![2; 16];
    assert!(matches!(repo.insert(&short).await, Err(DbError::Conflict)));

    // An unknown user is rejected by the foreign key.
    assert!(matches!(
        repo.insert(&session("missing", 3, T0)).await,
        Err(DbError::Conflict)
    ));

    // touch only writes when the stored time is older than the cut-off.
    assert!(!repo.touch(&[1; 32], T1, T0).await.expect("touch"));
    assert!(repo.touch(&[1; 32], T1, T1).await.expect("touch"));
    assert_eq!(
        repo.get(&[1; 32])
            .await
            .expect("get")
            .map(|s| s.last_seen_at),
        Some(T1.to_owned())
    );

    // Rotation keeps the session under a new hash.
    let r = repo.clone();
    db.tx(move |tx| Box::pin(async move { r.rotate_in(tx, &[1; 32], &[4; 32], T2).await }))
        .await
        .expect("rotate");
    assert_eq!(repo.get(&[1; 32]).await.expect("old"), None);
    let rotated = repo.get(&[4; 32]).await.expect("new").expect("present");
    assert_eq!(rotated.created_at, T0);
    assert_eq!(rotated.last_seen_at, T2);
    let r = repo.clone();
    let missing = db
        .tx(move |tx| Box::pin(async move { r.rotate_in(tx, &[1; 32], &[5; 32], T2).await }))
        .await;
    assert!(matches!(missing, Err(DbError::NotFound)));

    let r = repo.clone();
    let (s5, s6, s7) = (
        session(&alice, 5, T2),
        session(&alice, 6, T2),
        session(&bob, 7, T2),
    );
    db.tx(move |tx| {
        Box::pin(async move {
            r.insert_in(tx, &s5).await?;
            r.insert_in(tx, &s6).await?;
            r.insert_in(tx, &s7).await
        })
    })
    .await
    .expect("insert in tx");
    assert_eq!(repo.list_for_user(&alice).await.expect("list").len(), 3);

    // Revoke every other session of alice, keeping one; bob is untouched.
    let (r, id) = (repo.clone(), alice.clone());
    let deleted = db
        .tx(move |tx| Box::pin(async move { r.delete_for_user_in(tx, &id, Some(&[5; 32])).await }))
        .await
        .expect("delete others");
    assert_eq!(deleted, 2);
    let left: Vec<Vec<u8>> = repo
        .list_for_user(&alice)
        .await
        .expect("list")
        .into_iter()
        .map(|s| s.id_hash)
        .collect();
    assert_eq!(left, vec![vec![5; 32]]);
    assert_eq!(repo.list_for_user(&bob).await.expect("bob").len(), 1);

    let (r, id) = (repo.clone(), alice.clone());
    let deleted = db
        .tx(move |tx| Box::pin(async move { r.delete_for_user_in(tx, &id, None).await }))
        .await
        .expect("delete all");
    assert_eq!(deleted, 1);

    assert!(repo.delete(&[7; 32]).await.expect("delete"));
    assert!(!repo.delete(&[7; 32]).await.expect("delete again"));
    let r = repo.clone();
    assert!(
        !db.tx(move |tx| Box::pin(async move { r.delete_in(tx, &[7; 32]).await }))
            .await
            .expect("delete in tx")
    );

    // Expiry sweeps idle and absolute-expired sessions only.
    let idle = session(&bob, 10, T0);
    let fresh = session(&bob, 11, T2);
    let mut ended = session(&bob, 12, T2);
    ended.absolute_expiry = T1.to_owned();
    for s in [&idle, &fresh, &ended] {
        repo.insert(s).await.expect("insert");
    }
    assert_eq!(repo.delete_expired(T2, T1).await.expect("sweep"), 2);
    assert!(repo.get(&[11; 32]).await.expect("fresh").is_some());
    assert_eq!(repo.list_for_user(&bob).await.expect("bob").len(), 1);
});
