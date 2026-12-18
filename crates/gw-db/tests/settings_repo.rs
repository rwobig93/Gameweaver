//! `SettingRepo` conformance on every available backend.
#![allow(clippy::expect_used)]

#[path = "harness.rs"]
mod harness;

use gw_db::repo::settings::{SettingRepo, SettingRow, SettingsStamp, SqlSettingRepo};
use gw_db::repo::users::{SqlUserRepo, UserKind, UserRepo, UserRow};
use gw_db::{Db, DbError, new_id};

const T0: &str = "2026-01-01T00:00:00.000Z";
const T1: &str = "2026-01-02T00:00:00.000Z";

fn plain(key: &str, json: &str, by: Option<&str>, at: &str) -> SettingRow {
    SettingRow {
        key: key.to_owned(),
        value_json: Some(json.to_owned()),
        secret_id: None,
        version: 1,
        updated_by: by.map(str::to_owned),
        updated_at: at.to_owned(),
    }
}

async fn in_tx<T: Send + 'static>(
    db: &Db,
    repo: SqlSettingRepo,
    f: impl FnOnce(SqlSettingRepo, &mut gw_db::Tx) -> gw_db::TxFuture<'_, T> + Send + 'static,
) -> Result<T, DbError> {
    db.tx(move |tx| f(repo, tx)).await
}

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

repo_suite!(setting_repo_suite, |db: Db| async move {
    let repo = SqlSettingRepo::new(db.clone());
    assert_eq!(repo.list().await.expect("list").len(), 0);
    assert_eq!(
        repo.stamp().await.expect("stamp"),
        SettingsStamp {
            rows: 0,
            versions: 0
        }
    );

    let user = create_user(&db, "setter").await;
    let first = plain("a.one", "true", Some(&user), T0);
    let other = plain("b.two", "[\"x\"]", None, T0);
    let (a, b) = (first.clone(), other.clone());
    in_tx(&db, repo.clone(), move |repo, tx| {
        Box::pin(async move {
            repo.upsert_in(tx, &a).await?;
            repo.upsert_in(tx, &b).await
        })
    })
    .await
    .expect("insert");
    let listed = repo.list().await.expect("list");
    assert_eq!(listed, vec![first.clone(), other.clone()]);
    assert_eq!(
        repo.stamp().await.expect("stamp"),
        SettingsStamp {
            rows: 2,
            versions: 2
        }
    );

    // Replacing a value keeps the key, raises the version and moves the stamp.
    let changed = plain("a.one", "false", None, T1);
    let c = changed.clone();
    in_tx(&db, repo.clone(), move |repo, tx| {
        Box::pin(async move { repo.upsert_in(tx, &c).await })
    })
    .await
    .expect("replace");
    let stored = repo.list().await.expect("list").remove(0);
    assert_eq!(
        (
            stored.value_json.as_deref(),
            stored.version,
            stored.updated_by,
            stored.updated_at.as_str()
        ),
        (Some("false"), 2, None, T1)
    );
    assert_eq!(repo.stamp().await.expect("stamp").versions, 3);

    // A write that fails rolls the whole batch back.
    let (good, bad) = (
        plain("c.three", "1", None, T1),
        plain("d.four", "1", None, T1),
    );
    let result = in_tx(&db, repo.clone(), move |repo, tx| {
        Box::pin(async move {
            repo.upsert_in(tx, &good).await?;
            let mut bad = bad;
            bad.value_json = None;
            repo.upsert_in(tx, &bad).await
        })
    })
    .await;
    assert!(
        result.is_err(),
        "a row with neither value nor secret is refused"
    );
    assert_eq!(repo.list().await.expect("list").len(), 2);

    // Deleting reports whether the key existed.
    let removed = in_tx(&db, repo.clone(), |repo, tx| {
        Box::pin(async move {
            let first = repo.delete_in(tx, "a.one").await?;
            let second = repo.delete_in(tx, "a.one").await?;
            let seen = repo.get_in(tx, "b.two").await?;
            Ok((first, second, seen.is_some()))
        })
    })
    .await
    .expect("delete");
    assert_eq!(removed, (true, false, true));
    assert_eq!(repo.list().await.expect("list").len(), 1);
});

repo_suite!(
    a_sealed_setting_needs_an_existing_secret,
    |db: Db| async move {
        let repo = SqlSettingRepo::new(db.clone());
        let row = SettingRow {
            key: "s.sealed".into(),
            value_json: None,
            secret_id: Some(new_id()),
            version: 1,
            updated_by: None,
            updated_at: T0.to_owned(),
        };
        let result = in_tx(&db, repo, move |repo, tx| {
            Box::pin(async move { repo.upsert_in(tx, &row).await })
        })
        .await;
        assert!(matches!(result, Err(DbError::Conflict)), "{result:?}");
    }
);
