//! `ApiTokenRepo` conformance on every available backend.
#![allow(clippy::expect_used)]

use gw_db::repo::api_tokens::{ApiTokenRepo, ApiTokenRow, SqlApiTokenRepo};
use gw_db::repo::users::{SqlUserRepo, UserKind, UserRepo, UserRow};
use gw_db::{Db, DbError, new_id};

const T0: &str = "2026-01-01T00:00:00.000Z";
const T1: &str = "2026-01-01T01:00:00.000Z";
const T2: &str = "2026-01-01T02:00:00.000Z";
const T9: &str = "2026-04-01T00:00:00.000Z";

async fn create_user(db: &Db, username: &str, kind: UserKind) -> String {
    let row = UserRow {
        id: new_id(),
        username: username.to_owned(),
        email: (kind == UserKind::User).then(|| format!("{username}@example.com")),
        email_verified_at: None,
        display_name: username.to_owned(),
        kind,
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

fn token(id: &str, user_id: &str, marker: u8, created_at: &str) -> ApiTokenRow {
    ApiTokenRow {
        id: id.to_owned(),
        user_id: user_id.to_owned(),
        name: format!("token {id}"),
        token_hash: vec![marker; 32],
        scopes: vec!["server.start".into(), "server.view".into()],
        created_by: Some(user_id.to_owned()),
        created_at: created_at.to_owned(),
        expires_at: T9.to_owned(),
        last_used_at: None,
        last_used_ip: None,
        revoked_at: None,
    }
}

async fn create(db: &Db, row: &ApiTokenRow) -> Result<(), DbError> {
    let (repo, row) = (SqlApiTokenRepo::new(db.clone()), row.clone());
    db.tx(move |tx| Box::pin(async move { repo.create_in(tx, &row).await }))
        .await
}

repo_suite!(api_token_repo_suite, |db: Db| async move {
    let repo = SqlApiTokenRepo::new(db.clone());
    let alice = create_user(&db, "alice", UserKind::User).await;
    let bot = create_user(&db, "bot", UserKind::Service).await;
    create_user(&db, "another-bot", UserKind::Service).await;

    let first = token("AAAAAAA1", &alice, 1, T0);
    create(&db, &first).await.expect("create");
    assert_eq!(
        repo.get("AAAAAAA1").await.expect("get"),
        Some(first.clone())
    );
    assert_eq!(repo.get("ZZZZZZZZ").await.expect("get none"), None);

    // The id and the hash are unique, ids are 8 characters, hashes 32 bytes, owners exist.
    assert!(matches!(create(&db, &first).await, Err(DbError::Conflict)));
    assert!(matches!(
        create(&db, &token("AAAAAAA2", &alice, 1, T0)).await,
        Err(DbError::Conflict)
    ));
    assert!(matches!(
        create(&db, &token("SHORT", &alice, 3, T0)).await,
        Err(DbError::Conflict)
    ));
    let mut short_hash = token("AAAAAAA3", &alice, 4, T0);
    short_hash.token_hash = vec![4; 16];
    assert!(matches!(
        create(&db, &short_hash).await,
        Err(DbError::Conflict)
    ));
    assert!(matches!(
        create(&db, &token("AAAAAAA4", "missing", 5, T0)).await,
        Err(DbError::Conflict)
    ));
    // A failed insert leaves no scopes behind.
    assert_eq!(repo.get("AAAAAAA2").await.expect("get"), None);

    let second = token("BBBBBBB1", &alice, 6, T1);
    create(&db, &second).await.expect("create second");
    let bots = token("CCCCCCC1", &bot, 7, T0);
    create(&db, &bots).await.expect("create bot token");
    let listed = repo.list_for_user(&alice).await.expect("list");
    assert_eq!(listed, vec![second.clone(), first.clone()]);
    assert_eq!(repo.count_active(&alice, T2).await.expect("count"), 2);
    assert_eq!(repo.count_active(&alice, T9).await.expect("count"), 0);

    // touch only writes when the stored use is older than the cut-off.
    assert!(
        repo.touch("AAAAAAA1", T1, "192.0.2.7", T1)
            .await
            .expect("touch")
    );
    assert!(
        !repo
            .touch("AAAAAAA1", T2, "192.0.2.8", T1)
            .await
            .expect("touch")
    );
    let touched = repo.get("AAAAAAA1").await.expect("get").expect("row");
    assert_eq!(touched.last_used_at.as_deref(), Some(T1));
    assert_eq!(touched.last_used_ip.as_deref(), Some("192.0.2.7"));

    // Revocation is scoped to the owner and happens once.
    let (r, owner, other) = (repo.clone(), alice.clone(), bot.clone());
    let (by_other, by_owner, again) = db
        .tx(move |tx| {
            Box::pin(async move {
                let a = r.revoke_in(tx, &other, "AAAAAAA1", T2).await?;
                let b = r.revoke_in(tx, &owner, "AAAAAAA1", T2).await?;
                let c = r.revoke_in(tx, &owner, "AAAAAAA1", T2).await?;
                Ok((a, b, c))
            })
        })
        .await
        .expect("revoke");
    assert!(!by_other && by_owner && !again);
    assert_eq!(
        repo.get("AAAAAAA1")
            .await
            .expect("get")
            .expect("row")
            .revoked_at
            .as_deref(),
        Some(T2)
    );
    assert_eq!(repo.count_active(&alice, T2).await.expect("count"), 1);

    let (r, owner) = (repo.clone(), alice.clone());
    let revoked = db
        .tx(move |tx| Box::pin(async move { r.revoke_for_user_in(tx, &owner, T2).await }))
        .await
        .expect("revoke all");
    assert_eq!(revoked, 1);
    assert_eq!(repo.count_active(&alice, T0).await.expect("count"), 0);
    assert_eq!(repo.count_active(&bot, T0).await.expect("count"), 1);

    let services = repo.service_accounts().await.expect("service accounts");
    let names: Vec<_> = services.iter().map(|u| u.username.as_str()).collect();
    assert_eq!(names, ["another-bot", "bot"]);
    assert!(services.iter().all(|u| u.kind == UserKind::Service));
});

repo_suite!(only_long_ended_tokens_are_deleted, |db: Db| async move {
    let repo = SqlApiTokenRepo::new(db.clone());
    let alice = create_user(&db, "alice", UserKind::User).await;
    // The cut-off is T1: T0 is older, T2 newer.
    let cases: [(&str, &str, Option<&str>, bool); 7] = [
        ("WORKING1", T9, None, true),
        ("EXPIRED0", T0, None, false),
        ("EXPIREDC", T1, None, true),
        ("EXPIRED2", T2, None, true),
        ("REVOKED0", T9, Some(T0), false),
        ("REVOKEDC", T9, Some(T1), true),
        ("REVOKED2", T9, Some(T2), true),
    ];
    for (marker, (id, expires_at, revoked_at, _)) in (1u8..).zip(cases) {
        let mut row = token(id, &alice, marker, T0);
        row.expires_at = expires_at.to_owned();
        row.revoked_at = revoked_at.map(str::to_owned);
        create(&db, &row).await.expect("create");
    }

    assert_eq!(repo.delete_ended(T1).await.expect("delete"), 2);
    for (id, _, _, kept) in cases {
        assert_eq!(repo.get(id).await.expect("get").is_some(), kept, "{id}");
    }
    // The scopes went too, so the id is free again.
    create(&db, &token("EXPIRED0", &alice, 9, T0))
        .await
        .expect("create again");
});
