//! The file that the step before the first start of a server makes.
//!
//! The step runs while its file is missing. A file from a run that did not finish must not pass
//! for the real one, so a marker in the server folder names the file while a run is under way.
//! The game account can write that folder: the marker decides nothing but whether a file in the
//! same folder is set aside, and no file is ever deleted or replaced.
//!
//! A file that somebody uploads or restores is whole, so it clears the marker
//! ([`Marker::file_placed`]).

use std::io::Read as _;
use std::path::Path;

use gw_common::fs_meta::EntryKind;
use gw_common::paths::{Confined, FsError, MAX_PATH_BYTES, validate_relative};

use crate::exec::handlers::config_apply::OwnershipHandBack;

/// There while a run is under way, and after one that Woven did not see the end of. Holds the
/// path of the file.
const MARKER: &str = ".gameweaver/first-start";
const STATE_FOLDER: &str = ".gameweaver";
/// Files of failed runs that are kept next to each other.
const MAX_ASIDE: u32 = 1000;

fn text(error: &FsError) -> String {
    error.to_string()
}

/// The note about a run that has not ended.
#[derive(Debug)]
pub struct Marker;

impl Marker {
    /// The file a run in `root` has not finished. A marker that cannot be read names none.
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
        validate_relative(&path).ok()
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

/// Whether `path` is `folder` or below it, as the file system of this host compares names.
pub fn within(path: &str, folder: &str) -> bool {
    let fold = |name: &str| {
        if cfg!(windows) {
            name.to_lowercase()
        } else {
            name.to_owned()
        }
    };
    let (path, folder) = (fold(path), fold(folder));
    path.strip_prefix(&folder)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The file, relative to the folder of its server.
#[derive(Debug)]
pub struct CreatedFile {
    root: Confined,
    path: String,
}

impl CreatedFile {
    /// The file `path` of the server in `install_dir`.
    pub fn open(install_dir: &Path, path: &str) -> Result<Self, String> {
        Ok(Self {
            root: Confined::open_root(install_dir).map_err(|e| text(&e))?,
            path: validate_relative(path).map_err(|e| e.to_string())?,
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

    /// Why the server does not have the file; `None` when it does, from a run that finished or
    /// from its user.
    pub fn missing(&self) -> Result<Option<String>, String> {
        Ok(if !self.exists()? {
            Some(format!("`{}` is missing", self.path))
        } else if self.unfinished() {
            Some(format!(
                "`{}` is from a first start that did not finish",
                self.path
            ))
        } else {
            None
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

    /// After a run that failed: what is at the path becomes `<path>.unfinished`, or with a
    /// number when there is one already, and the next start tries again.
    pub fn set_aside(&self) -> Result<(), String> {
        if !self.unfinished() {
            return Ok(());
        }
        if self.exists()? {
            let aside = format!("{}.unfinished", self.path);
            let names = (2..=MAX_ASIDE).map(|number| format!("{aside}-{number}"));
            let mut names = std::iter::once(aside.clone()).chain(names);
            loop {
                let Some(name) = names.next() else {
                    return Err(format!("there are too many files like `{aside}`"));
                };
                match self.root.rename_new(&self.path, &name) {
                    Ok(()) => break,
                    Err(FsError::Exists { .. }) => {}
                    Err(error) => return Err(text(&error)),
                }
            }
        }
        self.clear()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::runtime::isolation::GameOwnerHandBack;

    const PATH: &str = "saves/world.zip";

    struct Server(tempfile::TempDir);

    impl Server {
        fn new() -> Self {
            Self(tempfile::tempdir().unwrap())
        }

        fn file(&self) -> CreatedFile {
            CreatedFile::open(self.0.path(), PATH).unwrap()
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
