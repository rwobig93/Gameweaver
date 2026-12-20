//! Applying a verified update per install kind, caching the previous version, and restoring
//! it.
//!
//! - `tarball` and `zip`: the component is stopped, each binary is swapped with the shared
//!   `swap` (rename aside, rename in) and the server's `woven-bundle` dir is replaced as a
//!   whole (renamed aside to `woven-bundle.previous`, the new one renamed in, both in the
//!   install dir). On zip the new helper goes into its own version dir and the helper service
//!   is repointed. The previous version is the live install, copied into the work dir first.
//! - `deb` and `rpm`: the component package and the `gameweaver-update-helper` package are
//!   installed in one package manager call; nothing is swapped behind the package manager.
//!   A rollback reinstalls only the cached component package and never downgrades the helper.
//! - `nsis`: the verified installer runs with `/S` and a private `TMP` and `TEMP` inside the
//!   work dir; a rollback runs the cached previous installer with `/ALLOWDOWNGRADE=1`.
//!
//! Woven updates stop only the Woven unit or service; game server units and shim jobs are
//! never touched.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use gw_common::archive::{self, ArchiveKind, ExtractOptions};
use gw_common::hash::{HashAlgorithm, Hasher, digest_reader};
use gw_update::records::CachedPrevious;
use gw_update::swap;
use gw_update::verify::MAX_SIGNATURE_BYTES;
use gw_update::{InstallKind, TrustState, Version};

use crate::layout::InstallLayout;
use crate::platform::{Platform, helper_package_needed};
use crate::request::{ApplyPlan, HELPER_PACKAGE, HelperComponent, Refusal, copy_small};
use crate::spool::SpoolDir;
use crate::state::{InstalledPackage, Store};

/// The attempt's staging dir in the work dir, emptied at the start of every attempt.
pub const ATTEMPT_DIR: &str = "attempt";
const STAGED_TREE: &str = "attempt/new";
const PREVIOUS_DIR: &str = "previous";
const PREVIOUS_NEW: &str = "previous.new";
const INSTALLED_DIR: &str = "installed";
/// Spool files a component provides for the first update of a package install whose
/// installed package the helper has not cached yet.
pub const PREVIOUS_PACKAGE: &str = "previous-package";
/// The installed release's signed checksum list, for [`PREVIOUS_PACKAGE`].
pub const PREVIOUS_SUMS: &str = "previous-SHA256SUMS";
/// Signature of [`PREVIOUS_SUMS`].
pub const PREVIOUS_SUMS_SIG: &str = "previous-SHA256SUMS.minisig2";
const MAX_SUMS_BYTES: usize = 1024 * 1024;

/// What `prepare` found: the extracted release tree for archives.
#[derive(Debug, Clone)]
pub struct Prepared {
    tree: Option<PathBuf>,
}

/// Applies and restores one component's install.
pub struct Engine<'a> {
    /// The component.
    pub component: HelperComponent,
    /// The install kind.
    pub kind: InstallKind,
    /// Its paths.
    pub install: &'a InstallLayout,
    /// Privileged effects.
    pub platform: &'a dyn Platform,
    /// The work dir.
    pub store: &'a Store,
    /// Largest file copied from the spool.
    pub max_file_bytes: u64,
}

impl Engine<'_> {
    fn is_archive(&self) -> bool {
        matches!(self.kind, InstallKind::Tarball | InstallKind::Zip)
    }

    fn is_package(&self) -> bool {
        matches!(self.kind, InstallKind::Deb | InstallKind::Rpm)
    }

    /// Unpacks archives and checks every file the apply needs, or checks package metadata,
    /// before anything is stopped.
    pub fn prepare(&self, plan: &ApplyPlan) -> Result<Prepared, Refusal> {
        if self.is_archive() {
            let tree = self.extract(&plan.artifact.path)?;
            for slot in &self.install.binaries {
                require_file(&join_rel(&tree, &slot.archive), "the release archive")?;
                require_file(&slot.installed, "the install")?;
            }
            if let Some((installed, rel)) = &self.install.bundle {
                require_dir(&join_rel(&tree, rel), "the release archive")?;
                require_dir(installed, "the install")?;
            }
            if let Some(rel) = &self.install.helper_in_archive {
                require_file(&join_rel(&tree, rel), "the release archive")?;
            }
            return Ok(Prepared { tree: Some(tree) });
        }
        if self.is_package() {
            self.check_package(&plan.artifact.path, self.component.package(), &plan.to)?;
            let helper = plan
                .helper_package
                .as_ref()
                .ok_or_else(|| Refusal::new("the helper package is missing"))?;
            self.check_package(&helper.path, HELPER_PACKAGE, &plan.to)?;
        }
        Ok(Prepared { tree: None })
    }

    pub(crate) fn check_package(
        &self,
        path: &Path,
        name: &str,
        version: &Version,
    ) -> Result<(), Refusal> {
        let meta = self
            .platform
            .package_metadata(path)
            .map_err(|e| Refusal::new(format!("reading the package failed: {e}")))?;
        if meta.name != name || meta.version.cmp_precedence(version).is_ne() {
            return Err(Refusal::new(format!(
                "the package is {} {}, expected {name} {version}",
                meta.name, meta.version
            )));
        }
        Ok(())
    }

    fn extract(&self, artifact: &Path) -> Result<PathBuf, Refusal> {
        let refuse =
            |e: &dyn std::fmt::Display| Refusal::new(format!("unpacking the release failed: {e}"));
        let mut file = File::open(artifact).map_err(|e| refuse(&e))?;
        let mut head = [0u8; 512];
        let n = read_head(&mut file, &mut head).map_err(|e| refuse(&e))?;
        let kind =
            ArchiveKind::detect(&head[..n]).ok_or_else(|| refuse(&"unknown archive format"))?;
        let expected = if self.kind == InstallKind::Zip {
            kind == ArchiveKind::Zip
        } else {
            matches!(kind, ArchiveKind::TarGz | ArchiveKind::Tar)
        };
        if !expected {
            return Err(refuse(
                &"the archive format does not match the install kind",
            ));
        }
        let file = File::open(artifact).map_err(|e| refuse(&e))?;
        archive::extract(
            file,
            kind,
            self.store.work(),
            STAGED_TREE,
            &ExtractOptions::default(),
        )
        .map_err(|e| refuse(&e))?;
        let root = self.store.work_path().join(STAGED_TREE);
        let entries: Vec<_> = fs::read_dir(&root)
            .map_err(|e| refuse(&e))?
            .collect::<Result<_, _>>()
            .map_err(|e| refuse(&e))?;
        // Release archives carry one top-level dir; files directly at the root work too.
        if let [only] = entries.as_slice()
            && only.file_type().is_ok_and(|t| t.is_dir())
        {
            return Ok(only.path());
        }
        Ok(root)
    }

    /// Caches the installed version as the previous version in `previous/` and returns its
    /// record. Archives copy the live install; packages and installers reuse the cached
    /// installed package or, for the first update, a package the component placed in the
    /// spool that appears in the installed release's signed `SHA256SUMS`. Without either the
    /// update is refused: no rollback path, no update.
    pub fn cache_previous(
        &self,
        from: &Version,
        spool: &SpoolDir,
        trust: &TrustState,
    ) -> Result<CachedPrevious, Refusal> {
        let fail = |e: &dyn std::fmt::Display| {
            Refusal::new(format!("caching the previous version failed: {e}"))
        };
        let new = self.store.fresh_dir(PREVIOUS_NEW).map_err(|e| fail(&e))?;
        let (sha256, rel) = if self.is_archive() {
            let files = new.join("files");
            for slot in &self.install.binaries {
                copy_file(&slot.installed, &join_rel(&files, &slot.archive))
                    .map_err(|e| fail(&e))?;
            }
            if let Some((installed, rel)) = &self.install.bundle {
                copy_dir(installed, &join_rel(&files, rel)).map_err(|e| fail(&e))?;
            }
            (dir_hash(&files).map_err(|e| fail(&e))?, "files".to_owned())
        } else {
            let source = self.previous_package_source(from, spool, trust)?;
            let name = format!("previous-{from}.{}", package_extension(self.kind));
            copy_file(&source, &new.join(&name)).map_err(|e| fail(&e))?;
            (file_hash(&new.join(&name)).map_err(|e| fail(&e))?, name)
        };
        let work = self.store.work();
        if work.kind(PREVIOUS_DIR).map_err(|e| fail(&e))?.is_some() {
            work.remove(PREVIOUS_DIR).map_err(|e| fail(&e))?;
        }
        work.rename(PREVIOUS_NEW, PREVIOUS_DIR)
            .map_err(|e| fail(&e))?;
        Ok(CachedPrevious {
            version: from.clone(),
            kind: self.kind,
            sha256,
            path: self
                .store
                .work_path()
                .join(PREVIOUS_DIR)
                .join(rel)
                .to_string_lossy()
                .into_owned(),
        })
    }

    fn previous_package_source(
        &self,
        from: &Version,
        spool: &SpoolDir,
        trust: &TrustState,
    ) -> Result<PathBuf, Refusal> {
        if let Ok(Some(installed)) = self.store.private::<InstalledPackage>()
            && installed.file.version.cmp_precedence(from).is_eq()
            && installed.file.kind == self.kind
            && file_hash(Path::new(&installed.file.path)).ok().as_deref()
                == Some(installed.file.sha256.as_str())
        {
            return Ok(PathBuf::from(installed.file.path));
        }
        let attempt = self.store.work_path().join(ATTEMPT_DIR);
        let missing = || {
            Refusal::new(format!(
                "the installed {from} package is not in the update helper's cache and the spool has no verifiable copy, so the update could not be rolled back and is refused; seed the cache with `{} seed-package --component {} --package <the installed {from} package> --sums SHA256SUMS` (the release's signed checksums, with SHA256SUMS.minisig2 next to it) and try again",
                seed_program(self.kind),
                self.component
            ))
        };
        if spool.open_untrusted(PREVIOUS_PACKAGE)?.is_none() {
            return Err(missing());
        }
        let sums = copy_small(
            spool,
            PREVIOUS_SUMS,
            &attempt,
            PREVIOUS_SUMS,
            MAX_SUMS_BYTES,
        )?;
        let signature = copy_small(
            spool,
            PREVIOUS_SUMS_SIG,
            &attempt,
            PREVIOUS_SUMS_SIG,
            MAX_SIGNATURE_BYTES,
        )?;
        gw_update::signer_of(&sums, &signature, trust.revoked_key_ids()).map_err(|e| {
            Refusal::new(format!(
                "the previous release's SHA256SUMS was refused: {e}"
            ))
        })?;
        let dest = attempt.join(format!(
            "{PREVIOUS_PACKAGE}.{}",
            package_extension(self.kind)
        ));
        let file = spool
            .open_untrusted(PREVIOUS_PACKAGE)?
            .ok_or_else(missing)?;
        copy_bounded(file, &dest, self.max_file_bytes)
            .map_err(|e| Refusal::new(format!("copying the previous package failed: {e}")))?;
        let listing = SignedListing::Sums(String::from_utf8_lossy(&sums).into_owned());
        self.check_listed(&listing, &dest, from)?;
        Ok(dest)
    }

    /// Checks a copied release file against a verified signed listing: listed by its SHA-256
    /// (and size, for a manifest entry), and the component's package of `version` (deb and
    /// rpm metadata) or a `version` installer (NSIS file name).
    pub(crate) fn check_listed(
        &self,
        listing: &SignedListing,
        file: &Path,
        version: &Version,
    ) -> Result<(), Refusal> {
        let sha = file_hash(file).map_err(|e| Refusal::new(e.to_string()))?;
        let name = match listing {
            SignedListing::Sums(text) => sums_entry(text, &sha).ok_or_else(|| {
                Refusal::new("the package is not listed in the signed SHA256SUMS")
            })?,
            SignedListing::Entry { name, sha256, size } => {
                let len = fs::metadata(file)
                    .map_err(|e| Refusal::new(e.to_string()))?
                    .len();
                if !sha256.eq_ignore_ascii_case(&sha) || *size != len {
                    return Err(Refusal::new(
                        "the package does not match its entry in the signed manifest",
                    ));
                }
                name.clone()
            }
        };
        if self.is_package() {
            self.check_package(file, self.component.package(), version)
        } else if names_version(&name, version) && name.to_ascii_lowercase().ends_with(".exe") {
            Ok(())
        } else {
            Err(Refusal::new(format!(
                "the signed listing names the installer {name}, not a {version} installer"
            )))
        }
    }

    /// Stops the component, installs the new version and starts it. A failure after the stop
    /// is returned for the caller to roll back.
    pub fn apply(&self, plan: &ApplyPlan, prepared: &Prepared) -> Result<(), String> {
        match self.kind {
            InstallKind::Tarball | InstallKind::Zip => {
                let tree = prepared
                    .tree
                    .as_ref()
                    .ok_or("the release archive was not unpacked")?;
                self.platform.stop_component().map_err(|e| e.0)?;
                for slot in &self.install.binaries {
                    put_file(&slot.installed, &join_rel(tree, &slot.archive), true)?;
                }
                if let Some((installed, rel)) = &self.install.bundle {
                    replace_dir(installed, &join_rel(tree, rel), true)?;
                }
                if let Some(rel) = &self.install.helper_in_archive {
                    self.platform
                        .install_helper(&join_rel(tree, rel), &plan.to)
                        .map_err(|e| e.0)?;
                }
                self.platform.start_component().map_err(|e| e.0)
            }
            InstallKind::Deb | InstallKind::Rpm => {
                let helper = plan
                    .helper_package
                    .as_ref()
                    .ok_or("the helper package is missing")?;
                let staged = self
                    .platform
                    .package_metadata(&helper.path)
                    .map_err(|e| e.0)?;
                let installed = self
                    .platform
                    .installed_package_version(&staged.name)
                    .map_err(|e| e.0)?;
                let mut packages: Vec<&Path> = vec![&plan.artifact.path];
                if helper_package_needed(installed.as_ref(), &staged.version) {
                    packages.push(&helper.path);
                }
                self.platform.stop_component().map_err(|e| e.0)?;
                self.platform
                    .install_packages(&packages, false)
                    .map_err(|e| e.0)?;
                self.platform.start_component().map_err(|e| e.0)
            }
            InstallKind::Nsis => {
                self.run_installer(&plan.artifact.path, &["/S"])?;
                self.platform.start_component().map_err(|e| e.0)
            }
        }
    }

    fn run_installer(&self, installer: &Path, args: &[&str]) -> Result<(), String> {
        static RUN: AtomicU64 = AtomicU64::new(0);
        let rel = format!(
            "tmp-{}-{}",
            std::process::id(),
            RUN.fetch_add(1, Ordering::Relaxed)
        );
        let temp = self.store.fresh_dir(&rel).map_err(|e| e.to_string())?;
        let result = self.platform.run_installer(installer, args, &temp);
        let _ = self.store.work().remove(&rel);
        result.map_err(|e| e.0)
    }

    /// Re-hashes the cached previous version against its record.
    pub fn verify_cache(&self, cached: &CachedPrevious) -> Result<(), Refusal> {
        let path = Path::new(&cached.path);
        let actual = if self.is_archive() {
            dir_hash(path)
        } else {
            file_hash(path)
        }
        .map_err(|e| Refusal::new(format!("the cached previous version cannot be read: {e}")))?;
        if actual != cached.sha256 || cached.kind != self.kind {
            return Err(Refusal::new(
                "the cached previous version does not match its recorded SHA-256",
            ));
        }
        Ok(())
    }

    /// Stops the component and puts the cached previous version back (binaries and the
    /// server's bundle dir, the component package without the helper package, or the previous
    /// installer). The caller starts it.
    pub fn restore(&self, cached: &CachedPrevious) -> Result<(), String> {
        let source = Path::new(&cached.path);
        match self.kind {
            InstallKind::Tarball | InstallKind::Zip => {
                self.platform.stop_component().map_err(|e| e.0)?;
                for slot in &self.install.binaries {
                    put_file(&slot.installed, &join_rel(source, &slot.archive), false)?;
                }
                if let Some((installed, rel)) = &self.install.bundle {
                    replace_dir(installed, &join_rel(source, rel), false)?;
                }
                Ok(())
            }
            InstallKind::Deb | InstallKind::Rpm => {
                self.platform.stop_component().map_err(|e| e.0)?;
                self.platform
                    .install_packages(&[source], true)
                    .map_err(|e| e.0)
            }
            InstallKind::Nsis => self.run_installer(source, &["/S", "/ALLOWDOWNGRADE=1"]),
        }
    }

    /// After a confirmed update of a package install, caches the package now installed for
    /// the next update.
    pub fn after_confirm(&self, artifact: &Path, to: &Version) -> Result<(), String> {
        if self.is_archive() {
            return Ok(());
        }
        self.cache_installed(artifact, to)
    }

    /// After a rollback, the restored previous package is the installed one.
    pub fn after_rollback(&self, cached: &CachedPrevious) -> Result<(), String> {
        if self.is_archive() {
            return Ok(());
        }
        self.cache_installed(Path::new(&cached.path), &cached.version)
    }

    /// Copies `source` into `installed/` under a fixed name and records it in `installed.json`
    /// as the package of the installed `version`, replacing any earlier entry.
    pub(crate) fn cache_installed(&self, source: &Path, version: &Version) -> Result<(), String> {
        let dir = self
            .store
            .fresh_dir(&format!("{INSTALLED_DIR}.new"))
            .map_err(|e| e.to_string())?;
        let name = format!("installed-{version}.{}", package_extension(self.kind));
        copy_file(source, &dir.join(&name)).map_err(|e| e.to_string())?;
        let sha256 = file_hash(&dir.join(&name)).map_err(|e| e.to_string())?;
        let work = self.store.work();
        if work
            .kind(INSTALLED_DIR)
            .map_err(|e| e.to_string())?
            .is_some()
        {
            work.remove(INSTALLED_DIR).map_err(|e| e.to_string())?;
        }
        work.rename(&format!("{INSTALLED_DIR}.new"), INSTALLED_DIR)
            .map_err(|e| e.to_string())?;
        let path = self.store.work_path().join(INSTALLED_DIR).join(name);
        self.store
            .set_private(&InstalledPackage {
                file: CachedPrevious {
                    version: version.clone(),
                    kind: self.kind,
                    sha256,
                    path: path.to_string_lossy().into_owned(),
                },
            })
            .map_err(|e| e.to_string())
    }
}

/// What a release signature vouches for, once the signature is verified: the text of a
/// signed `SHA256SUMS`, or one artifact entry of a signed manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SignedListing {
    /// A `sha256sum`-format list.
    Sums(String),
    /// One manifest artifact.
    Entry {
        /// Its file name.
        name: String,
        /// Lower-case hex SHA-256.
        sha256: String,
        /// Size in bytes.
        size: u64,
    },
}

/// How an administrator runs the helper on `kind`, for messages.
pub(crate) fn seed_program(kind: InstallKind) -> &'static str {
    match kind {
        InstallKind::Deb | InstallKind::Rpm => "sudo /usr/libexec/gameweaver/gw-update-helper",
        _ => "gw-update-helper",
    }
}

pub(crate) fn package_extension(kind: InstallKind) -> &'static str {
    match kind {
        InstallKind::Deb => "deb",
        InstallKind::Rpm => "rpm",
        InstallKind::Nsis => "exe",
        InstallKind::Tarball => "tar.gz",
        InstallKind::Zip => "zip",
    }
}

/// Whether a release file name carries `version` as a whole token.
fn names_version(name: &str, version: &Version) -> bool {
    let v = version.to_string();
    name.match_indices(&v).any(|(at, _)| {
        let before = name[..at].chars().next_back();
        let after = name[at + v.len()..].chars().next();
        before.is_some_and(|c| c == '-' || c == '_')
            && after.is_none_or(|c| matches!(c, '-' | '_' | '.'))
    })
}

/// The file name listed with `sha256` in a `sha256sum`-format list.
pub fn sums_entry(text: &str, sha256: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let (hash, name) = line.split_once(char::is_whitespace)?;
        let name = name.trim_start().trim_start_matches('*').trim();
        (hash.eq_ignore_ascii_case(sha256) && !name.is_empty()).then(|| name.to_owned())
    })
}

fn read_head(file: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(filled)
}

fn join_rel(base: &Path, rel: &str) -> PathBuf {
    let mut path = base.to_path_buf();
    path.extend(rel.split('/'));
    path
}

fn require_file(path: &Path, what: &str) -> Result<(), Refusal> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(()),
        _ => Err(Refusal::new(format!(
            "{what} has no regular file {}",
            path.display()
        ))),
    }
}

fn require_dir(path: &Path, what: &str) -> Result<(), Refusal> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(()),
        _ => Err(Refusal::new(format!(
            "{what} has no directory {}",
            path.display()
        ))),
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

/// Copies `source` next to `installed` and swaps it in. `keep_previous` keeps the replaced
/// file as the swap's `.previous`; otherwise (a restore) the replaced file is deleted.
fn put_file(installed: &Path, source: &Path, keep_previous: bool) -> Result<(), String> {
    let staged = with_suffix(installed, ".gw-new");
    let _ = fs::remove_file(&staged);
    copy_file(source, &staged).map_err(|e| format!("staging {}: {e}", installed.display()))?;
    let result = if fs::symlink_metadata(installed).is_ok() {
        swap::swap(installed, &staged).map_err(|e| e.to_string())
    } else {
        fs::rename(&staged, installed).map_err(|e| e.to_string())
    };
    if result.is_err() {
        let _ = fs::remove_file(&staged);
    }
    result?;
    if !keep_previous && let Ok(previous) = swap::previous_path(installed) {
        let _ = fs::remove_file(previous);
    }
    Ok(())
}

/// Replaces the directory `installed` with a copy of `source`: the copy is made beside it,
/// the current dir is renamed aside (`<name>.previous` when `keep_previous`, otherwise
/// `<name>.failed` and deleted) and the copy renamed in, all in the same parent.
fn replace_dir(installed: &Path, source: &Path, keep_previous: bool) -> Result<(), String> {
    let staged = with_suffix(installed, ".gw-new");
    let aside = with_suffix(
        installed,
        if keep_previous {
            ".previous"
        } else {
            ".failed"
        },
    );
    let describe = |e: io::Error| format!("replacing {}: {e}", installed.display());
    remove_tree(&staged).map_err(describe)?;
    copy_dir(source, &staged).map_err(describe)?;
    remove_tree(&aside).map_err(describe)?;
    let had_current = fs::symlink_metadata(installed).is_ok();
    if had_current {
        fs::rename(installed, &aside).map_err(describe)?;
    }
    if let Err(e) = fs::rename(&staged, installed) {
        if had_current {
            let _ = fs::rename(&aside, installed);
        }
        return Err(describe(e));
    }
    if !keep_previous {
        let _ = remove_tree(&aside);
    }
    Ok(())
}

fn remove_tree(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn copy_file(source: &Path, dest: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(source)?;
    if !meta.is_file() {
        return Err(io::Error::other(format!(
            "{} is not a regular file",
            source.display()
        )));
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(source, dest)?;
    Ok(())
}

pub(crate) fn copy_bounded(reader: File, dest: &Path, max: u64) -> io::Result<()> {
    let mut out = File::create(dest)?;
    let copied = io::copy(&mut reader.take(max + 1), &mut out)?;
    if copied > max {
        drop(out);
        let _ = fs::remove_file(dest);
        return Err(io::Error::other("the file is larger than allowed"));
    }
    out.sync_all()
}

/// Copies a directory tree, refusing links.
fn copy_dir(source: &Path, dest: &Path) -> io::Result<()> {
    fs::create_dir_all(dest)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let meta = fs::symlink_metadata(entry.path())?;
        let target = dest.join(entry.file_name());
        if meta.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else if meta.is_file() {
            fs::copy(entry.path(), &target)?;
        } else {
            return Err(io::Error::other(format!(
                "{} is not a regular file or directory",
                entry.path().display()
            )));
        }
    }
    Ok(())
}

/// Lower-case hex SHA-256 of a file.
pub fn file_hash(path: &Path) -> io::Result<String> {
    Ok(digest_reader(File::open(path)?, HashAlgorithm::Sha256)?.to_hex())
}

/// SHA-256 of a directory: the hash of its sorted `"<sha256>  <relative/path>\n"` lines.
/// Links and special files are refused.
pub fn dir_hash(root: &Path) -> io::Result<String> {
    let mut files = BTreeMap::new();
    collect(root, "", &mut files)?;
    let mut hasher = Hasher::new(HashAlgorithm::Sha256);
    for (rel, sha) in &files {
        hasher.update(format!("{sha}  {rel}\n").as_bytes());
    }
    Ok(hasher.finalize().to_hex())
}

fn collect(dir: &Path, prefix: &str, files: &mut BTreeMap<String, String>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let meta = fs::symlink_metadata(entry.path())?;
        if meta.is_dir() {
            collect(&entry.path(), &rel, files)?;
        } else if meta.is_file() {
            files.insert(rel, file_hash(&entry.path())?);
        } else {
            return Err(io::Error::other(format!("{rel} is not a regular file")));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_entries_and_version_tokens() {
        let sha = "a".repeat(64);
        let text = format!(
            "{}  other.deb\n{sha} *gameweaver-server-1.2.0-setup.exe\n",
            "b".repeat(64)
        );
        assert_eq!(
            sums_entry(&text, &sha).as_deref(),
            Some("gameweaver-server-1.2.0-setup.exe")
        );
        assert_eq!(sums_entry(&text, &"c".repeat(64)), None);
        let v = Version::new(1, 2, 0);
        assert!(names_version("gameweaver-server-1.2.0-setup.exe", &v));
        assert!(names_version("gameweaver-woven_1.2.0_amd64.deb", &v));
        assert!(!names_version("gameweaver-server-11.2.0-setup.exe", &v));
        assert!(!names_version("gameweaver-server-1.2.01-setup.exe", &v));
    }

    #[test]
    fn dir_hash_covers_names_and_content() {
        let a = tempfile::tempdir().unwrap();
        fs::create_dir(a.path().join("sub")).unwrap();
        fs::write(a.path().join("sub").join("x"), b"1").unwrap();
        fs::write(a.path().join("y"), b"2").unwrap();
        let first = dir_hash(a.path()).unwrap();
        let b = tempfile::tempdir().unwrap();
        copy_dir(a.path(), b.path()).unwrap();
        assert_eq!(dir_hash(b.path()).unwrap(), first);
        fs::rename(b.path().join("y"), b.path().join("z")).unwrap();
        assert_ne!(dir_hash(b.path()).unwrap(), first);
        fs::write(a.path().join("y"), b"3").unwrap();
        assert_ne!(dir_hash(a.path()).unwrap(), first);
    }
}
