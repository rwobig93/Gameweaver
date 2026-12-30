//! A checkout of the catalog repository: its layout, the check of every file, the JSON
//! Schemas, the index servers verify and the comparison of two versions.
//!
//! The content is untrusted. Files are read through a confined directory handle, links are
//! refused and never followed, every file has a size limit before it is read, and messages
//! carry no control or format characters.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::Path;

use gw_common::fs_meta::EntryKind;
use gw_common::hash::{HashAlgorithm, Hasher};
use gw_common::paths::{Confined, FsError, validate_relative};
use gw_common::text::{is_format_char, is_unicode_line_break};
use gw_gamedef::{ContentType, Definition, Os, Resource, ResourceType};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::entry::{Element, Entry};
use super::link::changed_ground;
use super::profiles::ProfileRules;
use super::rename::Names;
use super::steam::servers::ServerList;

/// `format` of `catalog.json`.
pub const CATALOG_FORMAT: &str = "gameweaver-catalog-repository";
/// The only `schema_version` of `catalog.json`.
pub const CATALOG_SCHEMA_VERSION: u32 = 1;
/// `format` of `index.json`. A change older servers cannot read gets a new format.
pub const INDEX_FORMAT: &str = "gameweaver-catalog-index";
/// Name of the index.
pub const INDEX_FILE: &str = "index.json";
/// Name of the index signature, which the index cannot list.
pub const SIGNATURE_FILE: &str = "index.json.minisig2";

/// Largest `game.json`, also the profile size limit of its definition.
pub const MAX_ENTRY_BYTES: u64 = 1024 * 1024;
const MAX_META_BYTES: u64 = 16 * 1024;
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
const MAX_ENTRIES_ON_DISK: usize = 20_000;
const MAX_DEPTH: usize = 8;
const MAX_PROBLEMS: usize = 1000;
const MAX_MESSAGE: usize = 400;

/// Top-level directories whose files the catalog does not interpret.
const FREE_DIRS: &[&str] = &["scripts", "docs", "keys", ".github", ".gitlab"];
/// Top-level files next to `catalog.json`; dot files are allowed too.
const ROOT_FILES: &[&str] = &["README.md", "CONTRIBUTING.md", "LICENSE"];

/// The repository's `catalog.json`.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CatalogFile {
    /// Always `gameweaver-catalog-repository`.
    pub format: String,
    /// Always 1.
    pub schema_version: u32,
    /// Lowest Gameweaver server version that may use this catalog.
    pub min_server_version: String,
}

/// One file of the archive.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct IndexFile {
    /// Path relative to the root, `/`-separated.
    pub path: String,
    /// Size in bytes.
    pub size: u64,
    /// SHA-256, lowercase hex.
    pub sha256: String,
}

/// What one entry needs.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct IndexGame {
    /// Slug of the entry.
    pub slug: String,
    /// Path of its document.
    pub path: String,
    /// Lowest server version.
    pub min_server_version: String,
    /// Lowest Woven version.
    pub min_woven_version: String,
}

/// `index.json`. Readers ignore fields they do not know.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Index {
    /// Always `gameweaver-catalog-index`.
    pub format: String,
    /// Grows with every publish.
    pub sequence: u64,
    /// When the index was made, RFC 3339 in UTC.
    pub created_at: String,
    /// Commit the files come from.
    pub commit: String,
    /// Lowest Gameweaver server version that may use this catalog.
    pub min_server_version: String,
    /// Every file but the index and its signature, ordered by path.
    pub files: Vec<IndexFile>,
    /// The entries, ordered by slug.
    pub games: Vec<IndexGame>,
}

/// The parts of an index the caller decides, so the same input gives the same bytes.
#[derive(Debug, Clone)]
pub struct IndexStamp {
    sequence: u64,
    created_at: String,
    commit: String,
}

impl IndexStamp {
    /// Check the values: a positive sequence, an RFC 3339 time and a full commit id.
    pub fn new(sequence: u64, created_at: &str, commit: &str) -> Result<Self, String> {
        if sequence == 0 {
            return Err("sequence: must be 1 or more".into());
        }
        let created_at: jiff::Timestamp = created_at
            .parse()
            .map_err(|_| "created_at: must be an RFC 3339 timestamp".to_owned())?;
        let full = matches!(commit.len(), 40 | 64)
            && commit
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if !full {
            return Err("commit: must be a full lowercase hex commit id".into());
        }
        Ok(Self {
            sequence,
            created_at: created_at.to_string(),
            commit: commit.to_owned(),
        })
    }
}

/// One finding about one file.
#[derive(Debug, Clone, Serialize)]
pub struct Problem {
    /// Path relative to the root.
    pub file: String,
    /// What is wrong.
    pub message: String,
}

/// `text` without characters that could steer a terminal or hide text, and not endless.
fn printable(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() && !is_format_char(*c) && !is_unicode_line_break(*c))
        .take(MAX_MESSAGE)
        .collect()
}

/// The findings of a run.
#[derive(Debug, Clone, Default)]
pub struct Problems(Vec<Problem>);

impl Problems {
    fn add(&mut self, file: &str, message: impl AsRef<str>) {
        if self.0.len() < MAX_PROBLEMS {
            self.0.push(Problem {
                file: printable(file),
                message: printable(message.as_ref()),
            });
        }
    }

    /// The findings in the order they were made.
    pub fn list(&self) -> &[Problem] {
        &self.0
    }

    /// Whether nothing was found.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// What a file is by its path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot<'a> {
    Catalog,
    Entry(&'a str),
    SteamServers,
    SteamOverrides,
    Other,
    /// The index and its signature, which a published branch holds.
    Published,
}

impl<'a> Slot<'a> {
    fn of(path: &'a str) -> Option<Self> {
        let parts: Vec<&str> = path.split('/').collect();
        match parts.as_slice() {
            ["catalog.json"] => Some(Self::Catalog),
            [INDEX_FILE | SIGNATURE_FILE] => Some(Self::Published),
            [name] if ROOT_FILES.contains(name) || name.starts_with('.') => Some(Self::Other),
            ["games", slug, "game.json"] => Some(Self::Entry(slug)),
            ["games", _, "README.md"] => Some(Self::Other),
            ["steam", "servers.json"] => Some(Self::SteamServers),
            ["steam", "overrides.json"] => Some(Self::SteamOverrides),
            ["schemas", name] if name.strip_suffix(".json").is_some() => Some(Self::Other),
            [dir, _, ..] if FREE_DIRS.contains(dir) => Some(Self::Other),
            _ => None,
        }
    }

    const fn limit(self) -> u64 {
        match self {
            Self::Catalog => MAX_META_BYTES,
            Self::Entry(_) => MAX_ENTRY_BYTES,
            _ => MAX_FILE_BYTES,
        }
    }

    /// Whether a directory may lead to files of the layout.
    fn may_hold_files(dir: &str) -> bool {
        let parts: Vec<&str> = dir.split('/').collect();
        match parts.as_slice() {
            ["games" | "steam" | "schemas"] | ["games", _] => true,
            [top, ..] => FREE_DIRS.contains(top),
            [] => false,
        }
    }
}

/// What a walk over the repository found.
#[derive(Debug, Default)]
pub struct Scan {
    /// Every finding.
    pub problems: Problems,
    /// The entries by folder name; only those whose document could be read.
    pub entries: BTreeMap<String, Entry>,
    files: BTreeMap<String, IndexFile>,
    min_server_version: String,
    seen: usize,
    bytes: u64,
}

/// Why the repository cannot be read or written at all.
#[derive(Debug, thiserror::Error)]
pub enum RepositoryError {
    /// The directory cannot be opened.
    #[error("cannot open the directory: {0}")]
    Open(std::io::Error),
    /// A file operation failed.
    #[error("{0}")]
    Fs(#[from] FsError),
    /// Reading a file failed.
    #[error("cannot read: {0}")]
    Read(std::io::Error),
    /// Writing failed.
    #[error("cannot write: {0}")]
    Write(std::io::Error),
    /// A document cannot be serialized.
    #[error("cannot write JSON: {0}")]
    Json(#[from] serde_json::Error),
}

/// A directory holding a catalog.
#[derive(Debug)]
pub struct Repository {
    root: Confined,
}

impl Repository {
    /// Open `dir`, which the caller chose and so may itself be reached through a link.
    pub fn open(dir: &Path) -> Result<Self, RepositoryError> {
        let dir = std::fs::canonicalize(dir).map_err(RepositoryError::Open)?;
        Ok(Self {
            root: Confined::open_root(dir)?,
        })
    }

    /// Check the layout and every file.
    pub fn validate(&self) -> Result<Scan, RepositoryError> {
        let mut scan = self.read(true)?;
        if !scan.files.contains_key("catalog.json") {
            scan.problems.add("catalog.json", "is missing");
        }
        let mut slugs = BTreeMap::new();
        let mut servers = BTreeMap::new();
        for (folder, entry) in &scan.entries {
            let file = format!("games/{folder}/game.json");
            if entry.game.slug != *folder {
                scan.problems
                    .add(&file, "game.slug: must equal the folder name");
            }
            if let Some(other) = slugs.insert(entry.game.slug.clone(), folder) {
                scan.problems
                    .add(&file, format!("game.slug: games/{other} has it too"));
            }
            if let Some(id) = entry.steam_server_app_id
                && let Some(other) = servers.insert(id, folder)
            {
                scan.problems.add(
                    &file,
                    format!("steam_server_app_id: games/{other} has it too"),
                );
            }
            let rules = ProfileRules::with_limit(MAX_ENTRY_BYTES.cast_signed());
            if let Err(reasons) = entry.check(&rules) {
                for reason in reasons {
                    scan.problems.add(&file, reason);
                }
            }
        }
        Ok(scan)
    }

    /// Walk the tree and read the documents; with `strict` the layout is judged too.
    fn read(&self, strict: bool) -> Result<Scan, RepositoryError> {
        let mut scan = Scan::default();
        self.walk("", 0, strict, &mut scan)?;
        Ok(scan)
    }

    fn walk(
        &self,
        dir: &str,
        depth: usize,
        strict: bool,
        scan: &mut Scan,
    ) -> Result<(), RepositoryError> {
        let listed = self.root.list_dir(dir)?;
        if strict && dir.starts_with("games/") && !listed.iter().any(|e| e.name == "game.json") {
            scan.problems.add(dir, "has no game.json");
        }
        for found in listed {
            // The repository's own data is not part of the content.
            if dir.is_empty() && found.name == ".git" {
                continue;
            }
            let path = if dir.is_empty() {
                found.name.clone()
            } else {
                format!("{dir}/{}", found.name)
            };
            scan.seen += 1;
            if scan.seen > MAX_ENTRIES_ON_DISK {
                if scan.seen == MAX_ENTRIES_ON_DISK + 1 {
                    scan.problems.add(&path, "too many files");
                }
                return Ok(());
            }
            if validate_relative(&path).ok().as_deref() != Some(path.as_str())
                || path.chars().any(is_format_char)
            {
                scan.problems.add(&path, "the name is not allowed");
                continue;
            }
            match found.kind {
                EntryKind::Dir => {
                    if depth >= MAX_DEPTH {
                        scan.problems.add(&path, "nested too deeply");
                    } else if Slot::may_hold_files(&path) {
                        self.walk(&path, depth + 1, strict, scan)?;
                    } else if strict {
                        scan.problems.add(&path, "unknown directory");
                    }
                }
                EntryKind::File => match Slot::of(&path) {
                    Some(Slot::Published) => {}
                    Some(slot) => self.file(&path, slot, scan)?,
                    None if strict => scan.problems.add(&path, "unknown file"),
                    None => {}
                },
                EntryKind::Link => scan.problems.add(&path, "links are not allowed"),
                EntryKind::Other => scan.problems.add(&path, "not a regular file"),
            }
        }
        Ok(())
    }

    fn file(&self, path: &str, slot: Slot<'_>, scan: &mut Scan) -> Result<(), RepositoryError> {
        let limit = slot.limit();
        let mut bytes = Vec::new();
        self.root
            .open_read(path)?
            .take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(RepositoryError::Read)?;
        let size = bytes.len() as u64;
        if size > limit {
            scan.problems
                .add(path, format!("larger than {limit} bytes"));
            return Ok(());
        }
        scan.bytes += size;
        if scan.bytes > MAX_TOTAL_BYTES {
            scan.problems
                .add(path, format!("the files exceed {MAX_TOTAL_BYTES} bytes"));
            scan.seen = MAX_ENTRIES_ON_DISK + 1;
            return Ok(());
        }
        scan.files.insert(
            path.to_owned(),
            IndexFile {
                path: path.to_owned(),
                size,
                sha256: Self::sha256(&bytes),
            },
        );
        match slot {
            Slot::Catalog => match serde_json::from_slice::<CatalogFile>(&bytes) {
                Ok(catalog) => {
                    if catalog.format != CATALOG_FORMAT {
                        scan.problems
                            .add(path, format!("format: must be {CATALOG_FORMAT}"));
                    }
                    if catalog.schema_version != CATALOG_SCHEMA_VERSION {
                        scan.problems.add(
                            path,
                            format!("schema_version: only {CATALOG_SCHEMA_VERSION} is supported"),
                        );
                    }
                    if semver::Version::parse(&catalog.min_server_version).is_err() {
                        scan.problems.add(path, "min_server_version: not a version");
                    }
                    scan.min_server_version = catalog.min_server_version;
                }
                Err(error) => scan.problems.add(path, error.to_string()),
            },
            Slot::Entry(folder) => match serde_json::from_slice::<Entry>(&bytes) {
                Ok(entry) => {
                    scan.entries.insert(folder.to_owned(), entry);
                }
                Err(error) => scan.problems.add(path, error.to_string()),
            },
            Slot::SteamServers => {
                let parsed = std::str::from_utf8(&bytes)
                    .map_err(|_| "not UTF-8".to_owned())
                    .and_then(|text| ServerList::parse(text).map_err(|e| e.to_string()));
                if let Err(reason) = parsed {
                    scan.problems.add(path, reason);
                }
            }
            Slot::SteamOverrides => {
                if let Err(error) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                    scan.problems.add(path, error.to_string());
                }
            }
            Slot::Other | Slot::Published => {}
        }
        Ok(())
    }

    fn sha256(bytes: &[u8]) -> String {
        let mut hasher = Hasher::new(HashAlgorithm::Sha256);
        hasher.update(bytes);
        hasher.finalize().to_hex()
    }

    /// Replace `path` with `bytes`; a link in its place is removed, not written through.
    fn write(&self, path: &str, bytes: &[u8]) -> Result<(), RepositoryError> {
        if self.root.kind(path)?.is_some() {
            self.root.remove(path)?;
        }
        self.root
            .create_new(path)?
            .write_all(bytes)
            .map_err(RepositoryError::Write)
    }

    fn json<T: Serialize>(value: &T) -> Result<Vec<u8>, RepositoryError> {
        let mut bytes = serde_json::to_vec_pretty(value)?;
        bytes.push(b'\n');
        Ok(bytes)
    }

    /// Write the JSON Schemas of the documents into `schemas/`; returns their paths.
    pub fn write_schemas(&self) -> Result<Vec<&'static str>, RepositoryError> {
        let schemas = [
            (
                "schemas/catalog.schema.json",
                schemars::schema_for!(CatalogFile),
            ),
            ("schemas/game.schema.json", schemars::schema_for!(Entry)),
            ("schemas/index.schema.json", schemars::schema_for!(Index)),
        ];
        if self.root.kind("schemas")? == Some(EntryKind::Link) {
            return Err(FsError::Link {
                path: "schemas".to_owned(),
            }
            .into());
        }
        self.root.create_dir_all("schemas")?;
        let mut written = Vec::new();
        for (path, schema) in schemas {
            self.write(path, &Self::json(&schema.to_value())?)?;
            written.push(path);
        }
        Ok(written)
    }

    /// Write `index.json` for a repository that passes [`Self::validate`]; nothing is
    /// written when it does not.
    pub fn write_index(&self, stamp: &IndexStamp) -> Result<Scan, RepositoryError> {
        let scan = self.validate()?;
        if !scan.problems.is_empty() {
            return Ok(scan);
        }
        let index = Index {
            format: INDEX_FORMAT.to_owned(),
            sequence: stamp.sequence,
            created_at: stamp.created_at.clone(),
            commit: stamp.commit.clone(),
            min_server_version: scan.min_server_version.clone(),
            files: scan.files.values().cloned().collect(),
            games: scan
                .entries
                .iter()
                .map(|(slug, entry)| {
                    let (server, woven) = entry.minimum_versions();
                    IndexGame {
                        slug: slug.clone(),
                        path: format!("games/{slug}/game.json"),
                        min_server_version: server.to_string(),
                        min_woven_version: woven.to_string(),
                    }
                })
                .collect(),
        };
        self.write(INDEX_FILE, &Self::json(&index)?)?;
        Ok(scan)
    }

    /// Judge the step from the published catalog `old` to this one: this one must be valid,
    /// and no entry may lose something servers have settings for, or move saved data,
    /// without saying so.
    pub fn compare(&self, old: &Self) -> Result<Scan, RepositoryError> {
        // The old rules may differ from the present ones, so the old entries are only read.
        let old = old.read(false)?;
        let mut new = self.validate()?;
        for problem in old.problems.list() {
            new.problems
                .add(&problem.file, format!("old: {}", problem.message));
        }
        for (slug, before) in &old.entries {
            let file = format!("games/{slug}/game.json");
            let by_server = before.steam_server_app_id.and_then(|id| {
                new.entries
                    .values()
                    .find(|e| e.steam_server_app_id == Some(id))
            });
            let Some(after) = by_server.or_else(|| new.entries.get(slug)) else {
                new.problems
                    .add(&file, "the entry is gone; games are never removed");
                continue;
            };
            for reason in (Comparison { before, after }).problems() {
                new.problems.add(&file, reason);
            }
        }
        Ok(new)
    }
}

fn content_name(content: ContentType) -> String {
    format!("{content:?}").to_lowercase()
}

/// Two versions of one entry.
struct Comparison<'a> {
    before: &'a Entry,
    after: &'a Entry,
}

impl Comparison<'_> {
    fn definition(entry: &Entry) -> Result<Definition, String> {
        serde_json::from_value(entry.definition.clone()).map_err(|e| format!("definition: {e}"))
    }

    /// The paths saved data lives in and backups take or leave out.
    fn saved_paths(definition: &Definition) -> BTreeSet<String> {
        let spec = definition.backup.as_ref();
        let included = |key: &String| spec.is_some_and(|s| s.include.contains(key));
        let mut paths = BTreeSet::new();
        for resource in &definition.resources {
            let saved = matches!(
                resource.kind,
                ResourceType::SaveData | ResourceType::SavePathRoot | ResourceType::BackupPath
            );
            if saved || included(&resource.key) {
                for os in [Os::Windows, Os::Linux] {
                    if let Some(path) = resource.path_for(os) {
                        paths.insert(format!("{os:?}:{path}"));
                    }
                }
            }
        }
        for glob in spec.into_iter().flat_map(|s| &s.exclude_globs) {
            paths.insert(format!("exclude:{glob}"));
        }
        // With another one the files that are there lie elsewhere, saves among them.
        for os in [Os::Windows, Os::Linux] {
            let folders = definition.archive_folder.as_ref();
            if let Some(folder) = folders.and_then(|f| f.for_os(os)) {
                paths.insert(format!("archive:{os:?}:{folder}"));
            }
            let folders = definition.profile_folder.as_ref();
            if let Some(folder) = folders.and_then(|f| f.for_os(os)) {
                paths.insert(format!("profile:{os:?}:{folder}"));
            }
        }
        paths
    }

    /// The configuration files that a start would have to turn into another format: it reads the
    /// file that is there, and the host refuses the whole profile. The file counts, whatever
    /// resource names it.
    fn changed_formats(old: &Definition, new: &Definition) -> Vec<String> {
        let files = |definition: &Definition, os: Os| -> Vec<(String, Resource)> {
            let resources = definition.resources.iter();
            let edited = resources.filter(|r| r.content.accepts_items() && !r.items.is_empty());
            edited
                .filter_map(|r| Some((r.path_for(os)?.to_owned(), r.clone())))
                .collect()
        };
        let mut changed = Vec::new();
        for os in [Os::Windows, Os::Linux] {
            let present = files(new, os);
            for (path, was) in files(old, os) {
                let same = |p: &str| p.to_lowercase() == path.to_lowercase();
                let next = present
                    .iter()
                    .find(|(p, is)| same(p) && is.load_existing && is.content != was.content);
                if let Some((_, is)) = next {
                    changed.push(format!(
                        "resources.{}: `{path}` on {os:?} is {} and becomes {}; the files of \
                         servers keep their format, so their next start would fail",
                        is.key,
                        content_name(was.content),
                        content_name(is.content),
                    ));
                }
            }
        }
        changed
    }

    fn problems(&self) -> Vec<String> {
        let (before, after) = (self.before, self.after);
        let (old, new) = match (Self::definition(before), Self::definition(after)) {
            (Ok(old), Ok(new)) => (old, new),
            (old, new) => {
                return old.err().into_iter().chain(new.err()).collect();
            }
        };
        let mut problems = Vec::new();
        if before.steam_server_app_id.is_some()
            && before.steam_server_app_id != after.steam_server_app_id
        {
            problems.push("steam_server_app_id: servers match games by it".to_owned());
        }
        let present = Element::all(&new);
        let mut lost: Vec<String> = Element::all(&old)
            .iter()
            .filter(|e| !after.changes.accounts_for(e, &present))
            .map(|e| format!("{e} is gone; record it under changes.renamed or changes.removed"))
            .collect();
        lost.sort();
        problems.extend(lost);
        let kept_renames = before
            .changes
            .renamed
            .iter()
            .all(|r| after.changes.renamed.contains(r));
        let kept_removals = before
            .changes
            .removed
            .iter()
            .all(|e| after.changes.removed.contains(e) || present.contains(e));
        if !kept_renames || !kept_removals {
            problems.push("changes: earlier records must stay".to_owned());
        }
        let renamed = Names::new(&after.changes, &old, &new).renamed(old.clone());
        if after.paths_revision < before.paths_revision {
            problems.push("paths_revision: must not go down".to_owned());
        } else if after.paths_revision == before.paths_revision
            && (Self::saved_paths(&old) != Self::saved_paths(&new)
                || !changed_ground(&renamed, &new).is_empty())
        {
            problems.push(
                "the save or backup paths, the folder a step starts in, the file made before the \
                 first start, the files that make it unnecessary or the Steam branch change; raise \
                 paths_revision to confirm"
                    .to_owned(),
            );
        }
        problems.extend(Self::changed_formats(&old, &new));
        problems
    }
}
