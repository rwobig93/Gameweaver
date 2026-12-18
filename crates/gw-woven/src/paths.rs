//! Filesystem locations. Every path is absolute and Woven never changes its working directory,
//! so nothing resolves against the binary dir or the caller's cwd.

use std::path::{Component, Path, PathBuf};

/// Config file name inside the config directory.
pub const CONFIG_FILE_NAME: &str = "woven.toml";

/// A path that cannot be used.
#[derive(Debug, thiserror::Error)]
pub enum PathError {
    /// The path is relative, contains `..` or is a network or device path.
    #[error("{what} must be an absolute local path without `..`: {}", path.display())]
    NotAbsolute {
        /// Which setting or location the path came from.
        what: String,
        /// The rejected path.
        path: PathBuf,
    },
}

/// Where Woven keeps its config, state and logs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WovenPaths {
    /// The config file; read-only at runtime.
    pub config_file: PathBuf,
    /// Woven state: identity, local database and launch records.
    pub state_dir: PathBuf,
    /// Log file directory; `None` where logs go to the journal through stdout.
    pub log_dir: Option<PathBuf>,
    /// Default parent of the game server directories.
    pub default_servers_root: PathBuf,
    /// Default backup directory.
    pub default_backups_root: PathBuf,
}

impl WovenPaths {
    /// The platform layout with optional overrides for the config file and state dir.
    pub fn resolve(config: Option<PathBuf>, state_dir: Option<PathBuf>) -> Result<Self, PathError> {
        let mut paths = Self::platform_default()?;
        if let Some(config) = config {
            require_absolute(&config, "--config")?;
            paths.config_file = config;
        }
        if let Some(state_dir) = state_dir {
            require_absolute(&state_dir, "--state-dir")?;
            paths.state_dir = state_dir;
        }
        Ok(paths)
    }

    /// The layout used when nothing is overridden.
    #[cfg(windows)]
    pub fn platform_default() -> Result<Self, PathError> {
        Self::windows_layout(std::env::var_os("ProgramData").as_deref())
    }

    /// The layout used when nothing is overridden.
    #[cfg(not(windows))]
    #[allow(clippy::unnecessary_wraps)]
    pub fn platform_default() -> Result<Self, PathError> {
        Ok(Self::linux_layout())
    }

    /// Linux layout: config in `/etc`, state in `/var/lib`, logs to journald.
    #[cfg(not(windows))]
    pub fn linux_layout() -> Self {
        Self {
            config_file: PathBuf::from("/etc/gameweaver-woven").join(CONFIG_FILE_NAME),
            state_dir: PathBuf::from("/var/lib/gameweaver-woven"),
            log_dir: None,
            // Outside the state dir: the game account cannot traverse Woven's 0700 state dir.
            default_servers_root: PathBuf::from("/srv/gameweaver-woven/servers"),
            default_backups_root: PathBuf::from("/var/lib/gameweaver-woven/backups"),
        }
    }

    /// Windows layout under `%ProgramData%\Gameweaver\Woven`, given the `ProgramData` value.
    #[cfg(windows)]
    pub fn windows_layout(program_data: Option<&std::ffi::OsStr>) -> Result<Self, PathError> {
        let base = program_data.map_or_else(|| PathBuf::from(r"C:\ProgramData"), PathBuf::from);
        require_absolute(&base, "%ProgramData%")?;
        let root = Self::windows_root(&base);
        Ok(Self {
            config_file: root.join(CONFIG_FILE_NAME),
            state_dir: root.join("state"),
            log_dir: Some(root.join("logs")),
            default_servers_root: root.join("servers"),
            default_backups_root: root.join("backups"),
        })
    }

    /// `<ProgramData>\Gameweaver\Woven`, the directory `service install` secures.
    #[cfg(windows)]
    pub fn windows_root(program_data: &Path) -> PathBuf {
        program_data.join("Gameweaver").join("Woven")
    }

    /// Client key, certificate and CA bundle.
    pub fn identity_dir(&self) -> PathBuf {
        self.state_dir.join("identity")
    }
}

/// Reject relative paths, `..` components and, on Windows, UNC and device paths.
pub fn require_absolute(path: &Path, what: &str) -> Result<(), PathError> {
    let error = || PathError::NotAbsolute {
        what: what.to_owned(),
        path: path.to_path_buf(),
    };
    if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
        return Err(error());
    }
    #[cfg(windows)]
    {
        use std::path::Prefix;
        match path.components().next() {
            Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)) => {}
            _ => return Err(error()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn relative_and_parent_paths_are_rejected() {
        assert!(require_absolute(Path::new("state"), "x").is_err());
        assert!(require_absolute(Path::new("./state"), "x").is_err());
        #[cfg(not(windows))]
        {
            assert!(require_absolute(Path::new("/var/lib/../tmp"), "x").is_err());
            assert!(require_absolute(Path::new("/var/lib/gameweaver-woven"), "x").is_ok());
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn linux_layout_is_absolute_and_logs_to_the_journal() {
        let paths = WovenPaths::linux_layout();
        assert_eq!(
            paths.config_file,
            Path::new("/etc/gameweaver-woven/woven.toml")
        );
        assert_eq!(paths.state_dir, Path::new("/var/lib/gameweaver-woven"));
        assert_eq!(
            paths.identity_dir(),
            Path::new("/var/lib/gameweaver-woven/identity")
        );
        assert!(paths.log_dir.is_none());
        assert!(!paths.default_servers_root.starts_with(&paths.state_dir));
    }

    #[cfg(windows)]
    #[test]
    fn windows_layout_lives_under_program_data() {
        use std::ffi::OsStr;

        let paths = WovenPaths::windows_layout(Some(OsStr::new(r"D:\Data"))).unwrap();
        assert_eq!(
            paths.config_file,
            Path::new(r"D:\Data\Gameweaver\Woven\woven.toml")
        );
        assert_eq!(
            paths.state_dir,
            Path::new(r"D:\Data\Gameweaver\Woven\state")
        );
        assert_eq!(
            paths.identity_dir(),
            Path::new(r"D:\Data\Gameweaver\Woven\state\identity")
        );
        assert_eq!(
            paths.log_dir.as_deref(),
            Some(Path::new(r"D:\Data\Gameweaver\Woven\logs"))
        );

        let fallback = WovenPaths::windows_layout(None).unwrap();
        assert_eq!(
            fallback.config_file,
            Path::new(r"C:\ProgramData\Gameweaver\Woven\woven.toml")
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_rejects_relative_unc_and_device_bases() {
        use std::ffi::OsStr;

        for bad in [
            r"ProgramData",
            r"\\server\share",
            r"\\?\C:\ProgramData",
            r"\\.\C:\x",
            r"C:relative",
            r"\rooted",
        ] {
            assert!(
                WovenPaths::windows_layout(Some(OsStr::new(bad))).is_err(),
                "{bad} was accepted"
            );
        }
        assert!(require_absolute(Path::new(r"C:\ProgramData\..\Windows"), "x").is_err());
    }

    #[test]
    fn overrides_must_be_absolute() {
        assert!(WovenPaths::resolve(Some(PathBuf::from("woven.toml")), None).is_err());
        assert!(WovenPaths::resolve(None, Some(PathBuf::from("state"))).is_err());
    }
}
