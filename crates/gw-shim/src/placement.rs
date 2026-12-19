//! Where Woven finds the shim binary it launches.
//!
//! - Linux: the packaged path, [`LINUX_SHIM_PATHS`] in order. Packages replace the binary by
//!   rename, so a running shim keeps its inode.
//! - Windows: Woven copies its shipped shim to
//!   `%ProgramData%\Gameweaver\Woven\runtime\shim\<version>\gw-shim.exe` on first use
//!   ([`VersionedShims::ensure`]), so the installer never replaces a running shim, and removes
//!   versions no running server uses ([`VersionedShims::prune`]). The directory ACLs (game
//!   user read and execute) are set by the caller.

use std::collections::HashSet;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// Packaged shim locations on Linux, first match wins.
pub const LINUX_SHIM_PATHS: [&str; 2] = [
    "/opt/gameweaver/libexec/gw-shim",
    "/usr/libexec/gameweaver/gw-shim",
];

/// File name of the shim binary on Windows.
pub const WINDOWS_SHIM_FILE: &str = "gw-shim.exe";

/// The first packaged shim that exists on Linux.
pub fn linux_shim_path() -> Option<PathBuf> {
    LINUX_SHIM_PATHS
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
}

/// `<windows root>\runtime\shim`, given `%ProgramData%\Gameweaver\Woven`.
pub fn windows_shim_root(woven_root: &Path) -> PathBuf {
    woven_root.join("runtime").join("shim")
}

/// Whether `version` is safe as a single directory name.
pub fn valid_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 64
        && version != "."
        && version != ".."
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+' | b'_'))
        && !version.ends_with('.')
}

/// Versioned shim copies under one root directory.
#[derive(Debug, Clone)]
pub struct VersionedShims {
    root: PathBuf,
    file_name: String,
}

impl VersionedShims {
    /// Copies under `root`, each named `file_name` inside a version directory.
    pub fn new(root: impl Into<PathBuf>, file_name: impl Into<String>) -> Self {
        Self {
            root: root.into(),
            file_name: file_name.into(),
        }
    }

    /// The path of `version`'s copy.
    pub fn path_of(&self, version: &str) -> io::Result<PathBuf> {
        if !valid_version(version) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("`{version}` is not a valid shim version"),
            ));
        }
        Ok(self.root.join(version).join(&self.file_name))
    }

    /// Makes sure `version`'s copy exists and matches `source`, copying it through a temporary
    /// file and a rename when it is missing. An existing copy with other content is refused
    /// rather than replaced, because a running shim may be using it.
    pub fn ensure(&self, source: &Path, version: &str) -> io::Result<PathBuf> {
        let target = self.path_of(version)?;
        let dir = self.root.join(version);
        if fs::symlink_metadata(&target).is_ok() {
            if same_content(source, &target)? {
                return Ok(target);
            }
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!(
                    "{} differs from {}; refusing to replace a shim that may be running",
                    target.display(),
                    source.display()
                ),
            ));
        }
        fs::create_dir_all(&dir)?;
        let staged = dir.join(format!("{}.partial", self.file_name));
        fs::copy(source, &staged)?;
        if let Err(error) = fs::rename(&staged, &target) {
            let _ = fs::remove_file(&staged);
            return Err(error);
        }
        Ok(target)
    }

    /// Removes every version directory not in `keep`. Directories that cannot be removed (a
    /// shim still running from them on Windows) are skipped. Returns the removed versions.
    pub fn prune(&self, keep: &HashSet<String>) -> io::Result<Vec<String>> {
        let mut removed = Vec::new();
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(removed),
            Err(e) => return Err(e),
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if keep.contains(&name) || !valid_version(&name) {
                continue;
            }
            // Never follow a link out of the root: only real directories are removed.
            if !entry.file_type()?.is_dir() {
                continue;
            }
            if fs::remove_dir_all(entry.path()).is_ok() {
                removed.push(name);
            }
        }
        removed.sort();
        Ok(removed)
    }
}

fn same_content(a: &Path, b: &Path) -> io::Result<bool> {
    let (mut fa, mut fb) = (fs::File::open(a)?, fs::File::open(b)?);
    if fa.metadata()?.len() != fb.metadata()?.len() {
        return Ok(false);
    }
    let (mut ba, mut bb) = (vec![0_u8; 64 * 1024], vec![0_u8; 64 * 1024]);
    loop {
        let na = read_full(&mut fa, &mut ba)?;
        let nb = read_full(&mut fb, &mut bb)?;
        if na != nb || ba[..na] != bb[..nb] {
            return Ok(false);
        }
        if na == 0 {
            return Ok(true);
        }
    }
}

fn read_full(file: &mut fs::File, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(filled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_single_safe_names() {
        for good in ["1.0.0", "1.2.3-rc.1", "0.0.0+build_7"] {
            assert!(valid_version(good), "{good}");
        }
        for bad in [
            "",
            ".",
            "..",
            "1/2",
            r"1\2",
            "1.0.",
            "a b",
            "x:y",
            &"9".repeat(65),
        ] {
            assert!(!valid_version(bad), "{bad}");
        }
    }

    #[test]
    fn ensure_copies_once_and_refuses_to_replace_a_different_copy() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("gw-shim.bin");
        fs::write(&source, b"shim v1").unwrap();
        let shims = VersionedShims::new(dir.path().join("shim"), "gw-shim.exe");

        let first = shims.ensure(&source, "1.0.0").unwrap();
        assert_eq!(fs::read(&first).unwrap(), b"shim v1");
        assert_eq!(shims.ensure(&source, "1.0.0").unwrap(), first);

        fs::write(&source, b"shim v2").unwrap();
        let error = shims.ensure(&source, "1.0.0").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&first).unwrap(), b"shim v1");
        assert!(shims.ensure(&source, "../evil").is_err());
    }

    #[test]
    fn prune_keeps_versions_in_use() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("gw-shim.bin");
        fs::write(&source, b"shim").unwrap();
        let shims = VersionedShims::new(dir.path().join("shim"), "gw-shim.exe");
        for version in ["1.0.0", "1.1.0", "1.2.0"] {
            shims.ensure(&source, version).unwrap();
        }
        fs::write(dir.path().join("shim").join("notes.txt"), b"x").unwrap();
        let keep = HashSet::from(["1.1.0".to_owned(), "1.2.0".to_owned()]);
        assert_eq!(shims.prune(&keep).unwrap(), vec!["1.0.0".to_owned()]);
        assert!(shims.path_of("1.1.0").unwrap().is_file());
        assert!(!dir.path().join("shim").join("1.0.0").exists());
        assert!(dir.path().join("shim").join("notes.txt").exists());
        let empty = VersionedShims::new(dir.path().join("missing"), "gw-shim.exe");
        assert_eq!(empty.prune(&keep).unwrap(), Vec::<String>::new());
    }
}
