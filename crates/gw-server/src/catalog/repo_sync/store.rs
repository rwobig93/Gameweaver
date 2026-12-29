//! The catalog in use: the last good copy below `<data_dir>/catalog`, or the one compiled in.
//!
//! Every source has its own directory, so a custom source cannot replace the copy of the public
//! one. Reading a copy checks it like a new download, and nothing here needs the network.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use anyhow::Context;
use gw_common::paths::{Confined, FsError};
use semver::Version;
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use super::copy::{Copy, CopyError, unpack};
use super::fetch::{Site, custom_archive};
use super::keys::CatalogKeys;
use super::{BRANCH_SETTING, CONFIRM_SETTING, KEY_SETTING, OFFICIAL, SOURCE_SETTING, URL_SETTING};
use crate::auth::hex;
use crate::catalog::collection::Catalog;
use crate::settings::Settings;

const DIR: &str = "catalog";
const COPY: &str = "copy";
const NEW: &str = "new";
const OLD: &str = "old";

/// What decides whether a copy may be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trust {
    /// One of the embedded keys signed it.
    Embedded,
    /// The key an admin set signed it.
    Key(String),
    /// An admin confirmed that the source may be used without a signature.
    Unsigned,
}

/// Why the custom source cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unusable {
    /// It has no address.
    NoAddress,
    /// It has no key and nobody confirmed that.
    Unconfirmed,
}

/// The source the settings choose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    /// Nothing is fetched and nothing changes on its own.
    Off,
    /// The public repository, one address first.
    Official(Site),
    /// A custom address.
    Custom(Custom),
    /// A custom address that cannot be used as it is set.
    Unusable(Unusable),
}

/// A custom source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Custom {
    /// Address of the archive.
    pub archive: String,
    /// What it has to be signed with.
    pub trust: Trust,
}

impl Custom {
    /// Name of the source; every address is one of its own.
    pub fn scope(&self) -> String {
        let hash = hex(&Sha256::digest(self.archive.as_bytes()));
        format!("custom-{}", hash.get(..32).unwrap_or(&hash))
    }
}

impl Selection {
    /// Name of the source its copies and accepted publishes are kept under.
    pub fn scope(&self) -> Option<String> {
        match self {
            Self::Official(_) => Some(OFFICIAL.to_owned()),
            Self::Custom(custom) => Some(custom.scope()),
            Self::Off | Self::Unusable(_) => None,
        }
    }

    /// Whether `site` belongs to the source.
    pub fn asks(&self, site: Site) -> bool {
        match self {
            Self::Official(_) => site != Site::Custom,
            Self::Custom(_) => site == Site::Custom,
            Self::Off | Self::Unusable(_) => false,
        }
    }

    /// The source `settings` choose; the default without any.
    pub fn of(settings: Option<&Settings>) -> Self {
        let text = |key: &str| {
            settings
                .and_then(|s| s.get::<String>(key).ok())
                .unwrap_or_default()
        };
        match text(SOURCE_SETTING).as_str() {
            "off" => Self::Off,
            "gitlab" => Self::Official(Site::Gitlab),
            "custom" => {
                let url = text(URL_SETTING);
                let Ok(archive) = custom_archive(&url, &text(BRANCH_SETTING)) else {
                    return Self::Unusable(Unusable::NoAddress);
                };
                let key = text(KEY_SETTING);
                let trust = if !key.trim().is_empty() {
                    Trust::Key(key)
                } else if text(CONFIRM_SETTING) == url {
                    Trust::Unsigned
                } else {
                    return Self::Unusable(Unusable::Unconfirmed);
                };
                Self::Custom(Custom { archive, trust })
            }
            _ => Self::Official(Site::Github),
        }
    }
}

/// A copy that was unpacked and passed its checks, not in use yet.
#[derive(Debug)]
pub struct Candidate {
    scope: String,
    /// What is in it.
    pub catalog: Catalog,
}

type Slot = (String, Trust, Option<Arc<Catalog>>);

/// The copies on disk and the catalog in use.
#[derive(Debug)]
pub struct CatalogStore {
    root: PathBuf,
    version: Version,
    keys: Option<CatalogKeys>,
    built_in: OnceLock<Arc<Catalog>>,
    /// The copies read so far, one per source; the lock also covers their directories.
    copies: Mutex<Vec<Slot>>,
}

impl CatalogStore {
    /// The store below `data_dir`.
    pub fn new(data_dir: &Path) -> Self {
        let data_dir = std::path::absolute(data_dir).unwrap_or_else(|_| data_dir.to_path_buf());
        Self {
            root: data_dir.join(DIR),
            version: Version::parse(env!("CARGO_PKG_VERSION"))
                .unwrap_or_else(|_| Version::new(0, 0, 0)),
            keys: None,
            built_in: OnceLock::new(),
            copies: Mutex::default(),
        }
    }

    /// The same store with other keys for the public catalog.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn with_keys(mut self, keys: CatalogKeys) -> Self {
        self.keys = Some(keys);
        self
    }

    /// The same store in a server of `version` that has `catalog` compiled in.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn with_build(mut self, version: Version, catalog: Catalog) -> Self {
        self.version = version;
        self.built_in = OnceLock::from(Arc::new(catalog));
        self
    }

    /// The catalog compiled into the server.
    pub fn built_in(&self) -> anyhow::Result<Arc<Catalog>> {
        if let Some(catalog) = self.built_in.get() {
            return Ok(Arc::clone(catalog));
        }
        let catalog = Arc::new(Catalog::built_in()?);
        Ok(Arc::clone(self.built_in.get_or_init(|| catalog)))
    }

    /// The keys `trust` stands for; `None` when no signature is asked for.
    pub fn keys(&self, trust: &Trust) -> anyhow::Result<Option<CatalogKeys>> {
        let keys = match (trust, &self.keys) {
            (Trust::Unsigned, _) => return Ok(None),
            (Trust::Key(text), _) => CatalogKeys::custom(text),
            (Trust::Embedded, Some(keys)) => Ok(keys.clone()),
            (Trust::Embedded, None) => CatalogKeys::embedded(),
        };
        keys.map(Some)
            .map_err(|reason| anyhow::anyhow!("the key of the catalog {reason}"))
    }

    /// The catalog in use under `selection`: the copy of a custom source, else the newer of the
    /// last public copy and the one compiled in.
    pub async fn current(&self, selection: &Selection) -> anyhow::Result<Arc<Catalog>> {
        if let Selection::Custom(custom) = selection
            && let Some(copy) = self.copy(&custom.scope(), &custom.trust).await?
        {
            return Ok(copy);
        }
        let built_in = self.built_in()?;
        Ok(match self.copy(OFFICIAL, &Trust::Embedded).await? {
            Some(copy) if !built_in.edition().newer_than(copy.edition()) => copy,
            _ => built_in,
        })
    }

    /// The last good copy of the source `scope`; `None` when there is none that passes.
    pub async fn copy(&self, scope: &str, trust: &Trust) -> anyhow::Result<Option<Arc<Catalog>>> {
        let mut copies = self.copies.lock().await;
        if let Some((.., copy)) = copies.iter().find(|(s, t, _)| s == scope && t == trust) {
            return Ok(copy.clone());
        }
        let keys = self.keys(trust)?;
        let (root, version, name) = (self.root.clone(), self.version.clone(), scope.to_owned());
        let read = tokio::task::spawn_blocking(move || {
            recover(&root, &name)?;
            let dir = root.join(&name).join(COPY);
            if !dir.is_dir() {
                return Ok(None);
            }
            read_copy(&dir, &version, keys.as_ref()).map(Some)
        })
        .await
        .context("reading the catalog stopped")?;
        let copy = match read {
            Ok(copy) => copy.map(Arc::new),
            Err(error) => {
                tracing::warn!(%error, scope, "the stored copy of the game catalog is not used");
                None
            }
        };
        copies.retain(|(s, ..)| s != scope);
        copies.push((scope.to_owned(), trust.clone(), copy.clone()));
        Ok(copy)
    }

    /// Unpack `archive` of the source `scope` next to its copy and check it.
    pub async fn unpack(
        &self,
        scope: &str,
        trust: &Trust,
        archive: Vec<u8>,
    ) -> anyhow::Result<Result<Candidate, CopyError>> {
        let _guard = self.copies.lock().await;
        let keys = self.keys(trust)?;
        let (root, version, name) = (self.root.clone(), self.version.clone(), scope.to_owned());
        tokio::task::spawn_blocking(move || {
            let checked = (|| {
                let confined = Confined::create_root(&root)?;
                let new = format!("{name}/{NEW}");
                confined.create_dir_all(&name)?;
                discard(&confined, &new)?;
                unpack(archive, &confined, &new)?;
                read_copy(&root.join(&name).join(NEW), &version, keys.as_ref())
            })();
            if checked.is_err() {
                drop_new(&root, &name);
            }
            checked.map(|catalog| Candidate {
                scope: name,
                catalog,
            })
        })
        .await
        .context("unpacking the catalog stopped")
    }

    /// Use `candidate` from now on instead of the copy its source had.
    pub async fn install(&self, candidate: Candidate, trust: &Trust) -> anyhow::Result<()> {
        let mut copies = self.copies.lock().await;
        let (root, name) = (self.root.clone(), candidate.scope.clone());
        tokio::task::spawn_blocking(move || -> Result<(), FsError> {
            let confined = Confined::open_root(&root)?;
            let place = |part: &str| format!("{name}/{part}");
            discard(&confined, &place(OLD))?;
            if confined.kind(&place(COPY))?.is_some() {
                confined.rename(&place(COPY), &place(OLD))?;
            }
            confined.rename(&place(NEW), &place(COPY))?;
            if let Err(error) = discard(&confined, &place(OLD)) {
                tracing::warn!(%error, "cannot remove the previous copy of the game catalog");
            }
            // One custom source is set at a time.
            if name != OFFICIAL {
                for other in confined.list_dir("")? {
                    if other.name.starts_with("custom-") && other.name != name {
                        discard(&confined, &other.name)?;
                    }
                }
            }
            Ok(())
        })
        .await
        .context("storing the catalog stopped")??;
        copies.retain(|(s, ..)| *s != candidate.scope);
        copies.push((
            candidate.scope,
            trust.clone(),
            Some(Arc::new(candidate.catalog)),
        ));
        Ok(())
    }

    /// Remove `candidate`; the copy of its source stays.
    pub async fn reject(&self, candidate: Candidate) {
        let _guard = self.copies.lock().await;
        let root = self.root.clone();
        let done = tokio::task::spawn_blocking(move || drop_new(&root, &candidate.scope)).await;
        if done.is_err() {
            tracing::warn!("removing a refused copy of the game catalog stopped");
        }
    }
}

fn read_copy(
    dir: &Path,
    version: &Version,
    keys: Option<&CatalogKeys>,
) -> Result<Catalog, CopyError> {
    let copy = Copy::open(dir, version)?;
    match keys {
        Some(keys) => copy.signed(keys),
        None => copy.unsigned(),
    }
}

fn discard(root: &Confined, path: &str) -> Result<(), FsError> {
    if root.kind(path)?.is_some() {
        root.remove(path)?;
    }
    Ok(())
}

fn drop_new(root: &Path, scope: &str) {
    let removed = Confined::open_root(root).and_then(|c| discard(&c, &format!("{scope}/{NEW}")));
    if let Err(error) = removed {
        tracing::warn!(%error, "cannot remove a refused copy of the game catalog");
    }
}

/// Bring back the previous copy when the server stopped between the two renames of
/// [`CatalogStore::install`].
fn recover(root: &Path, scope: &str) -> Result<(), CopyError> {
    if !root.is_dir() {
        return Ok(());
    }
    let confined = Confined::open_root(root)?;
    let (copy, old) = (format!("{scope}/{COPY}"), format!("{scope}/{OLD}"));
    if confined.kind(scope)?.is_some()
        && confined.kind(&copy)?.is_none()
        && confined.kind(&old)?.is_some()
    {
        confined.rename(&old, &copy)?;
    }
    Ok(())
}
