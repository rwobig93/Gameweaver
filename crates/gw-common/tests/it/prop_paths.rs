//! Property tests of path confinement: `validate_relative` against an independent oracle, and
//! `Confined` against hostile paths with a link planted in the root.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path};

use gw_common::paths::{Confined, MAX_PATH_BYTES, MAX_PATH_DEPTH, validate_relative};
use proptest::prelude::*;

/// Components a hostile caller would try, next to ordinary names.
const SEGMENTS: &[&str] = &[
    "a",
    "dir",
    "file.txt",
    "..",
    ".",
    "",
    "...",
    "a.",
    "a ",
    "CON",
    "nul.txt",
    "COM1",
    "lpt\u{b9}",
    "a:b",
    "a:stream",
    "C:",
    "~",
    "%2e%2e",
    "*",
    "a?b",
    "a|b",
    "\u{202e}gpj",
    "a\u{2028}b",
    "caf\u{e9}",
    "\u{ff0e}\u{ff0e}",
    "\u{2024}\u{2024}",
    "link",
    "\0",
    "a\nb",
];

pub fn hostile_path() -> impl Strategy<Value = String> {
    let part = prop_oneof![
        3 => proptest::sample::select(SEGMENTS).prop_map(str::to_owned),
        1 => "\\PC{0,12}",
    ];
    let sep = proptest::sample::select(&["/", "\\", "//", "\\/"][..]);
    let prefix =
        proptest::sample::select(&["", "", "", "/", "\\", "C:\\", "\\\\?\\", "//host/"][..]);
    (
        prefix,
        proptest::collection::vec((part, sep), 0..8),
        "[a-z]{0,3}",
    )
        .prop_map(|(prefix, parts, tail)| {
            let mut out = prefix.to_owned();
            for (part, sep) in parts {
                out.push_str(&part);
                out.push_str(sep);
            }
            out.push_str(&tail);
            out
        })
}

proptest! {
    #[test]
    fn accepted_paths_are_normal_relative_and_stable(path in prop_oneof![hostile_path(), "\\PC{0,64}"]) {
        let Ok(clean) = validate_relative(&path) else { return Ok(()); };
        prop_assert!(!clean.is_empty() && clean.len() <= MAX_PATH_BYTES);
        prop_assert!(!clean.starts_with('/'));
        prop_assert!(!clean.contains('\\'));
        let parts: Vec<&str> = clean.split('/').collect();
        prop_assert!(parts.len() <= MAX_PATH_DEPTH);
        for part in &parts {
            prop_assert!(!part.is_empty() && *part != "." && *part != "..", "component {part:?}");
            prop_assert!(!part.ends_with(['.', ' ']));
            prop_assert!(!part.contains([':', '<', '>', '"', '|', '?', '*']));
            prop_assert!(!part.chars().any(char::is_control));
        }
        // The normal form is a fixed point and keeps every component of the input.
        prop_assert_eq!(validate_relative(&clean), Ok(clean.clone()));
        let input: Vec<&str> = path.split(['/', '\\']).collect();
        prop_assert_eq!(parts, input);
        // std agrees that it is a plain relative path.
        prop_assert!(Path::new(&clean).components().all(|c| matches!(c, Component::Normal(_))));
    }

    #[test]
    fn every_path_with_a_parent_or_root_marker_is_refused(
        before in "(?:[a-z]{1,4}/){0,3}",
        after in "(?:/[a-z]{1,4}){0,3}",
        sep in proptest::sample::select(&["/", "\\"][..]),
    ) {
        let escape = format!("{before}..{after}").replace('/', sep);
        prop_assert!(validate_relative(&escape).is_err(), "{escape:?}");
        let rooted = format!("{sep}{before}x");
        let drive = format!("C:{sep}{before}x");
        let stream = format!("{before}x:stream");
        prop_assert!(validate_relative(&rooted).is_err());
        prop_assert!(validate_relative(&drive).is_err());
        prop_assert!(validate_relative(&stream).is_err());
    }
}

/// A root with a sibling directory outside it and, where the OS allows, a link to that
/// directory inside the root.
struct Arena {
    _tmp: tempfile::TempDir,
    root: Confined,
    outside: std::path::PathBuf,
    linked: bool,
}

impl Arena {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root_dir = tmp.path().join("root");
        let outside = tmp.path().join("outside");
        fs::create_dir(&root_dir).unwrap();
        fs::create_dir(&outside).unwrap();
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&outside, root_dir.join("link")).is_ok();
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_dir(&outside, root_dir.join("link")).is_ok();
        #[cfg(not(any(unix, windows)))]
        let linked = false;
        Self {
            root: Confined::open_root(&root_dir).unwrap(),
            outside,
            linked,
            _tmp: tmp,
        }
    }

    fn outside_entries(&self) -> BTreeSet<std::ffi::OsString> {
        fs::read_dir(&self.outside)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect()
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    #[test]
    fn confined_access_never_leaves_the_root(paths in proptest::collection::vec(hostile_path(), 1..6)) {
        let arena = Arena::new();
        let canonical_root = fs::canonicalize(arena.root.root()).unwrap();
        for path in &paths {
            let _ = arena.root.create_dir_all(path);
            let _ = arena.root.create_new(path);
            let _ = arena.root.open_read(path);
            let _ = arena.root.remove(path);
            let _ = arena.root.create(&format!("link/{path}"));
            if let Ok(resolved) = arena.root.resolve(path) {
                prop_assert!(resolved.starts_with(arena.root.root()));
                prop_assert!(!resolved.components().any(|c| matches!(c, Component::ParentDir)));
            }
        }
        prop_assert!(arena.outside_entries().is_empty(), "an entry appeared outside the root");
        // Everything that was created is below the root once links are resolved.
        let mut stack = vec![arena.root.root().to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(&dir).unwrap() {
                let entry = entry.unwrap();
                let real = fs::canonicalize(entry.path()).unwrap();
                if entry.file_name() == "link" && arena.linked {
                    continue;
                }
                prop_assert!(real.starts_with(&canonical_root), "{real:?}");
                if entry.file_type().unwrap().is_dir() {
                    stack.push(entry.path());
                }
            }
        }
    }
}
