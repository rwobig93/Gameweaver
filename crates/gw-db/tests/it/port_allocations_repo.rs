//! `PortAllocationRepo` conformance on every available backend.
#![allow(clippy::expect_used)]

use gw_db::repo::game_servers::{
    DESIRED_STOPPED, GameServerRepo, GameServerRow, Ports, STATE_NOT_INSTALLED, SqlGameServerRepo,
};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::hosts::{HostRepo, HostRow, SqlHostRepo};
use gw_db::repo::port_allocations::{PortAllocation, PortAllocationRepo, SqlPortAllocationRepo};
use gw_db::repo::profiles::{ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_db::{Db, DbError, new_id};

const T0: &str = "2026-01-01T00:00:00.000Z";
const T1: &str = "2026-01-02T00:00:00.000Z";

async fn tx<F>(db: &Db, f: F) -> Result<(), DbError>
where
    F: for<'t> FnOnce(&'t mut gw_db::Tx) -> gw_db::TxFuture<'t, ()>,
{
    db.tx(f).await
}

async fn host(db: &Db) -> String {
    let row = HostRow {
        id: new_id(),
        name: "host".into(),
        owner_id: None,
        enabled: true,
        os: "linux".into(),
        arch: "x86_64".into(),
        woven_version: "0.1.0".into(),
        last_seen_at: None,
        created_at: T0.to_owned(),
    };
    let (repo, id) = (SqlHostRepo::new(db.clone()), row.id.clone());
    tx(db, move |tx| {
        Box::pin(async move { repo.create_in(tx, &row).await })
    })
    .await
    .expect("host");
    id
}

async fn game(db: &Db) -> String {
    let row = GameRow {
        id: new_id(),
        name: "Game".into(),
        slug: format!("game-{}", &new_id()[30..]),
        description: String::new(),
        source_kind: "manual".into(),
        steam_app_id: None,
        steam_server_app_id: None,
        supports_windows: true,
        supports_linux: true,
        latest_version: String::new(),
        latest_version_checked_at: None,
        default_profile_id: None,
        cover_image_url: String::new(),
        header_image_url: String::new(),
        store_url: String::new(),
        created_at: T0.to_owned(),
        updated_at: T0.to_owned(),
        developers: "[]".into(),
        publishers: "[]".into(),
        genres: "[]".into(),
    };
    let (repo, id) = (SqlGameRepo::new(db.clone()), row.id.clone());
    tx(db, move |tx| {
        Box::pin(async move { repo.create_in(tx, &row).await })
    })
    .await
    .expect("game");
    id
}

async fn server(db: &Db, host_id: &str, game_id: &str) -> String {
    let profile = ProfileRow {
        id: new_id(),
        game_id: game_id.to_owned(),
        kind: "server".into(),
        name: "server".into(),
        owner_id: None,
        allow_auto_delete: false,
        origin: gw_db::repo::profiles::ORIGIN_NATIVE.to_owned(),
        review_required: false,
        definition_json: r#"{"schema_version":1}"#.into(),
        schema_version: 1,
        version: 1,
        created_at: T0.to_owned(),
        updated_at: T0.to_owned(),
    };
    let row = GameServerRow {
        id: new_id(),
        name: "Server".to_owned(),
        owner_id: None,
        host_id: host_id.to_owned(),
        game_id: game_id.to_owned(),
        override_profile_id: profile.id.clone(),
        shared_profile_id: None,
        desired_state: DESIRED_STOPPED.to_owned(),
        actual_state: STATE_NOT_INSTALLED.to_owned(),
        state_reason: None,
        state_changed_at: None,
        build_version: String::new(),
        config_hash: String::new(),
        config_revision: 0,
        game_port: None,
        peer_port: None,
        query_port: None,
        rcon_port: None,
        password_secret_id: None,
        admin_password_secret_id: None,
        rcon_password_secret_id: None,
        game_token_secret_id: None,
        is_private: false,
        eula_accepted_by: None,
        eula_accepted_at: None,
        max_players: None,
        memory_min_mb: None,
        memory_max_mb: None,
        delete_requested_at: None,
        delete_backups: false,
        delete_command_id: None,
        version: 1,
        created_at: T0.to_owned(),
        updated_at: T0.to_owned(),
    };
    let (profiles, servers, id) = (
        SqlProfileRepo::new(db.clone()),
        SqlGameServerRepo::new(db.clone()),
        row.id.clone(),
    );
    tx(db, move |tx| {
        Box::pin(async move {
            profiles.create_in(tx, &profile).await?;
            servers.create_in(tx, &row).await
        })
    })
    .await
    .expect("server");
    id
}

fn allocation(host: &str, port: i64, protocol: &str, server: &str, role: &str) -> PortAllocation {
    PortAllocation {
        host_id: host.to_owned(),
        port,
        protocol: protocol.to_owned(),
        server_id: server.to_owned(),
        role: role.to_owned(),
    }
}

async fn insert(db: &Db, a: PortAllocation) -> Result<bool, DbError> {
    let repo = SqlPortAllocationRepo::new(db.clone());
    let won = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = std::sync::Arc::clone(&won);
    tx(db, move |tx| {
        Box::pin(async move {
            let inserted = repo.insert_in(tx, &a).await?;
            flag.store(inserted, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        })
    })
    .await?;
    Ok(won.load(std::sync::atomic::Ordering::SeqCst))
}

repo_suite!(port_allocation_repo_suite, |db: Db| async move {
    let repo = SqlPortAllocationRepo::new(db.clone());
    let (host_id, other_host) = (host(&db).await, host(&db).await);
    let game_id = game(&db).await;
    let (one, two) = (
        server(&db, &host_id, &game_id).await,
        server(&db, &host_id, &game_id).await,
    );

    // A port holds one server per transport.
    assert!(
        insert(&db, allocation(&host_id, 27015, "tcp", &one, "game"))
            .await
            .expect("tcp")
    );
    assert!(
        insert(&db, allocation(&host_id, 27015, "udp", &one, "game"))
            .await
            .expect("udp")
    );
    assert!(
        !insert(&db, allocation(&host_id, 27015, "udp", &two, "game"))
            .await
            .expect("taken")
    );
    assert!(
        !insert(&db, allocation(&host_id, 27015, "tcp", &two, "query"))
            .await
            .expect("taken")
    );
    // The same number is free on another host and on a free transport elsewhere.
    assert!(
        insert(&db, allocation(&other_host, 27015, "udp", &two, "game"))
            .await
            .expect("other")
    );
    assert!(
        insert(&db, allocation(&host_id, 27016, "udp", &two, "query"))
            .await
            .expect("query")
    );

    // A server holds a role once per transport.
    assert!(
        !insert(&db, allocation(&host_id, 27017, "udp", &one, "game"))
            .await
            .expect("role")
    );

    // Unknown hosts and servers are refused outright.
    assert!(matches!(
        insert(&db, allocation(&new_id(), 28000, "udp", &one, "peer")).await,
        Err(DbError::Conflict)
    ));
    assert!(matches!(
        insert(&db, allocation(&host_id, 28000, "udp", &new_id(), "peer")).await,
        Err(DbError::Conflict)
    ));

    // One transport of a port can be given back; another server's stays.
    for other in [
        allocation(&host_id, 27016, "udp", &one, "query"),
        allocation(&host_id, 27016, "udp", &two, "query"),
    ] {
        let write = repo.clone();
        tx(&db, move |tx| {
            Box::pin(async move { write.release_in(tx, &other).await })
        })
        .await
        .expect("release one");
    }
    assert_eq!(repo.for_host(&host_id).await.expect("host").len(), 2);
    assert!(
        insert(&db, allocation(&host_id, 27016, "udp", &two, "query"))
            .await
            .expect("free again")
    );

    let mine = repo.for_server(&one).await.expect("server");
    assert_eq!(
        mine.iter()
            .map(|a| (a.port, a.protocol.as_str()))
            .collect::<Vec<_>>(),
        [(27015, "tcp"), (27015, "udp")]
    );
    assert_eq!(repo.for_host(&host_id).await.expect("host").len(), 3);

    // Ports on the row: assign leaves the version, a versioned write bumps it.
    let (write, id) = (repo.clone(), one.clone());
    tx(&db, move |tx| {
        Box::pin(async move {
            write
                .assign_in(
                    tx,
                    &id,
                    Ports {
                        game: Some(27015),
                        ..Ports::default()
                    },
                )
                .await
        })
    })
    .await
    .expect("assign");
    let servers = SqlGameServerRepo::new(db.clone());
    let row = servers.get(&one).await.expect("get");
    assert_eq!((row.game_port, row.version), (Some(27015), 1));
    let (write, id) = (repo.clone(), one.clone());
    tx(&db, move |tx| {
        Box::pin(async move {
            write
                .set_ports_in(
                    tx,
                    &id,
                    Ports {
                        game: Some(27020),
                        ..Ports::default()
                    },
                    1,
                    T1,
                )
                .await
        })
    })
    .await
    .expect("versioned");
    let (write, id) = (repo.clone(), one.clone());
    let stale = tx(&db, move |tx| {
        Box::pin(async move { write.set_ports_in(tx, &id, Ports::default(), 1, T1).await })
    })
    .await;
    assert!(matches!(stale, Err(DbError::VersionConflict)));
    let row = servers.get(&one).await.expect("get");
    assert_eq!((row.game_port, row.version), (Some(27020), 2));

    // Release by server, and on delete of the server.
    let (write, id) = (repo.clone(), one.clone());
    let released = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let count = std::sync::Arc::clone(&released);
    tx(&db, move |tx| {
        Box::pin(async move {
            count.store(
                write.delete_for_server_in(tx, &id).await?,
                std::sync::atomic::Ordering::SeqCst,
            );
            Ok(())
        })
    })
    .await
    .expect("release");
    assert_eq!(released.load(std::sync::atomic::Ordering::SeqCst), 2);
    let (write, id) = (servers.clone(), two.clone());
    tx(&db, move |tx| {
        Box::pin(async move { write.delete_in(tx, &id).await })
    })
    .await
    .expect("delete server");
    assert_eq!(repo.for_server(&two).await.expect("gone").len(), 0);
});

repo_suite!(
    concurrent_inserts_of_one_port_have_one_winner,
    |db: Db| async move {
        let host_id = host(&db).await;
        let game_id = game(&db).await;
        let mut servers = Vec::new();
        for _ in 0..8 {
            servers.push(server(&db, &host_id, &game_id).await);
        }
        let mut tasks = Vec::new();
        for id in servers {
            let (db, host_id) = (db.clone(), host_id.clone());
            tasks.push(tokio::spawn(async move {
                insert(&db, allocation(&host_id, 30000, "udp", &id, "game")).await
            }));
        }
        let mut winners = 0;
        for task in tasks {
            if task.await.expect("task").expect("insert") {
                winners += 1;
            }
        }
        assert_eq!(winners, 1);
    }
);
