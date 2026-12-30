//! Storage of uploaded and fetched game files.
//!
//! Files live at `<data_dir>/files/<game_id>/<file_id>`. Both parts are server-generated UUIDs
//! that are parsed before they reach a path, so no request value is ever a path component; the
//! upload's file name is kept only as metadata. Content is written to a temporary file in
//! `<data_dir>/files/.incoming` while the SHA-256 is computed, then renamed into place, so a
//! file is either complete or absent.

use std::path::{Path, PathBuf};

use gw_db::repo::game_files::GameFileRow;
use gw_gamedef::Os;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use tokio::fs;
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

use crate::auth::hex;
use crate::catalog::discovery::os_name;

/// Longest file name and version kept.
pub const MAX_FILENAME_LEN: usize = 255;
/// Longest version text.
pub const MAX_VERSION_LEN: usize = 128;
/// Longest notes text.
pub const MAX_NOTES_LEN: usize = 2000;
/// Default of `files.max_upload_bytes`: 2 GiB.
pub const DEFAULT_MAX_UPLOAD_BYTES: i64 = 2 * 1024 * 1024 * 1024;

/// How the server unpacks a file when it installs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileFormat {
    /// A single file, copied as is.
    Binary,
    /// A zip archive.
    Zip,
    /// A gzip-compressed tar archive.
    TarGz,
    /// An xz-compressed tar archive.
    TarXz,
}

impl FileFormat {
    /// Stored and wire form.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Binary => "binary",
            Self::Zip => "zip",
            Self::TarGz => "tar_gz",
            Self::TarXz => "tar_xz",
        }
    }

    /// The format a file name suggests: `.zip`, `.tar.gz`, `.tgz`, `.tar.xz` and `.txz` by
    /// extension, any other name is a plain binary.
    #[allow(clippy::case_sensitive_file_extension_comparisons)]
    pub fn from_filename(name: &str) -> Self {
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".zip") {
            Self::Zip
        } else if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
            Self::TarGz
        } else if lower.ends_with(".tar.xz") || lower.ends_with(".txz") {
            Self::TarXz
        } else {
            Self::Binary
        }
    }

    /// Parse the stored form.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "binary" => Some(Self::Binary),
            "zip" => Some(Self::Zip),
            "tar_gz" => Some(Self::TarGz),
            "tar_xz" => Some(Self::TarXz),
            _ => None,
        }
    }
}

/// Hash algorithm of an upstream-published checksum. SHA-1 only detects corruption, it is no
/// defense against a malicious mirror.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    utoipa::ToSchema,
    schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum HashAlgo {
    /// SHA-1, 40 hex characters.
    Sha1,
    /// SHA-256, 64 hex characters.
    Sha256,
}

impl HashAlgo {
    /// Length of the hex digest.
    pub const fn hex_len(self) -> usize {
        match self {
            Self::Sha1 => 40,
            Self::Sha256 => 64,
        }
    }

    /// What some vendors write before the digest.
    pub const fn prefix(self) -> &'static str {
        match self {
            Self::Sha1 => "sha1:",
            Self::Sha256 => "sha256:",
        }
    }

    /// Name for people.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Sha1 => "SHA-1",
            Self::Sha256 => "SHA-256",
        }
    }
}

/// A version text: 1 to 128 characters of letters, digits and `. _ + -`. The limit keeps the
/// text safe to embed in a selector.
pub fn clean_version(text: &str) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() || text.len() > MAX_VERSION_LEN {
        return Err(format!(
            "version: must be 1 to {MAX_VERSION_LEN} characters"
        ));
    }
    if !text
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'))
    {
        return Err("version: only letters, digits and . _ + - are allowed".into());
    }
    Ok(text.to_owned())
}

/// Notes: at most 2000 characters, no control characters except line breaks.
pub fn clean_notes(text: &str) -> Result<String, String> {
    let text = text.trim();
    if text.chars().count() > MAX_NOTES_LEN {
        return Err(format!("notes: at most {MAX_NOTES_LEN} characters"));
    }
    if text.chars().any(|c| c.is_control() && c != '\n') {
        return Err("notes: control characters are not allowed".into());
    }
    Ok(text.to_owned())
}

/// The file name of an upload reduced to a plain name for display: the part after the last
/// path separator, without control characters, at most 255 bytes. Never used as a path.
pub fn clean_filename(raw: &str) -> String {
    let name = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    let plain: String = name
        .chars()
        .filter(|c| !c.is_control() && !gw_common::text::is_format_char(*c))
        .collect();
    let mut clean = plain.trim().to_owned();
    while clean.len() > MAX_FILENAME_LEN {
        clean.pop();
    }
    if clean.is_empty() || clean == "." || clean == ".." {
        "file".to_owned()
    } else {
        clean
    }
}

/// Why storing or locating a file failed.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The content exceeded the size cap.
    #[error("the file is larger than {0} bytes")]
    TooLarge(u64),
    /// An id is not a UUID.
    #[error("not a valid file location")]
    BadId,
    /// The file system failed.
    #[error("file storage failed: {0}")]
    Io(#[from] std::io::Error),
}

/// A stored file's measured properties.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    /// Size in bytes.
    pub size: u64,
    /// SHA-256, lowercase hex.
    pub sha256: String,
    /// Location relative to the data directory.
    pub storage_path: String,
}

/// The current one of `files` for a host that runs `os`: the one for that system, else the one
/// for all.
pub fn current_for(files: &[GameFileRow], os: Os) -> Option<&GameFileRow> {
    let current = |system: &str| files.iter().find(|f| f.is_current && f.os == system);
    current(os_name(os)).or_else(|| current(""))
}

/// The game file area of the data directory.
#[derive(Debug, Clone)]
pub struct FileStore {
    root: PathBuf,
}

impl FileStore {
    /// The store below `data_dir`.
    pub fn new(data_dir: &Path) -> Self {
        Self {
            root: data_dir.join("files"),
        }
    }

    /// The location of a file relative to the data directory.
    pub fn relative(game_id: &str, file_id: &str) -> Result<String, StoreError> {
        let game = Uuid::parse_str(game_id).map_err(|_| StoreError::BadId)?;
        let file = Uuid::parse_str(file_id).map_err(|_| StoreError::BadId)?;
        Ok(format!("files/{}/{}", game.hyphenated(), file.hyphenated()))
    }

    /// The path of a file, from its ids; the stored `storage_path` is never trusted.
    pub fn path(&self, game_id: &str, file_id: &str) -> Result<PathBuf, StoreError> {
        let relative = Self::relative(game_id, file_id)?;
        let tail = relative.strip_prefix("files/").unwrap_or(&relative);
        Ok(self.root.join(tail))
    }

    /// Start a file of at most `cap` bytes.
    pub async fn begin(&self, cap: u64) -> Result<Incoming, StoreError> {
        let dir = self.root.join(".incoming");
        fs::create_dir_all(&dir).await?;
        let path = dir.join(Uuid::new_v4().hyphenated().to_string());
        let file = fs::File::create(&path).await?;
        Ok(Incoming {
            store: self.clone(),
            path,
            file: Some(file),
            hasher: Sha256::new(),
            sha1: None,
            size: 0,
            cap,
        })
    }

    /// Delete a file; a missing file is not an error.
    pub async fn remove(&self, game_id: &str, file_id: &str) -> Result<(), StoreError> {
        match fs::remove_file(self.path(game_id, file_id)?).await {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

/// A file being written. Dropping it without [`Incoming::finish`] deletes the temporary file.
#[derive(Debug)]
pub struct Incoming {
    store: FileStore,
    path: PathBuf,
    file: Option<fs::File>,
    hasher: Sha256,
    sha1: Option<Sha1>,
    size: u64,
    cap: u64,
}

impl Incoming {
    /// Also compute a SHA-1, for checking a published SHA-1 digest.
    #[must_use]
    pub fn track_sha1(mut self) -> Self {
        self.sha1 = Some(Sha1::new());
        self
    }

    /// The digest of what was written so far, lowercase hex; `None` for SHA-1 unless
    /// [`Incoming::track_sha1`] was called.
    pub fn digest(&self, algo: HashAlgo) -> Option<String> {
        match algo {
            HashAlgo::Sha256 => Some(hex(&self.hasher.clone().finalize())),
            HashAlgo::Sha1 => self.sha1.as_ref().map(|h| hex(&h.clone().finalize())),
        }
    }

    /// Append `chunk`; fails with [`StoreError::TooLarge`] before writing past the cap.
    pub async fn write(&mut self, chunk: &[u8]) -> Result<(), StoreError> {
        let next = self.size.saturating_add(chunk.len() as u64);
        if next > self.cap {
            return Err(StoreError::TooLarge(self.cap));
        }
        let file = self
            .file
            .as_mut()
            .ok_or_else(|| std::io::Error::other("the file is closed"))?;
        file.write_all(chunk).await?;
        self.hasher.update(chunk);
        if let Some(sha1) = &mut self.sha1 {
            sha1.update(chunk);
        }
        self.size = next;
        Ok(())
    }

    /// Bytes written so far.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Flush and move the file to its place; returns what was measured.
    pub async fn finish(mut self, game_id: &str, file_id: &str) -> Result<Stored, StoreError> {
        let target = self.store.path(game_id, file_id)?;
        let storage_path = FileStore::relative(game_id, file_id)?;
        if let Some(mut file) = self.file.take() {
            file.flush().await?;
            file.sync_all().await?;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).await?;
        }
        fs::rename(&self.path, &target).await?;
        // The temporary file no longer exists; nothing is left for Drop to remove.
        self.path = PathBuf::new();
        Ok(Stored {
            size: self.size,
            sha256: hex(&self.hasher.clone().finalize()),
            storage_path,
        })
    }
}

impl Drop for Incoming {
    fn drop(&mut self) {
        if !self.path.as_os_str().is_empty() {
            // Best effort: a leftover is an orphan in `.incoming`, never served.
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_file_is_hashed_while_written_and_renamed_into_place() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileStore::new(dir.path());
        let (game, file) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
        let mut incoming = store.begin(1024).await.unwrap();
        incoming.write(b"hello ").await.unwrap();
        incoming.write(b"world").await.unwrap();
        let stored = incoming.finish(&game, &file).await.unwrap();
        assert_eq!(stored.size, 11);
        assert_eq!(
            stored.sha256,
            "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9"
        );
        assert_eq!(stored.storage_path, format!("files/{game}/{file}"));
        let path = store.path(&game, &file).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"hello world");
        assert!(path.starts_with(dir.path().join("files")));
        let incoming = dir.path().join("files").join(".incoming");
        assert_eq!(std::fs::read_dir(incoming).unwrap().count(), 0);
        store.remove(&game, &file).await.unwrap();
        store.remove(&game, &file).await.unwrap();
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn the_cap_stops_a_write_and_drop_removes_the_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileStore::new(dir.path());
        let mut incoming = store.begin(8).await.unwrap();
        incoming.write(b"12345").await.unwrap();
        assert!(matches!(
            incoming.write(b"6789").await,
            Err(StoreError::TooLarge(8))
        ));
        assert_eq!(incoming.size(), 5);
        drop(incoming);
        let leftovers = std::fs::read_dir(dir.path().join("files").join(".incoming"))
            .unwrap()
            .count();
        assert_eq!(leftovers, 0);
    }

    #[test]
    fn ids_must_be_uuids_so_no_path_component_comes_from_a_request() {
        let store = FileStore::new(Path::new("data"));
        let ok = Uuid::new_v4().to_string();
        for bad in ["..", "../x", "a/b", "a\\b", "", "C:", &format!("{ok}/..")] {
            assert!(store.path(bad, &ok).is_err(), "{bad}");
            assert!(store.path(&ok, bad).is_err(), "{bad}");
        }
        assert!(store.path(&ok, &ok).is_ok());
    }

    #[test]
    fn names_versions_and_notes_are_cleaned() {
        assert_eq!(clean_filename("../../etc/passwd"), "passwd");
        assert_eq!(clean_filename("C:\\a\\b.zip"), "b.zip");
        assert_eq!(clean_filename(".."), "file");
        assert_eq!(clean_filename("a\u{0}b\n.jar"), "ab.jar");
        assert_eq!(clean_filename(&"x".repeat(400)).len(), MAX_FILENAME_LEN);
        assert_eq!(clean_version(" 1.21.4-rc1+b2 ").unwrap(), "1.21.4-rc1+b2");
        for bad in ["", "1 2", "1'2", "a/b", &"1".repeat(129)] {
            assert!(clean_version(bad).is_err(), "{bad}");
        }
        assert!(clean_notes("ok\nline").is_ok());
        assert!(clean_notes("bad\u{7}").is_err());
        assert_eq!(FileFormat::parse("tar_gz"), Some(FileFormat::TarGz));
        assert_eq!(FileFormat::parse("rar"), None);
        for name in ["a.tar.xz", "A.TXZ"] {
            assert_eq!(FileFormat::from_filename(name), FileFormat::TarXz);
        }
        assert_eq!(FileFormat::from_filename("a.xz"), FileFormat::Binary);
        assert_eq!(FileFormat::parse("tar_xz"), Some(FileFormat::TarXz));
    }
}
