//! The files of the game image store: `<data_dir>/game-images/<sha256>.jpg`.
//!
//! The name is the hash of the content, checked to be one before it becomes a path, and every
//! access is confined to the directory. All functions block; call them from a blocking context.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use gw_common::fs_meta::EntryKind;
use gw_common::paths::{Confined, FsError};
use sha2::{Digest, Sha256};

use crate::auth::hex;

const DIR: &str = "game-images";
const EXTENSION: &str = ".jpg";

/// The image directory below the data directory.
#[derive(Debug, Clone)]
pub struct ImageStore {
    root: PathBuf,
}

fn is_hash(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn file_name(sha256: &str) -> Option<String> {
    is_hash(sha256).then(|| format!("{sha256}{EXTENSION}"))
}

impl ImageStore {
    /// The store below `data_dir`.
    pub fn new(data_dir: &Path) -> Self {
        let data_dir = std::path::absolute(data_dir).unwrap_or_else(|_| data_dir.to_path_buf());
        Self {
            root: data_dir.join(DIR),
        }
    }

    /// Write `bytes` under their hash and return it. A file of that name is replaced, which
    /// repairs a damaged one and renews its time so a clean-up at the same moment keeps it.
    pub fn put(&self, bytes: &[u8]) -> Result<String, FsError> {
        let sha256 = hex(&Sha256::digest(bytes));
        let root = Confined::create_root(&self.root)?;
        gw_common::atomic::write(&root, &format!("{sha256}{EXTENSION}"), bytes)?;
        Ok(sha256)
    }

    /// The content of a stored image; `None` when it is missing or not readable.
    pub fn read(&self, sha256: &str) -> Option<Vec<u8>> {
        use std::io::Read;
        let name = file_name(sha256)?;
        let mut bytes = Vec::new();
        Confined::open_root(&self.root)
            .ok()?
            .open_read(&name)
            .ok()?
            .read_to_end(&mut bytes)
            .ok()?;
        Some(bytes)
    }

    /// Hashes of the stored images with their size in bytes.
    pub fn list(&self) -> HashMap<String, u64> {
        let Ok(dir) = Confined::open_root(&self.root) else {
            return HashMap::new();
        };
        dir.list_dir("")
            .unwrap_or_default()
            .into_iter()
            .filter_map(|entry| {
                let hash = entry.name.strip_suffix(EXTENSION)?;
                let meta = dir.metadata(&entry.name).ok()??;
                (is_hash(hash) && meta.kind == EntryKind::File && meta.len > 0)
                    .then(|| (hash.to_owned(), meta.len))
            })
            .collect()
    }

    /// Remove every file older than `min_age` whose hash is not in `keep`, including leftovers
    /// of interrupted writes; returns how many were removed.
    pub fn sweep(&self, keep: &HashSet<String>, min_age: Duration) -> usize {
        let Ok(dir) = Confined::open_root(&self.root) else {
            return 0;
        };
        let now = SystemTime::now();
        dir.list_dir("")
            .unwrap_or_default()
            .into_iter()
            .filter(|entry| {
                let hash = entry.name.strip_suffix(EXTENSION).unwrap_or_default();
                if entry.kind == EntryKind::Dir || keep.contains(hash) {
                    return false;
                }
                let old = dir
                    .metadata(&entry.name)
                    .ok()
                    .flatten()
                    .and_then(|meta| meta.modified)
                    .is_some_and(|at| now.duration_since(at).unwrap_or_default() >= min_age);
                old && dir.remove(&entry.name).is_ok()
            })
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_hashes_become_file_names() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("secret.jpg"), b"x").unwrap();
        let store = ImageStore::new(dir.path());
        let good = store.put(b"image").unwrap();
        assert_eq!(store.read(&good).as_deref(), Some(&b"image"[..]));
        std::fs::write(dir.path().join(DIR).join("plain.jpg"), b"x").unwrap();
        for bad in [
            "plain",
            "../secret",
            "..\\secret",
            "",
            "AB",
            &"AB".repeat(32),
            &format!("../{}", "a".repeat(61)),
            &format!("{}/", "a".repeat(63)),
        ] {
            assert!(store.read(bad).is_none(), "{bad}");
        }
        assert_eq!(store.list(), HashMap::from([(good, 5)]));
    }

    #[test]
    fn a_sweep_keeps_named_and_recent_files() {
        let dir = tempfile::tempdir().unwrap();
        let store = ImageStore::new(dir.path());
        let used = store.put(b"1").unwrap();
        store.put(b"2").unwrap();
        std::fs::write(dir.path().join(DIR).join(".gw-tmp-1"), b"left").unwrap();
        let keep = HashSet::from([used.clone()]);
        assert_eq!(store.sweep(&keep, Duration::from_hours(1)), 0);
        assert_eq!(store.sweep(&keep, Duration::ZERO), 2);
        assert_eq!(store.list().into_keys().collect::<Vec<_>>(), [used]);
        assert_eq!(std::fs::read_dir(dir.path().join(DIR)).unwrap().count(), 1);
    }
}
