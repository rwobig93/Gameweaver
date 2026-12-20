//! `IpRuleRepo` conformance on every available backend.
#![allow(clippy::expect_used)]

#[path = "harness.rs"]
mod harness;

use gw_db::repo::ip_rules::{
    ACTION_ALLOW, ACTION_DENY, IpRuleRepo, IpRuleRow, SOURCE_AUTO, SOURCE_MANUAL, SqlIpRuleRepo,
};
use gw_db::repo::users::{SqlUserRepo, UserKind, UserRepo, UserRow};
use gw_db::{Db, DbError, new_id};

const T0: &str = "2026-01-01T00:00:00.000Z";
const T1: &str = "2026-01-01T01:00:00.000Z";
const T2: &str = "2026-01-01T02:00:00.000Z";

async fn user(db: &Db) -> UserRow {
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
    let (repo, insert) = (SqlUserRepo::new(db.clone()), row.clone());
    db.tx(move |tx| Box::pin(async move { repo.create_in(tx, &insert).await }))
        .await
        .expect("user");
    row
}

fn rule(cidr: &str, action: &str, source: &str, expires_at: Option<&str>) -> IpRuleRow {
    IpRuleRow {
        id: new_id(),
        cidr: cidr.to_owned(),
        action: action.to_owned(),
        source: source.to_owned(),
        reason: String::new(),
        expires_at: expires_at.map(str::to_owned),
        created_by: None,
        created_at: T0.to_owned(),
        hits: 0,
    }
}

async fn insert(db: &Db, row: &IpRuleRow) -> Result<(), DbError> {
    let (repo, row) = (SqlIpRuleRepo::new(db.clone()), row.clone());
    db.tx(move |tx| Box::pin(async move { repo.insert_in(tx, &row).await }))
        .await
}

repo_suite!(ip_rule_repo_suite, |db: Db| async move {
    let repo = SqlIpRuleRepo::new(db.clone());
    let admin = user(&db).await;

    let mut allow = rule("192.0.2.0/24", ACTION_ALLOW, SOURCE_MANUAL, None);
    allow.created_by = Some(admin.id.clone());
    allow.reason = "office".into();
    insert(&db, &allow).await.expect("insert allow");
    let deny = rule("192.0.2.0/24", ACTION_DENY, SOURCE_MANUAL, Some(T1));
    insert(&db, &deny)
        .await
        .expect("same network, other action");
    assert!(matches!(
        insert(
            &db,
            &rule("192.0.2.0/24", ACTION_ALLOW, SOURCE_MANUAL, None)
        )
        .await,
        Err(DbError::Conflict)
    ));
    // Automatic rules are always temporary denies.
    assert!(matches!(
        insert(
            &db,
            &rule("198.51.100.1/32", ACTION_ALLOW, SOURCE_AUTO, Some(T1))
        )
        .await,
        Err(DbError::Conflict)
    ));
    assert!(matches!(
        insert(
            &db,
            &rule("198.51.100.1/32", ACTION_DENY, SOURCE_AUTO, None)
        )
        .await,
        Err(DbError::Conflict)
    ));

    let listed = repo.list().await.expect("list");
    assert_eq!(listed.len(), 2);
    let entry = listed
        .iter()
        .find(|e| e.rule.id == allow.id)
        .expect("allow");
    assert_eq!(entry.rule, allow);
    assert_eq!(
        entry.created_by_name.as_deref(),
        Some(admin.username.as_str())
    );
    assert_eq!(repo.get(&deny.id).await.expect("get"), Some(deny.clone()));
    assert_eq!(repo.get("missing").await.expect("get"), None);
    assert_eq!(
        repo.find("192.0.2.0/24", ACTION_DENY).await.expect("find"),
        Some(deny.clone())
    );

    // An automatic block restarts on the same row and never replaces a manual rule.
    let auto = rule("203.0.113.7/32", ACTION_DENY, SOURCE_AUTO, Some(T1));
    assert!(repo.upsert_auto(&auto).await.expect("auto"));
    let mut again = rule("203.0.113.7/32", ACTION_DENY, SOURCE_AUTO, Some(T2));
    again.created_at = T1.to_owned();
    again.reason = "again".into();
    assert!(repo.upsert_auto(&again).await.expect("auto again"));
    let stored = repo
        .find("203.0.113.7/32", ACTION_DENY)
        .await
        .expect("find")
        .expect("auto row");
    assert_eq!(stored.id, auto.id);
    assert_eq!(stored.expires_at.as_deref(), Some(T2));
    assert_eq!(stored.created_at, T1);
    assert_eq!(stored.reason, "again");
    assert!(
        !repo
            .upsert_auto(&rule("192.0.2.0/24", ACTION_DENY, SOURCE_AUTO, Some(T2)))
            .await
            .expect("over manual")
    );
    assert_eq!(
        repo.find("192.0.2.0/24", ACTION_DENY)
            .await
            .expect("find")
            .expect("manual")
            .source,
        SOURCE_MANUAL
    );
    assert_eq!(repo.count(SOURCE_AUTO).await.expect("count"), 1);
    assert_eq!(repo.count(SOURCE_MANUAL).await.expect("count"), 2);

    repo.add_hits(&[(allow.id.clone(), 3), ("missing".into(), 1)])
        .await
        .expect("hits");
    repo.add_hits(&[(allow.id.clone(), 2)]).await.expect("hits");
    assert_eq!(
        repo.get(&allow.id).await.expect("get").expect("row").hits,
        5
    );

    // The manual deny expired at T1 and the automatic rule at T2.
    assert_eq!(repo.purge_expired(T2, T1).await.expect("purge"), 1);
    assert!(repo.get(&deny.id).await.expect("get").is_none());
    assert_eq!(repo.count(SOURCE_AUTO).await.expect("count"), 1);

    let (tx_repo, id) = (repo.clone(), allow.id.clone());
    let deleted = db
        .tx(move |tx| Box::pin(async move { tx_repo.delete_in(tx, &id).await }))
        .await
        .expect("delete");
    assert!(deleted);
    insert(
        &db,
        &rule("2001:db8::/64", ACTION_DENY, SOURCE_MANUAL, None),
    )
    .await
    .expect("v6");
    assert_eq!(repo.delete_all(true).await.expect("clear auto"), 1);
    assert_eq!(repo.count(SOURCE_MANUAL).await.expect("count"), 1);
    assert_eq!(repo.delete_all(false).await.expect("clear"), 1);
    assert_eq!(repo.list().await.expect("list").len(), 0);
});
