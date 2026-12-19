//! The file cleanup task: which files of one directory a cleanup deletes.
//!
//! The plan only ever names direct children of the resolved root: entries are regular files
//! with plain names, matched by a glob without path separators and older than the cutoff.
//! Everything else (directories, links, odd names, files of unknown age) is left alone.

use gw_protocol::files::{DirEntry, FileKind};

/// Most files one run deletes.
pub const MAX_DELETIONS: usize = 500;
/// Most globs of one cleanup.
pub const MAX_GLOBS: usize = 8;
/// Longest glob, in bytes.
pub const MAX_GLOB_BYTES: usize = 128;
/// Longest age limit, in days.
pub const MAX_DAYS: u32 = 3650;

const MS_PER_DAY: i64 = 86_400_000;

/// A cleanup of one log directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupPlan {
    /// Key of the `log_path_root` resource of the server's definition.
    pub root: String,
    /// Names to delete: `*` matches any run of characters, `?` one character.
    pub globs: Vec<String>,
    /// Only files last modified more than this many days ago are deleted.
    pub older_than_days: u32,
}

impl CleanupPlan {
    /// Checks the plan; the message names the field.
    pub fn check(&self) -> Result<(), String> {
        let key_ok = !self.root.is_empty()
            && self.root.len() <= 64
            && self
                .root
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'));
        if !key_ok {
            return Err("root: a resource key of letters, digits, `_`, `-` and `.`".into());
        }
        if self.globs.is_empty() || self.globs.len() > MAX_GLOBS {
            return Err(format!("globs: 1 to {MAX_GLOBS} patterns"));
        }
        for glob in &self.globs {
            if let Some(problem) = glob_problem(glob) {
                return Err(format!("globs: {problem}"));
            }
        }
        if !(1..=MAX_DAYS).contains(&self.older_than_days) {
            return Err(format!("older_than_days: 1 to {MAX_DAYS}"));
        }
        Ok(())
    }

    /// The paths, relative to the server directory, of the files of `entries` (a listing of
    /// `dir`) this cleanup deletes at `now_ms` (milliseconds since the Unix epoch), oldest
    /// first and at most [`MAX_DELETIONS`].
    pub fn doomed(&self, dir: &str, entries: &[DirEntry], now_ms: i64) -> Vec<String> {
        let cutoff = now_ms.saturating_sub(i64::from(self.older_than_days) * MS_PER_DAY);
        let mut found: Vec<(i64, String)> = entries
            .iter()
            .filter(|e| e.kind == FileKind::File && plain_name(&e.name))
            .filter_map(|e| Some((e.modified_at.filter(|m| *m < cutoff)?, e)))
            .filter(|(_, e)| self.globs.iter().any(|g| glob_match(g, &e.name)))
            .filter_map(|(modified, e)| {
                let path = format!("{dir}/{}", e.name);
                gw_common::paths::validate_relative(&path)
                    .ok()
                    .filter(|clean| clean.starts_with(&format!("{dir}/")))
                    .map(|clean| (modified, clean))
            })
            .collect();
        found.sort();
        found.truncate(MAX_DELETIONS);
        found.into_iter().map(|(_, path)| path).collect()
    }
}

/// Why `glob` cannot be used, if it cannot.
pub fn glob_problem(glob: &str) -> Option<&'static str> {
    if glob.is_empty() || glob.len() > MAX_GLOB_BYTES {
        return Some("each pattern is 1 to 128 characters");
    }
    if !glob
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'*' | b'?'))
    {
        return Some("a pattern holds letters, digits, `.`, `_`, `-`, `*` and `?` only");
    }
    if glob.bytes().all(|b| matches!(b, b'*' | b'?')) {
        return Some("a pattern needs some fixed text, such as `*.log`");
    }
    None
}

fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', ':'])
        && !name.chars().any(char::is_control)
}

/// Whether `name` matches `glob` (`*` any run, `?` any one character).
pub fn glob_match(glob: &str, name: &str) -> bool {
    let (glob, name): (Vec<char>, Vec<char>) = (glob.chars().collect(), name.chars().collect());
    let (mut g, mut n) = (0, 0);
    let (mut star, mut resume) = (None, 0);
    while n < name.len() {
        if g < glob.len() && (glob[g] == '?' || glob[g] == name[n]) {
            g += 1;
            n += 1;
        } else if g < glob.len() && glob[g] == '*' {
            star = Some(g);
            resume = n;
            g += 1;
        } else if let Some(s) = star {
            g = s + 1;
            resume += 1;
            n = resume;
        } else {
            return false;
        }
    }
    glob[g..].iter().all(|c| *c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = MS_PER_DAY;
    const NOW: i64 = 1_800_000_000_000;

    fn entry(name: &str, kind: FileKind, age_days: Option<i64>) -> DirEntry {
        DirEntry {
            name: name.to_owned(),
            kind,
            size_bytes: 1,
            modified_at: age_days.map(|d| NOW - d * DAY),
        }
    }

    fn plan(globs: &[&str], days: u32) -> CleanupPlan {
        CleanupPlan {
            root: "logs".into(),
            globs: globs.iter().map(|g| (*g).to_owned()).collect(),
            older_than_days: days,
        }
    }

    #[test]
    fn globs_match_names() {
        assert!(glob_match("*.log", "server.log"));
        assert!(glob_match("*.log", ".log"));
        assert!(!glob_match("*.log", "server.log.1"));
        assert!(glob_match("latest-?.log", "latest-1.log"));
        assert!(!glob_match("latest-?.log", "latest-12.log"));
        assert!(glob_match("a*b*c", "aXXbYYc"));
        assert!(!glob_match("a*b*c", "aXXbYY"));
        assert!(glob_match("crash-*", "crash-2026"));
    }

    #[test]
    fn only_old_matching_regular_files_are_chosen() {
        let entries = [
            entry("old.log", FileKind::File, Some(30)),
            entry("older.log", FileKind::File, Some(60)),
            entry("new.log", FileKind::File, Some(1)),
            entry("old.txt", FileKind::File, Some(90)),
            entry("unknown.log", FileKind::File, None),
            entry("dir.log", FileKind::Dir, Some(90)),
            entry("link.log", FileKind::Link, Some(90)),
            entry("pipe.log", FileKind::Other, Some(90)),
        ];
        let doomed = plan(&["*.log"], 7).doomed("logs", &entries, NOW);
        assert_eq!(doomed, ["logs/older.log", "logs/old.log"]);
    }

    #[test]
    fn a_listing_cannot_steer_the_plan_out_of_the_root() {
        let entries = [
            entry("../secret.log", FileKind::File, Some(90)),
            entry("..", FileKind::File, Some(90)),
            entry("a/b.log", FileKind::File, Some(90)),
            entry("a\\b.log", FileKind::File, Some(90)),
            entry("C:evil.log", FileKind::File, Some(90)),
            entry("", FileKind::File, Some(90)),
            entry("bad\nname.log", FileKind::File, Some(90)),
            entry("fine.log", FileKind::File, Some(90)),
        ];
        let doomed = plan(&["*.log", "*"], 1).doomed("logs/deep", &entries, NOW);
        assert_eq!(doomed, ["logs/deep/fine.log"]);
        assert!(doomed.iter().all(|p| p.starts_with("logs/deep/")));
    }

    #[test]
    fn a_run_deletes_a_bounded_number_of_files() {
        let entries: Vec<DirEntry> = (0..MAX_DELETIONS + 50)
            .map(|i| entry(&format!("f{i}.log"), FileKind::File, Some(30)))
            .collect();
        assert_eq!(
            plan(&["*.log"], 7).doomed("logs", &entries, NOW).len(),
            MAX_DELETIONS
        );
    }

    #[test]
    fn plans_are_checked() {
        assert!(plan(&["*.log"], 7).check().is_ok());
        assert!(plan(&[], 7).check().is_err());
        assert!(plan(&["*"], 7).check().is_err());
        assert!(plan(&["../*.log"], 7).check().is_err());
        assert!(plan(&["a/b"], 7).check().is_err());
        assert!(plan(&["*.log"], 0).check().is_err());
        assert!(plan(&["*.log"], MAX_DAYS + 1).check().is_err());
        let mut bad_root = plan(&["*.log"], 7);
        bad_root.root = "../logs".into();
        assert!(bad_root.check().is_err());
        let many: Vec<&str> = vec!["*.log"; MAX_GLOBS + 1];
        assert!(plan(&many, 7).check().is_err());
    }
}
