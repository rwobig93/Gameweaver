//! Backup wire types: what `backup_create` archives, what `backup_restore` puts back, and the
//! entries a backup left out.
//!
//! The server resolves a server's backup spec (from its game definition) into a
//! [`BackupPlan`] of relative paths, so Woven archives exactly what the server recorded and
//! restores exactly those paths again.

use serde::{Deserialize, Serialize};

use crate::limits::{
    self, MAX_CONSOLE_LINE_BYTES, MAX_LIST_ITEMS, ValidationError, ValidationResult,
};

/// Most paths a plan includes.
pub const MAX_BACKUP_INCLUDES: usize = 64;
/// Most exclude patterns a plan carries.
pub const MAX_BACKUP_EXCLUDES: usize = 64;
/// Longest exclude pattern, in bytes.
pub const MAX_BACKUP_GLOB_BYTES: usize = 256;
/// Most console commands on each side of a quiesce.
pub const MAX_QUIESCE_COMMANDS: usize = 16;
/// Most launch steps that get them.
pub const MAX_QUIESCE_STEPS: usize = 4;
/// Longest wait after the `before` commands, in seconds.
pub const MAX_QUIESCE_WAIT_SECS: u32 = 300;
/// Largest raw chunk a `backup_read` returns; its base64 form stays below
/// [`crate::limits::MAX_FILE_CHUNK_BYTES`].
pub const MAX_BACKUP_CHUNK_BYTES: u32 = 384 * 1024;
/// Most commands a result lists as not sent.
pub const MAX_BACKUP_UNSENT: usize = MAX_QUIESCE_COMMANDS * MAX_QUIESCE_STEPS;
/// Most skipped entries a result lists; the rest are only counted.
pub const MAX_BACKUP_SKIPPED: usize = MAX_LIST_ITEMS;
/// [`BackupSkipped::reason`] of a file that Windows Data Deduplication replaced with a
/// placeholder. When there is one, the list has at least one.
pub const SKIPPED_DEDUPLICATED: &str = "deduplicated";

/// What a backup archives, relative to the server directory.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupPlan {
    /// Files and directories to archive, `/`-separated and relative to the server directory.
    #[serde(default)]
    pub include: Vec<String>,
    /// Patterns of paths to leave out: `*` and `?` stay within one path segment, `**` spans
    /// segments.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<String>,
    /// Console commands that make the game flush and pause its saves while the archive is
    /// written; only sent when the server runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiesce: Option<Quiesce>,
}

/// Console commands around a backup of a running server.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quiesce {
    /// Sent in order before the archive is written (`save-off`, `save-all flush`).
    #[serde(default)]
    pub before: Vec<String>,
    /// Sent in order after the archive is written, also when it failed (`save-on`).
    #[serde(default)]
    pub after: Vec<String>,
    /// Seconds to wait after the `before` commands so the game finishes writing.
    #[serde(default)]
    pub wait_secs: u32,
    /// Where the commands go.
    #[serde(default, skip_serializing_if = "QuiesceVia::is_console")]
    pub via: QuiesceVia,
    /// Launch steps of the host's system whose consoles get the commands; the primary step alone
    /// when empty. An older Woven ignores it, so the server does not send it one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<String>,
}

/// How quiesce commands reach the game.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuiesceVia {
    /// The game's console input.
    #[default]
    Console,
    /// The game's RCON port.
    Rcon,
}

impl QuiesceVia {
    /// Whether this is the default channel.
    pub const fn is_console(&self) -> bool {
        matches!(self, Self::Console)
    }
}

/// An entry a backup left out, with the reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupSkipped {
    /// Path relative to the server directory.
    pub path: String,
    /// Why: `link`, `deduplicated`, `hard_linked`, `foreign_owner`, `not_regular`,
    /// `invalid_name`, `too_deep`, `missing` or `changed_while_read`.
    pub reason: String,
}

/// A `before` command of [`Quiesce`] that did not reach the running game, so the archive may
/// lack what the game had not saved yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupUnsent {
    /// Launch step it was for; empty when the host does not know the name.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub step: String,
    /// The command.
    pub command: String,
    /// Why, as a code such as `console_unavailable` or `rcon_failed`.
    pub reason: String,
}

/// Checks a relative path of a plan: not empty, no control characters, no absolute path, no
/// `..` and no backslash; Woven checks it again against the file system rules.
pub fn relative_path(field: &'static str, value: &str) -> ValidationResult {
    limits::path(field, value)?;
    if value.starts_with('/')
        || value.contains('\\')
        || value.contains(':')
        || value
            .split('/')
            .any(|s| s.is_empty() || s == "." || s == "..")
    {
        return Err(ValidationError::new(field, "not a plain relative path"));
    }
    Ok(())
}

/// Checks a lowercase SHA-256 hex digest.
pub fn sha256_hex(field: &'static str, value: &str) -> ValidationResult {
    if value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        Ok(())
    } else {
        Err(ValidationError::new(
            field,
            "not a lowercase SHA-256 hex digest",
        ))
    }
}

fn console_commands(field: &'static str, commands: &[String]) -> ValidationResult {
    limits::count(field, commands.len(), MAX_QUIESCE_COMMANDS)?;
    commands.iter().try_for_each(|c| {
        limits::non_empty(field, c, MAX_CONSOLE_LINE_BYTES)?;
        if c.chars().any(char::is_control) {
            return Err(ValidationError::new(field, "control character"));
        }
        Ok(())
    })
}

impl crate::limits::Validate for BackupPlan {
    fn validate(&self) -> ValidationResult {
        if self.include.is_empty() {
            return Err(ValidationError::new("plan.include", "nothing to back up"));
        }
        limits::count("plan.include", self.include.len(), MAX_BACKUP_INCLUDES)?;
        self.include
            .iter()
            .try_for_each(|p| relative_path("plan.include", p))?;
        limits::count("plan.exclude", self.exclude.len(), MAX_BACKUP_EXCLUDES)?;
        self.exclude.iter().try_for_each(|g| {
            limits::non_empty("plan.exclude", g, MAX_BACKUP_GLOB_BYTES)?;
            if g.chars().any(char::is_control) || g.contains('\\') || g.starts_with('/') {
                return Err(ValidationError::new(
                    "plan.exclude",
                    "not a relative pattern",
                ));
            }
            Ok(())
        })?;
        if let Some(quiesce) = &self.quiesce {
            console_commands("plan.quiesce.before", &quiesce.before)?;
            console_commands("plan.quiesce.after", &quiesce.after)?;
            limits::count("plan.quiesce.steps", quiesce.steps.len(), MAX_QUIESCE_STEPS)?;
            for step in &quiesce.steps {
                limits::name("plan.quiesce.steps", step)?;
            }
            if quiesce.wait_secs > MAX_QUIESCE_WAIT_SECS {
                return Err(ValidationError::new("plan.quiesce.wait_secs", "too long"));
            }
        }
        Ok(())
    }
}

impl crate::limits::Validate for BackupUnsent {
    fn validate(&self) -> ValidationResult {
        limits::max_len("unsent.step", &self.step, limits::MAX_NAME_BYTES)?;
        console_commands("unsent.command", std::slice::from_ref(&self.command))?;
        limits::name("unsent.reason", &self.reason)
    }
}

impl crate::limits::Validate for BackupSkipped {
    fn validate(&self) -> ValidationResult {
        limits::path("skipped.path", &self.path)?;
        limits::name("skipped.reason", &self.reason)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::Validate;

    fn plan(include: &[&str]) -> BackupPlan {
        BackupPlan {
            include: include.iter().map(|s| (*s).to_owned()).collect(),
            ..BackupPlan::default()
        }
    }

    #[test]
    fn plans_need_plain_relative_paths() {
        assert!(
            plan(&["world", "config/server.properties"])
                .validate()
                .is_ok()
        );
        assert!(plan(&[]).validate().is_err());
        for bad in [
            "/etc", "../x", "a/../b", "a\\b", "C:/x", "a//b", "./a", "a\nb",
        ] {
            assert!(plan(&[bad]).validate().is_err(), "{bad}");
        }
    }

    #[test]
    fn quiesce_commands_are_bounded() {
        let mut p = plan(&["world"]);
        p.quiesce = Some(Quiesce {
            before: vec!["save-off".into(), "save-all flush".into()],
            after: vec!["save-on".into()],
            wait_secs: 5,
            via: QuiesceVia::Rcon,
            steps: Vec::new(),
        });
        assert!(p.validate().is_ok());
        p.quiesce = Some(Quiesce {
            before: vec!["say a\nop me".into()],
            ..Quiesce::default()
        });
        assert!(p.validate().is_err());
        p.quiesce = Some(Quiesce {
            wait_secs: MAX_QUIESCE_WAIT_SECS + 1,
            ..Quiesce::default()
        });
        assert!(p.validate().is_err());
    }

    #[test]
    fn digests_are_lowercase_hex() {
        assert!(sha256_hex("d", &"a".repeat(64)).is_ok());
        assert!(sha256_hex("d", &"A".repeat(64)).is_err());
        assert!(sha256_hex("d", "abc").is_err());
    }
}
