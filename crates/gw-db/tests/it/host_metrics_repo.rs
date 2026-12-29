//! `HostMetricsRepo` and the telemetry columns of `HostRepo` on every available backend.
#![allow(clippy::expect_used)]

use gw_db::repo::host_metrics::{HostMetricsRepo, HostMetricsRow, SqlHostMetricsRepo};
use gw_db::repo::hosts::{
    HostHello, HostInventory, HostRepo, HostRow, HostTelemetryRepo, SqlHostRepo,
};
use gw_db::repo::users::{SqlUserRepo, UserKind, UserRepo, UserRow};
use gw_db::{Db, DbError, new_id};

const T0: &str = "2026-01-01T00:00:00.000Z";

async fn host(db: &Db, name: &str) -> String {
    let user = UserRow {
        id: new_id(),
        username: format!("{name}-owner"),
        email: Some(format!("{name}@example.com")),
        email_verified_at: None,
        display_name: name.to_owned(),
        kind: UserKind::User,
        disabled: false,
        password_hash: None,
        created_at: T0.to_owned(),
        updated_at: T0.to_owned(),
    };
    let row = HostRow {
        id: new_id(),
        name: name.to_owned(),
        owner_id: Some(user.id.clone()),
        enabled: true,
        os: "linux".into(),
        arch: "x86_64".into(),
        woven_version: "0.1.0".into(),
        last_seen_at: None,
        created_at: T0.to_owned(),
    };
    let (users, hosts, user_row, host_row) = (
        SqlUserRepo::new(db.clone()),
        SqlHostRepo::new(db.clone()),
        user.clone(),
        row.clone(),
    );
    db.tx(move |tx| {
        Box::pin(async move {
            users.create_in(tx, &user_row).await?;
            hosts.create_in(tx, &host_row).await
        })
    })
    .await
    .expect("create host");
    row.id
}

fn rollup(host_id: &str, minute: &str, cpu: f64) -> HostMetricsRow {
    HostMetricsRow {
        host_id: host_id.to_owned(),
        minute: minute.to_owned(),
        cpu_avg: cpu,
        ram_avg: 1_000,
        rx_avg: 10,
        tx_avg: 20,
    }
}

repo_suite!(host_metrics_repo_suite, |db: Db| async move {
    let repo = SqlHostMetricsRepo::new(db.clone());
    let a = host(&db, "alpha").await;
    let b = host(&db, "beta").await;
    let m = |n: u32| format!("2026-01-01T00:{n:02}:00.000Z");

    repo.upsert(&[
        rollup(&a, &m(0), 10.0),
        rollup(&a, &m(1), 20.0),
        rollup(&b, &m(0), 5.0),
    ])
    .await
    .expect("upsert");
    // A repeated minute replaces the row instead of adding one.
    repo.upsert(&[rollup(&a, &m(1), 30.0)])
        .await
        .expect("replace");
    let rows = repo.range(&a, &m(0), &m(5)).await.expect("range");
    assert_eq!(rows.len(), 2);
    assert!((rows[1].cpu_avg - 30.0).abs() < f64::EPSILON);
    assert_eq!(repo.range(&a, &m(1), &m(2)).await.expect("range").len(), 1);
    assert_eq!(repo.range(&b, &m(0), &m(5)).await.expect("range").len(), 1);

    // An unknown host is refused as a conflict.
    assert!(matches!(
        repo.upsert(&[rollup(&new_id(), &m(0), 1.0)]).await,
        Err(DbError::Conflict)
    ));

    assert_eq!(repo.delete_before(&m(1)).await.expect("prune"), 2);
    assert_eq!(repo.range(&a, &m(0), &m(5)).await.expect("range").len(), 1);

    // Removing a host removes its rollups.
    let hosts = SqlHostRepo::new(db.clone());
    let id = a.clone();
    db.tx(move |tx| Box::pin(async move { hosts.delete_in(tx, &id).await }))
        .await
        .expect("delete host");
    assert_eq!(
        repo.range(&a, &m(0), &m(5)).await.expect("range"),
        Vec::new()
    );
});

repo_suite!(host_telemetry_repo_suite, |db: Db| async move {
    let repo = SqlHostRepo::new(db.clone());
    let id = host(&db, "alpha").await;

    let fresh = repo.telemetry(&id).await.expect("telemetry");
    assert_eq!(fresh.inventory_json, None);
    assert_eq!(fresh.install_kind, "");
    assert_eq!(fresh.failed_versions, "[]");
    assert_eq!(fresh.port_ranges, "");
    assert!(matches!(
        repo.telemetry("missing").await,
        Err(DbError::NotFound)
    ));

    repo.set_hello(
        &id,
        &HostHello {
            os: "windows",
            arch: "aarch64",
            woven_version: "0.2.0",
            failed_versions: "[\"0.1.5\"]",
            capabilities: "[\"start_profile\"]",
        },
    )
    .await
    .expect("hello");
    let row = repo.get(&id).await.expect("get");
    assert_eq!(
        (
            row.os.as_str(),
            row.arch.as_str(),
            row.woven_version.as_str()
        ),
        ("windows", "aarch64", "0.2.0")
    );

    repo.set_inventory(
        &id,
        &HostInventory {
            json: "{\"cpu_cores\":4}",
            at: T0,
            install_kind: "deb",
            target: "x86_64-unknown-linux-gnu",
        },
    )
    .await
    .expect("inventory");
    let row = repo.telemetry(&id).await.expect("telemetry");
    assert_eq!(row.inventory_json.as_deref(), Some("{\"cpu_cores\":4}"));
    assert_eq!(row.install_kind, "deb");
    assert_eq!(row.target, "x86_64-unknown-linux-gnu");
    assert_eq!(row.failed_versions, "[\"0.1.5\"]");
    assert_eq!(repo.list_telemetry().await.expect("list").len(), 1);

    let (r, host_id) = (repo.clone(), id.clone());
    db.tx(move |tx| {
        Box::pin(async move {
            r.set_name_in(tx, &host_id, "renamed").await?;
            r.set_port_ranges_in(tx, &host_id, "27015-27050").await
        })
    })
    .await
    .expect("edit");
    assert_eq!(repo.get(&id).await.expect("get").name, "renamed");
    assert_eq!(
        repo.telemetry(&id).await.expect("telemetry").port_ranges,
        "27015-27050"
    );

    let (r, host_id) = (repo.clone(), id.clone());
    let unknown_owner = db
        .tx(move |tx| Box::pin(async move { r.set_owner_in(tx, &host_id, &new_id()).await }))
        .await;
    assert!(matches!(unknown_owner, Err(DbError::Conflict)));
    let (r, host_id) = (repo.clone(), id.clone());
    let empty_name = db
        .tx(move |tx| Box::pin(async move { r.set_name_in(tx, &host_id, "").await }))
        .await;
    assert!(matches!(empty_name, Err(DbError::Conflict)));
    let (r, host_id) = (repo.clone(), id.clone());
    let missing = db
        .tx(move |tx| Box::pin(async move { r.set_name_in(tx, &format!("{host_id}x"), "n").await }))
        .await;
    assert!(matches!(missing, Err(DbError::NotFound)));
});
