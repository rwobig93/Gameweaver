//! Merges the files of a version into the server directory, file by file, and puts the state
//! before it back.
//!
//! - A file of the new version replaces the existing one, which moves to the previous
//!   directory. So does a file that the last install placed and the new version lacks.
//! - A file no install placed stays where it is.
//! - In the save and backup paths of the definition a file that is not exactly what the last
//!   install placed stays as well, also when the new version ships one.
//!
//! What to do is worked out before anything changes. The manifest that then goes to disk first
//! says how to undo every step, so an interruption at any point is undone by the next install
//! or by a rollback. The game account can write the manifest and the list of installed files:
//! both are read with a size limit, and every path in them goes through [`Confined`] again and
//! never through a link.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read;

use gw_common::atomic;
use gw_common::fs_meta::EntryKind;
use gw_common::hash::{self, HashAlgorithm};
use gw_common::paths::{Confined, FsError, validate_relative};
use gw_gamedef::{Definition, Os, ResourceType};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::{InstallError, is_reserved};

#[cfg(test)]
#[path = "merge_tests.rs"]
mod tests;

/// Staging trees of the server directory.
pub(super) const STAGING_DIR: &str = ".gameweaver/staging";
/// Where replaced files wait for a rollback.
const PREVIOUS_DIR: &str = ".gameweaver/previous";
/// The replaced files, apart from what else the previous directory holds.
const PREVIOUS_FILES: &str = ".gameweaver/previous/files";
/// The list of installed files that belongs to the replaced files.
const PREVIOUS_LIST: &str = ".gameweaver/previous/installed.json";
/// What the previous directory holds.
const MANIFEST: &str = ".gameweaver/previous/manifest.json";
/// The files the last install placed.
const INSTALLED_LIST: &str = ".gameweaver/installed.json";
/// Folders that an older Woven replaced as a whole, which may hold saves. Never deleted here.
const KEPT_DIR: &str = ".gameweaver/kept";
/// Largest manifest or list written and read back.
const MAX_LIST_BYTES: u64 = 32 * 1024 * 1024;
/// Manifests of this format list single files; format 1 listed the top entries of an archive.
const FORMAT: u8 = 2;

/// The manifest of the previous directory.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PreviousManifest {
    /// Absent in manifests of format 1.
    #[serde(default = "first_format")]
    format: u8,
    /// Build version the replaced files belonged to.
    pub version: Option<String>,
    /// Build version of the files that replaced them.
    #[serde(default)]
    to: String,
    /// Every step is done.
    #[serde(default)]
    placed: bool,
    /// Where the new files were staged: what is still there was not placed.
    #[serde(default)]
    stage: String,
    /// Paths that existed and now wait in the previous directory.
    replaced: Vec<String>,
    /// Paths the install created.
    added: Vec<String>,
    /// Folders the install created, parents first.
    #[serde(default)]
    folders: Vec<String>,
    /// Folders that go when the install leaves them empty, children first.
    #[serde(default)]
    emptied: Vec<String>,
    /// SHA-256 of the placed files in save and backup paths. One that changed since holds what
    /// the game wrote.
    #[serde(default)]
    hashes: BTreeMap<String, String>,
    /// There was a list of installed files.
    #[serde(default)]
    had_list: bool,
}

const fn first_format() -> u8 {
    1
}

impl PreviousManifest {
    /// The installed files are not completely those of either version, or the install ended
    /// before `current` was recorded as installed.
    fn is_unfinished(&self, current: Option<&str>) -> bool {
        !self.placed || (self.version.as_deref() == current && current != Some(self.to.as_str()))
    }

    /// Checks every path before one is used.
    fn check(&self) -> Result<(), InstallError> {
        let lists = [&self.replaced, &self.added, &self.folders, &self.emptied];
        for path in lists.into_iter().flatten() {
            let path = validate_relative(path).map_err(FsError::from)?;
            if is_reserved(&path) {
                return Err(InstallError::ReservedPath);
            }
        }
        if !self.stage.is_empty() && !self.stage.starts_with(&format!("{STAGING_DIR}/")) {
            return Err(InstallError::ReservedPath);
        }
        Ok(())
    }
}

/// The files the last install placed, with the SHA-256 of those in save and backup paths.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InstalledList {
    files: BTreeMap<String, Option<String>>,
}

/// The save and backup paths of definitions on this host.
#[derive(Debug, Default)]
pub(super) struct SavePaths(Vec<String>);

/// The save and backup paths of `definition` on this host, by the key of their resource.
fn saves_of(definition: &Definition) -> impl Iterator<Item = (&str, String)> {
    let kinds = [
        ResourceType::SaveData,
        ResourceType::SavePathRoot,
        ResourceType::BackupPath,
    ];
    let resources = definition.resources.iter();
    resources
        .filter(move |r| kinds.contains(&r.kind))
        .filter_map(|r| {
            let path = r.path_for(Os::current())?;
            let path = validate_relative(path.trim_end_matches('/')).ok()?;
            Some((r.key.as_str(), path))
        })
}

/// Refuses to go from `old` to `new` when they take the files from different folders of the
/// archive and the game would no longer find its saves: a merge leaves them where they are. Saves
/// that are already at the new path, or that only came with the installed version, are no reason.
pub(super) fn check_saves_move(
    install: &Confined,
    old: &Definition,
    new: &Definition,
) -> Result<(), InstallError> {
    let folder = |definition: &Definition| {
        let folders = definition.archive_folder.as_ref();
        folders
            .and_then(|f| f.for_os(Os::current()))
            .map(str::to_owned)
    };
    if folder(old) == folder(new) {
        return Ok(());
    }
    let kept = SavePaths::of([new]);
    let list = installed_list(install)?.unwrap_or_default();
    for (key, path) in saves_of(old) {
        if kept.contain(&path) || !holds_more(install, &path, &list)? {
            continue;
        }
        let target = saves_of(new).find(|(other, _)| *other == key);
        let target = target.map(|(_, path)| path);
        if let Some(target) = &target
            && holds_more(install, target, &InstalledList::default())?
        {
            continue;
        }
        return Err(InstallError::SavesInOldFolder {
            path,
            wanted: target.map_or_else(
                || "has no place for them; move them out of that folder".to_owned(),
                |target| {
                    format!("looks for them in `{target}`; stop the server and move them there")
                },
            ),
        });
    }
    Ok(())
}

/// Whether there is something at `path` that `list` did not place as it is.
fn holds_more(install: &Confined, path: &str, list: &InstalledList) -> Result<bool, InstallError> {
    let is_own = |path: &str| -> Result<bool, InstallError> {
        Ok(match list.files.get(path) {
            Some(Some(hash)) => sha256_of(install, path)? != *hash,
            Some(None) | None => true,
        })
    };
    match kind_at(install, path)? {
        None => Ok(false),
        Some(EntryKind::File) => is_own(path),
        Some(EntryKind::Dir) => {
            let mut more = false;
            files_below(install, path, "", &mut |below, kind| {
                more = more
                    || match kind {
                        EntryKind::Dir => false,
                        EntryKind::File => is_own(&join(path, &below))?,
                        _ => true,
                    };
                Ok(())
            })?;
            Ok(more)
        }
        Some(_) => Ok(true),
    }
}

impl SavePaths {
    /// The paths of all `definitions`.
    pub fn of<'a>(definitions: impl IntoIterator<Item = &'a Definition>) -> Self {
        let paths = definitions.into_iter().flat_map(saves_of);
        Self(paths.map(|(_, path)| path.to_lowercase()).collect())
    }

    /// Whether `path` is one of the paths or below one. Case does not count on any system: a
    /// file that is protected without need only stays.
    fn contain(&self, path: &str) -> bool {
        let path = path.to_lowercase();
        self.0.iter().any(|save| {
            path.strip_prefix(save.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
    }
}

/// What a merge did besides placing the files.
#[derive(Debug, Default)]
pub(super) struct Merged {
    /// Files in save and backup paths that stayed although the version has other content or
    /// none for them.
    pub kept: Vec<String>,
    /// Where folders that an older Woven replaced were put instead of deleting them.
    pub set_aside: Option<String>,
}

/// Places every file below `stage` at the same path of the server directory. `from` is the
/// installed version, `to` the new one.
pub(super) fn merge(
    install: &Confined,
    stage: &str,
    saves: &SavePaths,
    from: Option<String>,
    to: &str,
) -> Result<Merged, InstallError> {
    let list = installed_list(install)?;
    let mut plan = Plan::new(install, stage, saves, list.as_ref())?;
    plan.manifest.version = from;
    to.clone_into(&mut plan.manifest.to);
    let list = to_json(&InstalledList { files: plan.files })?;
    // `placed` only gets shorter when it turns true.
    to_json(&plan.manifest)?;

    let merged = Merged {
        kept: plan.kept,
        set_aside: clear_previous(install)?,
    };
    install.create_dir_all(PREVIOUS_FILES)?;
    let mut manifest = plan.manifest;
    write_manifest(install, &manifest)?;
    let applied = apply(install, &manifest, &plan.moves, &list).and_then(|()| {
        manifest.placed = true;
        write_manifest(install, &manifest)
    });
    if let Err(error) = applied {
        match restore(install, &mut manifest).and_then(|()| discard(install)) {
            Ok(()) => {}
            Err(undo) => tracing::error!(error = %undo, "cannot undo a failed install yet"),
        }
        return Err(error);
    }
    Ok(merged)
}

fn apply(
    install: &Confined,
    manifest: &PreviousManifest,
    moves: &[(String, String)],
    list: &[u8],
) -> Result<(), InstallError> {
    let mut parents = HashSet::new();
    for path in &manifest.replaced {
        let kept = format!("{PREVIOUS_FILES}/{path}");
        if let Some(parent) = parent_of(&kept)
            && parents.insert(parent.to_owned())
        {
            install.create_dir_all(parent)?;
        }
        step();
        install.rename(path, &kept)?;
    }
    for folder in &manifest.emptied {
        step();
        install.remove_empty_dir(folder)?;
    }
    for folder in &manifest.folders {
        step();
        install.create_dir_all(folder)?;
    }
    for (from, to) in moves {
        step();
        install.rename(from, to)?;
    }
    if manifest.had_list {
        step();
        install.rename(INSTALLED_LIST, PREVIOUS_LIST)?;
    }
    step();
    Ok(atomic::write(install, INSTALLED_LIST, list)?)
}

/// An interrupted install or rollback was undone.
#[derive(Debug)]
pub(super) struct Recovered {
    /// The version that is installed now; `None` before the first install.
    pub version: Option<String>,
}

/// Undoes an install or rollback that was interrupted. `current` is the recorded version.
pub(super) fn recover(
    install: &Confined,
    current: Option<&str>,
) -> Result<Option<Recovered>, InstallError> {
    let Ok(Some(mut manifest)) = read_manifest(install) else {
        return Ok(None);
    };
    if manifest.format != FORMAT || !manifest.is_unfinished(current) {
        return Ok(None);
    }
    tracing::warn!("undoing an install that was interrupted");
    restore(install, &mut manifest)?;
    Ok(Some(Recovered {
        version: manifest.version,
    }))
}

/// Puts the replaced files back and removes the added ones. Returns the version they belong
/// to. [`discard`] ends the rollback once that version is recorded.
pub(super) fn restore_previous(install: &Confined) -> Result<Option<String>, InstallError> {
    let mut manifest = read_manifest(install)?.ok_or(InstallError::NoPrevious)?;
    if manifest.format == FORMAT {
        restore(install, &mut manifest)?;
    } else {
        restore_folders(install, &manifest)?;
    }
    Ok(manifest.version)
}

/// Deletes the previous directory. It is moved out of the way first, so no half of it is left
/// to be taken for a complete one.
pub(super) fn discard(install: &Confined) -> Result<(), InstallError> {
    if install.kind(PREVIOUS_DIR)?.is_none() {
        return Ok(());
    }
    let discarded = format!("{STAGING_DIR}/discarded");
    install.create_dir_all(STAGING_DIR)?;
    if install.kind(&discarded)?.is_some() {
        install.remove(&discarded)?;
    }
    step();
    install.rename(PREVIOUS_DIR, &discarded)?;
    step();
    if let Err(error) = install.remove(&discarded) {
        tracing::warn!(%error, "cannot delete the files of an older version yet");
    }
    Ok(())
}

/// Makes room for a new previous directory. One of format 1 can hold saves that lay inside a
/// replaced folder, so it is moved instead of deleted; returns where to.
fn clear_previous(install: &Confined) -> Result<Option<String>, InstallError> {
    if install.kind(PREVIOUS_DIR)? != Some(EntryKind::Dir) {
        discard(install)?;
        return Ok(None);
    }
    let holds_nothing_else = match read_manifest(install) {
        Ok(Some(manifest)) => manifest.format == FORMAT || manifest.replaced.is_empty(),
        Ok(None) => {
            let mut files = 0;
            files_below(install, PREVIOUS_DIR, "", &mut |_, kind| {
                files += u32::from(kind != EntryKind::Dir);
                Ok(())
            })?;
            files == 0
        }
        Err(_) => false,
    };
    if holds_nothing_else {
        discard(install)?;
        return Ok(None);
    }
    let kept = free_kept_dir(install)?;
    step();
    install.rename(PREVIOUS_DIR, &kept)?;
    Ok(Some(kept))
}

/// A path in [`KEPT_DIR`] that is not taken.
fn free_kept_dir(install: &Confined) -> Result<String, InstallError> {
    install.create_dir_all(KEPT_DIR)?;
    let mut number = install.list_dir(KEPT_DIR)?.len() + 1;
    loop {
        let path = format!("{KEPT_DIR}/{number}");
        if install.kind(&path)?.is_none() {
            return Ok(path);
        }
        number += 1;
    }
}

/// What a merge is going to do.
struct Plan {
    manifest: PreviousManifest,
    /// Staged file and its place.
    moves: Vec<(String, String)>,
    /// The new list of installed files.
    files: BTreeMap<String, Option<String>>,
    kept: Vec<String>,
}

/// Works out a [`Plan`]; changes nothing.
struct Planner<'a> {
    install: &'a Confined,
    saves: &'a SavePaths,
    tree: Tree<'a>,
    /// What the last install placed and is still a file, by its present name.
    installed: BTreeMap<String, Option<String>>,
    /// Existing folders the new version also has.
    used: HashSet<String>,
    /// `manifest.replaced` as a set.
    displaced: HashSet<String>,
    emptied: BTreeSet<String>,
    plan: Plan,
}

impl Plan {
    fn new(
        install: &Confined,
        stage: &str,
        saves: &SavePaths,
        list: Option<&InstalledList>,
    ) -> Result<Self, InstallError> {
        let mut tree = Tree::new(install);
        let mut installed = BTreeMap::new();
        for (path, sha256) in list.into_iter().flat_map(|list| &list.files) {
            if let Ok(Spot::Taken {
                path,
                kind: EntryKind::File,
            }) = tree.spot(path)
            {
                installed.insert(path, sha256.clone());
            }
        }
        let mut planner = Planner {
            install,
            saves,
            tree,
            installed,
            used: HashSet::new(),
            displaced: HashSet::new(),
            emptied: BTreeSet::new(),
            plan: Self {
                manifest: PreviousManifest {
                    format: FORMAT,
                    stage: stage.to_owned(),
                    had_list: install.kind(INSTALLED_LIST)?.is_some(),
                    ..PreviousManifest::default()
                },
                moves: Vec::new(),
                files: BTreeMap::new(),
                kept: Vec::new(),
            },
        };
        let mut staged = Vec::new();
        files_below(install, stage, "", &mut |path, kind| {
            staged.push((path, kind));
            Ok(())
        })?;
        for (path, _) in staged.iter().filter(|(_, kind)| *kind == EntryKind::Dir) {
            planner.folder(path)?;
        }
        for (path, _) in staged.iter().filter(|(_, kind)| *kind != EntryKind::Dir) {
            planner.file(stage, path)?;
        }
        planner.gone()?;
        let mut plan = planner.plan;
        plan.manifest.replaced = planner.displaced.into_iter().collect();
        plan.manifest.replaced.sort_unstable();
        plan.manifest.emptied = planner.emptied.into_iter().collect();
        plan.manifest.emptied.sort_by_key(|path| {
            let depth = path.split('/').count();
            std::cmp::Reverse(depth)
        });
        plan.kept.sort_unstable();
        plan.kept.dedup();
        Ok(plan)
    }
}

impl Planner<'_> {
    /// A folder of the new version. Parents come first.
    fn folder(&mut self, folder: &str) -> Result<(), InstallError> {
        let created = match self.tree.spot(folder)? {
            Spot::Free(path) => path,
            Spot::Taken { path, kind } => match kind {
                EntryKind::Dir => {
                    self.used.insert(path);
                    return Ok(());
                }
                EntryKind::Link => return Ok(()),
                EntryKind::File if !self.holds_a_save(&path, None)? => {
                    let created = beside(&path, folder);
                    self.displaced.insert(path);
                    created
                }
                EntryKind::File | EntryKind::Other => return Err(InstallError::PathConflict(path)),
            },
            Spot::Below { path, kind, target } => match kind {
                EntryKind::Link => return Ok(()),
                EntryKind::File => target,
                _ => return Err(InstallError::PathConflict(path)),
            },
        };
        self.plan.manifest.folders.push(created);
        Ok(())
    }

    /// A file of the new version. All its folders were planned.
    fn file(&mut self, stage: &str, file: &str) -> Result<(), InstallError> {
        let staged = format!("{stage}/{file}");
        let save = self.saves.contain(file);
        let (target, replaced) = match self.tree.spot(file)? {
            Spot::Free(path) => (path, None),
            Spot::Taken { path, kind } => match kind {
                EntryKind::Link if save => {
                    self.plan.kept.push(path);
                    return Ok(());
                }
                EntryKind::File if self.holds_a_save(&path, Some(&staged))? => {
                    self.plan.kept.push(path);
                    return Ok(());
                }
                EntryKind::File | EntryKind::Link => (beside(&path, file), Some(path)),
                EntryKind::Dir => {
                    self.displace_folder(&path)?;
                    (beside(&path, file), None)
                }
                EntryKind::Other => return Err(InstallError::PathConflict(path)),
            },
            Spot::Below { path, kind, target } => match kind {
                EntryKind::File => (target, None),
                EntryKind::Link if save => {
                    self.plan.kept.push(file.to_owned());
                    return Ok(());
                }
                EntryKind::Link => return Err(InstallError::LinkedFolder(path)),
                _ => return Err(InstallError::PathConflict(path)),
            },
        };
        let sha256 = save.then(|| sha256_of(self.install, &staged)).transpose()?;
        let manifest = &mut self.plan.manifest;
        if let Some(sha256) = &sha256 {
            let at = replaced.as_ref().unwrap_or(&target);
            manifest.hashes.insert(at.clone(), sha256.clone());
        }
        match replaced {
            Some(path) => {
                self.displaced.insert(path);
            }
            None => manifest.added.push(target.clone()),
        }
        self.plan.files.insert(target.clone(), sha256);
        self.plan.moves.push((staged, target));
        Ok(())
    }

    /// The files of the last install that the new version lacks.
    fn gone(&mut self) -> Result<(), InstallError> {
        let installed: Vec<String> = self.installed.keys().cloned().collect();
        let kept: HashSet<String> = self.plan.kept.iter().cloned().collect();
        for path in installed {
            if self.displaced.contains(&path) || kept.contains(&path) {
                continue;
            }
            if self.holds_a_save(&path, None)? {
                self.plan.kept.push(path);
                continue;
            }
            let mut folder = parent_of(&path);
            while let Some(at) = folder.filter(|at| !self.used.contains(*at)) {
                self.emptied.insert(at.to_owned());
                folder = parent_of(at);
            }
            self.displaced.insert(path);
        }
        Ok(())
    }

    /// Clears the folder `path` for a file of the same name, which is only possible when it
    /// holds nothing but files of the last install.
    fn displace_folder(&mut self, path: &str) -> Result<(), InstallError> {
        let mut below = Vec::new();
        files_below(self.install, path, "", &mut |rest, kind| {
            below.push((format!("{path}/{rest}"), kind));
            Ok(())
        })?;
        self.emptied.insert(path.to_owned());
        for (path, kind) in below {
            if kind == EntryKind::Dir {
                self.emptied.insert(path);
            } else if self.installed.contains_key(&path) && !self.holds_a_save(&path, None)? {
                self.displaced.insert(path);
            } else {
                return Err(InstallError::PathConflict(path));
            }
        }
        Ok(())
    }

    /// Whether the existing file `path` lies in a save or backup path and is neither what the
    /// last install placed nor the same as `staged`. Without a record of the last install the
    /// file counts as changed.
    fn holds_a_save(&self, path: &str, staged: Option<&str>) -> Result<bool, InstallError> {
        if !self.saves.contain(path) {
            return Ok(false);
        }
        let found = sha256_of(self.install, path)?;
        if self.installed.get(path).and_then(Option::as_ref) == Some(&found) {
            return Ok(false);
        }
        match staged {
            Some(staged) => Ok(sha256_of(self.install, staged)? != found),
            None => Ok(true),
        }
    }
}

/// Undoes what `manifest` lists, as far as it was done. Doing it again changes nothing.
fn restore(install: &Confined, manifest: &mut PreviousManifest) -> Result<(), InstallError> {
    manifest.check()?;
    check_restore(install, manifest)?;
    if manifest.placed {
        manifest.placed = false;
        write_manifest(install, manifest)?;
    }
    for path in &manifest.added {
        let staged = format!("{}/{path}", manifest.stage);
        let never_placed = !manifest.stage.is_empty() && kind_at(install, &staged)?.is_some();
        if !never_placed
            && kind_at(install, path)? == Some(EntryKind::File)
            && !changed_since(install, manifest, path)?
        {
            step();
            install.remove(path)?;
        }
    }
    for folder in manifest.folders.iter().rev() {
        if kind_at(install, folder)? == Some(EntryKind::Dir) {
            step();
            install.remove_empty_dir(folder)?;
        }
    }
    for path in &manifest.replaced {
        let kept = format!("{PREVIOUS_FILES}/{path}");
        if kind_at(install, &kept)?.is_none() {
            continue;
        }
        if let Some(kind) = kind_at(install, path)? {
            if kind == EntryKind::File && changed_since(install, manifest, path)? {
                tracing::info!(%path, "a save the game wrote since the update stays");
                continue;
            }
            step();
            install.remove(path)?;
        }
        if let Some(parent) = parent_of(path) {
            install.create_dir_all(parent)?;
        }
        step();
        install.rename(&kept, path)?;
    }
    for folder in &manifest.emptied {
        if kind_at(install, folder)?.is_none() {
            step();
            install.create_dir_all(folder)?;
        }
    }
    if !manifest.had_list {
        if kind_at(install, INSTALLED_LIST)?.is_some() {
            step();
            install.remove(INSTALLED_LIST)?;
        }
    } else if kind_at(install, PREVIOUS_LIST)?.is_some() {
        if kind_at(install, INSTALLED_LIST)?.is_some() {
            install.remove(INSTALLED_LIST)?;
        }
        step();
        install.rename(PREVIOUS_LIST, INSTALLED_LIST)?;
    }
    let mut parts = manifest.stage.split('/');
    if let (Some(a), Some(b), Some(command)) = (parts.next(), parts.next(), parts.next()) {
        let _ = install.remove(&format!("{a}/{b}/{command}"));
    }
    // Everything is undone: what is created from here on is not the install's.
    *manifest = PreviousManifest {
        format: FORMAT,
        version: manifest.version.take(),
        had_list: true,
        ..PreviousManifest::default()
    };
    write_manifest(install, manifest)
}

/// Finds what would stop [`restore`] half way.
fn check_restore(install: &Confined, manifest: &PreviousManifest) -> Result<(), InstallError> {
    let mut tree = Tree::new(install);
    let added: HashSet<&str> = manifest.added.iter().map(String::as_str).collect();
    let lists = [
        &manifest.added,
        &manifest.replaced,
        &manifest.folders,
        &manifest.emptied,
    ];
    for path in lists.into_iter().flatten() {
        if let Spot::Below {
            path,
            kind: EntryKind::Link,
            ..
        } = tree.spot(path)?
        {
            return Err(InstallError::LinkedFolder(path));
        }
    }
    for path in &manifest.replaced {
        if kind_at(install, &format!("{PREVIOUS_FILES}/{path}"))?.is_none()
            || kind_at(install, path)? != Some(EntryKind::Dir)
        {
            continue;
        }
        files_below(install, path, "", &mut |rest, kind| {
            let path = format!("{path}/{rest}");
            let goes = kind == EntryKind::Dir
                || (added.contains(path.as_str()) && !changed_since(install, manifest, &path)?);
            if goes {
                Ok(())
            } else {
                Err(InstallError::PathConflict(path))
            }
        })?;
    }
    Ok(())
}

/// Whether the placed file `path` lies in a save or backup path and was written since.
fn changed_since(
    install: &Confined,
    manifest: &PreviousManifest,
    path: &str,
) -> Result<bool, InstallError> {
    match manifest.hashes.get(path) {
        Some(placed) => Ok(sha256_of(install, path)? != *placed),
        None => Ok(false),
    }
}

/// Undoes an update of format 1, which replaced top entries as a whole. The folders it put in
/// place are moved to [`KEPT_DIR`], since the manifest does not tell which files in them came
/// later.
fn restore_folders(install: &Confined, manifest: &PreviousManifest) -> Result<(), InstallError> {
    manifest.check()?;
    let mut kept_dir = None;
    let mut clear = |path: &str| -> Result<(), InstallError> {
        match kind_at(install, path)? {
            None => Ok(()),
            Some(EntryKind::Dir) => {
                let dir = match &kept_dir {
                    Some(dir) => dir,
                    None => kept_dir.insert(free_kept_dir(install)?),
                };
                let to = format!("{dir}/{path}");
                if let Some(parent) = parent_of(&to) {
                    install.create_dir_all(parent)?;
                }
                Ok(install.rename(path, &to)?)
            }
            Some(_) => Ok(install.remove(path)?),
        }
    };
    for path in &manifest.added {
        clear(path)?;
    }
    for path in &manifest.replaced {
        let kept = format!("{PREVIOUS_DIR}/{path}");
        if kind_at(install, &kept)?.is_none() {
            continue;
        }
        clear(path)?;
        if let Some(parent) = parent_of(path) {
            install.create_dir_all(parent)?;
        }
        install.rename(&kept, path)?;
    }
    if let Some(dir) = kept_dir {
        tracing::warn!(%dir, "kept the folders of the version that was rolled back");
    }
    Ok(())
}

/// The list of installed files, when there is one that can be trusted to match them. A Woven
/// that does not know the list leaves a manifest of format 1 when it installs.
fn installed_list(install: &Confined) -> Result<Option<InstalledList>, InstallError> {
    let outdated = match read_manifest(install) {
        Ok(manifest) => manifest.is_some_and(|m| m.format != FORMAT),
        Err(_) => true,
    };
    if outdated || install.kind(INSTALLED_LIST)?.is_none() {
        return Ok(None);
    }
    let list = read_json::<InstalledList>(install, INSTALLED_LIST).and_then(|list| {
        for path in list.files.keys() {
            if is_reserved(&validate_relative(path).map_err(FsError::from)?) {
                return Err(InstallError::ReservedPath);
            }
        }
        Ok(list)
    });
    match list {
        Ok(list) => Ok(Some(list)),
        Err(error) => {
            tracing::warn!(%error, "the list of installed files is unusable; the install deletes nothing");
            Ok(None)
        }
    }
}

fn read_manifest(install: &Confined) -> Result<Option<PreviousManifest>, InstallError> {
    if install.kind(MANIFEST)?.is_none() {
        return Ok(None);
    }
    read_json(install, MANIFEST).map(Some)
}

fn write_manifest(install: &Confined, manifest: &PreviousManifest) -> Result<(), InstallError> {
    step();
    Ok(atomic::write(install, MANIFEST, &to_json(manifest)?)?)
}

fn read_json<T: DeserializeOwned>(install: &Confined, path: &str) -> Result<T, InstallError> {
    let invalid = |what: String| InstallError::Io(std::io::Error::other(what));
    if install.kind(path)? != Some(EntryKind::File) {
        return Err(invalid(format!("{path} is not a file")));
    }
    let mut text = Vec::new();
    let file = install.open_read(path)?;
    file.take(MAX_LIST_BYTES + 1).read_to_end(&mut text)?;
    if text.len() as u64 > MAX_LIST_BYTES {
        return Err(invalid(format!("{path} is too large")));
    }
    serde_json::from_slice(&text).map_err(|e| invalid(format!("{path}: {e}")))
}

fn to_json(value: &impl Serialize) -> Result<Vec<u8>, InstallError> {
    let bytes = serde_json::to_vec(value)
        .map_err(|e| InstallError::Io(std::io::Error::other(e.to_string())))?;
    if bytes.len() as u64 > MAX_LIST_BYTES {
        return Err(InstallError::TooManyFiles);
    }
    Ok(bytes)
}

fn sha256_of(install: &Confined, path: &str) -> Result<String, InstallError> {
    let file = install.open_read(path)?;
    Ok(hash::digest_reader(file, HashAlgorithm::Sha256)?.to_hex())
}

/// Marks a change to the server directory. Tests end the merge here.
fn step() {
    #[cfg(test)]
    tests::step();
}

/// Calls `each` with every entry below `dir`, parents first, by its path below `dir`. Links are
/// not entered.
fn files_below(
    install: &Confined,
    dir: &str,
    below: &str,
    each: &mut dyn FnMut(String, EntryKind) -> Result<(), InstallError>,
) -> Result<(), InstallError> {
    let at = if below.is_empty() {
        dir.to_owned()
    } else {
        format!("{dir}/{below}")
    };
    for entry in install.list_dir(&at)? {
        let path = join(below, &entry.name);
        each(path.clone(), entry.kind)?;
        if entry.kind == EntryKind::Dir {
            files_below(install, dir, &path, each)?;
        }
    }
    Ok(())
}

/// What is at `path`. Nothing is below a file: the other version can have a file where this one
/// has a folder.
fn kind_at(install: &Confined, path: &str) -> Result<Option<EntryKind>, InstallError> {
    match install.kind(path) {
        Err(FsError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotADirectory => {
            Ok(None)
        }
        kind => Ok(kind?),
    }
}

fn parent_of(path: &str) -> Option<&str> {
    path.rsplit_once('/').map(|(parent, _)| parent)
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_owned()
    } else {
        format!("{dir}/{name}")
    }
}

/// The last part of `file` in the folder of `existing`: a new file keeps the spelling of its
/// version, and existing folders keep theirs.
fn beside(existing: &str, file: &str) -> String {
    let name = file.rsplit('/').next().unwrap_or(file);
    join(parent_of(existing).unwrap_or_default(), name)
}

/// What is at a path of the server directory.
#[derive(Debug)]
enum Spot {
    /// Nothing. The path has the spelling of the folders that exist.
    Free(String),
    /// An entry, by its name on disk.
    Taken { path: String, kind: EntryKind },
    /// Nothing, because `path`, one of the parents, is not a folder.
    Below {
        path: String,
        kind: EntryKind,
        target: String,
    },
}

/// Looks paths up part by part, never through a link. The file system decides whether two
/// spellings are one name; the answer has the spelling on disk.
struct Tree<'a> {
    install: &'a Confined,
    listed: HashMap<String, HashMap<String, EntryKind>>,
}

impl<'a> Tree<'a> {
    fn new(install: &'a Confined) -> Self {
        Self {
            install,
            listed: HashMap::new(),
        }
    }

    fn spot(&mut self, path: &str) -> Result<Spot, InstallError> {
        let mut at = String::new();
        let mut rest = path;
        loop {
            let (name, below) = match rest.split_once('/') {
                Some((name, below)) => (name, Some(below)),
                None => (rest, None),
            };
            let Some((name, kind)) = self.entry(&at, name)? else {
                return Ok(Spot::Free(join(&at, rest)));
            };
            let found = join(&at, &name);
            match below {
                None => return Ok(Spot::Taken { path: found, kind }),
                Some(below) if kind == EntryKind::Dir => {
                    at = found;
                    rest = below;
                }
                Some(_) => {
                    return Ok(Spot::Below {
                        path: found,
                        kind,
                        target: join(&at, rest),
                    });
                }
            }
        }
    }

    fn entry(
        &mut self,
        dir: &str,
        name: &str,
    ) -> Result<Option<(String, EntryKind)>, InstallError> {
        if !self.listed.contains_key(dir) {
            let entries = self.install.list_dir(dir)?;
            let entries = entries.into_iter().map(|e| (e.name, e.kind)).collect();
            self.listed.insert(dir.to_owned(), entries);
        }
        let entries = &self.listed[dir];
        if let Some(kind) = entries.get(name) {
            return Ok(Some((name.to_owned(), *kind)));
        }
        let path = join(dir, name);
        if entries.is_empty() || self.install.kind(&path)?.is_none() {
            return Ok(None);
        }
        let wanted = name.to_lowercase();
        let same = entries
            .iter()
            .find(|(name, _)| name.to_lowercase() == wanted);
        // The file system knows the name as another one, such as a short name of Windows.
        let (name, kind) = same.ok_or(InstallError::PathConflict(path))?;
        Ok(Some((name.clone(), *kind)))
    }
}
