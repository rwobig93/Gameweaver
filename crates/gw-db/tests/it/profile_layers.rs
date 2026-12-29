//! Who manages a game, the guard on the default profile of a linked game, what the host has of a
//! server's profile, and the migration that added both, on every available backend.
#![allow(clippy::expect_used)]

use crate::harness::{Backend, TestDb, with_each_backend};

use gw_db::repo::game_servers::{
    GameServerRepo, HOST_PROFILE_UNKNOWN, HostProfile, SqlGameServerRepo,
};
use gw_db::repo::games::{
    GameManager, GameRepo, MANAGED_CATALOG, MANAGED_LOCAL, MANAGED_UPSTREAM, SqlGameRepo,
};
use gw_db::repo::profiles::{KIND_DEFAULT, KIND_SERVER, KIND_SHARED, ProfileRepo, SqlProfileRepo};
use gw_db::{Db, DbError, Tx, TxFuture, new_id};
use sqlx::AssertSqlSafe;

const T0: &str = "2026-01-01T00:00:00.000Z";
const T1: &str = "2026-01-02T00:00:00.000Z";
const BEFORE: i64 = 20_261_225_120_000;

/// Run `sql` with text parameters.
async fn run(db: &Db, sql: &str, binds: &[&str]) -> Result<(), sqlx::Error> {
    macro_rules! on {
        ($pool:expr) => {{
            let mut query = sqlx::query(AssertSqlSafe(sql.to_owned()));
            for bind in binds {
                query = query.bind(*bind);
            }
            query.execute($pool).await.map(|_| ())
        }};
    }
    match db {
        Db::Sqlite(p) => on!(&p.writer),
        Db::Postgres(p) => on!(&p.pool),
    }
}

/// A host, a game with a profile of each kind and a server of it, inserted with the columns
/// every version of the schema has. Returns the ids of the game, the server and the profiles by
/// kind.
async fn seed(db: &Db, slug: &str) -> (String, String, [String; 3]) {
    let (host, game, server) = (new_id(), new_id(), new_id());
    run(
        db,
        "INSERT INTO hosts (id, name, os, arch, created_at) VALUES ($1, $2, 'linux', 'x86_64', $3)",
        &[&host, &format!("host-{slug}"), T0],
    )
    .await
    .expect("host");
    run(
        db,
        "INSERT INTO games (id, name, slug, source_kind, created_at, updated_at) \
         VALUES ($1, $2, $2, 'manual', $3, $3)",
        &[&game, slug, T0],
    )
    .await
    .expect("game");
    run(
        db,
        "INSERT INTO game_metadata (game_id) VALUES ($1)",
        &[&game],
    )
    .await
    .expect("metadata");
    let profiles = [KIND_DEFAULT, KIND_SHARED, KIND_SERVER].map(|kind| (new_id(), kind));
    for (id, kind) in &profiles {
        run(
            db,
            "INSERT INTO profiles (id, game_id, kind, name, definition_json, schema_version, \
             version, created_at, updated_at) VALUES ($1, $2, $3, $3, $4, 1, 1, $5, $5)",
            &[id, &game, kind, r#"{"schema_version":1}"#, T0],
        )
        .await
        .expect("profile");
    }
    run(
        db,
        "INSERT INTO game_servers (id, name, host_id, game_id, override_profile_id, \
         created_at, updated_at) VALUES ($1, 'srv', $2, $3, $4, $5, $5)",
        &[&server, &host, &game, &profiles[2].0, T0],
    )
    .await
    .expect("server");
    (game, server, profiles.map(|(id, _)| id))
}

async fn tx<F>(db: &Db, f: F) -> Result<(), DbError>
where
    F: for<'t> FnOnce(&'t mut Tx) -> TxFuture<'t, ()>,
{
    db.tx(f).await
}

async fn manage(db: &Db, game: &str, manager: GameManager) -> Result<(), DbError> {
    let (repo, game) = (SqlGameRepo::new(db.clone()), game.to_owned());
    tx(db, move |tx| {
        Box::pin(async move { repo.set_manager_in(tx, &game, &manager, T1).await })
    })
    .await
}

async fn sent(db: &Db, server: &str, command: &str, hash: &str) -> Result<(), DbError> {
    let repo = SqlGameServerRepo::new(db.clone());
    let (server, command, hash) = (server.to_owned(), command.to_owned(), hash.to_owned());
    tx(db, move |tx| {
        Box::pin(async move { repo.profile_sent_in(tx, &server, &command, &hash).await })
    })
    .await
}

async fn upgraded(test: TestDb) {
    let db = test.db.clone();
    let dir = match test.backend {
        Backend::Sqlite => "migrations/sqlite",
        Backend::Postgres => "migrations/postgres",
    };
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(dir);
    let mut migrator = sqlx::migrate::Migrator::new(path).await.expect("migrator");
    let before: Vec<_> = migrator
        .iter()
        .filter(|m| m.version <= BEFORE)
        .cloned()
        .collect();
    migrator.migrations = before.into();
    match &db {
        Db::Sqlite(p) => migrator.run(&p.writer).await.expect("old migrations"),
        Db::Postgres(p) => {
            let create = format!("CREATE SCHEMA \"{}\"", p.schema);
            sqlx::query(AssertSqlSafe(create))
                .execute(&p.pool)
                .await
                .expect("schema");
            migrator.run(&p.pool).await.expect("old migrations");
        }
    }
    let (game, server, [default, shared, _]) = seed(&db, "old").await;
    let (_, installed, _) = seed(&db, "installed").await;
    run(
        &db,
        "UPDATE game_servers SET actual_state = 'stopped' WHERE id = $1",
        &[&installed],
    )
    .await
    .expect("installed");
    db.migrate().await.expect("migrates");

    let games = SqlGameRepo::new(db.clone());
    assert_eq!(
        games.manager(&game).await.expect("game"),
        GameManager::local()
    );
    assert_eq!(games.linked().await.expect("linked"), Vec::new());
    assert_eq!(
        SqlGameServerRepo::new(db.clone())
            .host_profile(&server)
            .await
            .expect("server"),
        HostProfile::default()
    );
    let installed = SqlGameServerRepo::new(db.clone())
        .host_profile(&installed)
        .await
        .expect("server");
    assert_eq!(
        installed,
        HostProfile {
            host_configured: true,
            ..HostProfile::default()
        }
    );
    let profiles = SqlProfileRepo::new(db.clone());
    for id in [&default, &shared] {
        let row = profiles.get(id).await.expect("profile");
        assert_eq!((row.schema_version, row.version), (1, 1));
        assert_eq!(row.definition_json, r#"{"schema_version":1}"#);
    }
    test.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn existing_games_become_local_and_keep_their_profiles() {
    upgraded(TestDb::sqlite_unmigrated().await).await;
    if let Some(pg) = TestDb::postgres_unmigrated().await {
        upgraded(pg).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_entry_has_one_game_and_a_local_game_has_no_entry() {
    with_each_backend(|db, _| async move {
        let (one, _, _) = seed(&db, "one").await;
        let (two, _, _) = seed(&db, "two").await;
        let games = SqlGameRepo::new(db.clone());
        let entry = GameManager::linked(MANAGED_CATALOG, "entry");
        manage(&db, &one, entry.clone()).await.expect("linked");
        assert_eq!(games.manager(&one).await.expect("read"), entry);
        assert_eq!(
            games.linked().await.expect("list"),
            [(one.clone(), entry.clone())]
        );
        assert!(matches!(
            manage(&db, &two, entry.clone()).await,
            Err(DbError::Conflict)
        ));
        // The upstream has its own names.
        manage(&db, &two, GameManager::linked(MANAGED_UPSTREAM, "entry"))
            .await
            .expect("another manager");
        manage(&db, &one, GameManager::local())
            .await
            .expect("unlinked");
        manage(&db, &two, entry).await.expect("free again");
        for bad in [
            GameManager::linked(MANAGED_LOCAL, "entry"),
            GameManager::linked("someone", "entry"),
            GameManager {
                managed_by: MANAGED_CATALOG.to_owned(),
                catalog_entry_id: None,
            },
        ] {
            assert!(manage(&db, &one, bad.clone()).await.is_err(), "{bad:?}");
        }
        assert!(matches!(
            manage(&db, "nope", GameManager::local()).await,
            Err(DbError::NotFound)
        ));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_manager_writes_the_default_profile_of_a_linked_game() {
    with_each_backend(|db, _| async move {
        let (game, _, [default, shared, _]) = seed(&db, "guard").await;
        let repo = SqlProfileRepo::new(db.clone());
        manage(&db, &game, GameManager::linked(MANAGED_CATALOG, "entry"))
            .await
            .expect("linked");
        let mut row = repo.get(&default).await.expect("default");
        row.name = "changed".into();

        let (r, p) = (repo.clone(), row.clone());
        let update = tx(&db, move |tx| {
            Box::pin(async move { r.update_in(tx, &p, 1).await })
        });
        assert!(matches!(update.await, Err(DbError::GameLinked)));
        let (r, id) = (repo.clone(), default.clone());
        let delete = tx(&db, move |tx| {
            Box::pin(async move { r.delete_in(tx, &id).await })
        });
        assert!(matches!(delete.await, Err(DbError::GameLinked)));
        let (r, mut p) = (repo.clone(), row.clone());
        p.id = new_id();
        let create = tx(&db, move |tx| {
            Box::pin(async move { r.create_in(tx, &p).await })
        });
        assert!(matches!(create.await, Err(DbError::GameLinked)));
        assert_eq!(repo.get(&default).await.expect("same").version, 1);

        // Its other profiles stay writable, and the manager writes the default.
        let (r, mut p) = (repo.clone(), repo.get(&shared).await.expect("shared"));
        p.name = "renamed".into();
        tx(&db, move |tx| {
            Box::pin(async move { r.update_in(tx, &p, 1).await })
        })
        .await
        .expect("shared profile");
        let (r, p) = (repo.clone(), row.clone());
        tx(&db, move |tx| {
            Box::pin(async move {
                assert_eq!(r.overlays_of_game_in(tx, &p.game_id).await?.len(), 2);
                r.write_managed_default_in(tx, &p, Some(1)).await
            })
        })
        .await
        .expect("managed write");
        assert_eq!(repo.get(&default).await.expect("written").version, 2);
        let (r, p) = (repo.clone(), row);
        let stale = tx(&db, move |tx| {
            Box::pin(async move { r.write_managed_default_in(tx, &p, Some(1)).await })
        });
        assert!(matches!(stale.await, Err(DbError::VersionConflict)));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_has_what_its_last_finished_command_carried() {
    with_each_backend(|db, _| async move {
        let (game, server, [_, shared, _]) = seed(&db, "host").await;
        let repo = SqlGameServerRepo::new(db.clone());
        let host = |repo: SqlGameServerRepo, id: String| async move {
            repo.host_profile(&id)
                .await
                .expect("read")
                .host_profile_hash
        };
        sent(&db, &server, "c1", "h1").await.expect("sent");
        assert_eq!(host(repo.clone(), server.clone()).await, "");
        repo.profile_settled("other", true).await.expect("no match");
        assert_eq!(host(repo.clone(), server.clone()).await, "");
        assert_eq!(repo.profiles_in_transit().await.expect("open"), ["c1"]);
        repo.profile_settled("c1", true).await.expect("settled");
        assert_eq!(host(repo.clone(), server.clone()).await, "h1");

        // A failure that carried nothing new changes nothing; otherwise either may be there.
        sent(&db, &server, "c2", "h1").await.expect("sent");
        repo.profile_settled("c2", false).await.expect("settled");
        assert_eq!(host(repo.clone(), server.clone()).await, "h1");
        sent(&db, &server, "c3", "h2").await.expect("sent");
        repo.profile_settled("c3", false).await.expect("settled");
        assert_eq!(
            host(repo.clone(), server.clone()).await,
            HOST_PROFILE_UNKNOWN
        );
        repo.profile_settled("c3", true).await.expect("only once");
        assert_eq!(
            host(repo.clone(), server.clone()).await,
            HOST_PROFILE_UNKNOWN
        );

        let (r, id) = (repo.clone(), server.clone());
        tx(&db, move |tx| {
            Box::pin(async move {
                assert_eq!(r.of_game_in(tx, &game).await?.len(), 1);
                let mut profile = r.host_profile_in(tx, &id).await?;
                profile.host_profile_hash = "h3".into();
                r.set_host_profile_in(tx, &id, &profile).await?;
                r.set_configured_in(tx, &id).await?;
                r.set_shared_profile_in(tx, &id, &shared, T1).await
            })
        })
        .await
        .expect("restamped");
        let known = repo.host_profile(&server).await.expect("read");
        assert_eq!(known.host_profile_hash, "h3");
        assert!(known.host_configured);
        let row = repo.get(&server).await.expect("server");
        assert!(row.shared_profile_id.is_some());
        assert_eq!(row.version, 2);
        assert!(sent(&db, "nope", "c", "h").await.is_err());
    })
    .await;
}
