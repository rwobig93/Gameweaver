//! The migration that corrects owner columns which a transfer that broke off left behind the
//! owner grant, on every available backend.
#![allow(clippy::expect_used)]

use crate::harness::TestDb;
use crate::migrations::{migrate_until, run};
use crate::profile_layers::seed;

use gw_db::repo::game_servers::{GameServerRepo, SqlGameServerRepo};
use gw_db::repo::hosts::{HostRepo, SqlHostRepo};
use gw_db::{Db, new_id};

const BEFORE: i64 = 20_270_101_130_000;
const T0: &str = "2026-01-01T00:00:00.000Z";

async fn grant(db: &Db, kind: &str, id: &str, user: &str, owner: bool) {
    let sql = format!(
        "INSERT INTO grants (id, user_id, permission, scope_type, scope_id, owner, created_at) \
         VALUES ($1, $2, 'level:admin', $3, $4, {owner}, $5)"
    );
    run(db, &sql, &[&new_id(), user, kind, id, T0])
        .await
        .expect("grant");
}

async fn owners_follow_the_grant(test: TestDb) {
    let db = test.db.clone();
    migrate_until(&test, BEFORE).await;
    for user in ["old", "new"] {
        run(
            &db,
            "INSERT INTO users (id, username, display_name, email, kind, created_at, updated_at) \
             VALUES ($1, $1, $1, $1 || '@example.org', 'user', $2, $2)",
            &[user, T0],
        )
        .await
        .expect("user");
    }
    // The column and the owner grant before, and the column after.
    let cases = [
        (Some("old"), Some("new"), Some("new")),
        (None, Some("new"), Some("new")),
        (Some("new"), Some("new"), Some("new")),
        // Somebody with the Admin level who is no owner, and a column without any grant.
        (Some("old"), None, Some("old")),
        (None, None, None),
    ];
    let (servers, hosts) = (
        SqlGameServerRepo::new(db.clone()),
        SqlHostRepo::new(db.clone()),
    );
    let mut seeded = Vec::new();
    for (n, (column, owner, after)) in cases.into_iter().enumerate() {
        let (_, server, _) = seed(&db, &format!("case-{n}")).await;
        let host = format!("host-case-{n}");
        if let Some(column) = column {
            let sql = "UPDATE game_servers SET owner_id = $1 WHERE id = $2";
            run(&db, sql, &[column, &server]).await.expect("server");
            let sql = "UPDATE hosts SET owner_id = $1 WHERE name = $2";
            run(&db, sql, &[column, &host]).await.expect("host");
        }
        seeded.push((server, host, owner, after));
    }
    for (server, host, owner, _) in &seeded {
        let all = hosts.list().await.expect("hosts");
        let host = &all.iter().find(|row| row.name == *host).expect("host").id;
        let (user, owns) = owner.map_or(("new", false), |user| (user, true));
        grant(&db, "server", server, user, owns).await;
        grant(&db, "host", host, user, owns).await;
    }
    db.migrate().await.expect("migrates");
    let all = hosts.list().await.expect("hosts");
    for (server, host, _, after) in seeded {
        let found = servers.get(&server).await.expect("server");
        assert_eq!(found.owner_id.as_deref(), after, "{host}");
        let found = all.iter().find(|row| row.name == host).expect("host");
        assert_eq!(found.owner_id.as_deref(), after, "{host}");
    }
    test.cleanup().await;
}

#[tokio::test]
async fn owners_follow_the_grant_on_sqlite() {
    owners_follow_the_grant(TestDb::sqlite_unmigrated().await).await;
}

#[tokio::test]
async fn owners_follow_the_grant_on_postgres() {
    if let Some(test) = TestDb::postgres_unmigrated().await {
        owners_follow_the_grant(test).await;
    }
}
