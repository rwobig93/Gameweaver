//! Schema contract of `runtime.db` and the host boot record.
//!
//! An update rollback restores an older `woven.db` but never this file, and game servers keep
//! running through it, so an older Woven must be able to open a `runtime.db` that a newer one
//! migrated. Therefore:
//!
//! - migrations only add (new tables, new nullable or defaulted columns, new indexes, new
//!   rows); [`lint_additive`] rejects anything else
//! - code names its columns and ignores ones it does not know (N-1 reader)
//! - the migrator tolerates applied migrations it does not embed

use sqlx::migrate::Migrator;
use sqlx::{Row, SqlitePool};

use super::StateError;

/// Migrations for `runtime.db`. Unknown applied migrations are ignored so a rolled-back
/// Woven can open a file a newer release migrated.
pub(super) fn migrator() -> Migrator {
    let mut migrator = sqlx::migrate!("migrations/runtime");
    migrator.set_ignore_missing(true);
    migrator
}

/// Check that `sql` only adds to a schema: `CREATE TABLE`, `CREATE [UNIQUE] INDEX`,
/// `ALTER TABLE ... ADD COLUMN` (nullable or with a default) and `INSERT`. Everything else,
/// including drops, renames, column type changes and data rewrites, is rejected with a reason.
#[cfg(test)]
pub fn lint_additive(sql: &str) -> Result<(), String> {
    for statement in split_statements(sql) {
        let words: Vec<String> = statement
            .split(|c: char| c.is_whitespace() || c == '(' || c == ',')
            .filter(|w| !w.is_empty())
            .map(str::to_ascii_uppercase)
            .collect();
        let starts = |prefix: &[&str]| {
            words.len() >= prefix.len() && words.iter().zip(prefix).all(|(w, p)| w == p)
        };
        let has = |word: &str| words.iter().skip(3).any(|w| w == word);
        let allowed = if starts(&["ALTER", "TABLE"]) {
            words.get(3).is_some_and(|w| w == "ADD")
                && !has("DROP")
                && !has("RENAME")
                && !has("ALTER")
                && !has("MODIFY")
                && (!has("NOT") || has("DEFAULT"))
        } else {
            starts(&["CREATE", "TABLE"])
                || starts(&["CREATE", "INDEX"])
                || starts(&["CREATE", "UNIQUE", "INDEX"])
                || starts(&["INSERT"])
        };
        if !allowed {
            return Err(format!("not additive: `{}`", statement.trim()));
        }
    }
    Ok(())
}

/// Statements of a script with comments removed, split on `;` outside quotes.
#[cfg(test)]
fn split_statements(sql: &str) -> Vec<String> {
    let mut statements = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = sql.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                current.push(c);
                if c == q {
                    quote = None;
                }
            }
            None => match c {
                '\'' | '"' | '`' => {
                    quote = Some(c);
                    current.push(c);
                }
                '-' if chars.peek() == Some(&'-') => {
                    for next in chars.by_ref() {
                        if next == '\n' {
                            break;
                        }
                    }
                    current.push('\n');
                }
                '/' if chars.peek() == Some(&'*') => {
                    chars.next();
                    let mut prev = ' ';
                    for next in chars.by_ref() {
                        if prev == '*' && next == '/' {
                            break;
                        }
                        prev = next;
                    }
                    current.push(' ');
                }
                ';' => {
                    if !current.trim().is_empty() {
                        statements.push(std::mem::take(&mut current));
                    }
                    current.clear();
                }
                _ => current.push(c),
            },
        }
    }
    if !current.trim().is_empty() {
        statements.push(current);
    }
    statements
}

/// The host boot id (Linux) or boot time (Windows) recorded at a Woven start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostBootRecord {
    /// Identifier of the boot.
    pub boot_id: String,
    /// Unix seconds when Woven recorded it.
    pub recorded_at: i64,
}

/// The single host boot row.
#[derive(Debug, Clone)]
pub struct HostBoot {
    pool: SqlitePool,
}

impl HostBoot {
    pub(super) fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// The record stored at the previous Woven start.
    pub async fn get(&self) -> Result<Option<HostBootRecord>, StateError> {
        let row = sqlx::query("SELECT boot_id, recorded_at FROM host_boot WHERE id = 1")
            .fetch_optional(&self.pool)
            .await?;
        row.map(|row| {
            Ok(HostBootRecord {
                boot_id: row.try_get("boot_id")?,
                recorded_at: row.try_get("recorded_at")?,
            })
        })
        .transpose()
    }

    /// Store this start's boot id and return the previous record, so the caller can tell a
    /// host reboot (the ids differ) from a Woven restart (they match).
    pub async fn record(
        &self,
        boot_id: &str,
        now: i64,
    ) -> Result<Option<HostBootRecord>, StateError> {
        let mut tx = self.pool.begin().await?;
        let previous = sqlx::query("SELECT boot_id, recorded_at FROM host_boot WHERE id = 1")
            .fetch_optional(&mut *tx)
            .await?
            .map(|row| -> Result<HostBootRecord, sqlx::Error> {
                Ok(HostBootRecord {
                    boot_id: row.try_get("boot_id")?,
                    recorded_at: row.try_get("recorded_at")?,
                })
            })
            .transpose()?;
        sqlx::query(
            "INSERT INTO host_boot (id, boot_id, recorded_at) VALUES (1, ?1, ?2) \
             ON CONFLICT(id) DO UPDATE SET boot_id = excluded.boot_id, \
             recorded_at = excluded.recorded_at",
        )
        .bind(boot_id)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(previous)
    }
}
