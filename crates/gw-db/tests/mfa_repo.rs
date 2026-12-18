//! `MfaRepo` conformance on every available backend.
#![allow(clippy::expect_used)]

#[path = "harness.rs"]
mod harness;

use gw_db::repo::mfa::{MfaRepo, MfaRow, RecoveryCodeRow, SqlMfaRepo};
use gw_db::repo::secrets::{SecretRepo, SecretRow, SqlSecretRepo};
use gw_db::repo::sessions::{SessionMfa, SessionRepo, SessionRow, SqlSessionRepo};
use gw_db::repo::users::{SqlUserRepo, UserKind, UserRepo, UserRow};
use gw_db::{Db, DbError, new_id};

const T0: &str = "2026-01-01T00:00:00.000Z";
const T1: &str = "2026-01-02T00:00:00.000Z";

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

fn secret(marker: u8) -> SecretRow {
    SecretRow {
        id: new_id(),
        key_id: "key-a".to_owned(),
        wrapped_dek: vec![marker; 60],
        nonce: vec![marker; 12],
        ciphertext: vec![marker; 24],
        aad_hash: vec![marker; 32],
    }
}

async fn enroll(db: &Db, user_id: &str, marker: u8) -> MfaRow {
    let (secrets, repo) = (SqlSecretRepo::new(db.clone()), SqlMfaRepo::new(db.clone()));
    let sealed = secret(marker);
    let row = MfaRow {
        user_id: user_id.to_owned(),
        totp_secret_id: sealed.id.clone(),
        enabled_at: None,
        last_used_step: None,
        created_at: T0.to_owned(),
    };
    let insert = row.clone();
    db.tx(move |tx| {
        Box::pin(async move {
            secrets.insert_in(tx, &sealed).await?;
            repo.insert_in(tx, &insert).await
        })
    })
    .await
    .expect("insert pending authenticator");
    row
}

fn code(user_id: &str, marker: u8) -> RecoveryCodeRow {
    RecoveryCodeRow {
        id: new_id(),
        user_id: user_id.to_owned(),
        code_hash: vec![marker; 32],
        used_at: None,
        created_at: T0.to_owned(),
    }
}

async fn secret_exists(db: &Db, id: &str) -> bool {
    match SqlSecretRepo::new(db.clone()).get(id).await {
        Ok(_) => true,
        Err(DbError::NotFound) => false,
        Err(other) => panic!("secret lookup failed: {other}"),
    }
}

repo_suite!(mfa_repo_suite, |db: Db| async move {
    let repo = SqlMfaRepo::new(db.clone());
    let alice = create_user(&db, "alice").await;
    assert_eq!(repo.get(&alice).await.expect("get"), None);
    assert!(!repo.is_enabled(&alice).await.expect("enabled"));

    // A pending authenticator is not enabled and refuses steps.
    let pending = enroll(&db, &alice, 1).await;
    assert_eq!(repo.get(&alice).await.expect("get"), Some(pending.clone()));
    assert!(!repo.is_enabled(&alice).await.expect("enabled"));
    assert!(!repo.accept_step(&alice, 10).await.expect("step"));
    let again = enroll_twice(&db, &alice).await;
    assert!(matches!(again, Err(DbError::Conflict)), "{again:?}");

    // Confirming records the step; only newer steps are accepted afterwards.
    let tx_repo = repo.clone();
    let id = alice.clone();
    db.tx(move |tx| Box::pin(async move { tx_repo.enable_in(tx, &id, T1, 100).await }))
        .await
        .expect("enable");
    let enabled = repo.get(&alice).await.expect("get").expect("row");
    assert!(enabled.enabled());
    assert_eq!(enabled.last_used_step, Some(100));
    assert!(repo.is_enabled(&alice).await.expect("enabled"));
    assert!(!repo.accept_step(&alice, 100).await.expect("same step"));
    assert!(!repo.accept_step(&alice, 99).await.expect("older step"));
    assert!(repo.accept_step(&alice, 101).await.expect("newer step"));
    assert!(!repo.accept_step(&alice, 101).await.expect("replayed step"));
    let tx_repo = repo.clone();
    let id = alice.clone();
    let twice = db
        .tx(move |tx| Box::pin(async move { tx_repo.enable_in(tx, &id, T1, 200).await }))
        .await;
    assert!(matches!(twice, Err(DbError::NotFound)), "{twice:?}");

    // Recovery codes: replaced as a set, each usable once.
    let codes = vec![code(&alice, 1), code(&alice, 2)];
    let (tx_repo, id, insert) = (repo.clone(), alice.clone(), codes.clone());
    db.tx(move |tx| {
        Box::pin(async move { tx_repo.replace_recovery_codes_in(tx, &id, &insert).await })
    })
    .await
    .expect("store codes");
    let mut unused = repo.unused_recovery_codes(&alice).await.expect("unused");
    unused.sort_by(|a, b| a.id.cmp(&b.id));
    let mut expected = codes.clone();
    expected.sort_by(|a, b| a.id.cmp(&b.id));
    assert_eq!(unused, expected);
    assert!(repo.use_recovery_code(&codes[0].id, T1).await.expect("use"));
    assert!(
        !repo
            .use_recovery_code(&codes[0].id, T1)
            .await
            .expect("reuse")
    );
    assert_eq!(
        repo.unused_recovery_codes(&alice)
            .await
            .expect("unused")
            .len(),
        1
    );
    let fresh = vec![code(&alice, 3)];
    let (tx_repo, id, insert) = (repo.clone(), alice.clone(), fresh.clone());
    db.tx(move |tx| {
        Box::pin(async move { tx_repo.replace_recovery_codes_in(tx, &id, &insert).await })
    })
    .await
    .expect("replace codes");
    assert_eq!(
        repo.unused_recovery_codes(&alice).await.expect("unused"),
        fresh
    );

    // Deleting the authenticator deletes its sealed secret and leaves other accounts alone.
    let bob = create_user(&db, "bob").await;
    let bobs = enroll(&db, &bob, 2).await;
    let (tx_repo, id) = (repo.clone(), alice.clone());
    let (removed, codes_removed) = db
        .tx(move |tx| {
            Box::pin(async move {
                let removed = tx_repo.delete_in(tx, &id).await?;
                let codes = tx_repo.delete_recovery_codes_in(tx, &id).await?;
                Ok((removed, codes))
            })
        })
        .await
        .expect("delete");
    assert!(removed);
    assert_eq!(codes_removed, 1);
    assert_eq!(repo.get(&alice).await.expect("get"), None);
    assert!(!secret_exists(&db, &enabled.totp_secret_id).await);
    assert!(secret_exists(&db, &bobs.totp_secret_id).await);
    let tx_repo = repo.clone();
    let id = alice.clone();
    let none = db
        .tx(move |tx| Box::pin(async move { tx_repo.delete_in(tx, &id).await }))
        .await
        .expect("delete missing");
    assert!(!none);

    // Deleting the account cascades to its authenticator, its secret and its codes.
    let (tx_repo, id, insert) = (repo.clone(), bob.clone(), vec![code(&bob, 4)]);
    db.tx(move |tx| {
        Box::pin(async move { tx_repo.replace_recovery_codes_in(tx, &id, &insert).await })
    })
    .await
    .expect("bob's codes");
    delete_user(&db, &bob).await;
    assert_eq!(repo.get(&bob).await.expect("get"), None);
    assert!(!secret_exists(&db, &bobs.totp_secret_id).await);
    assert_eq!(
        repo.unused_recovery_codes(&bob).await.expect("codes"),
        Vec::new()
    );
});

async fn enroll_twice(db: &Db, user_id: &str) -> Result<(), DbError> {
    let (secrets, repo) = (SqlSecretRepo::new(db.clone()), SqlMfaRepo::new(db.clone()));
    let sealed = secret(9);
    let row = MfaRow {
        user_id: user_id.to_owned(),
        totp_secret_id: sealed.id.clone(),
        enabled_at: None,
        last_used_step: None,
        created_at: T0.to_owned(),
    };
    db.tx(move |tx| {
        Box::pin(async move {
            secrets.insert_in(tx, &sealed).await?;
            repo.insert_in(tx, &row).await
        })
    })
    .await
}

async fn delete_user(db: &Db, id: &str) {
    let sql = "DELETE FROM users WHERE id = $1";
    match db {
        Db::Sqlite(p) => {
            sqlx::query(sql)
                .bind(id)
                .execute(&p.writer)
                .await
                .expect("delete user");
        }
        Db::Postgres(p) => {
            sqlx::query(sql)
                .bind(id)
                .execute(&p.pool)
                .await
                .expect("delete user");
        }
    }
}

repo_suite!(session_mfa_state_suite, |db: Db| async move {
    let user = create_user(&db, "carol").await;
    let repo = SqlSessionRepo::new(db.clone());
    let row = SessionRow {
        id_hash: vec![7; 32],
        user_id: user,
        created_at: T0.to_owned(),
        last_seen_at: T0.to_owned(),
        absolute_expiry: T1.to_owned(),
        ip: None,
        user_agent: None,
        mfa_satisfied: false,
        mfa_enrollment_required: false,
        mfa_verified_at: None,
        reauthenticated_at: None,
    };
    repo.insert(&row).await.expect("insert");
    let tx_repo = repo.clone();
    db.tx(move |tx| {
        Box::pin(async move {
            tx_repo
                .set_mfa_in(
                    tx,
                    &[7; 32],
                    &SessionMfa {
                        satisfied: true,
                        enrollment_required: false,
                        verified_at: Some(T1.to_owned()),
                    },
                )
                .await
        })
    })
    .await
    .expect("set mfa");
    let stored = repo.get(&[7; 32]).await.expect("get").expect("row");
    assert!(stored.mfa_satisfied);
    assert_eq!(stored.mfa_verified_at.as_deref(), Some(T1));
    let tx_repo = repo.clone();
    let missing = db
        .tx(move |tx| {
            Box::pin(async move {
                tx_repo
                    .set_mfa_in(
                        tx,
                        &[8; 32],
                        &SessionMfa {
                            satisfied: true,
                            enrollment_required: false,
                            verified_at: None,
                        },
                    )
                    .await
            })
        })
        .await;
    assert!(matches!(missing, Err(DbError::NotFound)), "{missing:?}");
});
