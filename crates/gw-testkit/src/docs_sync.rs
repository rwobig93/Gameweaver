//! Reads the reference tables of the docs and compares them with what the code defines.
//!
//! A table is wrapped in `<!-- sync:<name> -->` and `<!-- /sync:<name> -->` markers. The names
//! in it are the backticked words of one column; a failure lists every name the code has but
//! the table lacks and every name the table has but the code lacks, with the file to edit.

#![allow(clippy::expect_used)]

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// The repository root.
pub fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("the testkit sits two levels below the workspace root")
        .to_path_buf()
}

/// A repository file as text.
pub fn read(relative: &str) -> String {
    let path = workspace_root().join(relative);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
}

/// The cells of one table row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// The trimmed text of each cell.
    pub cells: Vec<String>,
}

/// The data rows of the table between the `name` markers of the doc at `doc` (the header and
/// separator rows are skipped).
pub fn marked_rows(doc: &str, name: &str) -> Vec<Row> {
    let text = read(doc);
    let open = format!("<!-- sync:{name} -->");
    let close = format!("<!-- /sync:{name} -->");
    let start = text
        .find(&open)
        .unwrap_or_else(|| panic!("{doc}: marker `{open}` is missing"));
    let body = &text[start + open.len()..];
    let end = body
        .find(&close)
        .unwrap_or_else(|| panic!("{doc}: marker `{close}` is missing"));
    let mut rows: Vec<Row> = body[..end]
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with('|'))
        .map(|line| Row {
            cells: split_cells(line),
        })
        .collect();
    assert!(
        rows.len() >= 3,
        "{doc}: the `{name}` markers must wrap a table with a header and rows"
    );
    rows.drain(..2);
    rows
}

fn split_cells(line: &str) -> Vec<String> {
    let inner = line.trim_matches('|');
    let mut cells = Vec::new();
    let mut current = String::new();
    let mut in_code = false;
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '`' => {
                in_code = !in_code;
                current.push(c);
            }
            '\\' if chars.peek() == Some(&'|') => {
                current.push('|');
                chars.next();
            }
            '|' if !in_code => cells.push(std::mem::take(&mut current).trim().to_owned()),
            _ => current.push(c),
        }
    }
    cells.push(current.trim().to_owned());
    cells
}

/// The backticked words of a cell.
pub fn code_words(cell: &str) -> Vec<String> {
    cell.split('`')
        .skip(1)
        .step_by(2)
        .map(|word| word.trim().to_owned())
        .filter(|word| !word.is_empty())
        .collect()
}

/// The backticked words of column `column` of every row between the `name` markers.
pub fn marked_names(doc: &str, name: &str, column: usize) -> BTreeSet<String> {
    marked_rows(doc, name)
        .iter()
        .flat_map(|row| {
            code_words(
                row.cells
                    .get(column)
                    .unwrap_or_else(|| panic!("{doc}: a `{name}` row has no column {column}")),
            )
        })
        .collect()
}

/// The wire names of `CommandKind`, read from the arms of `CommandKind::name`. The match is
/// exhaustive, so a new variant cannot compile without its arm.
pub fn command_kind_names() -> BTreeSet<String> {
    let source = read("crates/gw-protocol/src/command.rs");
    let from = source
        .find("pub const fn name(&self)")
        .expect("CommandKind::name exists");
    let mut names = BTreeSet::new();
    for line in source[from..].lines().skip(1) {
        if line == "    }" {
            break;
        }
        if let Some((_, rest)) = line.split_once("=> \"")
            && let Some((name, _)) = rest.split_once('"')
        {
            names.insert(name.to_owned());
        }
    }
    assert!(!names.is_empty(), "no command kind names found");
    names
}

/// The tables the SQLite migrations leave behind: every `CREATE TABLE` minus every later
/// `DROP TABLE`, with the names `ALTER TABLE ... RENAME TO` gives.
pub fn migration_tables() -> BTreeSet<String> {
    let dir = workspace_root().join("crates/gw-db/migrations/sqlite");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("cannot list {}: {e}", dir.display()))
        .map(|entry| entry.expect("directory entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "sql"))
        .collect();
    files.sort();
    let mut tables = BTreeSet::new();
    for file in files {
        let sql = std::fs::read_to_string(&file).expect("migration is readable");
        for statement in sql.split(';') {
            let words: Vec<String> = statement
                .lines()
                .map(|line| line.split("--").next().unwrap_or_default())
                .collect::<Vec<_>>()
                .join(" ")
                .split_whitespace()
                .map(|word| word.trim_matches(|c| c == '"' || c == '`').to_lowercase())
                .collect();
            if let [alter, table, old, rename, to, new, ..] = words.as_slice()
                && [alter, table, rename, to] == ["alter", "table", "rename", "to"]
            {
                tables.remove(&table_name(old));
                tables.insert(table_name(new));
                continue;
            }
            let mut at = 0;
            while at + 2 < words.len() {
                if words[at] == "create" && words[at + 1] == "table" {
                    let mut name = at + 2;
                    if words[name..].starts_with(&["if".into(), "not".into(), "exists".into()]) {
                        name += 3;
                    }
                    if let Some(word) = words.get(name) {
                        tables.insert(table_name(word));
                    }
                    break;
                }
                if words[at] == "drop" && words[at + 1] == "table" {
                    let mut name = at + 2;
                    if words[name..].starts_with(&["if".into(), "exists".into()]) {
                        name += 2;
                    }
                    if let Some(word) = words.get(name) {
                        tables.remove(&table_name(word));
                    }
                    break;
                }
                at += 1;
            }
        }
    }
    tables
}

fn table_name(word: &str) -> String {
    word.split('(').next().unwrap_or(word).to_owned()
}

/// Collects mismatches of several lists so one run reports them all.
#[derive(Debug, Default)]
pub struct Report {
    failures: Vec<String>,
}

impl Report {
    /// A report with no failures.
    pub fn new() -> Self {
        Self::default()
    }

    /// Compare what the code defines (`code`, described by `source`) with what `doc` lists
    /// between its `marker` markers.
    pub fn compare(
        &mut self,
        what: &str,
        source: &str,
        doc: &str,
        marker: &str,
        code: &BTreeSet<String>,
        documented: &BTreeSet<String>,
    ) {
        let missing: Vec<&String> = code.difference(documented).collect();
        let stale: Vec<&String> = documented.difference(code).collect();
        if missing.is_empty() && stale.is_empty() {
            return;
        }
        let mut message = format!("{what} ({source}) and {doc} <!-- sync:{marker} --> differ:\n");
        for name in missing {
            let _ = writeln!(message, "  missing from {doc}: {name}");
        }
        for name in stale {
            let _ = writeln!(message, "  in {doc} but not in the code: {name}");
        }
        self.failures.push(message);
    }

    /// Record a failure that is not a list comparison.
    pub fn fail(&mut self, message: String) {
        self.failures.push(message);
    }

    /// Panic with every recorded failure.
    pub fn finish(self) {
        assert!(
            self.failures.is_empty(),
            "docs are out of sync with the code; edit the named doc, not the test:\n{}",
            self.failures.join("\n")
        );
    }
}
