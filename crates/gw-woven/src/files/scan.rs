//! The install discovery scan: a read-only walk of a server's directory that lists the
//! executable and configuration candidates the server turns into profile suggestions.
//!
//! The directory is untrusted: the walk never follows links, is bounded in depth and entries,
//! reads at most [`SNIFF_BYTES`] of a file of at most [`MAX_CONFIG_BYTES`] and only from files
//! owned by a [`TrustedOwners`] account (others are counted as skipped). Nothing is executed.

use std::collections::VecDeque;
use std::io::Read;

use gw_common::fs_meta::EntryKind;
use gw_common::paths::{Confined, FsError, validate_relative};
use gw_protocol::discovery::{
    DiscoveredFile, DiscoveredFormat, MAX_DISCOVERED_FILES, extension, is_config_candidate,
};

use super::{TrustedOwners, fs_error, join};
use crate::exec::CommandError;

/// Deepest directory the walk descends into.
const MAX_DEPTH: usize = 8;

/// Most directory entries the walk reads.
const MAX_ENTRIES: usize = 50_000;

/// Bytes read from the start of a file to detect its format.
const SNIFF_BYTES: u64 = 4096;

/// Largest file taken as a configuration candidate, in bytes.
pub const MAX_CONFIG_BYTES: u64 = 1024 * 1024;

/// Woven's own directory inside the server directory, never scanned.
const RESERVED: &str = ".gameweaver";

/// What a scan found.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Scan {
    /// Candidates, shallowest first.
    pub files: Vec<DiscoveredFile>,
    /// More candidates exist than one report carries.
    pub truncated: bool,
    /// Files left out: untrusted owner, unreadable or an invalid name.
    pub skipped: u32,
}

/// Scans `root`.
pub fn scan(root: &Confined, owners: &TrustedOwners) -> Result<Scan, CommandError> {
    let mut out = Scan::default();
    let mut queue = VecDeque::from([(String::new(), 0usize)]);
    let mut seen = 0usize;
    while let Some((dir, depth)) = queue.pop_front() {
        let entries = match root.list_dir(&dir) {
            Ok(entries) => entries,
            // A directory removed or unreadable since its parent was listed is left out.
            Err(FsError::Io { .. }) if depth > 0 => {
                out.skipped = out.skipped.saturating_add(1);
                continue;
            }
            Err(e) => return Err(fs_error(&e)),
        };
        for entry in entries {
            seen += 1;
            if seen > MAX_ENTRIES {
                out.truncated = true;
                return Ok(out);
            }
            let path = join(&dir, &entry.name);
            if dir.is_empty() && entry.name.eq_ignore_ascii_case(RESERVED) {
                continue;
            }
            let valid = !entry.name.contains(['/', '\\'])
                && !entry.name.contains(char::REPLACEMENT_CHARACTER)
                && validate_relative(&path).is_ok_and(|p| p == path);
            if !valid {
                out.skipped = out.skipped.saturating_add(1);
                continue;
            }
            match entry.kind {
                EntryKind::Dir if depth < MAX_DEPTH => queue.push_back((path, depth + 1)),
                EntryKind::File => {
                    if out.files.len() >= MAX_DISCOVERED_FILES {
                        out.truncated = true;
                        return Ok(out);
                    }
                    match candidate(root, owners, &path, dir.is_empty()) {
                        Candidate::Found(file) => out.files.push(file),
                        Candidate::Skipped => out.skipped = out.skipped.saturating_add(1),
                        Candidate::No => {}
                    }
                }
                _ => {}
            }
        }
    }
    Ok(out)
}

enum Candidate {
    Found(DiscoveredFile),
    Skipped,
    No,
}

fn candidate(root: &Confined, owners: &TrustedOwners, path: &str, top_level: bool) -> Candidate {
    let ext = extension(path);
    if top_level && ext.as_deref() == Some("exe") {
        let size = root.metadata(path).ok().flatten().map_or(0, |m| m.len);
        return Candidate::Found(DiscoveredFile {
            path: path.to_owned(),
            size_bytes: size,
            format: DiscoveredFormat::Binary,
            executable: false,
        });
    }
    let config = is_config_candidate(path);
    let script = top_level && ext.as_deref() == Some("sh");
    let bare = top_level && ext.is_none();
    if !config && !script && !bare {
        return Candidate::No;
    }
    let Ok(file) = owners.open(root, path) else {
        return Candidate::Skipped;
    };
    let Ok(meta) = file.metadata() else {
        return Candidate::Skipped;
    };
    let executable = is_executable(&meta);
    if bare && !executable {
        return Candidate::No;
    }
    if config && meta.len() > MAX_CONFIG_BYTES {
        return Candidate::No;
    }
    let format = if config {
        let mut head = Vec::new();
        if file.take(SNIFF_BYTES).read_to_end(&mut head).is_err() {
            return Candidate::Skipped;
        }
        sniff(ext.as_deref(), &head)
    } else if script {
        DiscoveredFormat::Text
    } else {
        DiscoveredFormat::Binary
    };
    Candidate::Found(DiscoveredFile {
        path: path.to_owned(),
        size_bytes: meta.len(),
        format,
        executable,
    })
}

#[cfg(unix)]
fn is_executable(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_meta: &std::fs::Metadata) -> bool {
    false
}

/// The format of a file with extension `ext` whose first bytes are `head`.
pub fn sniff(ext: Option<&str>, head: &[u8]) -> DiscoveredFormat {
    if head.contains(&0) {
        return DiscoveredFormat::Binary;
    }
    let text = String::from_utf8_lossy(head);
    let text = text.trim_start_matches('\u{feff}').trim_start();
    let first = text.lines().next().unwrap_or("").trim();
    if text.starts_with('<') {
        return DiscoveredFormat::Xml;
    }
    if text.starts_with('{') || (text.starts_with('[') && ext == Some("json")) {
        return DiscoveredFormat::Json;
    }
    let section = first.starts_with('[') && first.ends_with(']') && first.len() > 2;
    let has_section = section
        || text
            .lines()
            .map(str::trim)
            .any(|l| l.starts_with('[') && l.ends_with(']') && l.len() > 2);
    let assignment = text.lines().map(str::trim).any(|l| {
        !l.starts_with(['#', ';', '/']) && l.split_once('=').is_some_and(|(k, _)| !k.is_empty())
    });
    match (has_section, assignment, ext) {
        (true, _, _) | (_, true, Some("ini" | "cfg")) => DiscoveredFormat::Ini,
        (_, true, _) => DiscoveredFormat::Properties,
        _ => DiscoveredFormat::Text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_come_from_content_first() {
        assert_eq!(
            sniff(Some("cfg"), b"\xEF\xBB\xBF<?xml version=\"1.0\"?>"),
            DiscoveredFormat::Xml
        );
        assert_eq!(sniff(Some("ini"), b"{\"a\":1}"), DiscoveredFormat::Json);
        assert_eq!(sniff(Some("json"), b"[1,2]"), DiscoveredFormat::Json);
        assert_eq!(
            sniff(Some("ini"), b"[Server]\nName=x\n"),
            DiscoveredFormat::Ini
        );
        assert_eq!(sniff(Some("cfg"), b"hostname=x\n"), DiscoveredFormat::Ini);
        assert_eq!(
            sniff(Some("properties"), b"# c\nmotd=hi\n"),
            DiscoveredFormat::Properties
        );
        assert_eq!(sniff(Some("xml"), b"\x00\x01"), DiscoveredFormat::Binary);
        assert_eq!(sniff(Some("json"), b"just words"), DiscoveredFormat::Text);
    }
}
