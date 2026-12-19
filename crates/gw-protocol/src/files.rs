//! File manager wire types: directory listings and the transfer channel.
//!
//! Listings and small operations (delete, rename, create a directory) are commands with their
//! results. File content never travels in a command or a result: a `file_read` makes Woven send
//! the file to the server in chunks over the Woven listener, and a `file_write` makes Woven
//! fetch the new content from it. Both name a `transfer_id` the server created for one
//! command; the listener only accepts it from the host the command went to.

use serde::{Deserialize, Serialize};

use crate::limits::{self, MAX_LIST_ITEMS, ValidationError, ValidationResult};

/// Path of the transfer route on the Woven listener. Woven sends a file's chunks with `PUT`
/// and fetches content to write with `GET`.
pub const TRANSFER_PATH: &str = "/woven/v1/transfers/{transfer_id}";
/// Largest chunk Woven sends in one `PUT`, in bytes.
pub const MAX_TRANSFER_CHUNK_BYTES: usize = 1024 * 1024;
/// Largest file a transfer may carry, in bytes.
pub const MAX_TRANSFER_BYTES: u64 = 64 * 1024 * 1024 * 1024;
/// Query parameter of a chunk: the byte offset it starts at.
pub const CHUNK_OFFSET: &str = "offset";
/// Query parameter of a chunk: the size of the whole file.
pub const CHUNK_SIZE: &str = "size";
/// Query parameter of a chunk: the file's modification time in milliseconds since the Unix
/// epoch.
pub const CHUNK_MODIFIED_AT: &str = "modified_at";
/// Query parameter of a chunk: `true` on the last one.
pub const CHUNK_EOF: &str = "eof";

/// The transfer route for `transfer_id`.
pub fn transfer_path(transfer_id: uuid::Uuid) -> String {
    TRANSFER_PATH.replace("{transfer_id}", &transfer_id.hyphenated().to_string())
}

/// What a directory entry is, without following links.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    /// A regular file.
    File,
    /// A directory.
    Dir,
    /// A symbolic link, or on Windows a junction or other reparse point; listed, never
    /// followed.
    Link,
    /// A FIFO, socket or device.
    Other,
}

/// One entry of a directory listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirEntry {
    /// Entry name, without its directory.
    pub name: String,
    /// What it is.
    pub kind: FileKind,
    /// Size in bytes of a regular file; zero otherwise.
    pub size_bytes: u64,
    /// Modification time in milliseconds since the Unix epoch, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_at: Option<i64>,
}

/// Checks a listing: at most [`MAX_LIST_ITEMS`] entries with plain names.
pub fn validate_entries(entries: &[DirEntry]) -> ValidationResult {
    limits::count("entries", entries.len(), MAX_LIST_ITEMS)?;
    entries.iter().try_for_each(|e| {
        limits::path("entries.name", &e.name)?;
        if e.name.contains(['/', '\\']) {
            return Err(ValidationError::new("entries.name", "separator"));
        }
        Ok(())
    })
}

/// Checks a relative path field that may be empty (the server directory itself).
pub fn validate_dir_path(field: &'static str, path: &str) -> ValidationResult {
    if path.is_empty() {
        Ok(())
    } else {
        limits::path(field, path)
    }
}

/// Checks a transfer size against [`MAX_TRANSFER_BYTES`].
pub fn validate_size(field: &'static str, size: u64) -> ValidationResult {
    if size > MAX_TRANSFER_BYTES {
        return Err(ValidationError::new(field, "too large"));
    }
    Ok(())
}

/// Checks a lowercase hex SHA-256 digest.
pub fn validate_sha256(field: &'static str, digest: &str) -> ValidationResult {
    if digest.len() == 64
        && digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        Ok(())
    } else {
        Err(ValidationError::new(field, "not a lowercase hex SHA-256"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_path_names_the_id() {
        let id = uuid::Uuid::nil();
        assert_eq!(
            transfer_path(id),
            "/woven/v1/transfers/00000000-0000-0000-0000-000000000000"
        );
    }

    #[test]
    fn entries_and_digests_are_checked() {
        let entry = |name: &str| DirEntry {
            name: name.to_owned(),
            kind: FileKind::File,
            size_bytes: 1,
            modified_at: None,
        };
        assert!(validate_entries(&[entry("a.txt")]).is_ok());
        assert!(validate_entries(&[entry("a/b")]).is_err());
        assert!(validate_entries(&[entry("")]).is_err());
        assert!(validate_entries(&[entry("bell\u{7}")]).is_err());
        assert!(validate_sha256("d", &"a".repeat(64)).is_ok());
        assert!(validate_sha256("d", &"A".repeat(64)).is_err());
        assert!(validate_sha256("d", "abc").is_err());
        assert!(validate_dir_path("p", "").is_ok());
        assert!(validate_size("s", MAX_TRANSFER_BYTES + 1).is_err());
    }
}
