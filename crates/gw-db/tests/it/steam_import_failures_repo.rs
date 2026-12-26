//! `SteamImportFailureRepo` conformance on every available backend.
#![allow(clippy::expect_used)]

use crate::harness;

use gw_db::repo::secrets::{SecretRepo, SecretRow, SqlSecretRepo};
use gw_db::repo::settings::{SettingRepo, SettingRow, SqlSettingRepo};
use gw_db::repo::steam_import_failures::{
    FailureQuery, FailureSort, SqlSteamImportFailureRepo, SteamImportFailureRepo,
    SteamImportFailureRow,
};
use gw_db::{Db, DbError, new_id};
use harness::with_each_backend;

const T0: &str = "2026-01-01T00:00:00.000Z";
const T1: &str = "2026-01-02T00:00:00.000Z";
const T2: &str = "2026-01-03T00:00:00.000Z";

fn row(app_id: i64, reason: &str, excluded: bool, recheck: Option<&str>) -> SteamImportFailureRow {
    SteamImportFailureRow {
        app_id,
        name: format!("App {app_id}"),
        reason: reason.to_owned(),
        failure_count: 1,
        last_attempt_at: T0.to_owned(),
        next_recheck_at: recheck.map(str::to_owned),
        excluded,
    }
}

fn query() -> FailureQuery {
    FailureQuery {
        reason: None,
        excluded: None,
        sort: FailureSort::AppId,
        descending: false,
        offset: 0,
        limit: 50,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn failures_upsert_skip_list_and_clear() {
    with_each_backend(|db, _| async move {
        let repo = SqlSteamImportFailureRepo::new(db);
        repo.upsert(&row(10, "not_game", true, None))
            .await
            .expect("insert");
        repo.upsert(&row(20, "no_server", true, Some(T1)))
            .await
            .expect("insert");
        repo.upsert(&row(30, "error", false, Some(T1)))
            .await
            .expect("insert");

        let mut again = row(30, "error", false, Some(T1));
        again.failure_count = 3;
        again.excluded = true;
        again.next_recheck_at = Some(T2.to_owned());
        repo.upsert(&again).await.expect("replace");
        assert_eq!(repo.get(30).await.expect("get"), Some(again));
        assert_eq!(repo.get(99).await.expect("get"), None);

        let mut skipped = repo.skipped_ids(T0).await.expect("skipped");
        skipped.sort_unstable();
        assert_eq!(skipped, vec![10, 20, 30]);
        // Rechecks that have passed are no longer skipped; unset ones never lapse.
        let mut later = repo.skipped_ids(T1).await.expect("skipped");
        later.sort_unstable();
        assert_eq!(later, vec![10, 30]);

        let (rows, total) = repo.list(&query()).await.expect("list");
        assert_eq!((rows.len(), total), (3, 3));
        let filtered = FailureQuery {
            reason: Some("no_server".into()),
            ..query()
        };
        let (rows, total) = repo.list(&filtered).await.expect("list");
        assert_eq!((rows.len(), total), (1, 1));
        let open = FailureQuery {
            excluded: Some(false),
            ..query()
        };
        assert_eq!(repo.list(&open).await.expect("list").1, 0);

        assert!(repo.clear(10).await.expect("clear"));
        assert!(!repo.clear(10).await.expect("clear"));
    })
    .await;
}

async fn put_setting(db: &Db, key: &str, json: Option<&str>, secret: Option<&str>) {
    let row = SettingRow {
        key: key.to_owned(),
        value_json: json.map(str::to_owned),
        secret_id: secret.map(str::to_owned),
        version: 1,
        updated_by: None,
        updated_at: T0.to_owned(),
    };
    let repo = SqlSettingRepo::new(db.clone());
    db.tx(move |tx| Box::pin(async move { repo.upsert_in(tx, &row).await }))
        .await
        .expect("store the setting");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_upgrade_removes_retired_settings_and_old_verdicts() {
    with_each_backend(|db, backend| async move {
        let secrets = SqlSecretRepo::new(db.clone());
        let secret = |marker: u8| SecretRow {
            id: new_id(),
            key_id: "kek".to_owned(),
            wrapped_dek: vec![marker; 60],
            nonce: vec![marker; 12],
            ciphertext: vec![marker; 24],
            aad_hash: vec![marker; 32],
        };
        let (retired, other) = (secret(1), secret(2));
        secrets.insert(&retired).await.expect("insert");
        secrets.insert(&other).await.expect("insert");
        put_setting(&db, "steam.web_api_key", None, Some(&retired.id)).await;
        put_setting(&db, "smtp.password", None, Some(&other.id)).await;
        put_setting(&db, "steam.sync_enabled", Some("true"), None).await;
        put_setting(&db, "steam.filter_mode", Some(r#""lenient""#), None).await;
        put_setting(&db, "steam.server_name_patterns", Some(r#"["x"]"#), None).await;
        put_setting(&db, "steam.excluded_name_patterns", Some(r#"["y"]"#), None).await;
        let failures = SqlSteamImportFailureRepo::new(db.clone());
        failures
            .upsert(&row(258_550, "no_server", true, Some(T1)))
            .await
            .expect("insert");

        // The migration already ran on the empty database; an upgrade runs it on these rows. A
        // server without a key is the second round.
        for _ in 0..2 {
            let ran = match &db {
                Db::Sqlite(p) => sqlx::raw_sql(include_str!(
                    "../../migrations/sqlite/20261225120000_steam_server_list.sql"
                ))
                .execute(&p.writer)
                .await
                .map(|_| ()),
                Db::Postgres(p) => sqlx::raw_sql(include_str!(
                    "../../migrations/postgres/20261225120000_steam_server_list.sql"
                ))
                .execute(&p.pool)
                .await
                .map(|_| ()),
            };
            ran.expect("run the migration");
            let keys: Vec<String> = SqlSettingRepo::new(db.clone())
                .list()
                .await
                .expect("list")
                .into_iter()
                .map(|s| s.key)
                .collect();
            assert_eq!(
                keys,
                [
                    "smtp.password",
                    "steam.excluded_name_patterns",
                    "steam.sync_enabled"
                ],
                "{backend:?}"
            );
            assert!(matches!(
                secrets.get(&retired.id).await,
                Err(DbError::NotFound)
            ));
            assert_eq!(secrets.get(&other.id).await.expect("kept"), other);
            assert_eq!(failures.get(258_550).await.expect("get"), None);
        }
    })
    .await;
}
