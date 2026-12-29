//! Catalog repository tools: `gw-server catalog ...`.
//!
//! They work on a directory only: no configuration, data directory, database or network.

use std::path::PathBuf;

use anyhow::{Context, bail};
use clap::{Subcommand, ValueEnum};
use serde_json::json;

use crate::catalog::repository::{INDEX_FILE, IndexStamp, Repository, Scan};

/// How findings are printed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Output {
    /// One `file: message` line per finding.
    Text,
    /// One JSON object.
    Json,
}

/// Actions under `catalog`.
#[derive(Debug, Subcommand)]
pub enum CatalogAction {
    /// Check the layout and every entry of a catalog repository.
    Validate {
        /// Root of the repository.
        dir: PathBuf,
        /// Output format.
        #[arg(long, value_enum, default_value_t = Output::Text)]
        format: Output,
    },
    /// Write the JSON Schemas into `schemas/` of a catalog repository.
    Schema {
        /// Root of the repository.
        dir: PathBuf,
    },
    /// Write `index.json` for a valid catalog repository; signing is a separate step.
    Index {
        /// Root of the repository.
        dir: PathBuf,
        /// Sequence number, higher than the one published before.
        #[arg(long)]
        sequence: u64,
        /// Creation time, RFC 3339.
        #[arg(long)]
        created_at: String,
        /// Full id of the commit the files come from.
        #[arg(long)]
        commit: String,
    },
    /// Check that a new version of the catalog keeps what servers depend on.
    Compare {
        /// Root of the published version.
        old: PathBuf,
        /// Root of the new version.
        new: PathBuf,
        /// Output format.
        #[arg(long, value_enum, default_value_t = Output::Text)]
        format: Output,
    },
}

/// Print the findings; an error when there are any.
fn report(scan: &Scan, format: Output, done: &str) -> anyhow::Result<()> {
    let problems = scan.problems.list();
    match format {
        Output::Json => println!(
            "{}",
            json!({
                "ok": problems.is_empty(),
                "entries": scan.entries.len(),
                "problems": problems,
            })
        ),
        Output::Text => {
            for problem in problems {
                println!("{}: {}", problem.file, problem.message);
            }
            if problems.is_empty() {
                println!("{done}");
            }
        }
    }
    if !problems.is_empty() {
        bail!("{} problem(s)", problems.len());
    }
    Ok(())
}

/// Run one catalog action.
pub fn run(action: CatalogAction) -> anyhow::Result<()> {
    let open = |dir: &PathBuf| Repository::open(dir).with_context(|| format!("{}", dir.display()));
    match action {
        CatalogAction::Validate { dir, format } => {
            let scan = open(&dir)?.validate()?;
            let done = format!("ok: {} entries", scan.entries.len());
            report(&scan, format, &done)
        }
        CatalogAction::Schema { dir } => {
            for path in open(&dir)?.write_schemas()? {
                println!("wrote {path}");
            }
            Ok(())
        }
        CatalogAction::Index {
            dir,
            sequence,
            created_at,
            commit,
        } => {
            let stamp =
                IndexStamp::new(sequence, &created_at, &commit).map_err(anyhow::Error::msg)?;
            let scan = open(&dir)?.write_index(&stamp)?;
            let done = format!("wrote {INDEX_FILE}: {} entries", scan.entries.len());
            report(&scan, Output::Text, &done)
        }
        CatalogAction::Compare { old, new, format } => {
            let scan = open(&new)?.compare(&open(&old)?)?;
            let done = format!("ok: {} entries", scan.entries.len());
            report(&scan, format, &done)
        }
    }
}
