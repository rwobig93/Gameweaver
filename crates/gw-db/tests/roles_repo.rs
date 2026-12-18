//! `RoleRepo` conformance and the migration of `users.is_admin` into the Admin role, on every
//! available backend.
#![allow(clippy::expect_used)]

#[path = "harness.rs"]
mod harness;

use gw_db::repo::roles::{
    ADMIN_ROLE_ID, OPERATOR_ROLE_ID, RoleRepo, RoleRow, SqlRoleRepo, USER_ROLE_ID, VIEWER_ROLE_ID,
};
use gw_db::repo::users::{SqlUserRepo, UserKind, UserRepo, UserRow};
use gw_db::{Db, DbError, new_id};
use harness::{Backend, TestDb};
use sqlx::AssertSqlSafe;

const T0: &str = "2026-01-01T00:00:00.000Z";
const T1: &str = "2026-01-01T01:00:00.000Z";

fn user(username: &str) -> UserRow {
    UserRow {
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
    }
}

async fn create_user(db: &Db, row: UserRow) {
    let repo = SqlUserRepo::new(db.clone());
    db.tx(move |tx| Box::pin(async move { repo.create_in(tx, &row).await }))
        .await
        .expect("create user");
}

async fn assign(db: &Db, user_id: &str, role_id: &str) -> Result<bool, DbError> {
    let (repo, user_id, role_id) = (
        SqlRoleRepo::new(db.clone()),
        user_id.to_owned(),
        role_id.to_owned(),
    );
    db.tx(move |tx| Box::pin(async move { repo.assign_in(tx, &user_id, &role_id, T0).await }))
        .await
}

repo_suite!(role_repo_suite, |db: Db| async move {
    let repo = SqlRoleRepo::new(db.clone());

    // The migration seeds four built-in roles, none requiring MFA, Admin with no stored verbs.
    let roles = repo.list().await.expect("list");
    let builtin: Vec<_> = roles
        .iter()
        .filter(|r| r.builtin)
        .map(|r| r.id.as_str())
        .collect();
    assert_eq!(builtin.len(), 4, "{roles:?}");
    for id in [
        ADMIN_ROLE_ID,
        OPERATOR_ROLE_ID,
        USER_ROLE_ID,
        VIEWER_ROLE_ID,
    ] {
        let role = repo.get(id).await.expect("builtin");
        assert!(role.builtin);
        assert!(!role.require_mfa, "{} must not require MFA", role.name);
    }
    assert_eq!(
        repo.verbs(ADMIN_ROLE_ID).await.expect("verbs"),
        Vec::<String>::new()
    );
    assert!(
        repo.verbs(OPERATOR_ROLE_ID)
            .await
            .expect("verbs")
            .contains(&"server.start".to_owned())
    );

    // Custom roles: create, unique names, versioned update, verbs replaced, delete.
    let custom = RoleRow {
        id: new_id(),
        name: "Moderators".into(),
        description: String::new(),
        builtin: false,
        require_mfa: false,
        version: 1,
        created_at: T0.into(),
        updated_at: T0.into(),
    };
    let (r, row) = (repo.clone(), custom.clone());
    db.tx(move |tx| {
        Box::pin(async move {
            r.create_in(tx, &row).await?;
            r.set_verbs_in(tx, &row.id, &["server.view".into(), "server.start".into()])
                .await
        })
    })
    .await
    .expect("create role");
    assert_eq!(repo.get(&custom.id).await.expect("get"), custom);
    let (r, dup) = (
        repo.clone(),
        RoleRow {
            id: new_id(),
            ..custom.clone()
        },
    );
    let dup = db
        .tx(move |tx| Box::pin(async move { r.create_in(tx, &dup).await }))
        .await;
    assert!(matches!(dup, Err(DbError::Conflict)));

    let updated = RoleRow {
        description: "keeps order".into(),
        require_mfa: true,
        updated_at: T1.into(),
        ..custom.clone()
    };
    let (r, row) = (repo.clone(), updated.clone());
    db.tx(move |tx| Box::pin(async move { r.update_in(tx, &row, 1).await }))
        .await
        .expect("update");
    let stored = repo.get(&custom.id).await.expect("get");
    assert_eq!(stored.version, 2);
    assert!(stored.require_mfa);
    let (r, row) = (repo.clone(), updated.clone());
    let stale = db
        .tx(move |tx| Box::pin(async move { r.update_in(tx, &row, 1).await }))
        .await;
    assert!(matches!(stale, Err(DbError::VersionConflict)));

    let (r, id) = (repo.clone(), custom.id.clone());
    db.tx(move |tx| {
        Box::pin(async move { r.set_verbs_in(tx, &id, &["server.stop".into()]).await })
    })
    .await
    .expect("set verbs");
    assert_eq!(
        repo.verbs(&custom.id).await.expect("verbs"),
        vec!["server.stop".to_owned()]
    );

    // Assignments, holders and the enabled-admin count.
    let alice = user("alice");
    let bob = user("bob");
    let mut robot = user("robot");
    robot.kind = UserKind::Service;
    robot.email = None;
    for u in [alice.clone(), bob.clone(), robot.clone()] {
        create_user(&db, u).await;
    }
    assert!(assign(&db, &alice.id, ADMIN_ROLE_ID).await.expect("assign"));
    assert!(!assign(&db, &alice.id, ADMIN_ROLE_ID).await.expect("again"));
    assert!(
        assign(&db, &robot.id, ADMIN_ROLE_ID)
            .await
            .expect("assign service")
    );
    assert!(
        assign(&db, &bob.id, &custom.id)
            .await
            .expect("assign custom")
    );
    assert!(matches!(
        assign(&db, "missing", USER_ROLE_ID).await,
        Err(DbError::Conflict)
    ));
    // Service accounts never count as admins that can recover the installation.
    assert_eq!(
        repo.count_enabled_holders(ADMIN_ROLE_ID)
            .await
            .expect("count"),
        1
    );
    let mut holders = vec![alice.id.clone(), robot.id.clone()];
    holders.sort();
    assert_eq!(repo.holders(ADMIN_ROLE_ID).await.expect("holders"), holders);
    let names: Vec<_> = repo
        .roles_of_user(&bob.id)
        .await
        .expect("roles of bob")
        .into_iter()
        .map(|r| r.name)
        .collect();
    assert_eq!(names, vec!["Moderators".to_owned()]);
    assert_eq!(
        repo.verbs_of_user(&bob.id).await.expect("verbs of bob"),
        vec!["server.stop".to_owned()]
    );

    let (r, users, id) = (repo.clone(), SqlUserRepo::new(db.clone()), alice.id.clone());
    let (count, holds) = db
        .tx(move |tx| {
            Box::pin(async move {
                r.lock_in(tx, ADMIN_ROLE_ID).await?;
                let before = r
                    .count_enabled_holders_except_in(tx, ADMIN_ROLE_ID, "none")
                    .await?;
                let except = r
                    .count_enabled_holders_except_in(tx, ADMIN_ROLE_ID, &id)
                    .await?;
                assert_eq!((before, except), (1, 0));
                users.set_disabled_in(tx, &id, true, T1).await?;
                let count = r.count_enabled_holders_in(tx, ADMIN_ROLE_ID).await?;
                let holds = r.holds_in(tx, &id, ADMIN_ROLE_ID).await?;
                Ok((count, holds))
            })
        })
        .await
        .expect("disable");
    assert_eq!((count, holds), (0, true));

    let (r, id) = (repo.clone(), bob.id.clone());
    let removed = db
        .tx(move |tx| Box::pin(async move { r.unassign_in(tx, &id, USER_ROLE_ID).await }))
        .await
        .expect("unassign");
    assert!(!removed, "bob never held User");

    // Built-in roles cannot be deleted; deleting a custom role drops its assignments.
    let r = repo.clone();
    let builtin_delete = db
        .tx(move |tx| Box::pin(async move { r.delete_in(tx, VIEWER_ROLE_ID).await }))
        .await;
    assert!(matches!(builtin_delete, Err(DbError::NotFound)));
    let (r, id) = (repo.clone(), custom.id.clone());
    db.tx(move |tx| Box::pin(async move { r.delete_in(tx, &id).await }))
        .await
        .expect("delete custom");
    assert_eq!(
        repo.roles_of_user(&bob.id).await.expect("roles"),
        Vec::new()
    );
    assert!(matches!(repo.get(&custom.id).await, Err(DbError::NotFound)));
});

/// Apply the migrations that precede the RBAC migration, insert accounts carrying the old
/// `is_admin` flag, then migrate the rest.
async fn legacy_admin_migrates(test: TestDb) {
    let db = test.db.clone();
    let dir = match test.backend {
        Backend::Sqlite => "migrations/sqlite",
        Backend::Postgres => "migrations/postgres",
    };
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(dir);
    let mut migrator = sqlx::migrate::Migrator::new(path).await.expect("migrator");
    let before: Vec<_> = migrator
        .iter()
        .filter(|m| m.version <= 20_261_217_130_000)
        .cloned()
        .collect();
    migrator.migrations = before.into();

    let insert = "INSERT INTO users (id, username, email, display_name, kind, is_admin, disabled, created_at, updated_at) VALUES ($1, $2, $3, $2, 'user', $4, $5, $6, $6)";
    let rows = [
        ("root", true, false),
        ("member", false, false),
        ("gone", true, true),
    ];
    let mut ids = Vec::new();
    match &db {
        Db::Sqlite(p) => {
            migrator.run(&p.writer).await.expect("old migrations");
            for (name, admin, disabled) in rows {
                let id = new_id();
                sqlx::query(insert)
                    .bind(&id)
                    .bind(name)
                    .bind(format!("{name}@example.com"))
                    .bind(admin)
                    .bind(disabled)
                    .bind(T0)
                    .execute(&p.writer)
                    .await
                    .expect("legacy user");
                ids.push(id);
            }
        }
        Db::Postgres(p) => {
            let create = format!("CREATE SCHEMA \"{}\"", p.schema);
            sqlx::query(AssertSqlSafe(create))
                .execute(&p.pool)
                .await
                .expect("schema");
            migrator.run(&p.pool).await.expect("old migrations");
            for (name, admin, disabled) in rows {
                let id = new_id();
                sqlx::query(insert)
                    .bind(&id)
                    .bind(name)
                    .bind(format!("{name}@example.com"))
                    .bind(admin)
                    .bind(disabled)
                    .bind(T0)
                    .execute(&p.pool)
                    .await
                    .expect("legacy user");
                ids.push(id);
            }
        }
    }
    db.migrate().await.expect("rbac migration");

    let roles = SqlRoleRepo::new(db.clone());
    let mut holders = vec![ids[0].clone(), ids[2].clone()];
    holders.sort();
    assert_eq!(
        roles.holders(ADMIN_ROLE_ID).await.expect("holders"),
        holders
    );
    assert_eq!(
        roles
            .count_enabled_holders(ADMIN_ROLE_ID)
            .await
            .expect("count"),
        1
    );
    // The flag column is gone on both dialects; reading users still works.
    let users = SqlUserRepo::new(db.clone());
    assert_eq!(users.get(&ids[1]).await.expect("member").username, "member");
    let probe = "SELECT is_admin FROM users";
    let gone = match &db {
        Db::Sqlite(p) => sqlx::query(probe).fetch_all(&p.reader).await.is_err(),
        Db::Postgres(p) => sqlx::query(probe).fetch_all(&p.pool).await.is_err(),
    };
    assert!(gone, "users.is_admin must be dropped");
    test.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn is_admin_flag_becomes_the_admin_role() {
    legacy_admin_migrates(TestDb::sqlite_unmigrated().await).await;
    if let Some(pg) = TestDb::postgres_unmigrated().await {
        legacy_admin_migrates(pg).await;
    }
}
