//! `SteamAccountRepo` conformance on every available backend.
#![allow(clippy::expect_used)]

#[path = "harness.rs"]
mod harness;

use gw_db::repo::game_servers::{
    DESIRED_STOPPED, GameServerRepo, GameServerRow, STATE_NOT_INSTALLED, SqlGameServerRepo,
};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::hosts::{HostRepo, HostRow, SqlHostRepo};
use gw_db::repo::profiles::{ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_db::repo::secrets::{SecretRepo, SecretRow, SqlSecretRepo};
use gw_db::repo::steam_accounts::{SqlSteamAccountRepo, SteamAccountRepo, SteamAccountRow};
use gw_db::repo::users::{SqlUserRepo, UserKind, UserRepo, UserRow};
use gw_db::{Db, DbError, new_id};

const T0: &str = "2026-01-01T00:00:00.000Z";
const T1: &str = "2026-01-02T00:00:00.000Z";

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

fn secret() -> SecretRow {
    SecretRow {
        id: new_id(),
        key_id: "k1".into(),
        wrapped_dek: vec![1; 40],
        nonce: vec![2; 12],
        ciphertext: vec![3; 24],
        aad_hash: vec![4; 32],
    }
}

fn account(owner: &str, label: &str, secret_id: &str) -> SteamAccountRow {
    SteamAccountRow {
        id: new_id(),
        owner_id: owner.to_owned(),
        label: label.to_owned(),
        username: "steamuser".to_owned(),
        password_secret_id: secret_id.to_owned(),
        guard_mode: "mobile".to_owned(),
        created_at: T0.to_owned(),
        updated_at: T0.to_owned(),
    }
}

async fn create(db: &Db, row: &SteamAccountRow, secret: Option<SecretRow>) -> Result<(), DbError> {
    let (repo, secrets, row) = (
        SqlSteamAccountRepo::new(db.clone()),
        SqlSecretRepo::new(db.clone()),
        row.clone(),
    );
    tx(db, move |tx| {
        Box::pin(async move {
            if let Some(secret) = secret {
                secrets.insert_in(tx, &secret).await?;
            }
            repo.create_in(tx, &row).await
        })
    })
    .await
}

async fn secret_exists(db: &Db, id: &str) -> bool {
    SqlSecretRepo::new(db.clone()).get(id).await.is_ok()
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

repo_suite!(steam_account_repo_suite, |db: Db| async move {
    let repo = SqlSteamAccountRepo::new(db.clone());
    let (alice, bob) = (user(&db, "alice").await, user(&db, "bob").await);

    let first_secret = secret();
    let first = account(&alice, "main", &first_secret.id);
    create(&db, &first, Some(first_secret.clone()))
        .await
        .expect("create");
    assert_eq!(repo.get(&first.id).await.expect("get"), Some(first.clone()));
    assert_eq!(repo.get("missing").await.expect("get none"), None);

    // The owner and the secret must exist, the guard mode is one of three, labels are short.
    assert!(matches!(
        create(&db, &account("nobody", "x", &first_secret.id), None).await,
        Err(DbError::Conflict)
    ));
    assert!(matches!(
        create(&db, &account(&alice, "x", "no-secret"), None).await,
        Err(DbError::Conflict)
    ));
    let s = secret();
    let mut bad = account(&alice, "x", &s.id);
    bad.guard_mode = "sms".into();
    assert!(matches!(
        create(&db, &bad, Some(s)).await,
        Err(DbError::Conflict)
    ));
    let s = secret();
    let long = account(&alice, &"l".repeat(65), &s.id);
    assert!(matches!(
        create(&db, &long, Some(s)).await,
        Err(DbError::Conflict)
    ));

    let second_secret = secret();
    let second = account(&alice, "alt", &second_secret.id);
    create(&db, &second, Some(second_secret.clone()))
        .await
        .expect("second");
    let bobs_secret = secret();
    let bobs = account(&bob, "bob", &bobs_secret.id);
    create(&db, &bobs, Some(bobs_secret.clone()))
        .await
        .expect("bob");

    let mine: Vec<String> = repo
        .list_for_owner(&alice)
        .await
        .expect("list")
        .into_iter()
        .map(|a| a.label)
        .collect();
    assert_eq!(mine, ["alt", "main"]);
    assert_eq!(repo.list_all().await.expect("all").len(), 3);

    // An update can swap the secret; the old one is the caller's to delete.
    let new_secret = secret();
    let mut changed = first.clone();
    changed.label = "renamed".into();
    changed.guard_mode = "email".into();
    changed.password_secret_id = new_secret.id.clone();
    changed.updated_at = T1.into();
    let (r, secrets, c, ns) = (
        repo.clone(),
        SqlSecretRepo::new(db.clone()),
        changed.clone(),
        new_secret.clone(),
    );
    tx(&db, move |tx| {
        Box::pin(async move {
            secrets.insert_in(tx, &ns).await?;
            assert!(r.update_in(tx, &c).await?);
            Ok(())
        })
    })
    .await
    .expect("update");
    assert_eq!(
        repo.get(&first.id).await.expect("get"),
        Some(changed.clone())
    );

    // Server selections.
    let (host_id, game_id) = (host(&db).await, game(&db).await);
    let (one, two) = (
        server(&db, &host_id, &game_id).await,
        server(&db, &host_id, &game_id).await,
    );
    assert_eq!(repo.for_server(&one).await.expect("none"), None);
    repo.select_for_server(&one, Some(&first.id))
        .await
        .expect("select");
    repo.select_for_server(&two, Some(&first.id))
        .await
        .expect("select two");
    assert_eq!(repo.count_servers(&first.id).await.expect("count"), 2);
    repo.select_for_server(&one, Some(&second.id))
        .await
        .expect("reselect");
    assert_eq!(
        repo.for_server(&one).await.expect("for").map(|a| a.id),
        Some(second.id.clone())
    );
    repo.select_for_server(&one, None).await.expect("clear");
    assert_eq!(repo.for_server(&one).await.expect("cleared"), None);
    assert!(
        repo.select_for_server(&one, Some("missing")).await.is_err(),
        "an unknown account cannot be selected"
    );

    // Deleting an account removes its secret and its selections.
    assert!(repo.delete(&first.id).await.expect("delete"));
    assert!(!repo.delete(&first.id).await.expect("delete again"));
    assert!(!secret_exists(&db, &new_secret.id).await);
    assert_eq!(repo.for_server(&two).await.expect("gone"), None);
    assert_eq!(repo.count_servers(&first.id).await.expect("count"), 0);

    // Deleting the owner removes the accounts and their secrets.
    match &db {
        Db::Sqlite(p) => sqlx::query("DELETE FROM users WHERE id = ?")
            .bind(&bob)
            .execute(&p.writer)
            .await
            .map(|_| ()),
        Db::Postgres(p) => sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(&bob)
            .execute(&p.pool)
            .await
            .map(|_| ()),
    }
    .expect("delete bob");
    assert_eq!(repo.get(&bobs.id).await.expect("bob's"), None);
    assert!(!secret_exists(&db, &bobs_secret.id).await);
    assert!(secret_exists(&db, &second_secret.id).await);
});
