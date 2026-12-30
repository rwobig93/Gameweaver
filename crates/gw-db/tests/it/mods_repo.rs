//! `ModRepo` conformance on every available backend.
#![allow(clippy::expect_used)]

use gw_db::repo::game_files::{GameFileRepo, GameFileRow, SqlGameFileRepo};
use gw_db::repo::game_servers::{
    DESIRED_STOPPED, GameServerRepo, GameServerRow, STATE_NOT_INSTALLED, SqlGameServerRepo,
};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::hosts::{HostRepo, HostRow, SqlHostRepo};
use gw_db::repo::mods::{
    ModRepo, ModRow, STATE_INSTALLED, STATE_INSTALLING, STATE_UNINSTALLING, ServerModRow,
    ServerModView, SqlModRepo,
};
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

fn mod_row(game_id: &str, source: &str, external_id: &str) -> ModRow {
    ModRow {
        id: new_id(),
        game_id: game_id.to_owned(),
        source: source.to_owned(),
        external_id: external_id.to_owned(),
        name: format!("Mod {external_id}"),
        latest_version: String::new(),
        latest_checked_at: None,
        file_id: None,
        created_at: T0.to_owned(),
        updated_at: T0.to_owned(),
    }
}

fn server_mod(server_id: &str, mod_id: &str, command: &str, state: &str) -> ServerModRow {
    ServerModRow {
        server_id: server_id.to_owned(),
        mod_id: mod_id.to_owned(),
        state: state.to_owned(),
        installed_version: String::new(),
        enabled: true,
        load_order: 0,
        command_id: Some(command.to_owned()),
        last_error: String::new(),
        created_at: T0.to_owned(),
        updated_at: T0.to_owned(),
    }
}

async fn create(db: &Db, row: ModRow) -> Result<(), DbError> {
    let repo = SqlModRepo::new(db.clone());
    tx(db, move |tx| {
        Box::pin(async move { repo.create_in(tx, &row).await })
    })
    .await
}

async fn put(db: &Db, row: ServerModRow) {
    let repo = SqlModRepo::new(db.clone());
    tx(db, move |tx| {
        Box::pin(async move { repo.put_in(tx, &row).await })
    })
    .await
    .expect("put");
}

async fn file(db: &Db, game_id: &str, filename: &str, version: &str, at: &str) -> String {
    let row = GameFileRow {
        id: new_id(),
        game_id: game_id.to_owned(),
        version: version.to_owned(),
        os: String::new(),
        filename: filename.to_owned(),
        format: "binary".into(),
        size: 1,
        sha256: "a".repeat(64),
        storage_path: format!("files/{}", new_id()),
        uploaded_by: None,
        created_at: at.to_owned(),
        is_current: false,
        notes: String::new(),
    };
    let (repo, id) = (SqlGameFileRepo::new(db.clone()), row.id.clone());
    tx(db, move |tx| {
        Box::pin(async move { repo.create_in(tx, &row).await })
    })
    .await
    .expect("file");
    id
}

repo_suite!(mod_repo_suite, |db: Db| async move {
    let repo = SqlModRepo::new(db.clone());
    let host_id = host(&db).await;
    let (game_id, other_game) = (game(&db).await, game(&db).await);
    let (one, two) = (
        server(&db, &host_id, &game_id).await,
        server(&db, &host_id, &game_id).await,
    );

    // One mod per game, source and external id.
    let workshop = mod_row(&game_id, "workshop", "450814997");
    create(&db, workshop.clone()).await.expect("workshop");
    assert!(matches!(
        create(&db, mod_row(&game_id, "workshop", "450814997")).await,
        Err(DbError::Conflict)
    ));
    create(&db, mod_row(&other_game, "workshop", "450814997"))
        .await
        .expect("another game");
    assert!(create(&db, mod_row(&game_id, "vendor", "x")).await.is_err());
    assert_eq!(
        repo.find(&game_id, "workshop", "450814997")
            .await
            .expect("find"),
        Some(workshop.clone())
    );
    assert_eq!(
        repo.in_use("workshop").await.expect("in use"),
        Vec::<ModRow>::new()
    );

    // A server's row: put, settle, options; a later put keeps version and options.
    put(&db, server_mod(&one, &workshop.id, "c1", STATE_INSTALLING)).await;
    assert!(
        repo.settle("c1", STATE_INSTALLED, Some("1700"), "", T1)
            .await
            .expect("settle")
    );
    assert!(
        !repo
            .settle("gone", STATE_INSTALLED, None, "", T1)
            .await
            .expect("no row")
    );
    assert!(
        repo.set_options(&one, &workshop.id, false, 3, T1)
            .await
            .expect("options")
    );
    put(&db, server_mod(&one, &workshop.id, "c2", STATE_INSTALLING)).await;
    let view = repo
        .server_mod(&one, &workshop.id)
        .await
        .expect("view")
        .expect("row");
    assert_eq!(view.server_mod.installed_version, "1700");
    assert!(!view.server_mod.enabled);
    assert_eq!(view.server_mod.load_order, 3);
    assert_eq!(view.server_mod.command_id.as_deref(), Some("c2"));
    assert_eq!(view.external_id, "450814997");
    assert_eq!(repo.unsettled().await.expect("unsettled").len(), 1);
    assert_eq!(
        repo.in_use("workshop").await.expect("in use"),
        vec![workshop.clone()]
    );
    assert_eq!(
        repo.for_server(&two).await.expect("two"),
        Vec::<ServerModView>::new()
    );

    // Load order sorts a server's mods.
    let manual = mod_row(&game_id, "manual", "plugin.jar");
    create(&db, manual.clone()).await.expect("manual");
    let mut first = server_mod(&one, &manual.id, "c3", STATE_UNINSTALLING);
    first.load_order = -1;
    put(&db, first).await;
    let listed: Vec<String> = repo
        .for_server(&one)
        .await
        .expect("list")
        .into_iter()
        .map(|v| v.server_mod.mod_id)
        .collect();
    assert_eq!(listed, [manual.id.clone(), workshop.id.clone()]);
    assert!(repo.delete_by_command("c3").await.expect("delete"));
    assert_eq!(repo.for_server(&one).await.expect("list").len(), 1);

    // The newest file of a name is the manual mod's latest.
    assert!(
        repo.newest_file_named(&game_id, "plugin.jar")
            .await
            .expect("none")
            .is_none()
    );
    file(&db, &game_id, "plugin.jar", "1.0", T0).await;
    let newest = file(&db, &game_id, "plugin.jar", "1.1", T1).await;
    file(&db, &game_id, "other.jar", "9.9", T1).await;
    file(&db, &other_game, "plugin.jar", "9.9", T1).await;
    assert_eq!(
        repo.newest_file_named(&game_id, "plugin.jar")
            .await
            .expect("newest"),
        Some((newest.clone(), "1.1".to_owned()))
    );
    assert!(
        repo.set_latest(&manual.id, "1.1", Some(&newest), T1)
            .await
            .expect("latest")
    );
    assert!(
        repo.set_latest(&manual.id, "1.2", None, T1)
            .await
            .expect("latest")
    );
    let stored = repo.get(&manual.id).await.expect("get").expect("row");
    assert_eq!(stored.latest_version, "1.2");
    assert_eq!(stored.file_id.as_deref(), Some(newest.as_str()), "kept");
    assert_eq!(stored.latest_checked_at.as_deref(), Some(T1));

    // Deleting a server takes its rows along.
    delete_server(&db, &one).await;
    assert_eq!(
        repo.for_server(&one).await.expect("gone"),
        Vec::<ServerModView>::new()
    );
});

async fn delete_server(db: &Db, id: &str) {
    let repo = SqlGameServerRepo::new(db.clone());
    let id = id.to_owned();
    tx(db, move |tx| {
        Box::pin(async move { repo.delete_in(tx, &id).await })
    })
    .await
    .expect("delete server");
}
