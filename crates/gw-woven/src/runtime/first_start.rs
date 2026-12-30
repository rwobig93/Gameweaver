//! The file that the step before the first start of a server makes.
//!
//! The step runs while its file is missing. A file from a run that did not finish must not pass
//! for the real one, so a marker in the server folder says that a run is under way. The game
//! account can write that folder: the marker decides nothing but whether a file in the same
//! folder is set aside, and no file is ever deleted.

use std::path::Path;

use gw_common::fs_meta::EntryKind;
use gw_common::paths::Confined;

use crate::exec::handlers::config_apply::OwnershipHandBack;

/// There while a run is under way, and after one that Woven did not see the end of.
const MARKER: &str = ".gameweaver/first-start";
const STATE_FOLDER: &str = ".gameweaver";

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
            root: Confined::open_root(install_dir).map_err(|e| e.to_string())?,
            path: path.to_owned(),
        })
    }

    fn exists(&self) -> Result<bool, String> {
        match self.root.kind(&self.path).map_err(|e| e.to_string())? {
            None => Ok(false),
            Some(EntryKind::File) => Ok(true),
            Some(_) => Err(format!("`{}` is not a regular file", self.path)),
        }
    }

    fn unfinished(&self) -> Result<bool, String> {
        let marker = self.root.kind(MARKER).map_err(|e| e.to_string())?;
        Ok(marker.is_some())
    }

    /// Whether the server has the file, from a run that finished or from its user.
    pub fn is_ready(&self) -> Result<bool, String> {
        Ok(self.exists()? && !self.unfinished()?)
    }

    /// Before a run: sets a file of an unfinished one aside, makes the folder and the marker.
    pub fn begin(&self, owner: &dyn OwnershipHandBack) -> Result<(), String> {
        self.set_aside()?;
        let folder = self.path.rsplit_once('/').map(|(folder, _)| folder);
        for folder in folder.into_iter().chain([STATE_FOLDER]) {
            if self.root.kind(folder).map_err(|e| e.to_string())?.is_none() {
                self.root
                    .create_dir_all(folder)
                    .map_err(|e| e.to_string())?;
                owner
                    .hand_back(&self.root, folder)
                    .map_err(|e| e.to_string())?;
            }
        }
        gw_common::atomic::write(&self.root, MARKER, b"").map_err(|e| e.to_string())
    }

    /// After a run that ended well: the file has to be there, with something in it.
    pub fn finish(&self) -> Result<(), String> {
        let meta = self
            .exists()?
            .then(|| self.root.metadata(&self.path).map_err(|e| e.to_string()))
            .transpose()?
            .flatten();
        match meta {
            None => Err(format!("it did not create `{}`", self.path)),
            Some(meta) if meta.len == 0 => Err(format!("`{}` is empty", self.path)),
            Some(_) => self.root.remove(MARKER).map_err(|e| e.to_string()),
        }
    }

    /// After a run that failed: what is at the path becomes `<path>.unfinished`, and the next
    /// start tries again.
    pub fn set_aside(&self) -> Result<(), String> {
        if !self.unfinished()? {
            return Ok(());
        }
        if self.exists()? {
            let aside = format!("{}.unfinished", self.path);
            self.root
                .rename(&self.path, &aside)
                .map_err(|e| e.to_string())?;
        }
        self.root.remove(MARKER).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::runtime::isolation::GameOwnerHandBack;

    #[test]
    fn only_a_finished_run_counts_and_nothing_is_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("saves/world.zip");
        let owner = GameOwnerHandBack::default();
        let file = CreatedFile::open(dir.path(), "saves/world.zip").unwrap();
        assert!(!file.is_ready().unwrap());
        file.begin(&owner).unwrap();
        assert!(file.finish().unwrap_err().contains("did not create"));
        std::fs::write(&path, b"").unwrap();
        assert!(file.finish().unwrap_err().contains("is empty"));
        std::fs::write(&path, b"half").unwrap();
        assert!(!file.is_ready().unwrap());
        // Woven went away in the middle: the next run does not take the half for a world.
        file.begin(&owner).unwrap();
        assert!(!path.exists());
        let aside = dir.path().join("saves/world.zip.unfinished");
        assert_eq!(std::fs::read(&aside).unwrap(), b"half");
        std::fs::write(&path, b"whole").unwrap();
        file.finish().unwrap();
        assert!(file.is_ready().unwrap());
        // Without a run under way the file of the user stays where it is.
        file.set_aside().unwrap();
        assert!(file.is_ready().unwrap());

        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(file.is_ready().unwrap_err().contains("not a regular file"));
    }
}
