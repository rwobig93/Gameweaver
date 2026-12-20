//! `UserRepo` conformance on every available backend.
#![allow(clippy::expect_used)]

#[path = "harness.rs"]
mod harness;

use gw_db::repo::users::{ResetTokenRow, SqlUserRepo, UserKind, UserRepo, UserRow};
use gw_db::{Db, DbError, new_id};

const T0: &str = "2026-01-01T00:00:00.000Z";
const T1: &str = "2026-01-01T01:00:00.000Z";
const T2: &str = "2026-01-01T02:00:00.000Z";

fn user(username: &str) -> UserRow {
    UserRow {
        id: new_id(),
        username: username.to_owned(),
        email: Some(format!("{username}@example.com")),
        email_verified_at: None,
        display_name: username.to_uppercase(),
        kind: UserKind::User,
        disabled: false,
        password_hash: Some(format!("$argon2id$v=19$placeholder-{username}")),
        created_at: T0.to_owned(),
        updated_at: T0.to_owned(),
    }
}

async fn create(db: &Db, repo: &SqlUserRepo, row: UserRow) -> Result<(), DbError> {
    let repo = repo.clone();
    db.tx(move |tx| Box::pin(async move { repo.create_in(tx, &row).await }))
        .await
}

repo_suite!(user_repo_suite, |db: Db| async move {
    let repo = SqlUserRepo::new(db.clone());

    let alice = user("alice");
    create(&db, &repo, alice.clone()).await.expect("create");
    assert_eq!(repo.get(&alice.id).await.expect("get"), alice);
    assert!(matches!(repo.get("missing").await, Err(DbError::NotFound)));

    // A display name changes alone and bumps the update stamp.
    repo.set_display_name(&alice.id, "Alice A", T1)
        .await
        .expect("display name");
    let renamed = repo.get(&alice.id).await.expect("get");
    assert_eq!(
        (renamed.display_name.as_str(), renamed.updated_at.as_str()),
        ("Alice A", T1)
    );
    assert_eq!(renamed.username, alice.username);
    assert!(matches!(
        repo.set_display_name("missing", "x", T1).await,
        Err(DbError::NotFound)
    ));
    repo.set_display_name(&alice.id, &alice.display_name, T0)
        .await
        .expect("restore");
    assert_eq!(repo.get(&alice.id).await.expect("get"), alice);

    // Username and email are unique.
    let mut dup = user("alice");
    dup.email = Some("other@example.com".into());
    assert!(matches!(
        create(&db, &repo, dup).await,
        Err(DbError::Conflict)
    ));
    let mut dup_mail = user("alice2");
    dup_mail.email.clone_from(&alice.email);
    assert!(matches!(
        create(&db, &repo, dup_mail).await,
        Err(DbError::Conflict)
    ));

    // A user needs an email; a service account must not have one.
    let mut no_mail = user("bob");
    no_mail.email = None;
    assert!(matches!(
        create(&db, &repo, no_mail).await,
        Err(DbError::Conflict)
    ));
    let mut service = user("robot");
    service.kind = UserKind::Service;
    service.email = None;
    service.password_hash = None;
    create(&db, &repo, service.clone())
        .await
        .expect("create service");
    assert_eq!(
        repo.get(&service.id).await.expect("get").kind,
        UserKind::Service
    );

    let found = repo.find_by_login("alice").await.expect("by name");
    assert_eq!(found.map(|u| u.id), Some(alice.id.clone()));
    let found = repo
        .find_by_login("alice@example.com")
        .await
        .expect("by email");
    assert_eq!(found.map(|u| u.id), Some(alice.id.clone()));
    assert!(repo.find_by_login("nobody").await.expect("none").is_none());
    assert!(
        repo.find_by_username("alice@example.com")
            .await
            .expect("username only")
            .is_none()
    );

    let (r, id) = (repo.clone(), alice.id.clone());
    db.tx(move |tx| {
        Box::pin(async move {
            r.set_password_hash_in(tx, &id, "$argon2id$new", T1).await?;
            r.set_disabled_in(tx, &id, true, T1).await
        })
    })
    .await
    .expect("update");
    let updated = repo.get(&alice.id).await.expect("get updated");
    assert_eq!(updated.password_hash.as_deref(), Some("$argon2id$new"));
    assert!(updated.disabled);
    assert_eq!(updated.updated_at, T1);

    let r = repo.clone();
    let missing = db
        .tx(move |tx| Box::pin(async move { r.set_disabled_in(tx, "missing", true, T1).await }))
        .await;
    assert!(matches!(missing, Err(DbError::NotFound)));

    // Setup is claimed once; a second claim conflicts until released.
    assert!(!repo.setup_claimed().await.expect("claimed"));
    let (r, id) = (repo.clone(), alice.id.clone());
    db.tx(move |tx| Box::pin(async move { r.claim_setup_in(tx, &id, T0).await }))
        .await
        .expect("claim");
    assert!(repo.setup_claimed().await.expect("claimed"));
    let (r, id) = (repo.clone(), alice.id.clone());
    let again = db
        .tx(move |tx| Box::pin(async move { r.claim_setup_in(tx, &id, T0).await }))
        .await;
    assert!(matches!(again, Err(DbError::Conflict)));
    let r = repo.clone();
    db.tx(move |tx| Box::pin(async move { r.release_setup_in(tx).await }))
        .await
        .expect("release");
    assert!(!repo.setup_claimed().await.expect("claimed"));

    // A reset token is redeemed once and only before it expires.
    let token = ResetTokenRow {
        token_hash: vec![7; 32],
        user_id: alice.id.clone(),
        created_by: "local-cli".into(),
        created_at: T0.into(),
        expires_at: T1.into(),
    };
    let expired = ResetTokenRow {
        token_hash: vec![8; 32],
        expires_at: T0.into(),
        ..token.clone()
    };
    let (r, a, b) = (repo.clone(), token.clone(), expired.clone());
    db.tx(move |tx| {
        Box::pin(async move {
            r.insert_reset_token_in(tx, &a).await?;
            r.insert_reset_token_in(tx, &b).await
        })
    })
    .await
    .expect("insert tokens");
    let take = |hash: Vec<u8>, now: &'static str| {
        let r = repo.clone();
        let db = db.clone();
        async move {
            db.tx(move |tx| Box::pin(async move { r.take_reset_token_in(tx, &hash, now).await }))
                .await
                .expect("take")
        }
    };
    assert_eq!(take(vec![8; 32], T0).await, None, "expired token");
    assert_eq!(take(vec![7; 32], T0).await, Some(alice.id.clone()));
    assert_eq!(take(vec![7; 32], T0).await, None, "second use");

    let (r, a) = (
        repo.clone(),
        ResetTokenRow {
            token_hash: vec![9; 32],
            expires_at: T2.into(),
            ..token.clone()
        },
    );
    db.tx(move |tx| Box::pin(async move { r.insert_reset_token_in(tx, &a).await }))
        .await
        .expect("insert");
    let (r, id) = (repo.clone(), alice.id.clone());
    let deleted = db
        .tx(move |tx| Box::pin(async move { r.delete_reset_tokens_in(tx, &id).await }))
        .await
        .expect("delete tokens");
    assert_eq!(deleted, 1);
    assert_eq!(take(vec![9; 32], T0).await, None);

    // Expired tokens are removed in bulk; live ones stay.
    let (r, a, b) = (
        repo.clone(),
        ResetTokenRow {
            token_hash: vec![10; 32],
            expires_at: T0.into(),
            ..token.clone()
        },
        ResetTokenRow {
            token_hash: vec![11; 32],
            expires_at: T2.into(),
            ..token.clone()
        },
    );
    db.tx(move |tx| {
        Box::pin(async move {
            r.insert_reset_token_in(tx, &a).await?;
            r.insert_reset_token_in(tx, &b).await
        })
    })
    .await
    .expect("insert");
    assert_eq!(
        repo.delete_expired_reset_tokens(T1).await.expect("sweep"),
        1
    );
    assert_eq!(take(vec![11; 32], T0).await, Some(alice.id.clone()));
});

repo_suite!(user_email_repo_suite, |db: Db| async move {
    let repo = SqlUserRepo::new(db.clone());
    let (alice, bob) = (user("alice"), user("bob"));
    create(&db, &repo, alice.clone()).await.expect("alice");
    create(&db, &repo, bob.clone()).await.expect("bob");
    let alice_mail = alice.email.clone().expect("email");

    // Confirming applies only while the account still has that address.
    let (r, id, mail) = (repo.clone(), alice.id.clone(), alice_mail.clone());
    let confirmed = db
        .tx(move |tx| {
            Box::pin(async move {
                let first = r.verify_email_in(tx, &id, "other@example.com", T1).await?;
                let second = r.verify_email_in(tx, &id, &mail, T1).await?;
                let read = r.get_in(tx, &id).await?;
                Ok((first, second, read))
            })
        })
        .await
        .expect("verify");
    assert!(!confirmed.0);
    assert!(confirmed.1);
    assert_eq!(confirmed.2.email_verified_at.as_deref(), Some(T1));

    // A change replaces the address and marks it confirmed; a taken address conflicts.
    let (r, id) = (repo.clone(), alice.id.clone());
    db.tx(move |tx| {
        Box::pin(async move { r.change_email_in(tx, &id, "new@example.com", T2).await })
    })
    .await
    .expect("change");
    let read = repo.get(&alice.id).await.expect("get");
    assert_eq!(read.email.as_deref(), Some("new@example.com"));
    assert_eq!(read.email_verified_at.as_deref(), Some(T2));
    assert_eq!(read.updated_at, T2);

    let (r, id, taken) = (
        repo.clone(),
        alice.id.clone(),
        bob.email.clone().expect("email"),
    );
    let clash = db
        .tx(move |tx| Box::pin(async move { r.change_email_in(tx, &id, &taken, T2).await }))
        .await;
    assert!(matches!(clash, Err(DbError::Conflict)));
    let r = repo.clone();
    let missing = db
        .tx(move |tx| {
            Box::pin(async move { r.change_email_in(tx, "missing", "x@example.com", T2).await })
        })
        .await;
    assert!(matches!(missing, Err(DbError::NotFound)));
});

repo_suite!(user_pending_registration_repo_suite, |db: Db| async move {
    let repo = SqlUserRepo::new(db.clone());
    let (alice, bob, carol) = (user("alice"), user("bob"), user("carol"));
    for row in [&alice, &bob, &carol] {
        create(&db, &repo, row.clone()).await.expect("create");
    }
    assert!(!repo.is_pending_registration(&alice.id).await.expect("read"));

    let (r, a, b) = (repo.clone(), alice.id.clone(), bob.id.clone());
    db.tx(move |tx| {
        Box::pin(async move {
            r.mark_pending_registration_in(tx, &a, T0).await?;
            r.mark_pending_registration_in(tx, &b, T2).await
        })
    })
    .await
    .expect("mark");
    assert!(repo.is_pending_registration(&alice.id).await.expect("read"));
    assert!(!repo.is_pending_registration(&carol.id).await.expect("read"));

    // Only accounts registered at or before the cutoff go, and only the pending ones.
    assert_eq!(repo.delete_stale_registrations(T1).await.expect("sweep"), 1);
    assert!(matches!(repo.get(&alice.id).await, Err(DbError::NotFound)));
    repo.get(&bob.id).await.expect("bob stays");
    repo.get(&carol.id).await.expect("carol stays");

    let (r, b) = (repo.clone(), bob.id.clone());
    let cleared = db
        .tx(move |tx| {
            Box::pin(async move {
                let first = r.clear_pending_registration_in(tx, &b).await?;
                let second = r.clear_pending_registration_in(tx, &b).await?;
                Ok((first, second))
            })
        })
        .await
        .expect("clear");
    assert_eq!(cleared, (true, false));
    assert!(!repo.is_pending_registration(&bob.id).await.expect("read"));
});
