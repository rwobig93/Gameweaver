//! `ServerMetricsRepo` on every available backend.
#![allow(clippy::expect_used)]

#[path = "harness.rs"]
mod harness;

use gw_db::repo::game_servers::{
    DESIRED_STOPPED, GameServerRepo, GameServerRow, STATE_NOT_INSTALLED, SqlGameServerRepo,
};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::hosts::{HostRepo, HostRow, SqlHostRepo};
use gw_db::repo::profiles::{ORIGIN_NATIVE, ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_db::repo::server_metrics::{ServerMetricsRepo, ServerMetricsRow, SqlServerMetricsRepo};
use gw_db::{Db, DbError, new_id};

const T0: &str = "2026-01-01T00:00:00.000Z";

/// A host, a game, a profile and a server on them; returns the server id.
async fn server(db: &Db, name: &str) -> String {
    let host = HostRow {
        id: new_id(),
        name: format!("{name}-host"),
        owner_id: None,
        enabled: true,
        os: "linux".into(),
        arch: "x86_64".into(),
        woven_version: "0.1.0".into(),
        last_seen_at: None,
        created_at: T0.to_owned(),
    };
    let game = GameRow {
        id: new_id(),
        name: name.to_owned(),
        slug: format!("{name}-{}", &new_id()[30..]),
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
    let profile = ProfileRow {
        id: new_id(),
        game_id: game.id.clone(),
        kind: "server".into(),
        name: name.to_owned(),
        owner_id: None,
        allow_auto_delete: false,
        origin: ORIGIN_NATIVE.to_owned(),
        review_required: false,
        definition_json: r#"{"schema_version":1}"#.into(),
        schema_version: 1,
        version: 1,
        created_at: T0.to_owned(),
        updated_at: T0.to_owned(),
    };
    let row = GameServerRow {
        id: new_id(),
        name: name.to_owned(),
        owner_id: None,
        host_id: host.id.clone(),
        game_id: game.id.clone(),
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
    let id = row.id.clone();
    let (hosts, games, profiles, servers) = (
        SqlHostRepo::new(db.clone()),
        SqlGameRepo::new(db.clone()),
        SqlProfileRepo::new(db.clone()),
        SqlGameServerRepo::new(db.clone()),
    );
    db.tx(move |tx| {
        Box::pin(async move {
            hosts.create_in(tx, &host).await?;
            games.create_in(tx, &game).await?;
            profiles.create_in(tx, &profile).await?;
            servers.create_in(tx, &row).await
        })
    })
    .await
    .expect("server");
    id
}

fn rollup(server_id: &str, minute: &str, cpu: f64) -> ServerMetricsRow {
    ServerMetricsRow {
        server_id: server_id.to_owned(),
        minute: minute.to_owned(),
        cpu_avg: cpu,
        ram_avg: 1_000,
        players_avg: Some(2.5),
        rx_avg: None,
        tx_avg: None,
    }
}

repo_suite!(server_metrics_repo_suite, |db: Db| async move {
    let repo = SqlServerMetricsRepo::new(db.clone());
    let a = server(&db, "alpha").await;
    let b = server(&db, "beta").await;
    let m = |n: u32| format!("2026-01-01T00:{n:02}:00.000Z");

    repo.upsert(&[
        rollup(&a, &m(0), 10.0),
        rollup(&a, &m(1), 20.0),
        rollup(&b, &m(0), 5.0),
    ])
    .await
    .expect("upsert");
    // A repeated minute replaces the row; unreported columns stay null.
    let mut again = rollup(&a, &m(1), 30.0);
    again.rx_avg = Some(10);
    again.tx_avg = Some(20);
    again.players_avg = None;
    repo.upsert(&[again.clone()]).await.expect("replace");
    let rows = repo.range(&a, &m(0), &m(5)).await.expect("range");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1], again);
    assert_eq!(rows[0].rx_avg, None);
    assert_eq!(repo.range(&a, &m(1), &m(2)).await.expect("range").len(), 1);
    assert_eq!(repo.range(&b, &m(0), &m(5)).await.expect("range").len(), 1);

    // An unknown server is refused as a conflict.
    assert!(matches!(
        repo.upsert(&[rollup(&new_id(), &m(0), 1.0)]).await,
        Err(DbError::Conflict)
    ));

    assert_eq!(repo.delete_before(&m(1)).await.expect("prune"), 2);
    assert_eq!(repo.range(&a, &m(0), &m(5)).await.expect("range").len(), 1);

    // Removing a server removes its rollups.
    let servers = SqlGameServerRepo::new(db.clone());
    let id = a.clone();
    db.tx(move |tx| Box::pin(async move { servers.delete_in(tx, &id).await }))
        .await
        .expect("delete server");
    assert_eq!(
        repo.range(&a, &m(0), &m(5)).await.expect("range"),
        Vec::new()
    );
});
