//! Who manages a game, the guard on the default profile of a linked game, what the host has of a
//! server's profile, and the migration that added both, on every available backend.
#![allow(clippy::expect_used)]

use crate::harness::{TestDb, with_each_backend};
use crate::migrations::{migrate_until, run};

use gw_db::repo::game_servers::{
    ACTUAL_STATES, Delivery, GameServerRepo, HOST_PROFILE_UNKNOWN, HeldPath, HostProfile,
    SentProfile, SqlGameServerRepo,
};
use gw_db::repo::games::{
    GameManager, GameRepo, MANAGED_CATALOG, MANAGED_LOCAL, MANAGED_UPSTREAM, SqlGameRepo,
};
use gw_db::repo::profiles::{KIND_DEFAULT, KIND_SERVER, KIND_SHARED, ProfileRepo, SqlProfileRepo};
use gw_db::{Db, DbError, Tx, TxFuture, new_id};

const T0: &str = "2026-01-01T00:00:00.000Z";
const T1: &str = "2026-01-02T00:00:00.000Z";
const BEFORE: i64 = 20_261_225_120_000;

/// A host, a game with a profile of each kind and a server of it, inserted with the columns
/// every version of the schema has. Returns the ids of the game, the server and the profiles by
/// kind.
pub(crate) async fn seed(db: &Db, slug: &str) -> (String, String, [String; 3]) {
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

fn world(path: &str) -> Vec<HeldPath> {
    vec![HeldPath {
        key: "world".into(),
        path: path.into(),
        backup: true,
    }]
}

/// Hand over a definition with `hash` whose world is at the path of the same name.
async fn sent(db: &Db, server: &str, command: &str, hash: &str) -> Result<(), DbError> {
    let repo = SqlGameServerRepo::new(db.clone());
    let (server, command) = (server.to_owned(), command.to_owned());
    let sent = SentProfile {
        archive_folder: String::new(),
        hash: hash.to_owned(),
        definition: format!("def-{hash}"),
        paths: world(hash),
        assumed: world("before"),
    };
    tx(db, move |tx| {
        Box::pin(async move { repo.profile_sent_in(tx, &server, &command, &sent).await })
    })
    .await
}

/// A command of `kind` for `server` that ended as `state`.
async fn command(db: &Db, server: &str, kind: &str, state: &str) -> String {
    let id = new_id();
    run(
        db,
        "INSERT INTO commands (id, host_id, server_id, kind, mutating, payload_json, state, \
         max_attempts, created_at, updated_at) SELECT $1, host_id, id, $3, TRUE, '{}', $4, 1, $5, $5 \
         FROM game_servers WHERE id = $2",
        &[&id, server, kind, state, T0],
    )
    .await
    .expect("command");
    id
}

async fn upgraded(test: TestDb) {
    let db = test.db.clone();
    migrate_until(&test, BEFORE).await;
    let (game, server, [default, shared, _]) = seed(&db, "old").await;
    // Every state, with nothing on record and with each command that tells something.
    let mut servers = Vec::new();
    for (n, state) in ACTUAL_STATES.iter().enumerate() {
        for (kind, result, proves) in [
            ("", "", false),
            ("server_install", "succeeded", false),
            ("server_start", "failed", false),
            ("config_apply", "canceled", false),
            ("server_start", "succeeded", true),
            ("server_restart", "succeeded", true),
            ("config_apply", "succeeded", true),
            ("launch_values_set", "succeeded", true),
        ] {
            let (_, server, _) = seed(&db, &format!("s{n}{kind}{result}")).await;
            run(
                &db,
                "UPDATE game_servers SET actual_state = $2 WHERE id = $1",
                &[&server, state],
            )
            .await
            .expect("state");
            if !kind.is_empty() {
                command(&db, &server, kind, result).await;
            }
            let ran = matches!(*state, "starting" | "running" | "stopping" | "crashed");
            servers.push((server, ran || proves, format!("{state} {kind} {result}")));
        }
    }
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
    // Whatever the answer, the hash is the one of a profile without process patches, so every
    // server starts as before.
    for (server, host_configured, what) in servers {
        let known = SqlGameServerRepo::new(db.clone())
            .host_profile(&server)
            .await
            .expect("server");
        let expected = HostProfile {
            host_configured,
            ..HostProfile::default()
        };
        assert_eq!(known, expected, "{what}");
    }
    assert_eq!(
        games.unlinked().await.expect("unlinked"),
        Vec::<String>::new()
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
        assert_eq!(games.unlinked().await.expect("list"), Vec::<String>::new());
        manage(&db, &one, GameManager::local())
            .await
            .expect("unlinked");
        assert_eq!(games.unlinked().await.expect("list"), [one.as_str()]);
        manage(&db, &two, entry).await.expect("free again");
        let third = GameManager::linked(MANAGED_CATALOG, "third");
        manage(&db, &one, third).await.expect("linked again");
        assert_eq!(games.unlinked().await.expect("list"), Vec::<String>::new());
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

/// What is known about a host: its hash, the paths its files may be at and the open command.
async fn known(db: &Db, server: &str) -> (String, Option<String>, bool) {
    let host = SqlGameServerRepo::new(db.clone())
        .host_profile(server)
        .await
        .expect("read");
    let paths = host.held().map(|held| {
        let paths: Vec<String> = held.into_iter().map(|h| h.path).collect();
        paths.join(" ")
    });
    let open = host.sent_profile_command_id.is_some();
    (host.host_profile_hash, paths, open)
}

fn is(hash: &str, paths: &str, open: bool) -> (String, Option<String>, bool) {
    (hash.to_owned(), Some(paths.to_owned()), open)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_has_what_its_last_finished_command_carried() {
    use Delivery::{Expired, Failed, Succeeded, Unsent};
    with_each_backend(|db, _| async move {
        let (game, server, [_, shared, _]) = seed(&db, "host").await;
        let repo = SqlGameServerRepo::new(db.clone());
        let settle = async |command: &str, delivery| {
            repo.profile_settled(command, delivery)
                .await
                .expect("settled");
            known(&db, &server).await
        };
        let send = async |command: &str, hash: &str| {
            sent(&db, &server, command, hash).await.expect("sent");
            known(&db, &server).await
        };
        assert_eq!(known(&db, &server).await, (String::new(), None, false));
        // The first record says what the host is thought to have.
        assert_eq!(send("c1", "h1").await, is("", "before h1", true));
        assert_eq!(settle("other", Succeeded).await, is("", "before h1", true));
        assert_eq!(repo.profiles_in_transit().await.expect("open"), ["c1"]);
        assert_eq!(settle("c1", Succeeded).await, is("h1", "h1", false));

        // A failure that carried nothing new changes nothing; otherwise either may be there.
        send("c2", "h1").await;
        assert_eq!(settle("c2", Failed).await, is("h1", "h1", false));
        send("c3", "h2").await;
        assert_eq!(settle("c3", Unsent).await, is("h1", "h1", false));
        send("c4", "h2").await;
        let either = is(HOST_PROFILE_UNKNOWN, "h1 h2", false);
        assert_eq!(settle("c4", Failed).await, either);
        assert_eq!(settle("c4", Succeeded).await, either, "only once");
        send("c5", "h3").await;
        assert_eq!(settle("c5", Unsent).await, either, "no wiser than before");

        // The result of an expired command may still come.
        send("c6", "h4").await;
        let open = is(HOST_PROFILE_UNKNOWN, "h1 h2 h4", true);
        assert_eq!(settle("c6", Expired).await, open);
        assert_eq!(settle("c6", Expired).await, open, "swept again");
        assert_eq!(settle("c6", Succeeded).await, is("h4", "h4", false));

        // The first of two commands is not looked at any more, so it may have changed the host.
        send("c7", "h5").await;
        assert_eq!(
            send("c8", "h4").await,
            is(HOST_PROFILE_UNKNOWN, "h4 h5", true)
        );
        assert_eq!(
            settle("c7", Succeeded).await,
            is(HOST_PROFILE_UNKNOWN, "h4 h5", true)
        );
        assert_eq!(
            settle("c8", Failed).await,
            is(HOST_PROFILE_UNKNOWN, "h4 h5", false)
        );
        // Two of the same definition need no second look once one arrived.
        send("c9", "h6").await;
        send("c10", "h6").await;
        assert_eq!(settle("c10", Succeeded).await, is("h6", "h6", false));

        let (r, id) = (repo.clone(), server.clone());
        tx(&db, move |tx| {
            Box::pin(async move {
                assert_eq!(r.of_game_in(tx, &game).await?.len(), 1);
                let mut profile = r.host_profile_in(tx, &id).await?;
                profile.host_profile_hash = "h7".into();
                r.set_host_profile_in(tx, &id, &profile).await?;
                r.set_shared_profile_in(tx, &id, &shared, T1).await
            })
        })
        .await
        .expect("restamped");
        assert_eq!(known(&db, &server).await, is("h7", "h6", false));
        let row = repo.get(&server).await.expect("server");
        assert!(row.shared_profile_id.is_some());
        assert_eq!(row.version, 2);
        assert!(sent(&db, "nope", "c", "h").await.is_err());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_folder_of_the_archive_changes_only_with_the_files() {
    use Delivery::{Expired, Failed, Succeeded, Unsent};
    with_each_backend(|db, _| async move {
        let (_, server, _) = seed(&db, "folder").await;
        let repo = SqlGameServerRepo::new(db.clone());
        let send = async |command: &str, folder: &str| {
            let (r, server, command) = (repo.clone(), server.clone(), command.to_owned());
            let sent = SentProfile {
                archive_folder: folder.to_owned(),
                ..SentProfile::default()
            };
            tx(&db, move |tx| {
                Box::pin(async move { r.profile_sent_in(tx, &server, &command, &sent).await })
            })
            .await
            .expect("sent");
        };
        // The folder of the files, and of those a rollback brings back.
        let folders = async || {
            let host = repo.host_profile(&server).await.expect("read");
            (
                host.archive_folder().map(str::to_owned),
                host.previous_archive_folder,
            )
        };
        let are = |now: Option<&str>, before: &str| (now.map(str::to_owned), before.to_owned());
        assert_eq!(folders().await, are(Some(""), ""));
        send("f1", "a").await;
        assert_eq!(folders().await, are(None, ""), "on its way");
        for (delivery, now, before) in [
            (Expired, None, ""),
            (Succeeded, Some("a"), ""),
            (Failed, Some("a"), ""),
        ] {
            repo.profile_settled("f1", delivery).await.expect("settled");
            assert_eq!(folders().await, are(now, before), "{delivery:?}");
        }
        for (command, delivery) in [("f2", Failed), ("f3", Unsent)] {
            send(command, "b").await;
            repo.profile_settled(command, delivery)
                .await
                .expect("settled");
            assert_eq!(folders().await, are(Some("a"), ""), "{delivery:?}");
        }
        send("f4", "a").await;
        assert_eq!(folders().await, are(Some("a"), ""), "the same one");
        repo.profile_settled("f4", Succeeded)
            .await
            .expect("settled");
        assert_eq!(folders().await, are(Some("a"), "a"));

        // The first of two is not looked at any more.
        send("f5", "b").await;
        send("f6", "a").await;
        assert_eq!(folders().await, are(None, "a"));
        repo.profile_settled("f6", Failed).await.expect("settled");
        assert_eq!(folders().await, are(None, "a"));
        send("f7", "a").await;
        repo.profile_settled("f7", Succeeded)
            .await
            .expect("settled");
        assert_eq!(folders().await.0.as_deref(), Some("a"));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_brings_the_files_too_and_is_known_while_it_is_on_its_way() {
    with_each_backend(|db, _| async move {
        let (_, server, _) = seed(&db, "start").await;
        let (_, elsewhere, _) = seed(&db, "elsewhere").await;
        let repo = SqlGameServerRepo::new(db.clone());
        let host = repo.get(&server).await.expect("server").host_id;
        let on_its_way = async || repo.starts_in_transit(&host).await.expect("read");
        for (n, (kind, state, counts)) in [
            ("server_start", "queued", true),
            ("server_restart", "running", true),
            ("server_start", "succeeded", false),
            ("server_update", "running", false),
        ]
        .into_iter()
        .enumerate()
        {
            let mut commands = Vec::new();
            for server in [&server, &elsewhere] {
                let id = command(&db, server, kind, state).await;
                sent(&db, server, &id, &format!("h{n}"))
                    .await
                    .expect("sent");
                commands.push(id);
            }
            let wanted = counts.then(|| (server.clone(), commands[0].clone()));
            assert_eq!(on_its_way().await, Vec::from_iter(wanted), "{kind} {state}");
            run(&db, "UPDATE commands SET state = 'succeeded'", &[])
                .await
                .expect("finished");
        }
        let id = command(&db, &server, "server_start", "succeeded").await;
        sent(&db, &server, &id, "h9").await.expect("sent");
        repo.profile_settled(&id, Delivery::Started)
            .await
            .expect("settled");
        let host = repo.host_profile(&server).await.expect("read");
        assert_eq!(host.host_profile_hash, "h9");
        assert_eq!(host.host_definition_hash, "def-h9");
        assert!(host.host_configured, "no later file or value is needed");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_is_configured_by_the_commands_that_did_it() {
    with_each_backend(|db, _| async move {
        let repo = SqlGameServerRepo::new(db.clone());
        for (n, (kind, state, configures)) in [
            ("config_apply", "succeeded", true),
            ("launch_values_set", "succeeded", true),
            ("config_apply", "failed", false),
            ("launch_values_set", "queued", false),
            ("server_start", "succeeded", false),
        ]
        .into_iter()
        .enumerate()
        {
            let (_, one, _) = seed(&db, &format!("one{n}")).await;
            let (_, other, _) = seed(&db, &format!("other{n}")).await;
            let id = command(&db, &one, kind, state).await;
            command(&db, &other, kind, state).await;
            let configured = async |server: &str| {
                repo.host_profile(server)
                    .await
                    .expect("read")
                    .host_configured
            };
            assert!(!configured(&one).await);
            repo.note_configured(Some(&id)).await.expect("noted");
            assert_eq!(configured(&one).await, configures, "{kind} {state}");
            assert!(!configured(&other).await, "only the server of the command");
            repo.note_configured(None).await.expect("swept");
            assert_eq!(configured(&other).await, configures, "{kind} {state}");
        }
    })
    .await;
}
