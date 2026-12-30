//! The file that the step before the first start of a server makes.
//!
//! The step runs while its file is missing and no other file does instead of it (`unless`). A file
//! from a run that did not finish must not pass for a real one, so a marker in the server folder
//! names the file while a run is under way. The game account can write that folder: the marker
//! decides nothing but whether a file in it gets another name, and no file is ever deleted or
//! replaced.
//!
//! A file that somebody uploads or restores is whole, so it clears the marker
//! ([`Marker::file_placed`]).

use std::io::Read as _;
use std::path::Path;

use gw_common::fs_meta::EntryKind;
use gw_common::paths::{Confined, FsError, MAX_PATH_BYTES, validate_relative};
use gw_gamedef::FirstStart;

use crate::backup::glob_match;
use crate::exec::handlers::config_apply::OwnershipHandBack;

/// There while a run is under way, and after one that Woven did not see the end of. Holds the
/// path of the file.
const MARKER: &str = ".gameweaver/first-start";
const STATE_FOLDER: &str = ".gameweaver";
/// Files of failed runs that are kept next to each other.
const MAX_ASIDE: u32 = 1000;
/// Ending of the name of such a file; the second one has `-2` behind it.
const ASIDE: &str = ".unfinished";
/// Entries of a folder that are read to look for another save.
const MAX_ENTRIES: usize = if cfg!(test) { 50 } else { 10_000 };

fn text(error: &FsError) -> String {
    error.to_string()
}

/// The note about a run that has not ended.
#[derive(Debug)]
pub struct Marker;

impl Marker {
    /// The file a run in `root` has not finished. A marker that cannot be read names none, and
    /// neither does one that names a file of Woven.
    pub fn read(root: &Confined) -> Option<String> {
        if root.kind(MARKER).ok()? != Some(EntryKind::File) {
            return None;
        }
        let mut path = String::new();
        root.open_read(MARKER)
            .ok()?
            .take(MAX_PATH_BYTES as u64)
            .read_to_string(&mut path)
            .ok()?;
        let path = validate_relative(&path).ok()?;
        (!within(&path, STATE_FOLDER)).then_some(path)
    }

    /// Somebody put `path` there, a file or a folder: the file a run left unfinished is whole
    /// when it is the one, or came with the folder.
    pub fn file_placed(root: &Confined, path: &str) {
        let Some(unfinished) = Self::read(root) else {
            return;
        };
        let named = validate_relative(path).is_ok_and(|path| within(&unfinished, &path));
        if named && matches!(root.kind(&unfinished), Ok(Some(EntryKind::File))) {
            Self::clear(root);
        }
    }

    /// Forget the unfinished run.
    pub fn clear(root: &Confined) {
        if let Err(error) = root.remove(MARKER) {
            tracing::warn!(%error, "cannot remove the note about an unfinished first step");
        }
    }
}

/// `name` in the form in which the file system of this host compares it.
fn fold(name: &str) -> String {
    if cfg!(windows) {
        name.to_lowercase()
    } else {
        name.to_owned()
    }
}

/// Whether `name` is one that [`CreatedFile::set_aside`] gives.
fn is_aside(name: &str) -> bool {
    name.rsplit_once(ASIDE).is_some_and(|(_, number)| {
        let digits = number.strip_prefix('-');
        number.is_empty()
            || digits.is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// Whether `path` is `unfinished`, the file of a run, or one that the program writes on the way to
/// it, such as `world.tmp.zip` for `world.zip`.
fn of_run(path: &str, unfinished: &str) -> bool {
    let (path, unfinished) = (fold(path), fold(unfinished));
    let folder = unfinished.rfind('/').map_or(0, |at| at + 1);
    let ending = unfinished[folder..].rfind('.').filter(|at| *at > 0);
    let stem = &unfinished[..ending.map_or(unfinished.len(), |at| folder + at)];
    let rest = path.strip_prefix(stem);
    path == unfinished || rest.is_some_and(|rest| rest.starts_with('.') && !rest.contains('/'))
}

/// Whether `path` is `folder` or below it, as the file system of this host compares names.
pub fn within(path: &str, folder: &str) -> bool {
    let (path, folder) = (fold(path), fold(folder));
    path.strip_prefix(&folder)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The file that a step makes, and the files that do instead of it.
#[derive(Debug)]
pub struct CreatedFile<'a> {
    root: Confined,
    /// Relative to the folder of the server.
    path: String,
    step: &'a FirstStart,
}

impl<'a> CreatedFile<'a> {
    /// What `step` makes for the server in `install_dir`.
    pub fn open(install_dir: &Path, step: &'a FirstStart) -> Result<Self, String> {
        Ok(Self {
            root: Confined::open_root(install_dir).map_err(|e| text(&e))?,
            path: validate_relative(&step.creates).map_err(|e| e.to_string())?,
            step,
        })
    }

    fn exists(&self) -> Result<bool, String> {
        match self.root.kind(&self.path).map_err(|e| text(&e))? {
            None => Ok(false),
            Some(EntryKind::File) => Ok(true),
            Some(_) => Err(format!("`{}` is not a regular file", self.path)),
        }
    }

    fn unfinished(&self) -> bool {
        Marker::read(&self.root).is_some_and(|path| path == self.path)
    }

    /// The files like `unless` but for those that were set aside, and whether these are all.
    fn alike(&self) -> Result<(Vec<String>, bool), String> {
        let none = Ok((Vec::new(), true));
        let Some((folder, pattern)) = self.step.unless_parts() else {
            return none;
        };
        for (end, _) in folder.match_indices('/').chain([(folder.len(), "")]) {
            let folder = &folder[..end];
            match self.root.kind(folder).map_err(|e| text(&e))? {
                None => return none,
                Some(EntryKind::Dir) => {}
                Some(_) => {
                    return Err(format!(
                        "`{folder}` is a link or a file, not a folder that can be searched for a save"
                    ));
                }
            }
        }
        let pattern = fold(pattern);
        let wanted = |name: &str| glob_match(&pattern, &fold(name)) && !is_aside(name);
        let found = self.root.find_files(folder, MAX_ENTRIES, wanted);
        let (names, all) = found.map_err(|e| text(&e))?;
        let paths = names.iter().map(|name| format!("{folder}/{name}"));
        Ok((paths.collect(), all))
    }

    /// Whether a file does instead of the one the step makes. Fails when nobody can tell: a new
    /// world must not be made next to one that was only not seen.
    fn has_other(&self) -> Result<bool, String> {
        let unfinished = Marker::read(&self.root);
        let (files, all) = self.alike()?;
        let ours = |path: &String| unfinished.as_ref().is_some_and(|run| of_run(path, run));
        if files.iter().any(|path| !ours(path)) {
            Ok(true)
        } else if all {
            Ok(false)
        } else {
            let unless = self.step.unless.as_deref().unwrap_or_default();
            Err(format!(
                "there are more than {MAX_ENTRIES} entries to search for `{unless}`, too many to tell whether there is a save"
            ))
        }
    }

    /// Why the server needs the step; `None` when it has the file, from a run that finished or
    /// from its user, or one that does instead of it.
    pub fn missing(&self) -> Result<Option<String>, String> {
        let why = if !self.exists()? {
            format!("`{}` is missing", self.path)
        } else if self.unfinished() {
            format!("`{}` is from a first start that did not finish", self.path)
        } else {
            return Ok(None);
        };
        Ok(match &self.step.unless {
            _ if self.has_other()? => None,
            Some(unless) => Some(format!("{why} and there is no other file like `{unless}`")),
            None => Some(why),
        })
    }

    /// Before a run: sets a file of an unfinished one aside, makes the folder and the marker.
    pub fn begin(&self, owner: &dyn OwnershipHandBack) -> Result<(), String> {
        self.set_aside()?;
        let folder = self.path.rsplit_once('/').map(|(folder, _)| folder);
        for folder in folder.into_iter().chain([STATE_FOLDER]) {
            if self.root.kind(folder).map_err(|e| text(&e))?.is_none() {
                self.root.create_dir_all(folder).map_err(|e| text(&e))?;
                owner
                    .hand_back(&self.root, folder)
                    .map_err(|e| e.to_string())?;
            }
        }
        gw_common::atomic::write(&self.root, MARKER, self.path.as_bytes()).map_err(|e| text(&e))
    }

    /// After a run that ended well: the file has to be there, with something in it.
    pub fn finish(&self) -> Result<(), String> {
        let meta = self
            .exists()?
            .then(|| self.root.metadata(&self.path).map_err(|e| text(&e)))
            .transpose()?
            .flatten();
        match meta {
            None => Err(format!("it did not create `{}`", self.path)),
            Some(meta) if meta.len == 0 => Err(format!("`{}` is empty", self.path)),
            Some(_) => self.clear(),
        }
    }

    fn clear(&self) -> Result<(), String> {
        match self.root.kind(MARKER).map_err(|e| text(&e))? {
            None => Ok(()),
            Some(_) => self.root.remove(MARKER).map_err(|e| text(&e)),
        }
    }

    /// After a run that did not finish: what is at its path becomes `<path>.unfinished`, or with
    /// a number when there is one already, so that neither the next start nor the game takes it for
    /// a whole one. So does what the program wrote on the way to it and could pass for a save. The
    /// run can be one of an earlier definition with another path.
    pub fn set_aside(&self) -> Result<(), String> {
        let Some(path) = Marker::read(&self.root) else {
            return Ok(());
        };
        if self.root.kind(&path).map_err(|e| text(&e))? == Some(EntryKind::File) {
            self.rename_aside(&path)?;
        }
        let (alike, _) = self.alike()?;
        for file in alike.iter().filter(|file| of_run(file, &path)) {
            self.rename_aside(file)?;
        }
        self.clear()
    }

    fn rename_aside(&self, path: &str) -> Result<(), String> {
        let aside = format!("{path}{ASIDE}");
        let names = (2..=MAX_ASIDE).map(|number| format!("{aside}-{number}"));
        for name in std::iter::once(aside.clone()).chain(names) {
            match self.root.rename_new(path, &name) {
                Ok(()) => return Ok(()),
                Err(FsError::Exists { .. }) => {}
                Err(error) => return Err(text(&error)),
            }
        }
        Err(format!("there are too many files like `{aside}`"))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::runtime::isolation::GameOwnerHandBack;

    const PATH: &str = "saves/world.zip";

    struct Server(tempfile::TempDir, FirstStart);

    impl Server {
        fn new() -> Self {
            Self::with(&serde_json::json!({ "creates": PATH }))
        }

        fn with(step: &serde_json::Value) -> Self {
            let step = serde_json::from_value(step.clone()).unwrap();
            Self(tempfile::tempdir().unwrap(), step)
        }

        /// One that needs no new world while it has a file like `unless`.
        fn unless(unless: &str) -> Self {
            Self::with(&serde_json::json!({ "creates": PATH, "unless": unless }))
        }

        fn file(&self) -> CreatedFile<'_> {
            CreatedFile::open(self.0.path(), &self.1).unwrap()
        }

        fn needs_step(&self) -> bool {
            self.file().missing().unwrap().is_some()
        }

        fn write(&self, path: &str, content: &str) {
            let path = self.0.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }

        fn read(&self, path: &str) -> Option<String> {
            std::fs::read_to_string(self.0.path().join(path)).ok()
        }

        /// A run that Woven did not see the end of.
        fn unfinished(&self) {
            self.file().begin(&GameOwnerHandBack::default()).unwrap();
        }
    }

    #[test]
    fn only_a_finished_run_counts_and_nothing_is_deleted() {
        let server = Server::new();
        let owner = GameOwnerHandBack::default();
        let file = server.file();
        assert!(file.missing().unwrap().unwrap().contains("is missing"));
        file.begin(&owner).unwrap();
        assert!(file.finish().unwrap_err().contains("did not create"));
        server.write(PATH, "");
        assert!(file.finish().unwrap_err().contains("is empty"));
        server.write(PATH, "half");
        let why = file.missing().unwrap().unwrap();
        assert!(why.contains("did not finish"), "{why}");
        // Woven went away in the middle: the next run does not take the half for a world.
        file.begin(&owner).unwrap();
        assert_eq!(server.read(PATH), None);
        assert_eq!(server.read("saves/world.zip.unfinished").unwrap(), "half");
        server.write(PATH, "whole");
        file.finish().unwrap();
        assert_eq!(file.missing().unwrap(), None);
        // Without a run under way the file of the user stays where it is.
        file.set_aside().unwrap();
        assert_eq!(file.missing().unwrap(), None);

        std::fs::remove_file(server.0.path().join(PATH)).unwrap();
        std::fs::create_dir(server.0.path().join(PATH)).unwrap();
        assert!(file.missing().unwrap_err().contains("not a regular file"));
    }

    #[test]
    fn what_was_set_aside_before_is_never_replaced() {
        let server = Server::new();
        for content in ["first", "second", "third"] {
            server.unfinished();
            server.write(PATH, content);
            server.file().set_aside().unwrap();
        }
        assert_eq!(server.read(PATH), None);
        for (name, content) in [
            ("saves/world.zip.unfinished", "first"),
            ("saves/world.zip.unfinished-2", "second"),
            ("saves/world.zip.unfinished-3", "third"),
        ] {
            assert_eq!(server.read(name).as_deref(), Some(content), "{name}");
        }
    }

    #[test]
    fn only_the_marker_of_this_file_says_that_it_is_unfinished() {
        let server = Server::new();
        for other in ["saves/other.zip", "", "../world.zip"] {
            server.write(PATH, "world");
            server.write(MARKER, other);
            assert_eq!(server.file().missing().unwrap(), None, "{other}");
            server.file().set_aside().unwrap();
            assert_eq!(server.read(PATH).as_deref(), Some("world"), "{other}");
        }
    }

    #[test]
    fn another_file_in_the_folder_does_instead() {
        let server = Server::unless("saves/*.zip");
        assert!(server.needs_step(), "no folder");
        for other in [
            "saves/a.txt",
            "saves/deeper/a.zip",
            "a.zip",
            "saves/a.zip.bak",
        ] {
            server.write(other, "x");
            assert!(server.needs_step(), "{other}");
        }
        std::fs::create_dir(server.0.path().join("saves/folder.zip")).unwrap();
        let why = server.file().missing().unwrap().unwrap();
        assert!(why.contains("no other file like `saves/*.zip`"), "{why}");
        server.write("saves/W\u{f6}rld 1.zip", "mine");
        assert!(!server.needs_step());

        let server = Server::unless("saves/*.zip");
        server.write("saves/Mine.ZIP", "mine");
        assert_eq!(server.needs_step(), !cfg!(windows));
        // A folder that is none leaves a doubt.
        let server = Server::unless("saves/old/*.zip");
        server.write("saves", "a file");
        let doubt = server.file().has_other().unwrap_err();
        assert!(doubt.contains("`saves` is a link or a file"), "{doubt}");
    }

    #[test]
    fn what_a_step_left_unfinished_does_not_do_instead() {
        for unless in ["saves/*.zip", "saves/*", "saves/world*"] {
            let server = Server::unless(unless);
            for content in ["first", "second"] {
                server.unfinished();
                server.write(PATH, content);
                assert!(server.needs_step(), "{unless}");
                server.file().set_aside().unwrap();
                assert!(server.needs_step(), "{unless}");
            }
            assert!(server.read("saves/world.zip.unfinished-2").is_some());
            // Of a run of an earlier definition, which made another file.
            server.write(MARKER, "saves/world-old.zip");
            server.write("saves/world-old.zip", "half");
            assert!(server.needs_step(), "{unless}");
            server.unfinished();
            server.file().set_aside().unwrap();
            assert!(server.needs_step(), "{unless}");
            assert_eq!(
                server.read("saves/world-old.zip.unfinished").as_deref(),
                Some("half")
            );
            // What the program wrote on the way to its file.
            server.unfinished();
            server.write("saves/world.tmp.zip", "half");
            assert!(server.needs_step(), "{unless}");
            server.file().set_aside().unwrap();
            assert!(server.needs_step(), "{unless}");
            assert!(server.read("saves/world.tmp.zip.unfinished").is_some());
            // The file of the user counts next to all of that.
            server.unfinished();
            server.write(PATH, "half");
            server.write("saves/world-mine.zip", "mine");
            assert!(!server.needs_step(), "{unless}");
        }
        // Without a run the same name is as good as any.
        let server = Server::unless("saves/*.zip");
        server.write("saves/world.tmp.zip", "mine");
        assert!(!server.needs_step());

        for path in ["s/w.zip", "s/w.tmp.zip", "s/w.zip.tmp"] {
            assert!(of_run(path, "s/w.zip"), "{path}");
        }
        for path in ["s/w2.zip", "s/w", "w.zip", "s/w.d/a.zip", "s/v.zip"] {
            assert!(!of_run(path, "s/w.zip"), "{path}");
        }
        assert!(of_run("s.d/w.tmp", "s.d/w") && !of_run("s.d/v", "s.d/w"));
        assert!(!of_run("s/.a", "s/.w"));
        for name in ["a.unfinished", "a.zip.unfinished-12"] {
            assert!(is_aside(name), "{name}");
        }
        for name in [
            "a.unfinished.zip",
            "a.unfinished-",
            "a.unfinished-b",
            "unfinished",
        ] {
            assert!(!is_aside(name), "{name}");
        }
    }

    #[test]
    fn a_folder_with_too_many_entries_leaves_a_doubt() {
        let server = Server::unless("saves/*.zip");
        let folder = server.0.path().join("saves");
        std::fs::create_dir(&folder).unwrap();
        for number in 0..=MAX_ENTRIES {
            std::fs::File::create(folder.join(number.to_string())).unwrap();
        }
        let doubt = server.file().missing().unwrap_err();
        assert!(doubt.contains("too many to tell"), "{doubt}");
        std::fs::remove_file(folder.join("0")).unwrap();
        assert!(server.needs_step());
    }

    #[cfg(unix)]
    #[test]
    fn no_link_does_instead() {
        let server = Server::unless("saves/*.zip");
        server.write("else/real.zip", "x");
        server.write("saves/a.txt", "x");
        let inside = server.0.path().join("else/real.zip");
        std::os::unix::fs::symlink(inside, server.0.path().join("saves/link.zip")).unwrap();
        assert!(server.needs_step());

        let server = Server::unless("saves/*.zip");
        server.write("else/real.zip", "x");
        let folder = server.0.path().join("saves");
        std::os::unix::fs::symlink("else", folder).unwrap();
        let doubt = server.file().missing().unwrap_err();
        assert!(doubt.contains("is a link"), "{doubt}");
    }

    #[test]
    fn a_file_that_somebody_put_there_is_whole() {
        for placed in ["saves/world.zip", "saves", "saves\\world.zip"] {
            let server = Server::new();
            server.unfinished();
            server.write(PATH, "mine");
            Marker::file_placed(&server.file().root, placed);
            assert_eq!(server.file().missing().unwrap(), None, "{placed}");
            server.file().set_aside().unwrap();
            assert_eq!(server.read(PATH).as_deref(), Some("mine"), "{placed}");
        }
        for other in ["saves/world.zip.bak", "save", "saves/world"] {
            let server = Server::new();
            server.unfinished();
            server.write(PATH, "half");
            Marker::file_placed(&server.file().root, other);
            assert!(server.file().missing().unwrap().is_some(), "{other}");
        }
        assert_eq!(within("Saves/World.zip", "saves"), cfg!(windows));
    }
}
