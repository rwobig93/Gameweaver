//! A copy of the catalog repository on disk: unpacking an archive and reading the files.
//!
//! Everything in an archive is untrusted. Of a signed source nothing is looked at before the
//! signature of `index.json` holds and every file matches it: no file may be missing, changed
//! or extra. Then each entry is read on its own, so one this server cannot use leaves the
//! others usable. The copy in the data directory is checked the same way every time it is read.

use std::collections::{BTreeMap, HashSet};
use std::io::{Cursor, Read};
use std::path::Path;

use gw_common::archive::{ArchiveError, ArchiveKind, ExtractOptions, Limits, LinkPolicy, extract};
use gw_common::fs_meta::EntryKind;
use gw_common::paths::{Confined, FsError, validate_relative};
use gw_common::text::{is_format_char, is_unicode_line_break};
use jiff::Timestamp;
use semver::Version;
use sha2::{Digest, Sha256};

use super::keys::CatalogKeys;
use crate::auth::hex;
use crate::catalog::collection::{Catalog, CatalogGame, Edition, Skipped, satisfies};
use crate::catalog::entry::Entry;
use crate::catalog::repository::{
    CATALOG_FORMAT, CATALOG_SCHEMA_VERSION, CatalogFile, INDEX_FILE, INDEX_FORMAT, Index,
    MAX_ENTRY_BYTES, SIGNATURE_FILE,
};
use crate::catalog::steam::servers::ServerList;
use crate::catalog::upstream_job::SignatureError;

/// Largest archive a source may send.
pub const MAX_ARCHIVE_BYTES: usize = 16 * 1024 * 1024;
/// What an archive may unpack to.
pub const LIMITS: Limits = Limits {
    max_entries: 20_000,
    max_total_bytes: 64 * 1024 * 1024,
    max_file_bytes: MAX_FILE_BYTES,
    max_ratio: 100,
};
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// An SLH-DSA signature file is about 10.6 KB.
const MAX_SIGNATURE_BYTES: u64 = 16 * 1024;
const MAX_META_BYTES: u64 = 16 * 1024;
/// Directories below one another; the repository uses three.
const MAX_DEPTH: usize = 8;
/// Most entries that are named as unusable.
const MAX_SKIPPED: usize = 200;
const MAX_REASON: usize = 400;

/// Why a copy cannot be used.
#[derive(Debug, thiserror::Error)]
pub enum CopyError {
    /// The archive breaks a rule.
    #[error("the archive was refused: {0}")]
    Archive(#[from] ArchiveError),
    /// A file cannot be read.
    #[error("cannot read the copy: {0}")]
    Fs(#[from] FsError),
    /// A file cannot be read.
    #[error("cannot read the copy: {0}")]
    Io(#[from] std::io::Error),
    /// No accepted key signed the index.
    #[error("the signature of the index was refused: {0}")]
    Signature(#[from] SignatureError),
    /// The files are not those of the index, or a document is not what it should be.
    #[error("{0}")]
    Content(String),
    /// The whole catalog needs a newer server.
    #[error("the catalog needs Gameweaver {0} or newer")]
    NeedsNewerServer(Version),
}

fn content(reason: impl Into<String>) -> CopyError {
    CopyError::Content(printable(&reason.into()))
}

/// `text` without characters that could hide text or steer a terminal, and not endless.
fn printable(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() && !is_format_char(*c) && !is_unicode_line_break(*c))
        .take(MAX_REASON)
        .collect()
}

/// Unpack `archive` into the new directory `target` of `dest`. The one folder every forge puts
/// around the files is dropped.
pub fn unpack(archive: Vec<u8>, dest: &Confined, target: &str) -> Result<(), CopyError> {
    let options = ExtractOptions {
        limits: LIMITS,
        links: LinkPolicy::Reject,
        strip_components: 1,
        keep_times: false,
    };
    extract(
        Cursor::new(archive),
        ArchiveKind::TarGz,
        dest,
        target,
        &options,
    )?;
    Ok(())
}

/// A copy on disk.
#[derive(Debug)]
pub struct Copy<'a> {
    root: Confined,
    server: &'a Version,
}

impl<'a> Copy<'a> {
    /// The copy in `dir`, for a server of version `server`.
    pub fn open(dir: &Path, server: &'a Version) -> Result<Self, CopyError> {
        Ok(Self {
            root: Confined::open_root(dir)?,
            server,
        })
    }

    fn read(&self, path: &str, limit: u64) -> Result<Vec<u8>, CopyError> {
        let mut bytes = Vec::new();
        self.root
            .open_read(path)?
            .take(limit + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > limit {
            return Err(content(format!("{path}: larger than {limit} bytes")));
        }
        Ok(bytes)
    }

    /// Every file with its size and hash. Links and special files are refused.
    fn files(&self) -> Result<BTreeMap<String, (u64, String)>, CopyError> {
        let mut files = BTreeMap::new();
        let mut total = 0;
        let mut open = vec![(String::new(), 0)];
        while let Some((dir, depth)) = open.pop() {
            for found in self.root.list_dir(&dir)? {
                let path = if dir.is_empty() {
                    found.name
                } else {
                    format!("{dir}/{}", found.name)
                };
                if validate_relative(&path).ok().as_deref() != Some(path.as_str()) {
                    return Err(content(format!("{path}: the name is not allowed")));
                }
                match found.kind {
                    EntryKind::Dir if depth < MAX_DEPTH => open.push((path, depth + 1)),
                    EntryKind::Dir => return Err(content(format!("{path}: nested too deeply"))),
                    EntryKind::File => {
                        let bytes = self.read(&path, MAX_FILE_BYTES)?;
                        total += bytes.len() as u64;
                        if total > LIMITS.max_total_bytes || files.len() as u64 > LIMITS.max_entries
                        {
                            return Err(content("the copy is too large"));
                        }
                        files.insert(path, (bytes.len() as u64, hex(&Sha256::digest(&bytes))));
                    }
                    EntryKind::Link | EntryKind::Other => {
                        return Err(content(format!("{path}: not a regular file")));
                    }
                }
            }
        }
        Ok(files)
    }

    /// Read a copy whose index has to be signed with one of `keys`.
    pub fn signed(&self, keys: &CatalogKeys) -> Result<Catalog, CopyError> {
        for file in [INDEX_FILE, SIGNATURE_FILE] {
            if self.root.kind(file)? != Some(EntryKind::File) {
                return Err(content(format!("{file} is missing")));
            }
        }
        let index = self.read(INDEX_FILE, MAX_FILE_BYTES)?;
        let signature = String::from_utf8(self.read(SIGNATURE_FILE, MAX_SIGNATURE_BYTES)?)
            .map_err(|_| content(format!("{SIGNATURE_FILE}: not text")))?;
        let signer = keys.verify(&index, &signature)?;
        let digest = hex(&Sha256::digest(&index));
        let index: Index =
            serde_json::from_slice(&index).map_err(|e| content(format!("{INDEX_FILE}: {e}")))?;
        if index.format != INDEX_FORMAT {
            return Err(content(format!("{INDEX_FILE}: the format is not known")));
        }
        if index.sequence == 0 || i64::try_from(index.sequence).is_err() {
            return Err(content(format!("{INDEX_FILE}: the sequence is not usable")));
        }
        let created_at: Timestamp = index
            .created_at
            .parse()
            .map_err(|_| content(format!("{INDEX_FILE}: created_at is not a time")))?;
        self.compare(&index)?;
        self.check_server(&index.min_server_version)?;

        let paths: HashSet<&str> = index.files.iter().map(|f| f.path.as_str()).collect();
        let (mut games, mut skipped) = (Vec::new(), Vec::new());
        for listed in &index.games {
            let skip = |reason: String| Skipped {
                entry: printable(&listed.slug),
                reason: printable(&reason),
            };
            if listed.path != entry_path(&listed.slug) || !paths.contains(listed.path.as_str()) {
                skipped.push(skip("the index names another file for it".into()));
                continue;
            }
            let versions = Version::parse(&listed.min_server_version)
                .and_then(|server| Ok((server, Version::parse(&listed.min_woven_version)?)));
            let Ok((server, woven)) = versions else {
                skipped.push(skip("the index has no usable versions for it".into()));
                continue;
            };
            if !satisfies(self.server, &server) {
                skipped.push(skip(format!("it needs Gameweaver {server} or newer")));
                continue;
            }
            match self.game(&listed.slug) {
                Ok(game) => games.push(game.needing_woven(woven)),
                Err(reason) => skipped.push(skip(reason)),
            }
        }
        skipped.truncate(MAX_SKIPPED);
        let servers = self.servers(&mut skipped);
        let edition = Edition {
            rank: signer.rank,
            sequence: index.sequence,
            created_at: Some(created_at),
            commit: printable(&index.commit),
            key_id: signer.key_id,
            digest,
        };
        Ok(Catalog::new(games, skipped, servers, edition))
    }

    /// Read a copy of a source whose content an admin accepted without a signature. Its files
    /// are the index: they get the same checks and a digest that names them.
    pub fn unsigned(&self) -> Result<Catalog, CopyError> {
        let files = self.files()?;
        if !files.contains_key("catalog.json") {
            return Err(content("catalog.json is missing, so this is no catalog"));
        }
        let mut hasher = Sha256::new();
        for (path, (size, sha256)) in &files {
            hasher.update(format!("{path}\0{size}\0{sha256}\n"));
        }
        let meta: CatalogFile = serde_json::from_slice(&self.read("catalog.json", MAX_META_BYTES)?)
            .map_err(|e| content(format!("catalog.json: {e}")))?;
        if meta.format != CATALOG_FORMAT || meta.schema_version != CATALOG_SCHEMA_VERSION {
            return Err(content("catalog.json: the format is not known"));
        }
        self.check_server(&meta.min_server_version)?;
        let (mut games, mut skipped) = (Vec::new(), Vec::new());
        for slug in files.keys().filter_map(|path| slug_of(path)) {
            match self.game(slug) {
                Ok(game) => games.push(game),
                Err(reason) => skipped.push(Skipped {
                    entry: printable(slug),
                    reason: printable(&reason),
                }),
            }
        }
        skipped.truncate(MAX_SKIPPED);
        let servers = self.servers(&mut skipped);
        let edition = Edition {
            digest: hex(&hasher.finalize()),
            ..Edition::default()
        };
        Ok(Catalog::new(games, skipped, servers, edition))
    }

    /// Every file must be in the index with its size and hash, and the other way round.
    fn compare(&self, index: &Index) -> Result<(), CopyError> {
        let mut present = self.files()?;
        present.remove(INDEX_FILE);
        present.remove(SIGNATURE_FILE);
        for file in &index.files {
            match present.remove(&file.path) {
                Some((size, sha256)) if size == file.size && sha256 == file.sha256 => {}
                Some(_) => {
                    return Err(content(format!("{}: not the file of the index", file.path)));
                }
                None => return Err(content(format!("{}: missing or listed twice", file.path))),
            }
        }
        match present.keys().next() {
            Some(extra) => Err(content(format!("{extra}: not in the index"))),
            None => Ok(()),
        }
    }

    fn check_server(&self, wanted: &str) -> Result<(), CopyError> {
        let wanted =
            Version::parse(wanted).map_err(|_| content("min_server_version is not a version"))?;
        if satisfies(self.server, &wanted) {
            Ok(())
        } else {
            Err(CopyError::NeedsNewerServer(wanted))
        }
    }

    fn game(&self, slug: &str) -> Result<CatalogGame, String> {
        let bytes = self
            .read(&entry_path(slug), MAX_ENTRY_BYTES)
            .map_err(|e| e.to_string())?;
        let entry: Entry = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        if entry.id != slug {
            return Err("its id is not the name of its folder".into());
        }
        let (server, _) = entry.minimum_versions();
        if !satisfies(self.server, &server) {
            return Err(format!("it needs Gameweaver {server} or newer"));
        }
        CatalogGame::new(entry).map_err(|reasons| reasons.join("; "))
    }

    /// The list of Steam servers; one that cannot be used is reported and not taken.
    fn servers(&self, skipped: &mut Vec<Skipped>) -> Option<ServerList> {
        const PATH: &str = "steam/servers.json";
        if self.root.kind(PATH).ok()? != Some(EntryKind::File) {
            return None;
        }
        let parsed = self
            .read(PATH, MAX_FILE_BYTES)
            .map_err(|e| e.to_string())
            .and_then(|bytes| String::from_utf8(bytes).map_err(|_| "not text".to_owned()))
            .and_then(|text| ServerList::parse(&text).map_err(|e| e.to_string()));
        match parsed {
            Ok(list) => Some(list),
            Err(reason) => {
                skipped.push(Skipped {
                    entry: PATH.to_owned(),
                    reason: printable(&reason),
                });
                None
            }
        }
    }
}

fn entry_path(slug: &str) -> String {
    format!("games/{slug}/game.json")
}

fn slug_of(path: &str) -> Option<&str> {
    let slug = path.strip_prefix("games/")?.strip_suffix("/game.json")?;
    (!slug.is_empty() && !slug.contains('/')).then_some(slug)
}
