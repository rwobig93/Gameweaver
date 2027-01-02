//! Who sees the commands of a private server while it exists, after its privacy changed and after
//! it was removed, and what the migration that added the column leaves behind, on every available
//! backend.
#![allow(clippy::expect_used)]

use crate::commands_repo::{command, insert};
use crate::harness::TestDb;
use crate::migrations::{migrate_until, run};
use crate::profile_layers::seed;

use gw_db::repo::commands::{
    CommandFilter, CommandRepo, CommandSort, CommandVisibility, SqlCommandRepo,
};
use gw_db::repo::game_servers::{GameServerRepo, SqlGameServerRepo};
use gw_db::{Db, DbError};

const BEFORE: i64 = 20_270_101_130_000;

/// Somebody who may view every server but has no access to a private one.
fn global() -> CommandVisibility {
    CommandVisibility {
        all_server_commands: true,
        hide_private_servers: true,
        ..CommandVisibility::default()
    }
}

/// Somebody who may see everything.
fn admin() -> CommandVisibility {
    CommandVisibility {
        hide_private_servers: false,
        ..global()
    }
}

async fn host_of(db: &Db, server: &str) -> String {
    let repo = SqlGameServerRepo::new(db.clone());
    repo.get(server).await.expect("server").host_id
}

async fn set_private(db: &Db, server: &str, private: bool) {
    let sql = format!("UPDATE game_servers SET is_private = {private} WHERE id = $1");
    run(db, &sql, &[server]).await.expect("privacy");
}

async fn remove(db: &Db, server: &str) -> Result<(), DbError> {
    let (repo, id) = (SqlGameServerRepo::new(db.clone()), server.to_owned());
    db.tx(move |tx| Box::pin(async move { repo.delete_in(tx, &id).await }))
        .await
}

/// Whether `visibility` shows the commands `ids`: on the page, in its total and one by one.
async fn sees(db: &Db, visibility: CommandVisibility, server: &str, ids: &[String]) -> bool {
    let repo = SqlCommandRepo::new(db.clone());
    let filter = CommandFilter {
        visibility: visibility.clone(),
        server_id: Some(server.to_owned()),
        host_id: None,
        states: Vec::new(),
        since: None,
        kind: None,
        exclude_kinds: Vec::new(),
        q: None,
        sort: CommandSort::Created,
        descending: false,
        offset: 0,
        limit: 50,
    };
    let (rows, total) = repo.list(&filter).await.expect("list");
    let listed: Vec<String> = rows.into_iter().map(|row| row.id).collect();
    assert_eq!(total, listed.len() as u64);
    for id in ids {
        let shown = repo.shows(&visibility, id).await.expect("shows");
        assert_eq!(shown, listed.contains(id), "{id}");
    }
    assert!(listed.is_empty() || listed == ids, "{listed:?} of {ids:?}");
    !listed.is_empty()
}

async fn privacy_outlives_the_server(test: TestDb) {
    let db = test.db.clone();
    migrate_until(&test, BEFORE).await;
    let (_, before, _) = seed(&db, "removed-before").await;
    let mut ids = Vec::new();
    run(
        &db,
        "INSERT INTO commands (id, host_id, server_id, kind, mutating, payload_json, state, \
         max_attempts, created_at, updated_at) SELECT 'old', host_id, id, 'server_stop', TRUE, \
         '{}', 'failed', 1, created_at, created_at FROM game_servers WHERE id = $1",
        &[&before],
    )
    .await
    .expect("old command");
    run(&db, "DELETE FROM game_servers WHERE id = $1", &[&before])
        .await
        .expect("old removal");
    db.migrate().await.expect("migrates");

    // Nobody knows about a server that was removed before the column was there.
    let old = ["old".to_owned()];
    assert!(!sees(&db, global(), &before, &old).await);
    assert!(sees(&db, admin(), &before, &old).await);

    for private in [false, true] {
        let (_, server, _) = seed(&db, &format!("private-{private}")).await;
        let host = host_of(&db, &server).await;
        let first = command(&host, Some(&server), "server_stop", true);
        insert(&db, &first).await.expect("command");
        ids.clear();
        ids.push(first.id);

        // The privacy of now counts, whatever it was when the command was queued.
        for now in [private, !private, private] {
            set_private(&db, &server, now).await;
            assert_eq!(sees(&db, global(), &server, &ids).await, !now);
        }
        remove(&db, &server).await.expect("removal");
        assert!(matches!(remove(&db, &server).await, Err(DbError::NotFound)));
        assert_eq!(sees(&db, global(), &server, &ids).await, !private);
        // So it is for what comes later, such as the delete of a backup the server left.
        let late = command(&host, Some(&server), "backup_delete", false);
        insert(&db, &late).await.expect("late command");
        ids.push(late.id);
        assert_eq!(sees(&db, global(), &server, &ids).await, !private);

        assert!(sees(&db, admin(), &server, &ids).await);
        let of_host = CommandVisibility {
            server_hosts: vec![host],
            ..global()
        };
        assert!(sees(&db, of_host, &server, &ids).await);
        assert!(!sees(&db, CommandVisibility::default(), &server, &ids).await);
    }
    test.cleanup().await;
}

#[tokio::test]
async fn privacy_outlives_the_server_on_sqlite() {
    privacy_outlives_the_server(TestDb::sqlite_unmigrated().await).await;
}

#[tokio::test]
async fn privacy_outlives_the_server_on_postgres() {
    if let Some(test) = TestDb::postgres_unmigrated().await {
        privacy_outlives_the_server(test).await;
    }
}
