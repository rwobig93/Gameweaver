//! `HostRepo`, `EnrollTokenRepo` and `WovenCertRepo` conformance on every available backend.
#![allow(clippy::expect_used)]

#[path = "harness.rs"]
mod harness;

use gw_db::repo::enroll_tokens::{EnrollTokenRepo, EnrollTokenRow, SqlEnrollTokenRepo};
use gw_db::repo::hosts::{HostRepo, HostRow, SqlHostRepo};
use gw_db::repo::secrets::{SecretRepo, SecretRow, SqlSecretRepo};
use gw_db::repo::users::{SqlUserRepo, UserKind, UserRepo, UserRow};
use gw_db::repo::woven_certs::{SqlWovenCertRepo, WovenCaRow, WovenCertRepo, WovenCertRow};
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

fn host(owner: &str, name: &str) -> HostRow {
    HostRow {
        id: new_id(),
        name: name.to_owned(),
        owner_id: Some(owner.to_owned()),
        enabled: true,
        os: "linux".into(),
        arch: "x86_64".into(),
        woven_version: "0.1.0".into(),
        last_seen_at: None,
        created_at: T0.to_owned(),
    }
}

fn token(user: &str, byte: u8, expires_at: &str) -> EnrollTokenRow {
    EnrollTokenRow {
        id: new_id(),
        token_hash: vec![byte; 32],
        created_by: user.to_owned(),
        label: String::new(),
        created_at: T0.to_owned(),
        expires_at: expires_at.to_owned(),
        used_at: None,
        used_by_host: None,
    }
}

async fn create_host(db: &Db, row: &HostRow) -> Result<(), DbError> {
    let (repo, insert) = (SqlHostRepo::new(db.clone()), row.clone());
    db.tx(move |tx| Box::pin(async move { repo.create_in(tx, &insert).await }))
        .await
}

repo_suite!(host_repo_suite, |db: Db| async move {
    let repo = SqlHostRepo::new(db.clone());
    let owner = account(&db, "owner").await;
    let a = host(&owner, "alpha");
    create_host(&db, &a).await.expect("create");
    assert_eq!(repo.get(&a.id).await.expect("get"), a);
    assert!(matches!(repo.get("missing").await, Err(DbError::NotFound)));

    // An unknown owner and an empty name are refused.
    let mut orphan = host(&owner, "orphan");
    orphan.owner_id = Some(new_id());
    assert!(matches!(
        create_host(&db, &orphan).await,
        Err(DbError::Conflict)
    ));
    assert!(matches!(
        create_host(&db, &host(&owner, "")).await,
        Err(DbError::Conflict)
    ));

    let b = host(&owner, "beta");
    create_host(&db, &b).await.expect("create b");
    assert_eq!(repo.list().await.expect("list").len(), 2);

    let (r, id) = (repo.clone(), a.id.clone());
    db.tx(move |tx| Box::pin(async move { r.set_enabled_in(tx, &id, false).await }))
        .await
        .expect("disable");
    assert!(!repo.get(&a.id).await.expect("get").enabled);
    repo.set_last_seen(&a.id, T1).await.expect("seen");
    assert_eq!(
        repo.get(&a.id).await.expect("get").last_seen_at.as_deref(),
        Some(T1)
    );
    assert!(matches!(
        repo.set_last_seen("missing", T1).await,
        Err(DbError::NotFound)
    ));

    let (r, id) = (repo.clone(), b.id.clone());
    db.tx(move |tx| Box::pin(async move { r.delete_in(tx, &id).await }))
        .await
        .expect("delete");
    let (r, id) = (repo.clone(), b.id.clone());
    let again = db
        .tx(move |tx| Box::pin(async move { r.delete_in(tx, &id).await }))
        .await;
    assert!(matches!(again, Err(DbError::NotFound)));
    let remaining = repo.list().await.expect("list");
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, a.id);
    assert!(!remaining[0].enabled);
});

repo_suite!(enroll_token_repo_suite, |db: Db| async move {
    let repo = SqlEnrollTokenRepo::new(db.clone());
    let alice = account(&db, "alice").await;
    let live = token(&alice, 1, T2);
    let expired = token(&alice, 2, T1);
    let (r, rows) = (repo.clone(), vec![live.clone(), expired.clone()]);
    db.tx(move |tx| {
        Box::pin(async move {
            for row in &rows {
                r.insert_in(tx, row).await?;
            }
            Ok(())
        })
    })
    .await
    .expect("insert");

    // A hash is unique.
    let (r, dup) = (repo.clone(), token(&alice, 1, T2));
    let clash = db
        .tx(move |tx| Box::pin(async move { r.insert_in(tx, &dup).await }))
        .await;
    assert!(matches!(clash, Err(DbError::Conflict)));

    let (r, user) = (repo.clone(), alice.clone());
    let pending = db
        .tx(move |tx| Box::pin(async move { r.count_pending_in(tx, &user, T1).await }))
        .await
        .expect("count");
    assert_eq!(pending, 1);

    let consume = |hash: Vec<u8>, at: &'static str| {
        let (r, db) = (repo.clone(), db.clone());
        async move {
            db.tx(move |tx| Box::pin(async move { r.consume_in(tx, &hash, at).await }))
                .await
                .expect("consume")
        }
    };
    // An expired or unknown token is refused; a live one works exactly once.
    assert!(consume(vec![2; 32], T1).await.is_none());
    assert!(consume(vec![9; 32], T1).await.is_none());
    let taken = consume(vec![1; 32], T1).await.expect("live token");
    assert_eq!(taken.id, live.id);
    assert_eq!(taken.used_at.as_deref(), Some(T1));
    assert!(consume(vec![1; 32], T1).await.is_none());
    // At the expiry instant it no longer works.
    let edge = token(&alice, 3, T1);
    let (r, row) = (repo.clone(), edge.clone());
    db.tx(move |tx| Box::pin(async move { r.insert_in(tx, &row).await }))
        .await
        .expect("insert edge");
    assert!(consume(vec![3; 32], T1).await.is_none());

    let owner = account(&db, "owner").await;
    let h = host(&owner, "enrolled");
    create_host(&db, &h).await.expect("host");
    let (r, id, host_id) = (repo.clone(), live.id.clone(), h.id.clone());
    db.tx(move |tx| Box::pin(async move { r.set_used_by_in(tx, &id, &host_id).await }))
        .await
        .expect("used by");
    assert_eq!(
        repo.get(&live.id).await.expect("get").used_by_host,
        Some(h.id.clone())
    );

    // Cleanup removes expired unused tokens and keeps the used one as a record.
    assert_eq!(repo.delete_expired_unused(T2).await.expect("cleanup"), 2);
    assert!(repo.get(&live.id).await.is_ok());
    assert!(matches!(
        repo.get(&expired.id).await,
        Err(DbError::NotFound)
    ));
    let text = format!("{taken:?}");
    assert!(!text.contains("token_hash"), "{text}");
});

repo_suite!(woven_cert_repo_suite, |db: Db| async move {
    let repo = SqlWovenCertRepo::new(db.clone());
    let secret = SecretRow {
        id: new_id(),
        key_id: "k1".into(),
        wrapped_dek: vec![1; 40],
        nonce: vec![2; 12],
        ciphertext: vec![3; 48],
        aad_hash: vec![4; 32],
    };
    SqlSecretRepo::new(db.clone())
        .insert(&secret)
        .await
        .expect("secret");
    let ca = |active: bool, fp: char| WovenCaRow {
        id: new_id(),
        cert_pem: "pem".into(),
        spki_sha256: fp.to_string().repeat(64),
        key_secret_id: secret.id.clone(),
        active,
        not_after: T2.to_owned(),
        created_at: T0.to_owned(),
        retired_at: None,
    };
    let insert_ca = |row: WovenCaRow| {
        let (r, db) = (repo.clone(), db.clone());
        async move {
            db.tx(move |tx| Box::pin(async move { r.insert_ca_in(tx, &row).await }))
                .await
        }
    };
    assert_eq!(
        repo.trusted_cas().await.expect("cas"),
        Vec::<WovenCaRow>::new()
    );
    let first = ca(true, 'a');
    insert_ca(first.clone()).await.expect("first ca");
    // A second active CA is refused; an inactive one joins the bundle after the active one.
    assert!(matches!(
        insert_ca(ca(true, 'b')).await,
        Err(DbError::Conflict)
    ));
    let next = ca(false, 'c');
    insert_ca(next.clone()).await.expect("next ca");
    let cas = repo.trusted_cas().await.expect("cas");
    assert_eq!(cas, vec![first, next]);

    let owner = account(&db, "owner").await;
    let h = host(&owner, "certified");
    create_host(&db, &h).await.expect("host");
    let cert = |serial: &str, issued: &str| WovenCertRow {
        serial: serial.to_owned(),
        host_id: h.id.clone(),
        issued_at: issued.to_owned(),
        not_after: T2.to_owned(),
        revoked_at: None,
    };
    let insert_cert = |row: WovenCertRow| {
        let (r, db) = (repo.clone(), db.clone());
        async move {
            db.tx(move |tx| Box::pin(async move { r.insert_cert_in(tx, &row).await }))
                .await
        }
    };
    insert_cert(cert("4a01", T0)).await.expect("cert");
    insert_cert(cert("4a02", T1)).await.expect("cert 2");
    assert!(matches!(
        insert_cert(cert("4a01", T1)).await,
        Err(DbError::Conflict)
    ));
    let mut stray = cert("4a03", T1);
    stray.host_id = new_id();
    assert!(matches!(insert_cert(stray).await, Err(DbError::Conflict)));
    assert_eq!(repo.get_cert("4a01").await.expect("get"), cert("4a01", T0));
    assert!(matches!(
        repo.get_cert("ffff").await,
        Err(DbError::NotFound)
    ));
    let listed: Vec<String> = repo
        .certs_for_host(&h.id)
        .await
        .expect("list")
        .into_iter()
        .map(|c| c.serial)
        .collect();
    assert_eq!(listed, ["4a02", "4a01"]);

    let (r, id) = (repo.clone(), h.id.clone());
    let revoked = db
        .tx(move |tx| Box::pin(async move { r.revoke_host_in(tx, &id, T1).await }))
        .await
        .expect("revoke");
    assert_eq!(revoked, 2);
    assert_eq!(
        repo.get_cert("4a02")
            .await
            .expect("get")
            .revoked_at
            .as_deref(),
        Some(T1)
    );
    // Revoking again changes nothing and keeps the first revocation time.
    let (r, id) = (repo.clone(), h.id.clone());
    let again = db
        .tx(move |tx| Box::pin(async move { r.revoke_host_in(tx, &id, T2).await }))
        .await
        .expect("revoke again");
    assert_eq!(again, 0);

    // Deleting the host removes its certificates.
    let (hosts, id) = (SqlHostRepo::new(db.clone()), h.id.clone());
    db.tx(move |tx| Box::pin(async move { hosts.delete_in(tx, &id).await }))
        .await
        .expect("delete host");
    assert_eq!(
        repo.certs_for_host(&h.id).await.expect("list"),
        Vec::<WovenCertRow>::new()
    );
});
