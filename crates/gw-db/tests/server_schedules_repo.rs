//! `ServerScheduleRepo` on every available backend.
#![allow(clippy::expect_used, clippy::assert_is_empty)]

#[path = "harness.rs"]
mod harness;

use gw_db::repo::game_servers::{
    DESIRED_STOPPED, GameServerRepo, GameServerRow, STATE_NOT_INSTALLED, SqlGameServerRepo,
};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::hosts::{HostRepo, HostRow, SqlHostRepo};
use gw_db::repo::profiles::{ORIGIN_NATIVE, ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_db::repo::server_schedules::{
    OUTCOME_RUNNING, OUTCOME_SKIPPED, OUTCOME_SUCCEEDED, ServerScheduleRepo, ServerScheduleRow,
    ServerScheduleRunRow, SqlServerScheduleRepo,
};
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

fn schedule(server_id: &str, name: &str, next: Option<&str>) -> ServerScheduleRow {
    ServerScheduleRow {
        id: new_id(),
        server_id: server_id.to_owned(),
        name: name.to_owned(),
        schedule_kind: "daily_at".into(),
        schedule: "04:00".into(),
        tz: "Europe/Berlin".into(),
        action: "restart".into(),
        params_json: "{}".into(),
        warn_before_secs: 300,
        warn_command_template: "say Restarting in {minutes} minutes".into(),
        warn_via: "console".into(),
        missed_policy: "skip".into(),
        enabled: true,
        disabled_reason: None,
        created_by: None,
        run_as: None,
        next_run_at: next.map(str::to_owned),
        warned_for: None,
        last_run_at: None,
        last_outcome: None,
        created_at: T0.to_owned(),
        updated_at: T0.to_owned(),
    }
}

fn run(schedule: &ServerScheduleRow, minute: u32, outcome: &str) -> ServerScheduleRunRow {
    ServerScheduleRunRow {
        id: new_id(),
        schedule_id: schedule.id.clone(),
        server_id: schedule.server_id.clone(),
        scheduled_for: T0.to_owned(),
        started_at: format!("2026-01-01T00:{minute:02}:00.000Z"),
        finished_at: None,
        outcome: outcome.to_owned(),
        message: String::new(),
        command_id: None,
    }
}

repo_suite!(server_schedules_repo_suite, |db: Db| async move {
    let repo = SqlServerScheduleRepo::new(db.clone());
    let main = server(&db, "alpha").await;
    let other = server(&db, "beta").await;

    let mut a = schedule(&main, "nightly", Some("2026-01-02T03:00:00.000Z"));
    let b = schedule(&main, "paused", Some("2026-01-01T03:00:00.000Z"));
    let mut off = schedule(&main, "off", Some("2026-01-01T02:00:00.000Z"));
    off.enabled = false;
    let none = schedule(&main, "no next", None);
    for row in [&a, &b, &off, &none] {
        repo.insert(row).await.expect("insert");
    }
    assert_eq!(repo.get(&a.id).await.expect("get"), Some(a.clone()));
    assert_eq!(repo.get(&new_id()).await.expect("get"), None);
    assert_eq!(repo.for_server(&main).await.expect("list").len(), 4);
    assert!(repo.for_server(&other).await.expect("list").is_empty());

    // Only enabled schedules with a next run are active, earliest first.
    let active = repo.active().await.expect("active");
    assert_eq!(
        active.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
        ["paused", "nightly"]
    );

    a.name = "renamed".into();
    a.next_run_at = Some("2026-01-03T03:00:00.000Z".into());
    a.warned_for = None;
    assert!(repo.update(&a).await.expect("update"));
    assert_eq!(
        repo.get(&a.id).await.expect("get").expect("row").name,
        "renamed"
    );
    a.id = new_id();
    assert!(!repo.update(&a).await.expect("update unknown"));

    repo.set_warned(&b.id, "2026-01-01T03:00:00.000Z")
        .await
        .expect("warn");
    repo.mark_run(
        &b.id,
        "2026-01-01T03:00:00.000Z",
        Some("2026-01-02T03:00:00.000Z"),
        OUTCOME_RUNNING,
    )
    .await
    .expect("mark");
    repo.set_outcome(&b.id, OUTCOME_SUCCEEDED)
        .await
        .expect("outcome");
    let b_row = repo.get(&b.id).await.expect("get").expect("row");
    assert_eq!(
        b_row.warned_for.as_deref(),
        Some("2026-01-01T03:00:00.000Z")
    );
    assert_eq!(
        b_row.next_run_at.as_deref(),
        Some("2026-01-02T03:00:00.000Z")
    );
    assert_eq!(b_row.last_outcome.as_deref(), Some(OUTCOME_SUCCEEDED));

    repo.disable(&b.id, "the account lost a permission", T0)
        .await
        .expect("disable");
    let b_row = repo.get(&b.id).await.expect("get").expect("row");
    assert!(!b_row.enabled);
    assert_eq!(
        b_row.disabled_reason.as_deref(),
        Some("the account lost a permission")
    );
    assert_eq!(repo.active().await.expect("active").len(), 1);

    // History: running runs are found, finished once, and bounded per schedule.
    let live = run(&b, 1, OUTCOME_RUNNING);
    repo.insert_run(&live).await.expect("run");
    assert_eq!(repo.running().await.expect("running"), vec![live.clone()]);
    repo.attach_command(&live.id, "cmd-1", "restart queued")
        .await
        .expect("attach");
    let attached = repo.running().await.expect("running");
    assert_eq!(attached[0].command_id.as_deref(), Some("cmd-1"));
    assert_eq!(attached[0].message, "restart queued");
    assert_eq!(
        repo.running_for_server(&main).await.expect("running").len(),
        1
    );
    assert!(
        repo.running_for_server(&other)
            .await
            .expect("running")
            .is_empty()
    );
    assert!(
        repo.finish_run(&live.id, OUTCOME_SUCCEEDED, "done", T0)
            .await
            .expect("finish")
    );
    assert!(
        !repo
            .finish_run(&live.id, "failed", "again", T0)
            .await
            .expect("finish twice")
    );
    assert!(repo.running().await.expect("running").is_empty());
    for minute in 2..10 {
        repo.insert_run(&run(&b, minute, OUTCOME_SKIPPED))
            .await
            .expect("run");
    }
    let kept = repo.prune_runs(&b.id, 3).await.expect("prune");
    assert_eq!(kept, 6);
    let runs = repo.runs(&b.id, 10).await.expect("runs");
    assert_eq!(runs.len(), 3);
    assert!(runs[0].started_at > runs[2].started_at);

    // A schedule goes with its server, taking its runs along.
    assert!(repo.delete(&none.id).await.expect("delete"));
    assert!(!repo.delete(&none.id).await.expect("delete twice"));
    let servers = SqlGameServerRepo::new(db.clone());
    let id = main.clone();
    db.tx(move |tx| Box::pin(async move { servers.delete_in(tx, &id).await }))
        .await
        .expect("delete server");
    assert!(repo.for_server(&main).await.expect("list").is_empty());
    assert!(repo.runs(&b.id, 10).await.expect("runs").is_empty());

    // An unknown server is a conflict.
    assert!(matches!(
        repo.insert(&schedule(&new_id(), "ghost", None)).await,
        Err(DbError::Conflict)
    ));
});
