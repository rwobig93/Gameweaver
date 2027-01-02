//! `GameServerRepo` and `FavoriteRepo` conformance on every available backend.
#![allow(clippy::expect_used)]

use crate::harness::with_each_backend;

use gw_db::repo::favorites::{FavoriteRepo, SqlFavoriteRepo};
use gw_db::repo::game_servers::{
    DESIRED_RUNNING, DESIRED_STOPPED, GameServerQuery, GameServerRepo, GameServerRow, Ports,
    STATE_NOT_INSTALLED, SecretColumn, SqlGameServerRepo,
};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::hosts::{HostRepo, HostRow, SqlHostRepo};
use gw_db::repo::profiles::{KIND_SHARED, ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_db::repo::secrets::{SecretRepo, SecretRow, SqlSecretRepo};
use gw_db::repo::users::{SqlUserRepo, UserKind, UserRepo, UserRow};
use gw_db::{Db, DbError, new_id};

const T0: &str = "2026-01-01T00:00:00.000Z";
const T1: &str = "2026-01-02T00:00:00.000Z";

struct Fixture {
    user: String,
    other: String,
    host: String,
    game: String,
}

async fn tx<F>(db: &Db, f: F) -> Result<(), DbError>
where
    F: for<'t> FnOnce(&'t mut gw_db::Tx) -> gw_db::TxFuture<'t, ()>,
{
    db.tx(f).await
}

async fn user(db: &Db, name: &str) -> String {
    let row = UserRow {
        id: new_id(),
        username: name.to_owned(),
        email: Some(format!("{name}@example.invalid")),
        email_verified_at: None,
        display_name: name.to_owned(),
        kind: UserKind::User,
        disabled: false,
        password_hash: None,
        created_at: T0.to_owned(),
        updated_at: T0.to_owned(),
    };
    let (repo, id) = (SqlUserRepo::new(db.clone()), row.id.clone());
    tx(db, move |tx| {
        Box::pin(async move { repo.create_in(tx, &row).await })
    })
    .await
    .expect("user");
    id
}

async fn fixture(db: &Db) -> Fixture {
    let user_id = user(db, "srv-owner").await;
    let other = user(db, "srv-other").await;
    let host = HostRow {
        id: new_id(),
        name: "host".into(),
        owner_id: Some(user_id.clone()),
        enabled: true,
        os: "linux".into(),
        arch: "x86_64".into(),
        woven_version: "0.1.0".into(),
        last_seen_at: None,
        created_at: T0.to_owned(),
    };
    let host_id = host.id.clone();
    let hosts = SqlHostRepo::new(db.clone());
    tx(db, move |tx| {
        Box::pin(async move { hosts.create_in(tx, &host).await })
    })
    .await
    .expect("host");
    let game = GameRow {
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
    let game_id = game.id.clone();
    let games = SqlGameRepo::new(db.clone());
    tx(db, move |tx| {
        Box::pin(async move { games.create_in(tx, &game).await })
    })
    .await
    .expect("game");
    Fixture {
        user: user_id,
        other,
        host: host_id,
        game: game_id,
    }
}

async fn profile(db: &Db, game: &str, kind: &str) -> String {
    let row = ProfileRow {
        id: new_id(),
        game_id: game.to_owned(),
        kind: kind.to_owned(),
        name: kind.to_owned(),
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
    let (repo, id) = (SqlProfileRepo::new(db.clone()), row.id.clone());
    tx(db, move |tx| {
        Box::pin(async move { repo.create_in(tx, &row).await })
    })
    .await
    .expect("profile");
    id
}

fn server(f: &Fixture, name: &str, override_profile: &str) -> GameServerRow {
    GameServerRow {
        id: new_id(),
        name: name.to_owned(),
        owner_id: Some(f.user.clone()),
        host_id: f.host.clone(),
        game_id: f.game.clone(),
        override_profile_id: override_profile.to_owned(),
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
    }
}

async fn add(db: &Db, row: &GameServerRow) -> Result<(), DbError> {
    let (repo, row) = (SqlGameServerRepo::new(db.clone()), row.clone());
    tx(db, move |tx| {
        Box::pin(async move { repo.create_in(tx, &row).await })
    })
    .await
}

repo_suite!(game_server_repo_suite, |db: Db| async move {
    let repo = SqlGameServerRepo::new(db.clone());
    let f = fixture(&db).await;
    let own = profile(&db, &f.game, "server").await;
    let shared = profile(&db, &f.game, KIND_SHARED).await;
    let mut alpha = server(&f, "Alpha", &own);
    alpha.shared_profile_id = Some(shared.clone());
    add(&db, &alpha).await.expect("insert");
    assert_eq!(repo.get(&alpha.id).await.expect("get"), alpha);

    // One override profile per server; unknown hosts are refused.
    let twin = server(&f, "Twin", &own);
    assert!(matches!(add(&db, &twin).await, Err(DbError::Conflict)));
    let mut stray = server(&f, "Stray", &profile(&db, &f.game, "server").await);
    stray.host_id = new_id();
    assert!(matches!(add(&db, &stray).await, Err(DbError::Conflict)));

    let mut beta = server(&f, "beta", &profile(&db, &f.game, "server").await);
    beta.owner_id = Some(f.other.clone());
    add(&db, &beta).await.expect("beta");

    // Versioned update.
    let mut changed = alpha.clone();
    changed.name = "Alpha 2".into();
    changed.is_private = true;
    changed.updated_at = T1.to_owned();
    let (write, update) = (repo.clone(), changed.clone());
    tx(&db, move |tx| {
        Box::pin(async move { write.update_in(tx, &update, 1).await })
    })
    .await
    .expect("update");
    let (write, update) = (repo.clone(), changed.clone());
    let stale = tx(&db, move |tx| {
        Box::pin(async move { write.update_in(tx, &update, 1).await })
    })
    .await;
    assert!(matches!(stale, Err(DbError::VersionConflict)));
    let now = repo.get(&alpha.id).await.expect("get");
    assert_eq!((now.version, now.name.as_str()), (2, "Alpha 2"));
    assert!(now.is_private);

    // Desired and actual state leave the version alone.
    let (write, id) = (repo.clone(), alpha.id.clone());
    tx(&db, move |tx| {
        Box::pin(async move { write.set_desired_in(tx, &id, DESIRED_RUNNING, T1).await })
    })
    .await
    .expect("desired");
    repo.set_actual(&alpha.id, "running", Some("user"), T1)
        .await
        .expect("actual");
    let now = repo.get(&alpha.id).await.expect("get");
    assert_eq!(now.desired_state, DESIRED_RUNNING);
    assert_eq!(now.actual_state, "running");
    assert_eq!(now.state_reason.as_deref(), Some("user"));
    assert_eq!(now.version, 2);
    assert!(matches!(
        repo.set_actual(&new_id(), "running", None, T1).await,
        Err(DbError::NotFound)
    ));

    // An installed build is recorded without touching the state of a server that has files; one
    // without files, or in the middle of an install, is stopped by it.
    assert!(
        repo.set_installed(&alpha.id, "1.0", T1)
            .await
            .expect("installed")
    );
    let now = repo.get(&alpha.id).await.expect("get");
    assert_eq!(
        (now.build_version.as_str(), now.actual_state.as_str()),
        ("1.0", "running")
    );
    assert!(
        !repo
            .set_installed(&alpha.id, "1.0", T1)
            .await
            .expect("same build")
    );
    for state in ["not_installed", "installing", "updating"] {
        repo.set_actual(&alpha.id, state, Some("user"), T1)
            .await
            .expect("state");
        assert!(
            repo.set_installed(&alpha.id, "1.0", T1)
                .await
                .expect("placed"),
            "{state}"
        );
        let now = repo.get(&alpha.id).await.expect("get");
        assert_eq!(now.actual_state, "stopped", "{state}");
        assert_eq!(now.state_reason, None, "{state}");
    }
    assert!(
        !repo
            .set_installed(&new_id(), "1.0", T1)
            .await
            .expect("unknown server")
    );
    repo.set_actual(&alpha.id, "running", None, T1)
        .await
        .expect("running again");
    let now = repo.get(&alpha.id).await.expect("get");
    assert_eq!(now.version, 2);

    // Degraded steps are stored apart from the row, replaced as a whole and empty by default.
    assert_eq!(
        repo.degraded_steps(&alpha.id).await.expect("steps"),
        Vec::<String>::new()
    );
    repo.set_degraded_steps(&alpha.id, &["db".to_owned(), "proxy".to_owned()])
        .await
        .expect("set steps");
    assert_eq!(
        repo.degraded_steps(&alpha.id).await.expect("steps"),
        ["db", "proxy"]
    );
    repo.set_degraded_steps(&alpha.id, &[])
        .await
        .expect("clear steps");
    assert_eq!(
        repo.degraded_steps(&alpha.id).await.expect("steps"),
        Vec::<String>::new()
    );
    assert_eq!(repo.get(&alpha.id).await.expect("get").version, 2);

    // Settings writes bump the version.
    let (write, id, owner) = (repo.clone(), alpha.id.clone(), f.other.clone());
    tx(&db, move |tx| {
        Box::pin(async move {
            write
                .set_ports_in(
                    tx,
                    &id,
                    Ports {
                        game: Some(27015),
                        query: Some(27016),
                        ..Ports::default()
                    },
                    T1,
                )
                .await?;
            write.lock_in(tx, &id).await?;
            write.set_owner_in(tx, &id, &owner, T1).await?;
            write
                .set_secret_in(tx, &id, SecretColumn::RconPassword, None, false, T1)
                .await
        })
    })
    .await
    .expect("settings");
    let now = repo.get(&alpha.id).await.expect("get");
    assert_eq!((now.game_port, now.query_port), (Some(27015), Some(27016)));
    assert_eq!(now.owner_id.as_deref(), Some(f.other.as_str()));
    assert_eq!(now.version, 5);
    let locking = repo.clone();
    assert!(matches!(
        db.tx(move |tx| Box::pin(async move { locking.lock_in(tx, "no-such-server").await }))
            .await,
        Err(DbError::NotFound)
    ));
    let (write, id) = (repo.clone(), alpha.id.clone());
    let revision = db
        .tx(move |tx| Box::pin(async move { write.bump_config_revision_in(tx, &id, T1).await }))
        .await
        .expect("revision");
    assert_eq!(revision, 1);

    // A generated password is remembered as such; a password that is not there never is.
    assert_eq!(
        repo.generated_secrets(&alpha.id).await.expect("generated"),
        Vec::<SecretColumn>::new()
    );
    let secret = || SecretRow {
        id: new_id(),
        key_id: "k".into(),
        wrapped_dek: vec![1; 60],
        nonce: vec![1; 12],
        ciphertext: vec![1; 24],
        aad_hash: vec![1; 32],
    };
    let (sealed, token) = (secret(), secret());
    for row in [&sealed, &token] {
        let secrets = SqlSecretRepo::new(db.clone());
        secrets.insert(row).await.expect("secret");
    }
    let (write, id) = (repo.clone(), alpha.id.clone());
    tx(&db, move |tx| {
        Box::pin(async move {
            write
                .set_secret_in(tx, &id, SecretColumn::Password, None, true, T1)
                .await?;
            write
                .mark_generated_in(tx, &id, SecretColumn::RconPassword)
                .await?;
            write
                .set_secret_in(
                    tx,
                    &id,
                    SecretColumn::AdminPassword,
                    Some(&sealed.id),
                    true,
                    T1,
                )
                .await
        })
    })
    .await
    .expect("generated flags");
    assert_eq!(
        repo.generated_secrets(&alpha.id).await.expect("generated"),
        [SecretColumn::AdminPassword]
    );

    // A token has no such mark.
    let (write, id, token) = (repo.clone(), alpha.id.clone(), token.id.clone());
    tx(&db, move |tx| {
        Box::pin(async move {
            write
                .set_secret_in(tx, &id, SecretColumn::GameToken, Some(&token), true, T1)
                .await?;
            write
                .mark_generated_in(tx, &id, SecretColumn::GameToken)
                .await
        })
    })
    .await
    .expect("token");
    assert!(
        repo.get(&alpha.id)
            .await
            .expect("get")
            .game_token_secret_id
            .is_some()
    );
    assert_eq!(
        repo.generated_secrets(&alpha.id)
            .await
            .expect("generated")
            .len(),
        1
    );

    // Lists filter by every column and by favorites.
    let all = repo.list(&GameServerQuery::all()).await.expect("list");
    assert_eq!(all.len(), 2);
    let mut query = GameServerQuery::all();
    query.q = Some("ALPHA".into());
    assert_eq!(repo.list(&query).await.expect("q")[0].id, alpha.id);
    let mut query = GameServerQuery::all();
    query.owner_id = Some(f.user.clone());
    assert_eq!(repo.list(&query).await.expect("owner").len(), 0);
    query.owner_id = Some(f.other.clone());
    assert_eq!(repo.list(&query).await.expect("owner").len(), 2);
    let mut query = GameServerQuery::all();
    query.actual_states = vec!["running".into()];
    assert_eq!(repo.list(&query).await.expect("state").len(), 1);
    query.actual_states = vec!["running".into(), STATE_NOT_INSTALLED.into()];
    assert_eq!(repo.list(&query).await.expect("states").len(), 2);
    query.actual_states = vec!["crashed".into(), "failed".into()];
    assert_eq!(repo.list(&query).await.expect("none").len(), 0);
    let favorites = SqlFavoriteRepo::new(db.clone());
    favorites.add(&f.user, &beta.id, T0).await.expect("fav");
    favorites
        .add(&f.user, &beta.id, T1)
        .await
        .expect("fav again");
    let mut query = GameServerQuery::all();
    query.favorite_of = Some(f.user.clone());
    let favs = repo.list(&query).await.expect("favorites");
    assert_eq!(favs.iter().map(|s| &s.id).collect::<Vec<_>>(), [&beta.id]);

    // Usage queries.
    assert_eq!(
        repo.game_ids_in_use().await.expect("games"),
        std::slice::from_ref(&f.game)
    );
    assert_eq!(
        repo.owners_of_game(&f.game).await.expect("owners"),
        std::slice::from_ref(&f.other)
    );
    assert_eq!(repo.owners_of_game(&new_id()).await.expect("none").len(), 0);

    // Deletion bookkeeping.
    let command = new_id();
    let (write, id, waiting) = (repo.clone(), beta.id.clone(), command.clone());
    tx(&db, move |tx| {
        Box::pin(async move {
            write
                .mark_deleting_in(tx, &id, true, Some(&waiting), T1)
                .await
        })
    })
    .await
    .expect("mark");
    let pending = repo
        .by_delete_command(&command)
        .await
        .expect("by command")
        .expect("found");
    assert!(pending.delete_backups && pending.delete_requested_at.is_some());
    assert_eq!(pending.desired_state, DESIRED_STOPPED);
    assert_eq!(repo.deleting().await.expect("deleting").len(), 1);
    repo.clear_deleting(&beta.id, "uninstall_failed", T1)
        .await
        .expect("clear");
    assert_eq!(repo.deleting().await.expect("deleting").len(), 0);
    let (write, id) = (repo.clone(), beta.id.clone());
    tx(&db, move |tx| {
        Box::pin(async move { write.delete_in(tx, &id).await })
    })
    .await
    .expect("delete");
    assert!(matches!(repo.get(&beta.id).await, Err(DbError::NotFound)));
    assert_eq!(favorites.server_ids(&f.user).await.expect("fav").len(), 0);

    // A used game cannot be deleted.
    let (games, game) = (SqlGameRepo::new(db.clone()), f.game.clone());
    let refused = tx(&db, move |tx| {
        Box::pin(async move { games.delete_in(tx, &game).await })
    })
    .await;
    assert!(matches!(refused, Err(DbError::Conflict)), "{refused:?}");
});

repo_suite!(favorite_repo_suite, |db: Db| async move {
    let f = fixture(&db).await;
    let servers = SqlGameServerRepo::new(db.clone());
    let one = server(&f, "One", &profile(&db, &f.game, "server").await);
    let two = server(&f, "Two", &profile(&db, &f.game, "server").await);
    add(&db, &one).await.expect("one");
    add(&db, &two).await.expect("two");
    let repo = SqlFavoriteRepo::new(db.clone());
    repo.add(&f.user, &two.id, T0).await.expect("two");
    repo.add(&f.user, &one.id, T1).await.expect("one");
    assert_eq!(
        repo.server_ids(&f.user).await.expect("list"),
        [two.id.clone(), one.id.clone()]
    );
    assert_eq!(repo.server_ids(&f.other).await.expect("other").len(), 0);
    assert!(repo.remove(&f.user, &two.id).await.expect("remove"));
    assert!(!repo.remove(&f.user, &two.id).await.expect("again"));
    assert!(matches!(
        repo.add(&f.user, &new_id(), T0).await,
        Err(DbError::Conflict)
    ));
    let (write, id) = (servers.clone(), one.id.clone());
    db.tx(move |tx| Box::pin(async move { write.delete_in(tx, &id).await }))
        .await
        .expect("delete");
    assert_eq!(repo.server_ids(&f.user).await.expect("gone").len(), 0);
});

#[tokio::test(flavor = "multi_thread")]
async fn a_game_cannot_lose_the_system_of_a_host_with_its_servers() {
    with_each_backend(|db, _| async move {
        let fx = fixture(&db).await;
        let games = SqlGameRepo::new(db.clone());
        let servers = SqlGameServerRepo::new(db.clone());
        let override_id = profile(&db, &fx.game, "server").await;
        let busy = server(&fx, "busy", &override_id);
        add(&db, &busy).await.expect("server");
        assert_eq!(
            games.systems_in_use().await.expect("in use"),
            [(fx.game.clone(), "linux".to_owned())]
        );
        let placement = {
            let (repo, game, host) = (servers.clone(), fx.game.clone(), fx.host.clone());
            db.tx(move |tx| Box::pin(async move { repo.placement_in(tx, &game, &host).await }))
                .await
                .expect("placement")
        };
        assert_eq!(
            (placement.supports_windows, placement.supports_linux),
            (true, true)
        );
        assert_eq!(placement.os, "linux");

        let set = |windows: bool, linux: bool| {
            let (db, games, id) = (db.clone(), games.clone(), fx.game.clone());
            async move {
                let mut game = games.get(&id).await.expect("game");
                game.supports_windows = windows;
                game.supports_linux = linux;
                game.name = format!("{windows} {linux}");
                tx(&db, move |tx| {
                    Box::pin(async move { games.update_in(tx, &game).await })
                })
                .await
            }
        };
        assert!(matches!(
            set(true, false).await,
            Err(DbError::SystemInUse("linux"))
        ));
        let kept = games.get(&fx.game).await.expect("game");
        assert_eq!((kept.name.as_str(), kept.supports_linux), ("Game", true));
        set(false, true).await.expect("no server runs on Windows");
        let gone = busy.id;
        tx(&db, move |tx| {
            Box::pin(async move { servers.delete_in(tx, &gone).await })
        })
        .await
        .expect("delete");
        set(true, false).await.expect("no server is left");
    })
    .await;
}

repo_suite!(only_games_with_a_server_are_checked, |db: Db| async move {
    use gw_db::repo::game_files::{GameFileRepo, SqlGameFileRepo, VersionCheckRow};

    let (repo, files) = (
        SqlGameServerRepo::new(db.clone()),
        SqlGameFileRepo::new(db.clone()),
    );
    let f = fixture(&db).await;
    let set = async |enabled: bool| {
        let (write, row) = (
            files.clone(),
            VersionCheckRow {
                game_id: f.game.clone(),
                enabled,
                auto_fetch: false,
                config_json: "{}".into(),
                allowed_download_hosts: "[]".into(),
                configured_by: None,
                updated_at: T0.into(),
                last_checked_at: None,
                last_error: String::new(),
            },
        );
        tx(&db, move |tx| {
            Box::pin(async move { write.put_check_in(tx, &row).await })
        })
        .await
        .expect("check");
    };
    // All three ways to ask agree.
    let wanted = async || {
        let all = files.wanted_checks().await.expect("all").len();
        let one = files.wanted_check(&f.game).await.expect("one").is_some();
        let (read, game) = (files.clone(), f.game.clone());
        let inside = db
            .tx(move |tx| Box::pin(async move { read.wanted_check_in(tx, &game).await }))
            .await
            .expect("in a transaction");
        assert_eq!((all == 1, inside.is_some()), (one, one));
        one
    };
    set(true).await;
    assert!(!wanted().await && !files.has_server(&f.game).await.expect("none"));

    let row = server(&f, "only", &profile(&db, &f.game, "server").await);
    add(&db, &row).await.expect("server");
    assert!(wanted().await && files.has_server(&f.game).await.expect("one"));
    set(false).await;
    assert!(!wanted().await && files.has_server(&f.game).await.expect("one"));
    set(true).await;

    let (write, id) = (repo.clone(), row.id.clone());
    tx(&db, move |tx| {
        Box::pin(async move { write.mark_deleting_in(tx, &id, false, None, T1).await })
    })
    .await
    .expect("deleting");
    assert!(!wanted().await, "a server that goes does not count");
    repo.clear_deleting(&row.id, "uninstall_failed", T1)
        .await
        .expect("kept");
    assert!(wanted().await, "a server whose removal failed counts again");
});
