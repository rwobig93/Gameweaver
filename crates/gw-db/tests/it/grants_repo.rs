//! `GrantRepo` conformance on every available backend.
#![allow(clippy::expect_used)]

use gw_db::repo::grants::{
    ADMIN_LEVEL, GLOBAL_SCOPE, GrantPrincipal, GrantRepo, GrantRow, NamedGrantRow, SqlGrantRepo,
};
use gw_db::repo::roles::{RoleRepo, SqlRoleRepo, VIEWER_ROLE_ID};
use gw_db::repo::users::{SqlUserRepo, UserKind, UserRepo, UserRow};
use gw_db::{Db, DbError, new_id};

const T0: &str = "2026-01-01T00:00:00.000Z";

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

fn grant(principal: GrantPrincipal, permission: &str, scope: (&str, &str)) -> GrantRow {
    GrantRow {
        id: new_id(),
        principal,
        permission: permission.to_owned(),
        scope_type: scope.0.to_owned(),
        scope_id: scope.1.to_owned(),
        owner: false,
        created_by: Some("local-cli".into()),
        created_at: T0.to_owned(),
    }
}

async fn insert(db: &Db, row: GrantRow) -> Result<(), DbError> {
    let repo = SqlGrantRepo::new(db.clone());
    db.tx(move |tx| Box::pin(async move { repo.create_in(tx, &row).await }))
        .await
}

async fn set_owner(db: &Db, row: GrantRow) -> Result<(), DbError> {
    let repo = SqlGrantRepo::new(db.clone());
    db.tx(move |tx| Box::pin(async move { repo.set_owner_in(tx, &row).await }))
        .await
}

repo_suite!(grant_repo_suite, |db: Db| async move {
    let repo = SqlGrantRepo::new(db.clone());
    let alice = create_user(&db, "alice").await;
    let bob = create_user(&db, "bob").await;
    let roles = SqlRoleRepo::new(db.clone());
    let (r, id) = (roles.clone(), bob.clone());
    db.tx(move |tx| Box::pin(async move { r.assign_in(tx, &id, VIEWER_ROLE_ID, T0).await }))
        .await
        .expect("assign");

    let server = ("server", "s-1");
    let direct = grant(GrantPrincipal::User(alice.clone()), "level:view", server);
    insert(&db, direct.clone()).await.expect("insert");
    assert_eq!(repo.get(&direct.id).await.expect("get"), direct);
    assert!(matches!(repo.get("missing").await, Err(DbError::NotFound)));

    // The same grant twice conflicts; so do unknown principals and malformed scopes.
    let again = GrantRow {
        id: new_id(),
        ..direct.clone()
    };
    assert!(matches!(insert(&db, again).await, Err(DbError::Conflict)));
    let unknown = grant(
        GrantPrincipal::User("missing".into()),
        "server.view",
        server,
    );
    assert!(matches!(insert(&db, unknown).await, Err(DbError::Conflict)));
    let global_with_id = grant(
        GrantPrincipal::User(alice.clone()),
        "server.view",
        (GLOBAL_SCOPE, "x"),
    );
    assert!(matches!(
        insert(&db, global_with_id).await,
        Err(DbError::Conflict)
    ));
    let global_level = grant(
        GrantPrincipal::User(alice.clone()),
        "level:view",
        (GLOBAL_SCOPE, ""),
    );
    assert!(matches!(
        insert(&db, global_level).await,
        Err(DbError::Conflict)
    ));
    let mut role_owner = grant(
        GrantPrincipal::Role(VIEWER_ROLE_ID.into()),
        ADMIN_LEVEL,
        server,
    );
    role_owner.owner = true;
    assert!(matches!(
        insert(&db, role_owner).await,
        Err(DbError::Conflict)
    ));

    // Role grants reach every holder.
    let via_role = grant(
        GrantPrincipal::Role(VIEWER_ROLE_ID.into()),
        "server.start",
        server,
    );
    insert(&db, via_role.clone()).await.expect("role grant");
    let global = grant(
        GrantPrincipal::User(bob.clone()),
        "audit.read",
        (GLOBAL_SCOPE, ""),
    );
    insert(&db, global.clone()).await.expect("global grant");
    let mut bobs: Vec<_> = repo
        .for_user(&bob)
        .await
        .expect("for bob")
        .into_iter()
        .map(|g| g.id)
        .collect();
    bobs.sort();
    let mut expected = vec![via_role.id.clone(), global.id.clone()];
    expected.sort();
    assert_eq!(bobs, expected);
    assert_eq!(
        repo.for_principal(&GrantPrincipal::Role(VIEWER_ROLE_ID.into()))
            .await
            .expect("for role"),
        vec![via_role.clone()]
    );
    assert_eq!(
        repo.for_scope("server", "s-1").await.expect("scope").len(),
        2
    );
    let listed = repo
        .named_for_scope("server", "s-1")
        .await
        .expect("named scope");
    let mut names: Vec<_> = listed
        .iter()
        .map(|row| (row.grant.id.clone(), row.principal_name.clone()))
        .collect();
    names.sort();
    let mut expected_names = vec![
        (direct.id.clone(), Some("alice".to_owned())),
        (via_role.id.clone(), Some("Viewer".to_owned())),
    ];
    expected_names.sort();
    assert_eq!(names, expected_names);
    assert_eq!(
        repo.named_for_principal(&GrantPrincipal::Role(VIEWER_ROLE_ID.into()))
            .await
            .expect("named role"),
        vec![NamedGrantRow {
            grant: via_role.clone(),
            principal_name: Some("Viewer".to_owned()),
        }]
    );
    let bobs_own = repo
        .named_for_principal(&GrantPrincipal::User(bob.clone()))
        .await
        .expect("named user");
    assert_eq!(bobs_own.len(), 1);
    assert_eq!(bobs_own[0].principal_name.as_deref(), Some("bob"));

    // Ownership: one owner row per entity; a transfer replaces it.
    let mut owned = grant(GrantPrincipal::User(alice.clone()), ADMIN_LEVEL, server);
    owned.owner = true;
    set_owner(&db, owned.clone()).await.expect("owner");
    assert_eq!(
        repo.owner_of("server", "s-1").await.expect("owner"),
        Some(alice.clone())
    );
    let mut second = grant(GrantPrincipal::User(bob.clone()), ADMIN_LEVEL, server);
    second.owner = true;
    let duplicate_owner = GrantRow {
        principal: GrantPrincipal::User(bob.clone()),
        ..owned.clone()
    };
    let duplicate_owner = GrantRow {
        id: new_id(),
        ..duplicate_owner
    };
    assert!(matches!(
        insert(&db, duplicate_owner).await,
        Err(DbError::Conflict)
    ));
    set_owner(&db, second).await.expect("transfer");
    let inside = repo.clone();
    assert_eq!(
        db.tx(move |tx| Box::pin(async move { inside.owner_of_in(tx, "server", "s-1").await }))
            .await
            .expect("owner inside a transaction"),
        Some(bob.clone())
    );
    assert_eq!(
        repo.owner_of("server", "s-1").await.expect("owner"),
        Some(bob.clone())
    );
    assert!(matches!(repo.get(&owned.id).await, Err(DbError::NotFound)));
    assert_eq!(repo.owner_of("server", "s-2").await.expect("none"), None);

    let (r, id) = (repo.clone(), direct.id.clone());
    db.tx(move |tx| Box::pin(async move { r.delete_in(tx, &id).await }))
        .await
        .expect("delete");
    let r = repo.clone();
    let missing = db
        .tx(move |tx| Box::pin(async move { r.delete_in(tx, "missing").await }))
        .await;
    assert!(matches!(missing, Err(DbError::NotFound)));
    let r = repo.clone();
    let deleted = db
        .tx(move |tx| Box::pin(async move { r.delete_scope_in(tx, "server", "s-1").await }))
        .await
        .expect("delete scope");
    assert_eq!(deleted, 2);
    assert_eq!(
        roles.holders(VIEWER_ROLE_ID).await.expect("holders"),
        vec![bob.clone()]
    );
});
