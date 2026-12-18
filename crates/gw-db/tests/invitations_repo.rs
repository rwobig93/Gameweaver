//! `InvitationRepo` conformance on every available backend.
#![allow(clippy::expect_used)]

#[path = "harness.rs"]
mod harness;

use gw_db::repo::invitations::{InvitationRepo, InvitationRow, SqlInvitationRepo};
use gw_db::repo::roles::{ADMIN_ROLE_ID, OPERATOR_ROLE_ID, VIEWER_ROLE_ID};
use gw_db::repo::users::{SqlUserRepo, UserKind, UserRepo, UserRow};
use gw_db::{Db, DbError, new_id};

const T0: &str = "2026-01-01T00:00:00.000Z";
const T1: &str = "2026-01-01T01:00:00.000Z";
const T2: &str = "2026-01-01T02:00:00.000Z";

async fn inviter(db: &Db) -> String {
    let row = UserRow {
        id: new_id(),
        username: "inviter".into(),
        email: Some("inviter@example.com".into()),
        email_verified_at: None,
        display_name: "Inviter".into(),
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

fn invitation(by: &str, email: &str, byte: u8, expires_at: &str) -> InvitationRow {
    InvitationRow {
        id: new_id(),
        email: email.to_owned(),
        token_hash: vec![byte; 32],
        invited_by: by.to_owned(),
        created_at: T0.to_owned(),
        expires_at: expires_at.to_owned(),
    }
}

repo_suite!(invitation_repo_suite, |db: Db| async move {
    let repo = SqlInvitationRepo::new(db.clone());
    let by = inviter(&db).await;
    let (a, b) = (
        invitation(&by, "a@example.com", 1, T1),
        invitation(&by, "b@example.com", 2, T0),
    );
    let roles_a = vec![VIEWER_ROLE_ID.to_owned(), OPERATOR_ROLE_ID.to_owned()];
    let (r, ia, ib, ra) = (repo.clone(), a.clone(), b.clone(), roles_a.clone());
    db.tx(move |tx| {
        Box::pin(async move {
            r.insert_in(tx, &ia, &ra).await?;
            r.insert_in(tx, &ib, &[]).await
        })
    })
    .await
    .expect("insert");

    // One pending invitation per address; unknown roles are refused.
    let (r, dup) = (repo.clone(), invitation(&by, "a@example.com", 3, T1));
    let clash = db
        .tx(move |tx| Box::pin(async move { r.insert_in(tx, &dup, &[]).await }))
        .await;
    assert!(matches!(clash, Err(DbError::Conflict)));
    let (r, odd) = (repo.clone(), invitation(&by, "c@example.com", 4, T1));
    let refused = db
        .tx(move |tx| {
            Box::pin(async move { r.insert_in(tx, &odd, &["no-such-role".to_owned()]).await })
        })
        .await;
    assert!(matches!(refused, Err(DbError::Conflict)));
    assert!(repo.find_by_token(&[4; 32]).await.expect("find").is_none());

    let got = repo.get(&a.id).await.expect("get").expect("row");
    assert_eq!(got.row, a);
    let mut expected = roles_a.clone();
    expected.sort();
    assert_eq!(got.roles, expected);
    assert_eq!(
        repo.find_by_token(&[1; 32])
            .await
            .expect("find")
            .expect("row")
            .row
            .id,
        a.id
    );
    assert!(repo.get("missing").await.expect("get").is_none());
    let listed = repo.list().await.expect("list");
    assert_eq!(listed.len(), 2);
    assert_eq!(
        listed.iter().find(|i| i.row.id == b.id).expect("b").roles,
        Vec::<String>::new()
    );

    // A resend replaces the token: the old one finds nothing.
    let (r, id) = (repo.clone(), a.id.clone());
    let replaced = db
        .tx(move |tx| Box::pin(async move { r.replace_token_in(tx, &id, &[7; 32], T1, T2).await }))
        .await
        .expect("replace");
    assert!(replaced);
    assert!(repo.find_by_token(&[1; 32]).await.expect("find").is_none());
    let (r, nothing) = (repo.clone(), "missing");
    let replaced = db
        .tx(move |tx| {
            Box::pin(async move { r.replace_token_in(tx, nothing, &[8; 32], T1, T2).await })
        })
        .await
        .expect("replace");
    assert!(!replaced);

    // Taking uses it up once; an expired invitation is not returned.
    let take = |hash: Vec<u8>, now: &'static str| {
        let (db, repo) = (db.clone(), repo.clone());
        async move {
            db.tx(move |tx| Box::pin(async move { repo.take_in(tx, &hash, now).await }))
                .await
                .expect("take")
        }
    };
    assert!(take(vec![2; 32], T1).await.is_none());
    let taken = take(vec![7; 32], T1).await.expect("taken");
    assert_eq!(taken.row.email, "a@example.com");
    assert_eq!(taken.roles.len(), 2);
    assert!(take(vec![7; 32], T1).await.is_none());
    assert_eq!(repo.list().await.expect("list").len(), 0);

    // Expired invitations of an address can be cleared before a new one; roles cascade.
    let (r, old) = (repo.clone(), invitation(&by, "d@example.com", 5, T0));
    let roles = vec![ADMIN_ROLE_ID.to_owned()];
    db.tx(move |tx| Box::pin(async move { r.insert_in(tx, &old, &roles).await }))
        .await
        .expect("insert old");
    let r = repo.clone();
    let (live, expired) = db
        .tx(move |tx| {
            Box::pin(async move {
                let live = r
                    .delete_expired_for_email_in(tx, "d@example.com", "2025-12-31T00:00:00.000Z")
                    .await?;
                let expired = r
                    .delete_expired_for_email_in(tx, "d@example.com", T1)
                    .await?;
                Ok((live, expired))
            })
        })
        .await
        .expect("clear");
    assert_eq!((live, expired), (0, 1));
    let (r, c) = (repo.clone(), invitation(&by, "e@example.com", 6, T1));
    let id = c.id.clone();
    db.tx(move |tx| {
        Box::pin(async move {
            r.insert_in(tx, &c, &[]).await?;
            Ok(())
        })
    })
    .await
    .expect("insert e");
    let r = repo.clone();
    let (gone, again) = db
        .tx(move |tx| {
            Box::pin(async move {
                let gone = r.delete_in(tx, &id).await?;
                let again = r.delete_in(tx, &id).await?;
                Ok((gone, again))
            })
        })
        .await
        .expect("delete");
    assert!(gone && !again);
    assert!(!format!("{a:?}").contains("token_hash"));
});
