//! Property tests of archive extraction: hostile bytes and hostile entry names never write
//! outside the root, never panic, and either extract every entry under a valid name or leave
//! nothing behind.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::fs;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};

use gw_common::archive::{ArchiveKind, ExtractOptions, Limits, LinkPolicy, extract};
use gw_common::paths::{Confined, validate_relative};
use proptest::prelude::*;

use super::prop_paths::hostile_path;

struct Arena {
    _tmp: tempfile::TempDir,
    parent: PathBuf,
    root: PathBuf,
}

impl Arena {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        fs::create_dir(&root).unwrap();
        Self {
            parent: tmp.path().to_path_buf(),
            root,
            _tmp: tmp,
        }
    }

    fn confined(&self) -> Confined {
        Confined::open_root(&self.root).unwrap()
    }

    fn assert_nothing_outside(&self) -> Result<(), TestCaseError> {
        let beside: Vec<_> = fs::read_dir(&self.parent)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        prop_assert_eq!(beside, ["root"], "something escaped the root");
        Ok(())
    }
}

fn entries_under(dir: &Path) -> (BTreeSet<String>, BTreeSet<String>) {
    let (mut files, mut dirs) = (BTreeSet::new(), BTreeSet::new());
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        for entry in fs::read_dir(&current).unwrap() {
            let entry = entry.unwrap();
            let kind = entry.file_type().unwrap();
            assert!(!kind.is_symlink(), "a link was created");
            let rel = entry.path().strip_prefix(dir).unwrap().to_path_buf();
            let rel = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            if kind.is_dir() {
                stack.push(entry.path());
                dirs.insert(rel);
            } else {
                files.insert(rel);
            }
        }
    }
    (files, dirs)
}

fn options(links: LinkPolicy) -> ExtractOptions {
    ExtractOptions {
        limits: Limits {
            max_entries: 64,
            max_total_bytes: 1 << 20,
            max_file_bytes: 1 << 20,
            max_ratio: 200,
        },
        links,
        strip_components: 0,
        keep_times: true,
    }
}

fn tar_with(names: &[String], payload: &[u8]) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    for name in names {
        let mut header = tar::Header::new_gnu();
        header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
        header.set_entry_type(tar::EntryType::Regular);
        header.set_size(payload.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append(&header, payload).unwrap();
    }
    builder.into_inner().unwrap()
}

fn zip_with(names: &[String], payload: &[u8]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default();
    for name in names {
        if writer.start_file(name.as_str(), opts).is_ok() {
            writer.write_all(payload).unwrap();
        }
    }
    writer.finish().unwrap().into_inner()
}

fn names() -> impl Strategy<Value = Vec<String>> {
    proptest::collection::vec(
        hostile_path().prop_filter("fits a tar header", |n| n.len() < 100 && !n.is_empty()),
        1..6,
    )
}

/// The documented entry path rule: leading `./` and trailing `/` are dropped, an empty rest is
/// ignored when the name ended in a slash, and anything else must pass `validate_relative`.
fn normalized(raw: &str) -> Result<Option<String>, ()> {
    let mut path = raw;
    while let Some(rest) = path.strip_prefix("./") {
        path = rest;
    }
    let path = path.trim_end_matches('/');
    if path.is_empty() || path == "." {
        return if raw.ends_with('/') || raw == "." {
            Ok(None)
        } else {
            Err(())
        };
    }
    validate_relative(path).map(Some).map_err(|_| ())
}

/// The oracle: extraction succeeds only when every entry name is acceptable, and then writes
/// nothing but the named files and the directories leading to them.
fn check_named(
    kind: ArchiveKind,
    bytes: Vec<u8>,
    names: &[String],
    payload: &[u8],
) -> Result<(), TestCaseError> {
    let arena = Arena::new();
    let result = extract(
        Cursor::new(bytes),
        kind,
        &arena.confined(),
        "out",
        &options(LinkPolicy::Reject),
    );
    arena.assert_nothing_outside()?;
    if let Ok(report) = result {
        let mut allowed = BTreeSet::new();
        let mut required = BTreeSet::new();
        for name in names {
            let Ok(path) = normalized(name) else {
                return Err(TestCaseError::fail(format!(
                    "extracted the invalid name {name:?}"
                )));
            };
            if let Some(path) = path {
                if !name.ends_with('/') {
                    required.insert(path.clone());
                }
                allowed.insert(path);
            }
        }
        let (files, dirs) = entries_under(&arena.root.join("out"));
        let parents: BTreeSet<String> = allowed
            .iter()
            .flat_map(|p| {
                p.match_indices('/')
                    .map(|(i, _)| p[..i].to_owned())
                    .collect::<Vec<_>>()
            })
            .collect();
        for file in &files {
            prop_assert!(allowed.contains(file), "unexpected file {file:?}");
        }
        for dir in &dirs {
            prop_assert!(
                allowed.contains(dir) || parents.contains(dir),
                "unexpected directory {dir:?}"
            );
        }
        prop_assert!(
            required.is_subset(&files),
            "missing files {:?}",
            required.difference(&files).collect::<Vec<_>>()
        );
        prop_assert_eq!(report.files, files.len() as u64);
        prop_assert_eq!(report.bytes, payload.len() as u64 * files.len() as u64);
    } else {
        let left: Vec<_> = fs::read_dir(&arena.root).unwrap().collect();
        prop_assert!(left.is_empty(), "failed extraction left {left:?}");
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn tar_entry_names_are_confined(names in names(), payload in proptest::collection::vec(any::<u8>(), 0..32)) {
        check_named(ArchiveKind::Tar, tar_with(&names, &payload), &names, &payload)?;
    }

    #[test]
    fn zip_entry_names_are_confined(names in names(), payload in proptest::collection::vec(any::<u8>(), 0..32)) {
        let bytes = zip_with(&names, &payload);
        // The zip writer refuses some names itself; only the accepted ones are in the archive.
        let stored: Vec<String> = {
            let mut zip = zip::ZipArchive::new(Cursor::new(bytes.clone())).unwrap();
            (0..zip.len()).map(|i| zip.by_index_raw(i).unwrap().name().map_or_else(|_| String::new(), std::borrow::Cow::into_owned)).collect()
        };
        check_named(ArchiveKind::Zip, bytes, &stored, &payload)?;
    }

    #[test]
    fn arbitrary_bytes_never_panic_or_escape(
        kind in prop_oneof![Just(ArchiveKind::Zip), Just(ArchiveKind::Tar), Just(ArchiveKind::TarGz), Just(ArchiveKind::TarXz)],
        prefix in prop_oneof![
            Just(Vec::new()),
            Just(b"PK\x03\x04".to_vec()),
            Just(vec![0x1f, 0x8b, 8, 0]),
            // A stream header with CRC64 checks, its checksum included.
            Just(b"\xfd7zXZ\0\0\x04\xe6\xd6\xb4\x46".to_vec()),
        ],
        body in proptest::collection::vec(any::<u8>(), 0..2048),
    ) {
        let arena = Arena::new();
        let mut bytes = prefix;
        bytes.extend(body);
        let outcome = extract(
            Cursor::new(bytes),
            kind,
            &arena.confined(),
            "out",
            &options(LinkPolicy::Skip),
        );
        arena.assert_nothing_outside()?;
        if outcome.is_err() {
            let left: Vec<_> = fs::read_dir(&arena.root).unwrap().collect();
            prop_assert!(left.is_empty(), "failed extraction left {left:?}");
        }
    }

    #[test]
    fn detect_never_panics_and_zip_magic_wins(head in proptest::collection::vec(any::<u8>(), 0..600)) {
        let detected = ArchiveKind::detect(&head);
        if head.starts_with(b"PK\x03\x04") {
            prop_assert_eq!(detected, Some(ArchiveKind::Zip));
        }
    }
}
