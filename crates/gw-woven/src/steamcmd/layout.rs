//! Where `SteamCMD` and its files live on a host (ADR 0002 and ADR 0003).
//!
//! | | Linux | Windows |
//! | --- | --- | --- |
//! | One home per Steam login (`anonymous` or the account id), `SteamCMD` installed in it | `/var/lib/gameweaver-steam/<login>`, 0700, `gameweaver-steam` | `<Woven>\steam\<login>`, `gameweaver-steam` modify |
//! | Runscripts | `/var/lib/gameweaver-steam/runscripts`, Woven's, group `gameweaver-steam`, 2750 | `<Woven>\state\steam-runscripts`, `gameweaver-steam` read |
//! | Copies of the Steam client library for games | `/var/lib/gameweaver-steam/client`, 0755, `gameweaver-steam` | - |
//! | The downloaded `SteamCMD` archive | `/var/lib/gameweaver-steam/steamcmd`, Woven's, group `gameweaver-steam`, 2750 | `<Woven>\state\steamcmd` |
//!
//! The game account has no access to any of them; the unit of a game hides the whole folder. Each login keeps its own `SteamCMD` copy,
//! because `SteamCMD` stores its sentry files and cached logins next to its binary.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::runtime::isolation::{
    IsolationConfig, LINUX_STEAM_ROOT, STEAM_INSTALL_DIR_ENV, TaskSpec,
};

/// Where `SteamCMD` is downloaded from on this OS.
#[cfg(unix)]
pub const DOWNLOAD_URL: &str =
    "https://steamcdn-a.akamaihd.net/client/installer/steamcmd_linux.tar.gz";
/// Where `SteamCMD` is downloaded from on this OS.
#[cfg(windows)]
pub const DOWNLOAD_URL: &str = "https://steamcdn-a.akamaihd.net/client/installer/steamcmd.zip";
/// The only host the download may touch.
pub const DOWNLOAD_HOST: &str = "steamcdn-a.akamaihd.net";

/// The paths of the `SteamCMD` account's files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteamLayout {
    /// Parent of the per-login homes.
    pub root: PathBuf,
    /// Runscripts, written by Woven and read by the `SteamCMD` account.
    pub runscripts: PathBuf,
    /// The verified `SteamCMD` archive.
    pub archive_dir: PathBuf,
}

impl SteamLayout {
    /// Name of the downloaded archive.
    #[cfg(unix)]
    pub const ARCHIVE: &'static str = "steamcmd_linux.tar.gz";
    /// Name of the downloaded archive.
    #[cfg(windows)]
    pub const ARCHIVE: &'static str = "steamcmd.zip";
    /// The program in a home that runs `SteamCMD`.
    #[cfg(unix)]
    pub const PROGRAM: &'static str = "steamcmd.sh";
    /// The program in a home that runs `SteamCMD`.
    #[cfg(windows)]
    pub const PROGRAM: &'static str = "steamcmd.exe";

    /// Folder next to the homes with the Steam client libraries of the last run ([`super::client`]).
    pub const CLIENT: &'static str = "client";

    /// The packaged layout of this host.
    #[cfg(unix)]
    pub fn for_host(_config: &IsolationConfig) -> Self {
        let root = PathBuf::from(LINUX_STEAM_ROOT);
        Self {
            runscripts: root.join("runscripts"),
            archive_dir: root.join("steamcmd"),
            root,
        }
    }

    /// The packaged layout of this host.
    #[cfg(windows)]
    pub fn for_host(config: &IsolationConfig) -> Self {
        let _ = LINUX_STEAM_ROOT;
        Self {
            root: config.woven_root.join("steam"),
            runscripts: config.state_dir.join("steam-runscripts"),
            archive_dir: config.state_dir.join("steamcmd"),
        }
    }

    /// A layout below `base`, for tests and development runs.
    pub fn under(base: &Path) -> Self {
        Self {
            root: base.join("steam"),
            runscripts: base.join("runscripts"),
            archive_dir: base.join("steamcmd"),
        }
    }

    /// The home of login `name` (`anonymous` or an account id).
    pub fn home(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    /// The `SteamCMD` program in the home of `name`.
    pub fn program(&self, name: &str) -> PathBuf {
        self.home(name).join(Self::PROGRAM)
    }

    /// The downloaded archive.
    pub fn archive_path(&self) -> PathBuf {
        self.archive_dir.join(Self::ARCHIVE)
    }

    /// The task that runs the runscript `runscript` with the `SteamCMD` of login `home`:
    /// `HOME` is the login's home and the arguments name only the runscript, never a
    /// credential. On Linux the `gw-steam@` unit accepts nothing else.
    pub fn task_spec(&self, home: &str, runscript: &Path, install_dir: &Path) -> TaskSpec {
        let home_dir = self.home(home);
        let mut task = TaskSpec::new(self.program(home), &home_dir);
        task.args = vec![
            "+runscript".to_owned(),
            runscript.to_string_lossy().into_owned(),
        ];
        task.stdin = true;
        task.env = task_env(&home_dir);
        task.env.insert(
            STEAM_INSTALL_DIR_ENV.to_owned(),
            install_dir.to_string_lossy().into_owned(),
        );
        task
    }
}

#[cfg(unix)]
fn task_env(home: &Path) -> BTreeMap<String, String> {
    BTreeMap::from([("HOME".to_owned(), home.to_string_lossy().into_owned())])
}

#[cfg(windows)]
fn task_env(home: &Path) -> BTreeMap<String, String> {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_owned());
    let home_text = home.to_string_lossy().into_owned();
    let temp = home.join("temp").to_string_lossy().into_owned();
    BTreeMap::from([
        ("HOME".to_owned(), home_text.clone()),
        ("USERPROFILE".to_owned(), home_text),
        ("TEMP".to_owned(), temp.clone()),
        ("TMP".to_owned(), temp),
        ("PATH".to_owned(), format!(r"{root}\System32;{root}")),
        ("SystemDrive".to_owned(), root.chars().take(2).collect()),
        ("windir".to_owned(), root.clone()),
        ("SystemRoot".to_owned(), root),
    ])
}

/// Whether `name` may name a login home: `anonymous` or a lowercase hyphenated UUID.
pub fn valid_home_name(name: &str) -> bool {
    name == "anonymous"
        || uuid::Uuid::parse_str(name).is_ok_and(|id| id.as_hyphenated().to_string() == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_task_names_the_home_and_the_runscript_only() {
        let layout = SteamLayout::under(Path::new("/base"));
        let script = layout.runscripts.join("a.txt");
        let task = layout.task_spec("anonymous", &script, Path::new("/srv/x"));
        assert_eq!(task.program, layout.program("anonymous"));
        assert_eq!(task.cwd, layout.home("anonymous"));
        assert_eq!(
            task.args,
            [
                "+runscript".to_owned(),
                script.to_string_lossy().into_owned()
            ]
        );
        assert_eq!(
            task.env.get("HOME").map(String::as_str),
            Some(layout.home("anonymous").to_string_lossy().as_ref())
        );
        assert!(task.stdin);
    }

    #[test]
    fn home_names_are_anonymous_or_canonical_uuids() {
        assert!(valid_home_name("anonymous"));
        assert!(valid_home_name("67e55044-10b1-426f-9247-bb680e5fe0c8"));
        for bad in [
            "",
            "..",
            "Anonymous",
            "67E55044-10B1-426F-9247-BB680E5FE0C8",
            "a/b",
        ] {
            assert!(!valid_home_name(bad), "{bad}");
        }
    }
}
