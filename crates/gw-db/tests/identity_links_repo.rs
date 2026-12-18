//! `ProviderRepo` and `IdentityLinkRepo` conformance on every available backend.
#![allow(clippy::expect_used)]

#[path = "harness.rs"]
mod harness;

use gw_db::repo::identity_links::{
    IdentityLinkRepo, IdentityLinkRow, PreauthPurpose, PreauthRow, SqlIdentityLinkRepo, Unlink,
};
use gw_db::repo::identity_providers::{
    ProviderRepo, ProviderRoleRow, ProviderRow, SqlProviderRepo,
};
use gw_db::repo::roles::{USER_ROLE_ID, VIEWER_ROLE_ID};
use gw_db::repo::secrets::{SecretRepo, SecretRow, SqlSecretRepo};
use gw_db::repo::users::{SqlUserRepo, UserKind, UserRepo, UserRow};
use gw_db::{Db, DbError, new_id};

const T0: &str = "2026-01-01T00:00:00.000Z";
const T1: &str = "2026-01-02T00:00:00.000Z";
const T2: &str = "2026-01-03T00:00:00.000Z";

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

fn secret() -> SecretRow {
    SecretRow {
        id: new_id(),
        key_id: "key-a".to_owned(),
        wrapped_dek: vec![1; 60],
        nonce: vec![2; 12],
        ciphertext: vec![3; 24],
        aad_hash: vec![4; 32],
    }
}

fn provider(slug: &str, kind: &str, secret_id: Option<String>) -> ProviderRow {
    ProviderRow {
        id: new_id(),
        slug: slug.to_owned(),
        kind: kind.to_owned(),
        display_name: slug.to_owned(),
        enabled: true,
        issuer: Some(format!("https://{slug}.example")),
        authorization_url: None,
        token_url: None,
        userinfo_url: None,
        client_id: "client".to_owned(),
        client_secret_id: secret_id,
        scopes: "openid email".to_owned(),
        username_claim: "preferred_username".to_owned(),
        groups_claim: Some("groups".to_owned()),
        allow_auto_provision: false,
        satisfies_mfa: false,
        required_amr: String::new(),
        required_acr: None,
        admin_verified_at: None,
        version: 1,
        created_at: T0.to_owned(),
        updated_at: T0.to_owned(),
    }
}

async fn create_provider(db: &Db, row: &ProviderRow, sealed: Option<SecretRow>) {
    let (repo, secrets, row) = (
        SqlProviderRepo::new(db.clone()),
        SqlSecretRepo::new(db.clone()),
        row.clone(),
    );
    db.tx(move |tx| {
        Box::pin(async move {
            if let Some(sealed) = &sealed {
                secrets.insert_in(tx, sealed).await?;
            }
            repo.create_in(tx, &row).await
        })
    })
    .await
    .expect("create provider");
}

async fn secret_exists(db: &Db, id: &str) -> bool {
    match SqlSecretRepo::new(db.clone()).get(id).await {
        Ok(_) => true,
        Err(DbError::NotFound) => false,
        Err(other) => panic!("{other}"),
    }
}

repo_suite!(provider_repo_suite, |db: Db| async move {
    let repo = SqlProviderRepo::new(db.clone());
    let sealed = secret();
    let google = provider("google", "google", Some(sealed.id.clone()));
    create_provider(&db, &google, Some(sealed.clone())).await;
    let discord = provider("discord", "discord", None);
    create_provider(&db, &discord, None).await;

    assert_eq!(repo.get(&google.id).await.expect("get"), google);
    assert_eq!(
        repo.find_by_slug("discord").await.expect("slug"),
        Some(discord.clone())
    );
    assert_eq!(repo.find_by_slug("nope").await.expect("slug"), None);
    let slugs: Vec<_> = repo
        .list()
        .await
        .expect("list")
        .into_iter()
        .map(|p| p.slug)
        .collect();
    assert_eq!(slugs, ["discord", "google"]);

    // Slugs are unique; only ID-token kinds may vouch for MFA.
    let duplicate = provider("google", "oidc", None);
    let (r, d) = (repo.clone(), duplicate.clone());
    let err = db
        .tx(move |tx| Box::pin(async move { r.create_in(tx, &d).await }))
        .await
        .expect_err("duplicate slug");
    assert!(matches!(err, DbError::Conflict), "{err}");
    let mut trusted_discord = provider("discord2", "discord", None);
    trusted_discord.satisfies_mfa = true;
    let r = repo.clone();
    let err = db
        .tx(move |tx| Box::pin(async move { r.create_in(tx, &trusted_discord).await }))
        .await
        .expect_err("discord cannot satisfy mfa");
    assert!(matches!(err, DbError::Conflict), "{err}");

    // Versioned update.
    let mut changed = google.clone();
    changed.display_name = "Google Workspace".to_owned();
    changed.satisfies_mfa = true;
    changed.required_amr = "mfa otp".to_owned();
    changed.updated_at = T1.to_owned();
    let (r, c) = (repo.clone(), changed.clone());
    db.tx(move |tx| Box::pin(async move { r.update_in(tx, &c).await }))
        .await
        .expect("update");
    let stored = repo.get(&google.id).await.expect("get");
    assert_eq!(stored.display_name, "Google Workspace");
    assert_eq!(stored.version, 2);
    let (r, c) = (repo.clone(), changed.clone());
    let err = db
        .tx(move |tx| Box::pin(async move { r.update_in(tx, &c).await }))
        .await
        .expect_err("stale version");
    assert!(matches!(err, DbError::VersionConflict), "{err}");

    // Role mapping.
    let mapping = vec![
        ProviderRoleRow {
            group_name: "admins".to_owned(),
            role_id: USER_ROLE_ID.to_owned(),
        },
        ProviderRoleRow {
            group_name: "viewers".to_owned(),
            role_id: VIEWER_ROLE_ID.to_owned(),
        },
    ];
    let (r, id, m) = (repo.clone(), google.id.clone(), mapping.clone());
    db.tx(move |tx| Box::pin(async move { r.set_roles_in(tx, &id, &m).await }))
        .await
        .expect("set roles");
    assert_eq!(repo.roles(&google.id).await.expect("roles"), mapping);

    // Admin verification keeps the first time.
    assert!(!repo.any_admin_verified().await.expect("any"));
    repo.mark_admin_verified(&google.id, T1)
        .await
        .expect("mark");
    repo.mark_admin_verified(&google.id, T2)
        .await
        .expect("mark");
    assert_eq!(
        repo.get(&google.id)
            .await
            .expect("get")
            .admin_verified_at
            .as_deref(),
        Some(T1)
    );
    assert!(repo.any_admin_verified().await.expect("any"));

    // Deleting the provider removes its mapping and its sealed secret.
    let (r, id) = (repo.clone(), google.id.clone());
    db.tx(move |tx| Box::pin(async move { r.delete_in(tx, &id).await }))
        .await
        .expect("delete");
    assert!(!secret_exists(&db, &sealed.id).await);
    assert_eq!(repo.roles(&google.id).await.expect("roles"), Vec::new());
    assert!(matches!(repo.get(&google.id).await, Err(DbError::NotFound)));
    assert!(!repo.any_admin_verified().await.expect("any"));
});

repo_suite!(identity_link_repo_suite, |db: Db| async move {
    let links = SqlIdentityLinkRepo::new(db.clone());
    let idp = provider("authentik", "oidc", None);
    create_provider(&db, &idp, None).await;
    let alice = create_user(&db, "alice").await;
    let bob = create_user(&db, "bob").await;

    let link = IdentityLinkRow {
        id: new_id(),
        user_id: alice.clone(),
        provider_id: idp.id.clone(),
        issuer: "https://authentik.example".to_owned(),
        subject: "sub-1".to_owned(),
        email_at_link: Some("alice@example.com".to_owned()),
        created_at: T0.to_owned(),
        last_used_at: None,
    };
    let (l, row) = (links.clone(), link.clone());
    db.tx(move |tx| Box::pin(async move { l.create_in(tx, &row).await }))
        .await
        .expect("link");
    assert_eq!(
        links
            .find(&idp.id, "https://authentik.example", "sub-1")
            .await
            .expect("find"),
        Some(link.clone())
    );
    // A subject is scoped to its issuer.
    assert_eq!(
        links
            .find(&idp.id, "https://other.example", "sub-1")
            .await
            .expect("find"),
        None
    );

    // The same identity cannot link twice, and an account links once per provider.
    for (user, subject) in [(&bob, "sub-1"), (&alice, "sub-2")] {
        let mut again = link.clone();
        again.id = new_id();
        again.user_id = user.clone();
        again.subject = subject.to_owned();
        let l = links.clone();
        let err = db
            .tx(move |tx| Box::pin(async move { l.create_in(tx, &again).await }))
            .await
            .expect_err("unique");
        assert!(matches!(err, DbError::Conflict), "{err}");
    }

    links.touch(&link.id, T1).await.expect("touch");
    assert_eq!(
        links
            .get(&link.id)
            .await
            .expect("get")
            .last_used_at
            .as_deref(),
        Some(T1)
    );
    assert_eq!(links.list_for_user(&alice).await.expect("list").len(), 1);
    assert!(!links.delete_for_user(&link.id, &bob).await.expect("delete"));
    assert!(
        links
            .delete_for_user(&link.id, &alice)
            .await
            .expect("delete")
    );
    assert_eq!(links.list_for_user(&alice).await.expect("list"), Vec::new());

    // Concurrent unlinks of a password-less account never remove its last link.
    let second_idp = provider("keycloak", "oidc", None);
    create_provider(&db, &second_idp, None).await;
    let carol = create_user(&db, "carol").await;
    let mut carol_links = Vec::new();
    for (idp, subject) in [(&idp, "carol-1"), (&second_idp, "carol-2")] {
        let row = IdentityLinkRow {
            id: new_id(),
            user_id: carol.clone(),
            provider_id: idp.id.clone(),
            issuer: format!("https://{}.example", idp.slug),
            subject: subject.to_owned(),
            email_at_link: None,
            created_at: T0.to_owned(),
            last_used_at: None,
        };
        carol_links.push(row.id.clone());
        let l = links.clone();
        db.tx(move |tx| Box::pin(async move { l.create_in(tx, &row).await }))
            .await
            .expect("link");
    }
    for _ in 0..4 {
        let (first, second) = tokio::join!(
            links.unlink_keeping_sign_in(&carol_links[0], &carol),
            links.unlink_keeping_sign_in(&carol_links[1], &carol),
        );
        let outcomes = [first.expect("unlink"), second.expect("unlink")];
        assert_eq!(
            outcomes.iter().filter(|o| **o == Unlink::Removed).count(),
            1,
            "{outcomes:?}"
        );
        assert_eq!(links.list_for_user(&carol).await.expect("list").len(), 1);
        // Put the removed link back for the next round.
        let kept = links.list_for_user(&carol).await.expect("list").remove(0);
        let removed_id = carol_links
            .iter()
            .find(|id| **id != kept.id)
            .expect("one removed")
            .clone();
        let (idp, subject) = if kept.id == carol_links[0] {
            (&second_idp, "carol-2")
        } else {
            (&idp, "carol-1")
        };
        let row = IdentityLinkRow {
            id: removed_id,
            user_id: carol.clone(),
            provider_id: idp.id.clone(),
            issuer: format!("https://{}.example", idp.slug),
            subject: subject.to_owned(),
            email_at_link: None,
            created_at: T0.to_owned(),
            last_used_at: None,
        };
        let l = links.clone();
        db.tx(move |tx| Box::pin(async move { l.create_in(tx, &row).await }))
            .await
            .expect("relink");
    }
    // A single remaining link is kept; an unknown or foreign link is not found.
    assert_eq!(
        links
            .unlink_keeping_sign_in(&carol_links[0], &carol)
            .await
            .expect("unlink"),
        Unlink::Removed
    );
    assert_eq!(
        links
            .unlink_keeping_sign_in(&carol_links[1], &carol)
            .await
            .expect("unlink"),
        Unlink::LastSignIn
    );
    assert_eq!(
        links
            .unlink_keeping_sign_in(&carol_links[1], &bob)
            .await
            .expect("unlink"),
        Unlink::NotFound
    );
    assert_eq!(links.list_for_user(&carol).await.expect("list").len(), 1);
    // An account with a password may drop its last link.
    let (users, id) = (SqlUserRepo::new(db.clone()), carol.clone());
    db.tx(move |tx| Box::pin(async move { users.set_password_hash_in(tx, &id, "hash", T1).await }))
        .await
        .expect("set password");
    assert_eq!(
        links
            .unlink_keeping_sign_in(&carol_links[1], &carol)
            .await
            .expect("unlink"),
        Unlink::Removed
    );

    // Sign-ins in progress are taken once.
    let preauth = PreauthRow {
        state_hash: vec![7; 32],
        binding_hash: vec![8; 32],
        provider_id: idp.id.clone(),
        purpose: PreauthPurpose::Link.as_str().to_owned(),
        user_id: Some(alice.clone()),
        session_hash: Some(vec![9; 32]),
        return_to: "/settings".to_owned(),
        created_at: T0.to_owned(),
        expires_at: T1.to_owned(),
    };
    links.insert_preauth(&preauth).await.expect("insert");
    let (first, second) = tokio::join!(links.take_preauth(&[7; 32]), links.take_preauth(&[7; 32]));
    let taken: Vec<_> = [first.expect("take"), second.expect("take")]
        .into_iter()
        .flatten()
        .collect();
    assert_eq!(taken, vec![preauth.clone()]);
    assert_eq!(links.take_preauth(&[7; 32]).await.expect("take"), None);
    assert_eq!(PreauthPurpose::parse("link"), Some(PreauthPurpose::Link));

    let mut stale = preauth.clone();
    stale.state_hash = vec![5; 32];
    links.insert_preauth(&stale).await.expect("insert");
    let mut live = preauth;
    live.state_hash = vec![6; 32];
    live.expires_at = T2.to_owned();
    links.insert_preauth(&live).await.expect("insert");
    assert_eq!(links.delete_expired_preauth(T1).await.expect("sweep"), 1);
    assert!(links.take_preauth(&[6; 32]).await.expect("take").is_some());
});
