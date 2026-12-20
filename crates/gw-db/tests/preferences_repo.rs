//! `PreferenceRepo` conformance on every available backend.
#![allow(clippy::expect_used)]

#[path = "harness.rs"]
mod harness;

use gw_db::repo::preferences::{AvatarRow, PreferenceRepo, SqlPreferenceRepo};
use gw_db::repo::users::{SqlUserRepo, UserKind, UserRepo, UserRow};
use gw_db::{Db, DbError, new_id};

const T0: &str = "2026-01-01T00:00:00.000Z";

async fn user(db: &Db) -> String {
    let id = new_id();
    let row = UserRow {
        id: id.clone(),
        username: format!("u{}", &id[24..]),
        email: Some(format!("{}@example.com", &id[24..])),
        email_verified_at: None,
        display_name: "User".into(),
        kind: UserKind::User,
        disabled: false,
        password_hash: None,
        created_at: T0.to_owned(),
        updated_at: T0.to_owned(),
    };
    let repo = SqlUserRepo::new(db.clone());
    db.tx(move |tx| Box::pin(async move { repo.create_in(tx, &row).await }))
        .await
        .expect("user");
    id
}

repo_suite!(preference_repo_suite, |db: Db| async move {
    let repo = SqlPreferenceRepo::new(db.clone());
    let id = user(&db).await;

    assert_eq!(repo.get(&id).await.expect("get"), None);
    repo.put(&id, "{\"theme\":\"dark\"}", T0)
        .await
        .expect("put");
    repo.put(&id, "{\"theme\":\"light\"}", T0)
        .await
        .expect("replace");
    assert_eq!(
        repo.get(&id).await.expect("get").as_deref(),
        Some("{\"theme\":\"light\"}")
    );
    assert!(matches!(
        repo.put("missing", "{}", T0).await,
        Err(DbError::Conflict)
    ));

    assert!(repo.avatar(&id).await.expect("avatar").is_none());
    let avatar = AvatarRow {
        content_type: "image/png".into(),
        bytes: vec![1, 2, 3, 0, 255],
        etag: "\"abc\"".into(),
        updated_at: T0.into(),
    };
    repo.put_avatar(&id, &avatar).await.expect("put avatar");
    assert_eq!(
        repo.avatar(&id).await.expect("avatar"),
        Some(avatar.clone())
    );
    assert_eq!(
        repo.avatar_etag(&id).await.expect("etag").as_deref(),
        Some("\"abc\"")
    );
    assert!(repo.delete_avatar(&id).await.expect("delete"));
    assert!(!repo.delete_avatar(&id).await.expect("delete again"));
    assert!(matches!(
        repo.put_avatar("missing", &avatar).await,
        Err(DbError::Conflict)
    ));
});
