#![allow(
    clippy::unwrap_used,
    clippy::assert_is_empty,
    clippy::single_match_else
)]

use std::path::Path;
use std::process::Command;

use sqlx::SqliteConnection;
use sqlx::migrate::{Migration, MigrationType, Migrator};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions, Connection, SqlSafeStr};

use super::runtime_db::{lint_additive, migrator};
use super::*;

const SENTINEL: &[u8] = b"PLAINTEXT-SENTINEL-0123456789-abcdef";
const SERVER: &str = "11111111-1111-4111-8111-111111111111";
const ABORT_DIR_VAR: &str = "GW_WOVEN_STATE_ABORT_DIR";
const ABORT_MODE_VAR: &str = "GW_WOVEN_STATE_ABORT_MODE";

async fn open(dir: &Path) -> StateStore {
    StateStore::open(dir, Principal::CurrentUser).await.unwrap()
}

fn server(id: &str) -> ServerRecord {
    ServerRecord {
        server_id: id.to_owned(),
        game_id: "minecraft".to_owned(),
        install_dir: "/srv/one".to_owned(),
        desired_state: "running".to_owned(),
        actual_state: "stopped".to_owned(),
        build_version: Some("1.0".to_owned()),
        definition_json: r#"{"id":"minecraft"}"#.to_owned(),
        config_hash: "abc".to_owned(),
        updated_at: 10,
    }
}

fn launch(server_id: &str, launch_id: &str) -> RuntimeRecord {
    let mut record = RuntimeRecord::new(server_id, launch_id, RuntimeKind::Systemd, 100);
    record.unit_name = Some(format!("gw-game@{server_id}.service"));
    record
}

fn read_all_state_files(dir: &Path) -> Vec<u8> {
    let mut bytes = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            bytes.extend(std::fs::read(path).unwrap());
        }
    }
    bytes
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Runs in a child process: do the work named by the mode, then abort without closing
/// anything. Does nothing in a normal test run.
#[tokio::test]
async fn abort_child() {
    let (Some(dir), Some(mode)) = (
        std::env::var_os(ABORT_DIR_VAR),
        std::env::var_os(ABORT_MODE_VAR),
    ) else {
        return;
    };
    let store = open(Path::new(&dir)).await;
    match mode.to_str().unwrap() {
        "uncommitted" => {
            let mut tx = store.woven_pool.begin().await.unwrap();
            sqlx::query(
                "INSERT INTO servers (server_id, game_id, install_dir, desired_state, \
                 actual_state, definition_json, config_hash, updated_at) \
                 VALUES ('half', 'g', '/x', 'running', 'stopped', '{}', 'h', 1)",
            )
            .execute(&mut *tx)
            .await
            .unwrap();
            std::fs::write(Path::new(&dir).join("reached-abort"), b"").unwrap();
            std::process::abort();
        }
        _ => {
            store.servers.upsert(&server(SERVER)).await.unwrap();
            store
                .runtime
                .register_launch(&launch(SERVER, "launch-1"), SENTINEL)
                .await
                .unwrap();
            std::fs::write(Path::new(&dir).join("reached-abort"), b"").unwrap();
            std::process::abort();
        }
    }
}

fn run_aborting_child(dir: &Path, mode: &str) {
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "state::tests::abort_child", "--test-threads=1"])
        .env(ABORT_DIR_VAR, dir)
        .env(ABORT_MODE_VAR, mode)
        .status()
        .unwrap();
    assert!(!status.success(), "child should have aborted");
    assert!(
        dir.join("reached-abort").exists(),
        "child failed before the abort point"
    );
}

#[tokio::test]
async fn abort_mid_transaction_leaves_the_database_consistent() {
    let dir = tempfile::tempdir().unwrap();
    open(dir.path()).await.close().await;
    run_aborting_child(dir.path(), "uncommitted");
    let store = open(dir.path()).await;
    assert!(store.servers.list().await.unwrap().is_empty());
    sqlx::query_scalar::<_, String>("PRAGMA integrity_check")
        .fetch_one(&store.woven_pool)
        .await
        .map(|r| assert_eq!(r, "ok"))
        .unwrap();
}

#[tokio::test]
async fn committed_rows_survive_an_abort_and_the_ipc_secret_stays_sealed() {
    let dir = tempfile::tempdir().unwrap();
    open(dir.path()).await.close().await;
    run_aborting_child(dir.path(), "committed");

    let store = open(dir.path()).await;
    assert_eq!(
        store.servers.get(SERVER).await.unwrap().unwrap(),
        server(SERVER)
    );
    let record = store.runtime.get(SERVER).await.unwrap().unwrap();
    assert_eq!(record.launch_id, "launch-1");
    assert_eq!(record.ipc_secret_name, "ipc/launch-1");
    let secret = store.runtime.ipc_secret(SERVER).await.unwrap().unwrap();
    assert_eq!(secret.as_slice(), SENTINEL);

    store.close().await;
    let bytes = read_all_state_files(dir.path());
    assert!(!contains(&bytes, SENTINEL), "secret found in plaintext");
}

#[tokio::test]
async fn secrets_round_trip_and_never_reach_disk_in_plaintext() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path()).await;
    store.local_secrets.put("rcon/one", SENTINEL).await.unwrap();
    assert_eq!(
        store
            .local_secrets
            .get("rcon/one")
            .await
            .unwrap()
            .unwrap()
            .as_slice(),
        SENTINEL
    );
    assert!(store.local_secrets.get("missing").await.unwrap().is_none());
    store
        .local_secrets
        .put("rcon/one", b"replaced")
        .await
        .unwrap();
    assert_eq!(
        store
            .local_secrets
            .get("rcon/one")
            .await
            .unwrap()
            .unwrap()
            .as_slice(),
        b"replaced"
    );
    store.local_secrets.put("rcon/one", SENTINEL).await.unwrap();
    assert_eq!(store.local_secrets.names().await.unwrap(), ["rcon/one"]);
    store.close().await;

    let bytes = read_all_state_files(dir.path());
    assert!(!contains(&bytes, SENTINEL));
    let identity = read_all_state_files(&dir.path().join("identity"));
    assert!(!contains(&identity, SENTINEL));
}

#[tokio::test]
async fn a_secret_row_cannot_be_moved_to_another_name() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path()).await;
    store.local_secrets.put("a", b"value").await.unwrap();
    sqlx::query("UPDATE local_secrets SET name = 'b'")
        .execute(&store.woven_pool)
        .await
        .unwrap();
    assert!(matches!(
        store.local_secrets.get("b").await,
        Err(StateError::Secret { .. })
    ));
}

#[tokio::test]
async fn a_lost_local_key_is_refused_while_secrets_exist() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path()).await;
    store.local_secrets.put("a", b"value").await.unwrap();
    store.close().await;
    std::fs::remove_file(dir.path().join("identity").join("local.key")).unwrap();
    let error = StateStore::open(dir.path(), Principal::CurrentUser)
        .await
        .unwrap_err();
    assert!(matches!(error, StateError::KeyMissing { .. }), "{error}");
}

#[tokio::test]
async fn outbox_keeps_order_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path()).await;
    for n in 0..5 {
        store
            .outbox
            .push(OutboxClass::Event, &format!("{{\"n\":{n}}}"), n)
            .await
            .unwrap();
    }
    store.close().await;
    let store = open(dir.path()).await;
    let next = store
        .outbox
        .push(OutboxClass::Result, "{\"n\":5}", 5)
        .await
        .unwrap()
        .unwrap();
    let rows = store.outbox.peek(100).await.unwrap();
    let order: Vec<_> = rows.iter().map(|r| r.envelope_json.clone()).collect();
    assert_eq!(
        order,
        [
            "{\"n\":0}",
            "{\"n\":1}",
            "{\"n\":2}",
            "{\"n\":3}",
            "{\"n\":4}",
            "{\"n\":5}"
        ]
    );
    assert_eq!(rows.last().unwrap().id, next);
    assert_eq!(store.outbox.ack_through(rows[2].id).await.unwrap(), 3);
    store.outbox.record_attempt(next).await.unwrap();
    let rest = store.outbox.peek(100).await.unwrap();
    assert_eq!(rest.len(), 3);
    assert!(rest.iter().all(|r| r.attempts == 1));
    assert!(rest[0].id > rows[2].id);
}

#[tokio::test]
async fn outbox_cap_drops_metrics_then_events_and_never_results() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path()).await;
    let cap = 6;
    let push = |class, text: &'static str| {
        let outbox = store.outbox.clone();
        async move { outbox.push_capped(class, text, 0, cap).await.unwrap() }
    };
    push(OutboxClass::Result, "r1").await;
    push(OutboxClass::Metric, "m1").await;
    push(OutboxClass::Event, "e1").await;
    push(OutboxClass::Metric, "m2").await;
    push(OutboxClass::Result, "r2").await;
    push(OutboxClass::Metric, "m3").await;
    assert_eq!(store.outbox.count().await.unwrap(), 6);

    // Full: a new result evicts the oldest metric.
    assert!(push(OutboxClass::Result, "r3").await.is_some());
    let texts = |rows: Vec<OutboxRow>| {
        rows.into_iter()
            .map(|r| r.envelope_json)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        texts(store.outbox.peek(100).await.unwrap()),
        ["r1", "e1", "m2", "r2", "m3", "r3"]
    );
    push(OutboxClass::Result, "r4").await;
    push(OutboxClass::Result, "r5").await;
    // Metrics are gone, so events go next.
    assert!(push(OutboxClass::Result, "r6").await.is_some());
    assert_eq!(
        texts(store.outbox.peek(100).await.unwrap()),
        ["r1", "r2", "r3", "r4", "r5", "r6"]
    );
    // Only results left: a metric is dropped itself, a result is kept beyond the cap.
    assert!(push(OutboxClass::Metric, "m4").await.is_none());
    assert!(push(OutboxClass::Result, "r7").await.is_some());
    assert_eq!(store.outbox.count().await.unwrap(), 7);
}

#[tokio::test]
async fn replacing_woven_db_with_an_older_copy_keeps_runtime_state() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path()).await;
    store.servers.upsert(&server("old")).await.unwrap();
    store.close().await;
    let snapshot = dir.path().join("snapshot.db");
    std::fs::copy(dir.path().join(WOVEN_DB_FILE), &snapshot).unwrap();

    let store = open(dir.path()).await;
    store.servers.upsert(&server("new")).await.unwrap();
    store
        .runtime
        .register_launch(&launch(SERVER, "launch-2"), SENTINEL)
        .await
        .unwrap();
    store.journal.begin("cmd-1", "start", 5).await.unwrap();
    store
        .journal
        .finish("cmd-1", JournalStatus::Succeeded, "{}", 6)
        .await
        .unwrap();
    store.close().await;
    std::fs::copy(&snapshot, dir.path().join(WOVEN_DB_FILE)).unwrap();

    let store = open(dir.path()).await;
    let ids: Vec<_> = store
        .servers
        .list()
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.server_id)
        .collect();
    assert_eq!(ids, ["old"]);
    assert_eq!(
        store.runtime.get(SERVER).await.unwrap().unwrap().launch_id,
        "launch-2"
    );
    assert_eq!(
        store
            .runtime
            .ipc_secret(SERVER)
            .await
            .unwrap()
            .unwrap()
            .as_slice(),
        SENTINEL
    );
    assert_eq!(
        store.journal.unacknowledged_results().await.unwrap().len(),
        1
    );
}

#[tokio::test]
async fn register_launch_replaces_the_previous_secret_and_remove_clears_it() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path()).await;
    store
        .runtime
        .register_launch(&launch(SERVER, "l1"), b"one")
        .await
        .unwrap();
    store
        .runtime
        .register_launch(&launch(SERVER, "l2"), b"two")
        .await
        .unwrap();
    let names: Vec<String> = sqlx::query_scalar("SELECT name FROM runtime_secrets")
        .fetch_all(&store.runtime_pool)
        .await
        .unwrap();
    assert_eq!(names, ["ipc/l2"]);

    store
        .runtime
        .set_unit_identity(SERVER, "abcd", 42)
        .await
        .unwrap();
    store.runtime.set_console_seq(SERVER, 10).await.unwrap();
    store.runtime.set_console_seq(SERVER, 4).await.unwrap();
    store.runtime.mark_attached(SERVER, 200).await.unwrap();
    store
        .runtime
        .set_shim_info(SERVER, "1.2.3", 1)
        .await
        .unwrap();
    let record = store.runtime.get(SERVER).await.unwrap().unwrap();
    assert_eq!(record.invocation_id.as_deref(), Some("abcd"));
    assert_eq!(record.main_pid, Some(42));
    assert_eq!(record.console_seq, 10);
    assert_eq!(record.last_attached_at, Some(200));
    assert_eq!(record.shim_protocol, Some(1));

    assert!(store.runtime.remove(SERVER).await.unwrap());
    assert!(!store.runtime.remove(SERVER).await.unwrap());
    assert!(store.runtime.list().await.unwrap().is_empty());
    assert!(store.runtime.ipc_secret(SERVER).await.unwrap().is_none());
    let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM runtime_secrets")
        .fetch_one(&store.runtime_pool)
        .await
        .unwrap();
    assert_eq!(left, 0);
}

#[tokio::test]
async fn journal_deduplicates_replays_and_prunes() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path()).await;
    let day = 24 * 60 * 60;
    assert_eq!(
        store.journal.begin("c1", "start", 1).await.unwrap(),
        Received::New
    );
    assert!(matches!(
        store.journal.begin("c1", "start", 2).await.unwrap(),
        Received::Repeat(entry) if entry.received_at == 1
    ));
    assert_eq!(store.journal.start_attempt("c1").await.unwrap(), 1);
    assert_eq!(store.journal.in_flight().await.unwrap().len(), 1);
    assert!(
        store
            .journal
            .finish("c1", JournalStatus::Running, "{}", 3)
            .await
            .is_err()
    );
    store
        .journal
        .finish("c1", JournalStatus::Failed, "{\"ok\":false}", 3)
        .await
        .unwrap();
    assert!(store.journal.in_flight().await.unwrap().is_empty());
    let pending = store.journal.unacknowledged_results().await.unwrap();
    assert_eq!(pending[0].result_json.as_deref(), Some("{\"ok\":false}"));
    store.journal.acknowledge("c1", 4).await.unwrap();
    assert!(
        store
            .journal
            .unacknowledged_results()
            .await
            .unwrap()
            .is_empty()
    );

    store
        .journal
        .begin("c2", "stop", 3 + 7 * day)
        .await
        .unwrap();
    assert_eq!(store.journal.prune(3 + 7 * day).await.unwrap(), 0);
    assert_eq!(store.journal.prune(4 + 7 * day).await.unwrap(), 1);
    assert!(store.journal.get("c1").await.unwrap().is_none());
    assert!(store.journal.get("c2").await.unwrap().is_some());
}

#[tokio::test]
async fn journal_reopens_restarted_commands_and_forgets_acknowledgments() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path()).await;
    let journal = &store.journal;
    journal.begin("c1", "start", 1).await.unwrap();
    assert!(
        !journal.reopen("c1").await.unwrap(),
        "an open row is left alone"
    );
    journal
        .finish("c1", JournalStatus::Canceled, "{}", 2)
        .await
        .unwrap();
    assert_eq!(
        journal.get("c1").await.unwrap().unwrap().status,
        JournalStatus::Canceled
    );
    journal.acknowledge("c1", 3).await.unwrap();
    assert!(journal.unacknowledged_results().await.unwrap().is_empty());
    assert_eq!(journal.reset_acknowledgments().await.unwrap(), 1);
    assert_eq!(journal.unacknowledged_results().await.unwrap().len(), 1);

    assert!(journal.reopen("c1").await.unwrap());
    let entry = journal.get("c1").await.unwrap().unwrap();
    assert_eq!(entry.status, JournalStatus::Received);
    assert_eq!((entry.result_json, entry.finished_at), (None, None));
    assert_eq!(journal.in_flight().await.unwrap().len(), 1);
}

#[tokio::test]
async fn outbox_reads_after_a_cursor_and_deletes_single_rows() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path()).await;
    let mut ids = Vec::new();
    for n in 0..4 {
        let id = store
            .outbox
            .push(OutboxClass::Event, &format!("{{\"n\":{n}}}"), 1)
            .await
            .unwrap()
            .unwrap();
        ids.push(id);
    }
    let after = store.outbox.peek_after(ids[1], 10).await.unwrap();
    assert_eq!(after.iter().map(|r| r.id).collect::<Vec<_>>(), ids[2..]);
    assert!(store.outbox.delete(ids[2]).await.unwrap());
    assert!(!store.outbox.delete(ids[2]).await.unwrap());
    let rest = store.outbox.peek_after(0, 10).await.unwrap();
    assert_eq!(
        rest.iter().map(|r| r.id).collect::<Vec<_>>(),
        [ids[0], ids[1], ids[3]]
    );
}

#[tokio::test]
async fn servers_upsert_in_place_and_reject_tampered_definitions() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path()).await;
    let mut record = server(SERVER);
    store.servers.upsert(&record).await.unwrap();
    record.build_version = None;
    record.desired_state = "stopped".to_owned();
    store.servers.upsert(&record).await.unwrap();
    assert_eq!(store.servers.list().await.unwrap(), [record.clone()]);
    assert!(
        store
            .servers
            .set_actual_state(SERVER, "running", 20)
            .await
            .unwrap()
    );
    let loaded = store.servers.get(SERVER).await.unwrap().unwrap();
    assert_eq!(
        (loaded.actual_state.as_str(), loaded.updated_at),
        ("running", 20)
    );
    assert_eq!(loaded.desired_state, "stopped");
    let parsed: serde_json::Value = loaded.definition().unwrap();
    assert_eq!(parsed["id"], "minecraft");
    assert!(loaded.definition::<Vec<String>>().is_err());

    sqlx::query("UPDATE servers SET definition_json = 'not json'")
        .execute(&store.woven_pool)
        .await
        .unwrap();
    assert!(matches!(
        store.servers.get(SERVER).await,
        Err(StateError::Invalid { .. })
    ));
    assert!(store.servers.delete(SERVER).await.unwrap());
}

#[tokio::test]
async fn settings_and_host_boot_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path()).await;
    assert!(store.settings.get("k").await.unwrap().is_none());
    store.settings.set("k", "v1").await.unwrap();
    store.settings.set("k", "v2").await.unwrap();
    assert_eq!(
        store.settings.get("k").await.unwrap().as_deref(),
        Some("v2")
    );

    assert!(store.host_boot.record("boot-a", 1).await.unwrap().is_none());
    let previous = store.host_boot.record("boot-b", 2).await.unwrap().unwrap();
    assert_eq!(
        (previous.boot_id.as_str(), previous.recorded_at),
        ("boot-a", 1)
    );
    assert_eq!(
        store.host_boot.get().await.unwrap().unwrap().boot_id,
        "boot-b"
    );
    store.checkpoint_woven().await.unwrap();
}

#[test]
fn lint_rejects_non_additive_runtime_statements() {
    for bad in [
        "DROP TABLE server_runtime;",
        "DROP INDEX command_journal_finished;",
        "ALTER TABLE server_runtime RENAME TO other;",
        "ALTER TABLE server_runtime RENAME COLUMN launch_id TO id;",
        "ALTER TABLE server_runtime DROP COLUMN launch_id;",
        "ALTER TABLE server_runtime ALTER COLUMN main_pid TYPE TEXT;",
        "ALTER TABLE server_runtime ADD COLUMN extra TEXT NOT NULL;",
        "CREATE TABLE a (x INTEGER); -- fine\nDELETE FROM a;",
        "UPDATE server_runtime SET main_pid = NULL;",
        "/* hidden */ DROP TABLE a;",
    ] {
        assert!(lint_additive(bad).is_err(), "accepted: {bad}");
    }
    for good in [
        "CREATE TABLE a (x TEXT); CREATE INDEX a_x ON a (x);",
        "ALTER TABLE server_runtime ADD COLUMN extra TEXT;",
        "ALTER TABLE server_runtime ADD COLUMN extra INTEGER NOT NULL DEFAULT 0;",
        "-- DROP TABLE in a comment\nCREATE TABLE b (note TEXT DEFAULT 'DROP TABLE x');",
        "INSERT INTO host_boot (id, boot_id, recorded_at) VALUES (1, 'x', 0);",
    ] {
        assert!(lint_additive(good).is_ok(), "rejected: {good}");
    }
}

#[test]
fn shipped_runtime_migrations_are_additive() {
    let migrator = migrator();
    assert!(migrator.iter().count() >= 1);
    for migration in migrator.iter() {
        lint_additive(migration.sql.as_str())
            .unwrap_or_else(|reason| panic!("migration {}: {reason}", migration.version));
    }
}

async fn raw_connection(path: &Path) -> SqliteConnection {
    SqliteConnectOptions::new()
        .filename(path)
        .connect()
        .await
        .unwrap()
}

#[tokio::test]
async fn a_runtime_db_migrated_by_a_newer_release_still_works() {
    let dir = tempfile::tempdir().unwrap();
    open(dir.path()).await.close().await;
    let path = dir.path().join(RUNTIME_DB_FILE);

    let mut migrations: Vec<Migration> = migrator().iter().cloned().collect();
    migrations.push(Migration::new(
        99_999_999_999_999,
        "future".into(),
        MigrationType::Simple,
        "ALTER TABLE server_runtime ADD COLUMN future_flag TEXT; \
         CREATE TABLE future_table (id INTEGER PRIMARY KEY);"
            .into_sql_str(),
        false,
    ));
    let mut conn = raw_connection(&path).await;
    Migrator::with_migrations(migrations)
        .run(&mut conn)
        .await
        .unwrap();
    conn.close().await.unwrap();

    let store = open(dir.path()).await;
    store
        .runtime
        .register_launch(&launch(SERVER, "l1"), b"s")
        .await
        .unwrap();
    store.runtime.set_console_seq(SERVER, 3).await.unwrap();
    assert_eq!(store.runtime.list().await.unwrap().len(), 1);
    assert_eq!(
        store
            .runtime
            .get(SERVER)
            .await
            .unwrap()
            .unwrap()
            .console_seq,
        3
    );
    store.journal.begin("c", "k", 1).await.unwrap();
}

#[tokio::test]
async fn a_previous_runtime_schema_with_data_opens_with_the_current_code() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path()).unwrap();
    let keystore = Keystore::new(dir.path().to_path_buf(), Principal::CurrentUser).unwrap();
    let path = dir.path().join(RUNTIME_DB_FILE);
    keystore.prepare_file(&path).unwrap();

    // Every migration except the newest, as the previous release shipped them.
    let all: Vec<Migration> = migrator().iter().cloned().collect();
    let previous: Vec<Migration> = all[..all.len() - 1].to_vec();
    let mut conn = raw_connection(&path).await;
    if previous.is_empty() {
        // The first release has no predecessor; start from its own schema.
        Migrator::with_migrations(all.clone())
            .run(&mut conn)
            .await
            .unwrap();
    } else {
        Migrator::with_migrations(previous)
            .run(&mut conn)
            .await
            .unwrap();
    }
    sqlx::query(
        "INSERT INTO command_journal (command_id, kind, received_at, status) \
         VALUES ('old', 'start', 1, 'received')",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    conn.close().await.unwrap();

    let store = open(dir.path()).await;
    assert!(matches!(
        store.journal.begin("old", "start", 9).await.unwrap(),
        Received::Repeat(_)
    ));
}

/// A state directory whose `file` records another checksum for its first migration, as a
/// release with a replaced schema left it.
async fn replaced_schema(dir: &Path, file: &str) {
    open(dir).await.close().await;
    let mut conn = raw_connection(&dir.join(file)).await;
    sqlx::query(
        "UPDATE _sqlx_migrations SET checksum = X'00' \
         WHERE version = (SELECT MIN(version) FROM _sqlx_migrations)",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    // A later release's migration that is still pending must not run either.
    sqlx::query(
        "DELETE FROM _sqlx_migrations \
         WHERE version = (SELECT MAX(version) FROM _sqlx_migrations)",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    conn.close().await.unwrap();
}

#[tokio::test]
async fn state_of_a_release_with_a_replaced_schema_is_refused_and_left_unchanged() {
    for file in [WOVEN_DB_FILE, RUNTIME_DB_FILE] {
        let dir = tempfile::tempdir().unwrap();
        replaced_schema(dir.path(), file).await;
        let path = dir.path().join(file);
        let before = std::fs::read(&path).unwrap();

        let error = StateStore::open(dir.path(), Principal::CurrentUser)
            .await
            .unwrap_err();
        assert!(
            matches!(&error, StateError::Replaced { path: refused } if *refused == path),
            "{file}: {error}"
        );
        let text = error.to_string();
        assert!(text.contains("a fresh installation is needed"), "{text}");
        assert!(!text.contains('\n'), "{text}");
        assert_eq!(std::fs::read(&path).unwrap(), before, "{file} changed");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_readable_database_file_is_refused() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    open(dir.path()).await.close().await;
    for name in [WOVEN_DB_FILE, RUNTIME_DB_FILE, "identity/local.key"] {
        let path = dir.path().join(name);
        let mode = |p: &PathBuf| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600, "{name}");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let error = StateStore::open(dir.path(), Principal::CurrentUser)
            .await
            .unwrap_err();
        assert!(matches!(error, StateError::Keystore(_)), "{name}: {error}");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    open(dir.path()).await.close().await;
}

#[cfg(windows)]
#[tokio::test]
async fn database_files_and_key_carry_a_protected_acl_and_a_widened_one_is_refused() {
    use crate::keystore::windows_acl::{self, SecurityAccess};
    use crate::keystore_windows_ffi;

    let dir = tempfile::tempdir().unwrap();
    open(dir.path()).await.close().await;
    let me = keystore_windows_ffi::current_user_sid().unwrap();
    for name in [WOVEN_DB_FILE, RUNTIME_DB_FILE, "identity\\local.key"] {
        let path = dir.path().join(name);
        let handle = windows_acl::open_object(&path, SecurityAccess::Read).unwrap();
        let info = keystore_windows_ffi::query(&handle).unwrap();
        assert!(info.protected, "{name}");
        assert!(
            info.aces
                .iter()
                .filter(|a| a.kind == keystore_windows_ffi::AceKind::Allow)
                .all(|a| a.sid.as_deref().is_some_and(|s| s == me
                    || s == windows_acl::SYSTEM_SID
                    || s == windows_acl::ADMINISTRATORS_SID)),
            "{name}"
        );
    }
    let path = dir.path().join(WOVEN_DB_FILE);
    {
        let file = windows_acl::open_object(&path, SecurityAccess::Dacl).unwrap();
        let widened = format!("{}(A;;FR;;;BU)", windows_acl::file_sddl(&me));
        keystore_windows_ffi::apply(&file, &widened).unwrap();
    }
    let error = StateStore::open(dir.path(), Principal::CurrentUser)
        .await
        .unwrap_err();
    assert!(
        matches!(error, StateError::Keystore(KeystoreError::Insecure { .. })),
        "{error}"
    );
}
