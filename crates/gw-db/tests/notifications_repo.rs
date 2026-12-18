//! `NotificationRepo` conformance on every available backend.
#![allow(clippy::expect_used)]

#[path = "harness.rs"]
mod harness;

use gw_db::repo::notifications::{NotificationRepo, NotificationRow, SqlNotificationRepo};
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

fn row(user_id: &str, title: &str, created_at: &str) -> NotificationRow {
    NotificationRow {
        id: new_id(),
        user_id: user_id.to_owned(),
        level: "info".into(),
        title: title.to_owned(),
        body: String::new(),
        link: None,
        created_at: created_at.to_owned(),
        read_at: None,
    }
}

repo_suite!(notification_repo_suite, |db: Db| async move {
    let repo = SqlNotificationRepo::new(db.clone());
    let alice = create_user(&db, "alice").await;
    let bob = create_user(&db, "bob").await;

    // Ids are time-ordered, so insertion order is the listing order, newest first.
    let mut ids = Vec::new();
    for n in 0..5 {
        let mut item = row(&alice, &format!("n{n}"), T0);
        item.link = Some(format!("/servers/{n}"));
        item.body = "body".into();
        repo.insert(&item).await.expect("insert");
        ids.push(item.id);
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    repo.insert(&row(&bob, "bob's", T0)).await.expect("insert");

    let all = repo
        .list_for_user(&alice, false, None, 50)
        .await
        .expect("list");
    let titles: Vec<_> = all.iter().map(|r| r.title.as_str()).collect();
    assert_eq!(titles, ["n4", "n3", "n2", "n1", "n0"]);
    assert_eq!(all[0].link.as_deref(), Some("/servers/4"));
    assert!(all.iter().all(|r| r.user_id == alice));

    // Paging by cursor.
    let page = repo
        .list_for_user(&alice, false, None, 2)
        .await
        .expect("page");
    assert_eq!(page.len(), 2);
    let next = repo
        .list_for_user(&alice, false, Some(&page[1].id), 2)
        .await
        .expect("next page");
    let titles: Vec<_> = next.iter().map(|r| r.title.as_str()).collect();
    assert_eq!(titles, ["n2", "n1"]);

    // Read state.
    assert_eq!(repo.count_unread(&alice).await.expect("count"), 5);
    assert!(repo.mark_read(&alice, &ids[0], T1).await.expect("read"));
    assert!(
        repo.mark_read(&alice, &ids[0], T2)
            .await
            .expect("read again")
    );
    let first = repo
        .list_for_user(&alice, false, None, 50)
        .await
        .expect("list");
    let first = first.iter().find(|r| r.id == ids[0]).expect("row");
    assert_eq!(
        first.read_at.as_deref(),
        Some(T1),
        "the first read time stays"
    );
    assert_eq!(repo.count_unread(&alice).await.expect("count"), 4);
    let unread = repo
        .list_for_user(&alice, true, None, 50)
        .await
        .expect("unread");
    assert_eq!(unread.len(), 4);
    assert!(unread.iter().all(|r| r.read_at.is_none()));
    let unread_next = repo
        .list_for_user(&alice, true, Some(&unread[0].id), 50)
        .await
        .expect("unread before");
    assert_eq!(unread_next.len(), 3);

    // Another user's notification is not addressable.
    assert!(
        !repo
            .mark_read(&bob, &ids[1], T1)
            .await
            .expect("foreign read")
    );
    assert!(
        !repo
            .mark_read(&alice, "missing", T1)
            .await
            .expect("unknown read")
    );
    assert_eq!(repo.count_unread(&alice).await.expect("count"), 4);

    assert_eq!(repo.mark_all_read(&alice, T2).await.expect("read all"), 4);
    assert_eq!(repo.mark_all_read(&alice, T2).await.expect("read all"), 0);
    assert_eq!(repo.count_unread(&alice).await.expect("count"), 0);
    assert_eq!(repo.count_unread(&bob).await.expect("count"), 1);

    // Retention.
    let mut old = row(&bob, "old", "2025-01-01T00:00:00.000Z");
    old.level = "error".into();
    repo.insert(&old).await.expect("insert old");
    assert_eq!(
        repo.delete_created_before("2025-06-01T00:00:00.000Z")
            .await
            .expect("purge"),
        1
    );
    assert_eq!(repo.delete_created_before(T0).await.expect("purge"), 0);

    // Constraints.
    let mut bad_level = row(&bob, "x", T0);
    bad_level.level = "fatal".into();
    assert!(matches!(
        repo.insert(&bad_level).await,
        Err(DbError::Conflict)
    ));
    let no_user = row("missing", "x", T0);
    assert!(matches!(
        repo.insert(&no_user).await,
        Err(DbError::Conflict)
    ));
    assert!(matches!(
        repo.insert(&row(&bob, "", T0)).await,
        Err(DbError::Conflict)
    ));

    // Deleting the account removes its notifications.
    match &db {
        Db::Sqlite(p) => sqlx::query("DELETE FROM users WHERE id = ?")
            .bind(&bob)
            .execute(&p.writer)
            .await
            .expect("delete user")
            .rows_affected(),
        Db::Postgres(p) => sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(&bob)
            .execute(&p.pool)
            .await
            .expect("delete user")
            .rows_affected(),
    };
    let remaining = repo
        .list_for_user(&bob, false, None, 50)
        .await
        .expect("list");
    assert_eq!(remaining, Vec::new());
});
