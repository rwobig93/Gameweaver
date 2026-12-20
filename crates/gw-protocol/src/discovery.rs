//! Install discovery: the files of a game's install directory that can become profile
//! resources, found by a read-only scan on the host.
//!
//! The scan lists executable and configuration candidates with their size and the format
//! Woven read from the first bytes of the file. The server ranks them; nothing in the report
//! is acted on without a person accepting it.

use serde::{Deserialize, Serialize};

use crate::limits::{self, MAX_LIST_ITEMS, ValidationResult};

/// Most files one scan reports.
pub const MAX_DISCOVERED_FILES: usize = MAX_LIST_ITEMS;

/// The format of a discovered file, read from its extension and its first bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscoveredFormat {
    /// `[section]` headers with `key=value` lines.
    Ini,
    /// A JSON document.
    Json,
    /// An XML document.
    Xml,
    /// `key=value` or `key: value` lines without sections.
    Properties,
    /// Text that matches none of the other formats.
    Text,
    /// Not text, or not read.
    Binary,
}

/// One file of the install directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredFile {
    /// Path relative to the server directory.
    pub path: String,
    /// Size in bytes.
    pub size_bytes: u64,
    /// The detected format.
    pub format: DiscoveredFormat,
    /// The file has an execute permission bit (always false on Windows).
    #[serde(default)]
    pub executable: bool,
}

impl DiscoveredFile {
    /// Checks the path and the list bound of one entry.
    pub fn validate(&self) -> ValidationResult {
        limits::path("files.path", &self.path)
    }
}

/// Directory names (compared without case) that commonly hold a game server's configuration.
pub const CONFIG_DIRS: &[&str] = &[
    "config",
    "configs",
    "configuration",
    "conf",
    "cfg",
    "settings",
    "saved",
    "serverconfig",
    "server",
];

/// File extensions (lower case, without the dot) of configuration candidates.
pub const CONFIG_EXTENSIONS: &[&str] = &["ini", "cfg", "json", "xml", "properties"];

/// The lower-case extension of the last component of `path`, if it has one.
pub fn extension(path: &str) -> Option<String> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let (stem, ext) = name.rsplit_once('.')?;
    (!stem.is_empty() && !ext.is_empty()).then(|| ext.to_ascii_lowercase())
}

/// Whether `path` is a configuration candidate by name and place: it has a configuration
/// extension and sits at most one directory deep or below a directory in [`CONFIG_DIRS`].
pub fn is_config_candidate(path: &str) -> bool {
    if !extension(path).is_some_and(|e| CONFIG_EXTENSIONS.contains(&e.as_str())) {
        return false;
    }
    let mut parts: Vec<&str> = path.split('/').collect();
    parts.pop();
    parts.len() <= 1
        || parts
            .iter()
            .any(|dir| CONFIG_DIRS.iter().any(|c| dir.eq_ignore_ascii_case(c)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_candidates_follow_extension_and_place() {
        assert!(is_config_candidate("server.cfg"));
        assert!(is_config_candidate("data/server.json"));
        assert!(is_config_candidate("Saved/Config/WindowsServer/Game.ini"));
        assert!(!is_config_candidate("assets/textures/atlas.json"));
        assert!(!is_config_candidate("server.exe"));
        assert!(!is_config_candidate(".cfg"));
    }

    #[test]
    fn extensions_are_lower_cased() {
        assert_eq!(extension("a/B.EXE").as_deref(), Some("exe"));
        assert_eq!(extension("a/noext"), None);
    }
}
