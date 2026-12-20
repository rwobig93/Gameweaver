//! Seeding the installed-package cache outside an update (`gw-update-helper seed-package`).
//!
//! Package installs (deb, rpm, NSIS) roll back by reinstalling the previous package, and the
//! helper never downloads. After a confirmed update it keeps the package it installed; the
//! package of a version installed by an install script or by hand reaches the same cache
//! (`installed/installed-<version>.<ext>` and `installed.json` in the work dir) only through
//! this command, and only after it is verified:
//!
//! - the proof is the release's `SHA256SUMS` or, for Woven, the server's Woven bundle manifest
//!   `woven-bundle.json` (what an install from the server has); its signature (`.minisig2`)
//!   must be valid for an embedded release key the helper has not revoked, and a bundle
//!   manifest must be for exactly the installed version
//! - the package is copied into the work dir first and only the copy is checked: listed in the
//!   proof by SHA-256 (and size, for a manifest entry), and the component's package at the
//!   installed version (deb and rpm metadata) or an installer of that version (NSIS file name)
//! - inputs are opened without following a final link and must be regular files below the
//!   size limits; the cache uses fixed names in the root- or SYSTEM-only work dir
//!
//! Tarball and zip installs need no seed: the helper copies the live files before each update.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use gw_common::fs_meta::{self, EntryKind};
use gw_update::records::{CachedPrevious, HelperState, Record};
use gw_update::verify::{MAX_MANIFEST_BYTES, MAX_SIGNATURE_BYTES};
use gw_update::{Component, InstallKind, TrustState, Version};

use crate::apply::{SignedListing, copy_bounded, package_extension};
use crate::helper::{Ctx, Helper, HelperError};
use crate::request::{HelperComponent, Refusal};
use crate::state::InstalledPackage;

/// Scratch dir in the work dir, emptied before and removed after every seed.
const SEED_DIR: &str = "seed";
const MAX_SUMS_BYTES: u64 = 1024 * 1024;

/// The signed document that lists the package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeedProof {
    /// The release's `SHA256SUMS`.
    Sums(PathBuf),
    /// The Woven bundle manifest `woven-bundle.json` of the server's release (Woven only).
    BundleManifest(PathBuf),
}

/// What `seed-package` was given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeedRequest {
    /// The installed package (or NSIS installer).
    pub package: PathBuf,
    /// Its signed listing.
    pub proof: SeedProof,
    /// The proof's signature.
    pub signature: PathBuf,
}

impl SeedRequest {
    /// A request whose signature defaults to the proof's path with `.minisig2` appended.
    pub fn new(package: PathBuf, proof: SeedProof, signature: Option<PathBuf>) -> Self {
        let signature = signature.unwrap_or_else(|| {
            let mut path = match &proof {
                SeedProof::Sums(p) | SeedProof::BundleManifest(p) => p.clone().into_os_string(),
            };
            path.push(".minisig2");
            PathBuf::from(path)
        });
        Self {
            package,
            proof,
            signature,
        }
    }
}

impl Helper {
    /// Verifies the installed package against its signed listing and caches it as the
    /// rollback source for the next update. Refuses archive installs, an update in progress
    /// and anything that does not verify; nothing is cached then.
    pub fn seed(mut self, request: &SeedRequest) -> Result<CachedPrevious, HelperError> {
        let session = self.open_session()?;
        let ctx = self.ctx(&session);
        let state = Self::seed_state(&ctx)?;
        let installed = ctx
            .platform
            .installed_version()
            .map_err(|e| Refusal::new(format!("the installed version cannot be read: {e}")))?;
        let cached = verify_proof(
            request,
            ctx.component,
            ctx.kind,
            self.config().target,
            &installed,
            &state.trust,
        )
        .and_then(|listing| self.seed_verified(&ctx, &listing, &request.package, &installed))?;
        self.log(
            Some(ctx.store),
            &format!(
                "seeded the installed {} {installed} package for rollbacks",
                ctx.component.package()
            ),
        );
        Ok(cached)
    }

    /// Loads the state, refusing kinds without a package cache and an open attempt. A state
    /// written for another install kind is saved with the new kind, so the next run keeps the
    /// seeded package instead of dropping it as the old kind's.
    fn seed_state(ctx: &Ctx<'_>) -> Result<HelperState, HelperError> {
        if matches!(ctx.kind, InstallKind::Tarball | InstallKind::Zip) {
            return Err(Refusal::new(format!(
                "{} installs keep their previous files during an update; there is nothing to seed",
                ctx.kind.as_str()
            ))
            .into());
        }
        let stored_kind = HelperState::load(ctx.store.work())
            .map_err(crate::state::StateError::from)?
            .map(|s| s.install_kind);
        let state = ctx.store.load(ctx.component, ctx.kind)?;
        if let Some(attempt) = &state.attempt
            && !attempt.phase().is_terminal()
        {
            return Err(Refusal::new(
                "an update is in progress; seed the cache after it has ended",
            )
            .into());
        }
        if stored_kind.is_some_and(|k| k != ctx.kind) {
            ctx.store.save(&state)?;
        }
        Ok(state)
    }

    /// Copies the package into the work dir, checks the copy against the verified listing
    /// and caches it.
    pub(crate) fn seed_verified(
        &self,
        ctx: &Ctx<'_>,
        listing: &SignedListing,
        package: &Path,
        installed: &Version,
    ) -> Result<CachedPrevious, Refusal> {
        let dir = ctx
            .store
            .fresh_dir(SEED_DIR)
            .map_err(|e| Refusal::new(e.to_string()))?;
        let result = self.cache_checked_copy(ctx, listing, package, installed, &dir);
        let _ = ctx.store.work().remove(SEED_DIR);
        result
    }

    fn cache_checked_copy(
        &self,
        ctx: &Ctx<'_>,
        listing: &SignedListing,
        package: &Path,
        installed: &Version,
        dir: &Path,
    ) -> Result<CachedPrevious, Refusal> {
        let max = self.config().spool_policy.max_file_bytes;
        let copy = dir.join(format!("package.{}", package_extension(ctx.kind)));
        let file = open_input(package, max)?;
        copy_bounded(file, &copy, max)
            .map_err(|e| Refusal::new(format!("copying {} failed: {e}", package.display())))?;
        let engine = ctx.engine(max);
        engine.check_listed(listing, &copy, installed)?;
        engine
            .cache_installed(&copy, installed)
            .map_err(|e| Refusal::new(format!("caching the package failed: {e}")))?;
        let record = ctx
            .store
            .private::<InstalledPackage>()
            .map_err(|e| Refusal::new(e.to_string()))?
            .ok_or_else(|| Refusal::new("the cached package was not recorded"))?;
        Ok(record.file)
    }
}

/// Reads the proof and its signature and verifies the signature (and, for a bundle manifest,
/// scope, version and the artifact for this component, kind and target).
pub(crate) fn verify_proof(
    request: &SeedRequest,
    component: HelperComponent,
    kind: InstallKind,
    target: gw_update::Target,
    installed: &Version,
    trust: &TrustState,
) -> Result<SignedListing, Refusal> {
    if matches!(request.proof, SeedProof::BundleManifest(_)) && component != HelperComponent::Woven
    {
        return Err(Refusal::new(
            "a Woven bundle manifest lists only Woven packages; use the release's SHA256SUMS",
        ));
    }
    let signature = read_input(&request.signature, MAX_SIGNATURE_BYTES as u64)?;
    match &request.proof {
        SeedProof::Sums(path) => {
            let sums = read_input(path, MAX_SUMS_BYTES)?;
            gw_update::signer_of(&sums, &signature, trust.revoked_key_ids()).map_err(|e| {
                Refusal::new(format!("the signature of SHA256SUMS was refused: {e}"))
            })?;
            let text =
                String::from_utf8(sums).map_err(|_| Refusal::new("SHA256SUMS is not text"))?;
            Ok(SignedListing::Sums(text))
        }
        SeedProof::BundleManifest(path) => {
            let bytes = read_input(path, MAX_MANIFEST_BYTES as u64)?;
            let verified =
                gw_update::verify_bundle(&bytes, &signature, installed, trust.revoked_key_ids())
                    .map_err(|e| Refusal::new(format!("the bundle manifest was refused: {e}")))?;
            let artifact = verified
                .get()
                .artifact_for(Component::Woven, kind, target)
                .ok_or_else(|| {
                    Refusal::new(format!(
                        "the bundle manifest has no woven-{}-{} package",
                        kind.as_str(),
                        target.triple()
                    ))
                })?;
            Ok(SignedListing::Entry {
                name: artifact.file_name().to_owned(),
                sha256: artifact.sha256().to_owned(),
                size: artifact.size(),
            })
        }
    }
}

/// Reads at most `max` bytes of `path`.
fn read_input(path: &Path, max: u64) -> Result<Vec<u8>, Refusal> {
    let file = open_input(path, max)?;
    let mut bytes = Vec::new();
    file.take(max + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| Refusal::new(format!("reading {} failed: {e}", path.display())))?;
    if bytes.len() as u64 > max {
        return Err(Refusal::new(format!(
            "{} is larger than allowed",
            path.display()
        )));
    }
    Ok(bytes)
}

/// Opens a file named on the command line: a final link is not followed (and a FIFO does not
/// block), and the handle must be a regular file of at most `max` bytes.
fn open_input(path: &Path, max: u64) -> Result<File, Refusal> {
    let refuse = |what: &str| Refusal::new(format!("{} is {what}", path.display()));
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
        options.custom_flags(i32::try_from(flags.bits()).unwrap_or(0));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(crate::spool::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(e) => {
            if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(refuse("a link"));
            }
            return Err(Refusal::new(format!("cannot open {}: {e}", path.display())));
        }
    };
    let info = fs_meta::handle_info(&file)
        .map_err(|e: io::Error| Refusal::new(format!("cannot read {}: {e}", path.display())))?;
    match info.kind {
        EntryKind::File => {}
        EntryKind::Link => return Err(refuse("a link")),
        EntryKind::Dir | EntryKind::Other => return Err(refuse("not a regular file")),
    }
    if info.len > max {
        return Err(refuse("larger than allowed"));
    }
    Ok(file)
}
