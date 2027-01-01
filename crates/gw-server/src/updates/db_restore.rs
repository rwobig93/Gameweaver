//! Restoring a database snapshot: after a failed or rolled-back update (run by the old binary
//! before it migrates) and by `gw-server restore` (server stopped). The sequence:
//!
//! 1. Carry-over export: audit rows from the snapshot's high-water mark on are read from the
//!    current database into a 0600 file next to the snapshot (reused if a crashed restore
//!    left one, so a second attempt never loses them).
//! 2. Restore. SQLite: the snapshot's hash is checked, `-wal` and `-shm` are removed and a
//!    verified copy is renamed over the database file. PostgreSQL: Gameweaver's schema is
//!    renamed aside, `pg_restore --single-transaction --no-owner` recreates it from the
//!    snapshot, and the renamed schema is dropped on success or renamed back on failure.
//!    Nothing outside Gameweaver's schema is touched.
//! 3. The exported audit rows the restored database lacks are re-appended unchanged (original
//!    time, actor and content), marked as carried over, and `update.db_restored` is audited.
//! 4. Every browser session is deleted, and API tokens revoked after the snapshot are revoked
//!    again, so the restore can bring back no credential.
//! 5. The auth-state changes the restore undid are listed from the carried-over rows and kept
//!    for admins as a notice.
//! 6. The restore is recorded in the restored database by snapshot hash, so it never runs
//!    twice.

use std::path::{Path, PathBuf};

use gw_db::repo::audit::{AuditQuery, AuditRepo, AuditRow, SqlAuditRepo};
use gw_db::repo::updates::{DbRestoreRow, SqlUpdateRepo, UpdateRepo};
use gw_db::{Db, DbConfig};
use gw_update::records::{DbKind, DbSnapshot};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::db_snapshot::{PG_TOOL_TIMEOUT, PgAccess, SnapshotError, sha256_file};
use super::pg_tools::{self, PgTools, ToolUse};
use crate::audit::{AuditActor, AuditEvent, AuditSink, DbAuditSink};
use crate::auth::{now, timestamp};

/// Audit rows read per page during the carry-over export.
const PAGE: u32 = 1000;
/// Rows a little older than the high-water mark are exported too; duplicates are skipped by
/// id, so the margin only covers rows the audit writer flushed late.
const MARGIN_MS: i64 = 60_000;
/// Most audit rows carried over by one restore.
const MAX_CARRIED: usize = 1_000_000;

/// Audit actions whose undoing changes who may sign in or what they may do.
const AUTH_PREFIXES: &[&str] = &[
    "user.",
    "role.",
    "grant.",
    "mfa.enable",
    "mfa.disable",
    "mfa.reset",
    "mfa.recovery_codes",
    "token.create",
    "token.revoke",
    "service_account.",
    "auth.identity_link",
    "auth.identity_unlink",
    "auth.provider_",
    "auth.register",
];

/// Why a restore failed.
#[derive(Debug, thiserror::Error)]
pub enum RestoreError {
    /// The snapshot file does not match its recorded hash or engine.
    #[error("{0}")]
    Snapshot(String),
    /// The database failed.
    #[error(transparent)]
    Db(#[from] gw_db::DbError),
    /// A file or tool failed.
    #[error(transparent)]
    Io(#[from] SnapshotError),
}

/// One auth-state change made after the snapshot that the restore undid.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct UndoneChange {
    /// When it was made, RFC 3339 UTC.
    pub at: String,
    /// Who made it.
    pub actor: String,
    /// The audit action, such as `role.assign`.
    pub action: String,
    /// What it changed.
    #[schema(required = true)]
    pub target_type: Option<String>,
    /// Id of what it changed.
    #[schema(required = true)]
    pub target_id: Option<String>,
    /// The audit summary.
    pub summary: String,
}

/// What a restore did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreOutcome {
    /// The restore's id in `update_db_restores`.
    pub id: String,
    /// Audit rows re-appended.
    pub carried_over: usize,
    /// Browser sessions deleted.
    pub sessions_revoked: u64,
    /// API tokens revoked again.
    pub tokens_revoked: u64,
    /// The auth-state changes undone.
    pub undone: Vec<UndoneChange>,
    /// Whether this snapshot had been restored already, so nothing was done.
    pub already: bool,
}

/// Who asked for the restore and the versions involved.
#[derive(Debug, Clone)]
pub struct RestoreContext {
    /// `rollback` or `cli`.
    pub source: &'static str,
    /// The audit actor.
    pub actor: AuditActor,
    /// Version the database is restored away from.
    pub from_version: Option<String>,
    /// Version the database belongs to again.
    pub to_version: Option<String>,
}

/// The database file of a SQLite URL.
pub fn sqlite_file(url: &str) -> Option<PathBuf> {
    let rest = url
        .strip_prefix("sqlite://")
        .or_else(|| url.strip_prefix("sqlite:"))?;
    let path = rest.split('?').next().unwrap_or(rest);
    (!path.is_empty()).then(|| PathBuf::from(path))
}

fn export_path(snapshot: &DbSnapshot) -> PathBuf {
    let path = Path::new(&snapshot.path);
    let dir = path.parent().unwrap_or(Path::new("."));
    dir.join(format!(
        "restore-carry-{}.json",
        snapshot.sha256.get(..16).unwrap_or("unknown")
    ))
}

/// Whether the snapshot with `sha256` was restored into `db` already.
pub async fn already_restored(db: &Db, sha256: &str) -> Result<bool, gw_db::DbError> {
    Ok(SqlUpdateRepo::new(db.clone())
        .restore_by_snapshot(sha256)
        .await?
        .is_some())
}

fn kind_matches(kind: DbKind, url: &str) -> bool {
    match kind {
        DbKind::Sqlite => url.starts_with("sqlite:"),
        DbKind::Postgres => url.starts_with("postgres://") || url.starts_with("postgresql://"),
    }
}

/// Restores `snapshot` into the database at `db_config`, which no server may be using.
pub async fn restore(
    db_config: &DbConfig,
    snapshot: &DbSnapshot,
    pg: &PgAccess,
    context: &RestoreContext,
) -> Result<RestoreOutcome, RestoreError> {
    if !kind_matches(snapshot.kind, &db_config.url) {
        return Err(RestoreError::Snapshot(
            "the snapshot is for another database engine than database.url".into(),
        ));
    }
    let snapshot_file = PathBuf::from(&snapshot.path);
    let actual = sha256_file(&snapshot_file)?;
    if actual != snapshot.sha256 {
        return Err(RestoreError::Snapshot(format!(
            "{} does not match its recorded SHA-256",
            snapshot_file.display()
        )));
    }

    let current = Db::connect(db_config).await?;
    if matches!(current, Db::Postgres(_))
        && let Err(error) = recover_aside_schema(&current).await
    {
        current.close().await;
        return Err(error);
    }
    if already_restored(&current, &snapshot.sha256)
        .await
        .unwrap_or(false)
    {
        current.close().await;
        return Ok(RestoreOutcome {
            id: String::new(),
            carried_over: 0,
            sessions_revoked: 0,
            tokens_revoked: 0,
            undone: Vec::new(),
            already: true,
        });
    }
    // Tools that cannot restore are refused before anything is written or renamed.
    let tools = match &current {
        Db::Sqlite(_) => None,
        Db::Postgres(_) => match pg.tools(&current, ToolUse::Restore).await {
            Ok(tools) => Some(tools),
            Err(error) => {
                current.close().await;
                return Err(error.into());
            }
        },
    };
    let export = export_path(snapshot);
    let rows = if let Some(rows) = read_export(&export) {
        rows
    } else {
        let rows = export_audit(&current, snapshot.audit_high_water).await?;
        write_export(&export, &rows)?;
        rows
    };
    match tools {
        None => {
            current.close().await;
            let file = sqlite_file(&db_config.url)
                .ok_or_else(|| RestoreError::Snapshot("database.url names no file".into()))?;
            replace_sqlite(&file, &snapshot_file, &snapshot.sha256)?;
        }
        Some(tools) => {
            let result = restore_postgres(&current, &snapshot_file, pg, &tools).await;
            current.close().await;
            result?;
        }
    }

    let db = Db::connect(db_config).await?;
    let result = finish(&db, snapshot, rows, context).await;
    db.close().await;
    let outcome = result?;
    let _ = std::fs::remove_file(&export);
    Ok(outcome)
}

async fn export_audit(db: &Db, high_water: i64) -> Result<Vec<AuditRow>, RestoreError> {
    let from = time::OffsetDateTime::from_unix_timestamp_nanos(
        i128::from(high_water.saturating_sub(MARGIN_MS).max(0)) * 1_000_000,
    )
    .map_or_else(|_| "1970-01-01T00:00:00.000Z".to_owned(), timestamp);
    let repo = SqlAuditRepo::new(db.clone());
    let mut rows = Vec::new();
    let mut before = None;
    loop {
        let page = repo
            .query(&AuditQuery {
                from: Some(from.clone()),
                before_id: before.clone(),
                limit: PAGE,
                ..AuditQuery::default()
            })
            .await?;
        let done = page.len() < PAGE as usize;
        before = page.last().map(|r| r.id.clone());
        rows.extend(page);
        if done || rows.len() >= MAX_CARRIED {
            break;
        }
    }
    rows.reverse();
    Ok(rows)
}

#[derive(Serialize, Deserialize)]
struct ExportedRow {
    id: String,
    at: String,
    actor_type: String,
    actor_id: Option<String>,
    actor_display: String,
    action: String,
    target_type: Option<String>,
    target_id: Option<String>,
    outcome: String,
    ip: Option<String>,
    request_id: Option<String>,
    summary: String,
    changes: Option<String>,
}

impl From<&AuditRow> for ExportedRow {
    fn from(r: &AuditRow) -> Self {
        Self {
            id: r.id.clone(),
            at: r.at.clone(),
            actor_type: r.actor_type.clone(),
            actor_id: r.actor_id.clone(),
            actor_display: r.actor_display.clone(),
            action: r.action.clone(),
            target_type: r.target_type.clone(),
            target_id: r.target_id.clone(),
            outcome: r.outcome.clone(),
            ip: r.ip.clone(),
            request_id: r.request_id.clone(),
            summary: r.summary.clone(),
            changes: r.changes.clone(),
        }
    }
}

impl From<ExportedRow> for AuditRow {
    fn from(r: ExportedRow) -> Self {
        Self {
            id: r.id,
            at: r.at,
            actor_type: r.actor_type,
            actor_id: r.actor_id,
            actor_display: r.actor_display,
            action: r.action,
            target_type: r.target_type,
            target_id: r.target_id,
            outcome: r.outcome,
            ip: r.ip,
            request_id: r.request_id,
            summary: r.summary,
            changes: r.changes,
        }
    }
}

fn write_export(path: &Path, rows: &[AuditRow]) -> Result<(), RestoreError> {
    let exported: Vec<ExportedRow> = rows.iter().map(ExportedRow::from).collect();
    let bytes = serde_json::to_vec(&exported)
        .map_err(|e| SnapshotError::Io(format!("cannot encode the audit export: {e}")))?;
    let tmp = path.with_extension("json.tmp");
    let _ = std::fs::remove_file(&tmp);
    let io = |e: std::io::Error| SnapshotError::Io(format!("{}: {e}", path.display()));
    {
        use std::io::Write;
        let mut file = super::create_private_file(&tmp).map_err(io)?;
        file.write_all(&bytes).map_err(io)?;
        file.sync_all().map_err(io)?;
    }
    std::fs::rename(&tmp, path).map_err(io)?;
    Ok(())
}

fn read_export(path: &Path) -> Option<Vec<AuditRow>> {
    let bytes = std::fs::read(path).ok()?;
    let rows: Vec<ExportedRow> = serde_json::from_slice(&bytes).ok()?;
    Some(rows.into_iter().map(AuditRow::from).collect())
}

fn replace_sqlite(file: &Path, snapshot: &Path, sha256: &str) -> Result<(), RestoreError> {
    let io = |what: &Path, e: std::io::Error| SnapshotError::Io(format!("{}: {e}", what.display()));
    let tmp = file.with_extension("restore-tmp");
    let _ = std::fs::remove_file(&tmp);
    std::fs::copy(snapshot, &tmp).map_err(|e| io(&tmp, e))?;
    if sha256_file(&tmp)? != sha256 {
        let _ = std::fs::remove_file(&tmp);
        return Err(RestoreError::Snapshot(
            "the copied snapshot does not match its SHA-256".into(),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| io(&tmp, e))?;
    }
    // A write-ahead log of the replaced database would be replayed into the restored one.
    for suffix in ["-wal", "-shm"] {
        let mut side = file.as_os_str().to_owned();
        side.push(suffix);
        match std::fs::remove_file(PathBuf::from(&side)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io(Path::new(&side), e).into()),
        }
    }
    std::fs::rename(&tmp, file).map_err(|e| io(file, e))?;
    Ok(())
}

async fn restore_postgres(
    db: &Db,
    snapshot: &Path,
    pg: &PgAccess,
    tools: &PgTools,
) -> Result<(), RestoreError> {
    let repo = SqlUpdateRepo::new(db.clone());
    let schema = repo.pg_schema().unwrap_or_default().to_owned();
    let connection = pg
        .connection
        .clone()
        .ok_or_else(|| RestoreError::Snapshot("database.url is not a PostgreSQL URL".into()))?;
    if let Some(problem) = schema_problem(&schema) {
        return Err(RestoreError::Snapshot(problem.into()));
    }
    let aside = format!(
        "{}{}",
        aside_prefix(&schema),
        jiff::Timestamp::now().as_second()
    );
    repo.pg_rename_schema_aside(&aside).await?;
    let dir = snapshot.parent().unwrap_or(Path::new(".")).to_path_buf();
    let mut args = vec![
        "--single-transaction".to_owned(),
        "--exit-on-error".to_owned(),
        "--no-owner".to_owned(),
        "--no-password".to_owned(),
    ];
    if let Some(database) = connection.database_name() {
        args.push(format!("--dbname={database}"));
    }
    args.push(snapshot.to_string_lossy().into_owned());
    let program = tools.pg_restore.clone();
    let result = tokio::task::spawn_blocking(move || {
        connection.with_env(&dir, |env| {
            pg_tools::run(&program, &args, env, PG_TOOL_TIMEOUT)
        })
    })
    .await
    .map_err(|e| SnapshotError::Io(e.to_string()))?;
    match result {
        Ok(()) if repo.pg_schema_exists(&schema).await? => {
            repo.pg_drop_schema(&aside).await?;
            Ok(())
        }
        Ok(()) => {
            rename_back(&repo, &aside).await?;
            Err(RestoreError::Snapshot(
                "the snapshot did not contain Gameweaver's schema; the original was kept".into(),
            ))
        }
        Err(error) => {
            rename_back(&repo, &aside).await?;
            Err(SnapshotError::Tool(error).into())
        }
    }
}

/// Puts the renamed-aside schema back; on failure the log names where the data now is.
async fn rename_back(repo: &SqlUpdateRepo, aside: &str) -> Result<(), RestoreError> {
    repo.pg_rename_schema_back(aside).await.inspect_err(|error| {
        tracing::error!(%error, schema = aside, "cannot rename the original schema back; the data is in that schema");
    })?;
    Ok(())
}

/// Why `schema` cannot be restored by renaming it aside, or `None` when it can. A shared
/// schema holds objects that are not Gameweaver's, and the restore drops the old one.
pub fn schema_problem(schema: &str) -> Option<&'static str> {
    (schema == "public").then_some(
        "database.pg_schema is \"public\", which may hold objects that are not Gameweaver's; use a dedicated schema",
    )
}

fn aside_prefix(schema: &str) -> String {
    format!("{}_pre_restore_", truncate(schema, 40))
}

/// What a restore that died half-way left behind.
#[derive(Debug, PartialEq, Eq)]
enum AsideRecovery {
    /// Nothing to repair.
    Nothing,
    /// The live schema is missing and this renamed-aside one holds the data.
    RenameBack(String),
    /// The live schema is missing and several renamed-aside ones exist.
    Ambiguous,
}

fn plan_aside_recovery(prefix: &str, live_exists: bool, schemas: &[String]) -> AsideRecovery {
    if live_exists {
        return AsideRecovery::Nothing;
    }
    let mut asides = schemas.iter().filter(|name| {
        name.strip_prefix(prefix)
            .is_some_and(|stamp| !stamp.is_empty() && stamp.bytes().all(|b| b.is_ascii_digit()))
    });
    match (asides.next(), asides.next()) {
        (None, _) => AsideRecovery::Nothing,
        (Some(only), None) => AsideRecovery::RenameBack(only.clone()),
        (Some(_), Some(_)) => AsideRecovery::Ambiguous,
    }
}

/// Repairs a PostgreSQL restore that died after renaming the schema aside, so a retry (or
/// the old binary on its next start) finds the data where it expects it. Idempotent.
async fn recover_aside_schema(db: &Db) -> Result<(), RestoreError> {
    let repo = SqlUpdateRepo::new(db.clone());
    let Some(schema) = repo.pg_schema().map(str::to_owned) else {
        return Ok(());
    };
    let prefix = aside_prefix(&schema);
    let live = repo.pg_schema_exists(&schema).await?;
    let found = if live {
        Vec::new()
    } else {
        repo.pg_schemas_with_prefix(&prefix).await?
    };
    match plan_aside_recovery(&prefix, live, &found) {
        AsideRecovery::Nothing => Ok(()),
        AsideRecovery::RenameBack(aside) => {
            tracing::warn!(schema = %aside, "an interrupted restore left the schema renamed; renaming it back");
            rename_back(&repo, &aside).await
        }
        AsideRecovery::Ambiguous => Err(RestoreError::Snapshot(format!(
            "schema \"{schema}\" is missing and several \"{prefix}*\" schemas exist; rename the newest back with ALTER SCHEMA ... RENAME TO \"{schema}\""
        ))),
    }
}

fn truncate(text: &str, max: usize) -> &str {
    text.get(..max).unwrap_or(text)
}

fn is_auth_change(row: &AuditRow) -> bool {
    row.outcome == "success" && AUTH_PREFIXES.iter().any(|p| row.action.starts_with(p))
}

async fn finish(
    db: &Db,
    snapshot: &DbSnapshot,
    rows: Vec<AuditRow>,
    context: &RestoreContext,
) -> Result<RestoreOutcome, RestoreError> {
    db.migrate().await?;
    let audit = SqlAuditRepo::new(db.clone());
    let updates = SqlUpdateRepo::new(db.clone());
    let mut present = std::collections::HashSet::new();
    if let Some(first) = rows.first() {
        let mut before = None;
        loop {
            let page = audit
                .query(&AuditQuery {
                    from: Some(first.at.clone()),
                    before_id: before.clone(),
                    limit: PAGE,
                    ..AuditQuery::default()
                })
                .await?;
            let done = page.len() < PAGE as usize;
            before = page.last().map(|r| r.id.clone());
            present.extend(page.into_iter().map(|r| r.id));
            if done {
                break;
            }
        }
    }
    let carried: Vec<AuditRow> = rows
        .into_iter()
        .filter(|r| !present.contains(&r.id))
        .collect();
    for chunk in carried.chunks(500) {
        audit.insert_batch(chunk).await?;
    }
    let sessions_revoked = updates.delete_all_sessions().await?;
    let revoked_tokens: Vec<String> = carried
        .iter()
        .filter(|r| r.action == "token.revoke" && r.outcome == "success")
        .filter_map(|r| r.target_id.clone())
        .collect();
    let at = timestamp(now());
    let tokens_revoked = updates.revoke_tokens(&revoked_tokens, &at).await?;
    let undone: Vec<UndoneChange> = carried
        .iter()
        .filter(|r| is_auth_change(r))
        .map(|r| UndoneChange {
            at: r.at.clone(),
            actor: r.actor_display.clone(),
            action: r.action.clone(),
            target_type: r.target_type.clone(),
            target_id: r.target_id.clone(),
            summary: r.summary.clone(),
        })
        .collect();
    let id = gw_db::new_id();
    let row = DbRestoreRow {
        id: id.clone(),
        snapshot_sha256: snapshot.sha256.clone(),
        restored_at: at,
        source: context.source.to_owned(),
        from_version: context.from_version.clone(),
        to_version: context.to_version.clone(),
        carried_over: i64::try_from(carried.len()).unwrap_or(i64::MAX),
        sessions_revoked: i64::try_from(sessions_revoked).unwrap_or(i64::MAX),
        tokens_revoked: i64::try_from(tokens_revoked).unwrap_or(i64::MAX),
        undone: serde_json::to_string(&undone).unwrap_or_else(|_| "[]".into()),
        dismissed_at: None,
    };
    let ids: Vec<String> = carried.iter().map(|r| r.id.clone()).collect();
    updates.record_restore(&row, &ids).await?;
    let sink = DbAuditSink::spawn(db.clone());
    sink.record(
        AuditEvent::new("update.db_restored", context.actor.clone())
            .target("update", id.clone())
            .summary(format!(
                "database restored from the snapshot of {}",
                snapshot.taken_at
            ))
            .changes(json!({
                "snapshot_sha256": snapshot.sha256,
                "from_version": context.from_version,
                "to_version": context.to_version,
                "carried_over": carried.len(),
                "sessions_revoked": sessions_revoked,
                "tokens_revoked": tokens_revoked,
                "auth_changes_undone": undone.len(),
            })),
    );
    sink.shutdown().await;
    Ok(RestoreOutcome {
        id,
        carried_over: carried.len(),
        sessions_revoked,
        tokens_revoked,
        undone,
        already: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_files_come_from_the_url() {
        assert_eq!(
            sqlite_file("sqlite:///var/lib/gameweaver/gameweaver.db"),
            Some(PathBuf::from("/var/lib/gameweaver/gameweaver.db"))
        );
        assert_eq!(
            sqlite_file("sqlite://C:/ProgramData/Gameweaver/data/gameweaver.db?mode=rwc"),
            Some(PathBuf::from(
                "C:/ProgramData/Gameweaver/data/gameweaver.db"
            ))
        );
        assert_eq!(sqlite_file("postgres://h/db"), None);
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn an_interrupted_restore_is_rolled_back_to_the_one_renamed_schema() {
        let prefix = aside_prefix("gameweaver");
        assert_eq!(prefix, "gameweaver_pre_restore_");
        let plan = |live, found: &[&str]| plan_aside_recovery(&prefix, live, &names(found));
        assert_eq!(
            plan(true, &["gameweaver_pre_restore_1"]),
            AsideRecovery::Nothing
        );
        assert_eq!(plan(false, &[]), AsideRecovery::Nothing);
        assert_eq!(
            plan(false, &["gameweaver_pre_restore_1766000000"]),
            AsideRecovery::RenameBack("gameweaver_pre_restore_1766000000".into())
        );
        assert_eq!(
            plan(
                false,
                &["gameweaver_pre_restore_1", "gameweaver_pre_restore_2"]
            ),
            AsideRecovery::Ambiguous
        );
    }

    #[test]
    fn only_schemas_named_like_an_aside_are_candidates() {
        let prefix = aside_prefix("gameweaver");
        let plan = |found: &[&str]| plan_aside_recovery(&prefix, false, &names(found));
        assert_eq!(
            plan(&[
                "gameweaver_pre_restore_",
                "gameweaver_pre_restore_x1",
                "other"
            ]),
            AsideRecovery::Nothing
        );
        assert_eq!(
            plan(&["gameweaver_pre_restore_x1", "gameweaver_pre_restore_7"]),
            AsideRecovery::RenameBack("gameweaver_pre_restore_7".into())
        );
    }

    #[test]
    fn the_shared_public_schema_is_refused() {
        assert!(schema_problem("public").is_some());
        assert!(schema_problem("gameweaver").is_none());
    }

    #[test]
    fn only_successful_auth_changes_count_as_undone() {
        let row = |action: &str, outcome: &str| AuditRow {
            id: gw_db::new_id(),
            at: "2026-12-19T10:00:00.000Z".into(),
            actor_type: "user".into(),
            actor_id: None,
            actor_display: "boss".into(),
            action: action.into(),
            target_type: None,
            target_id: None,
            outcome: outcome.into(),
            ip: None,
            request_id: None,
            summary: String::new(),
            changes: None,
        };
        assert!(is_auth_change(&row("role.assign", "success")));
        assert!(is_auth_change(&row("user.password_change", "success")));
        assert!(is_auth_change(&row("token.revoke", "success")));
        assert!(!is_auth_change(&row("role.assign", "denied")));
        assert!(!is_auth_change(&row("server.start", "success")));
        assert!(!is_auth_change(&row("mfa.stepup", "success")));
    }
}
