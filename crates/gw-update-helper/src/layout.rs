//! Where the helper keeps its state, where the component's spool and binaries are, and the
//! root-owned `install-kind` file.
//!
//! | | Linux | Windows |
//! | --- | --- | --- |
//! | state root | `/var/lib/gameweaver-update/` (root, 0755) | `%ProgramData%\Gameweaver\UpdateHelper\` (SYSTEM and Administrators) |
//! | work dir | `<root>/<component>/` (root, 0700) | `<root>\<component>\` (SYSTEM and Administrators) |
//! | status | `<root>/status/<component>.json` (root:`<component group>`, 0640) | `<root>\status\<component>.json` (+ read for the component's service SID) |
//! | spool | `/var/lib/gameweaver/updates/`, `/var/lib/gameweaver-woven/updates/` | `%ProgramData%\Gameweaver\<Component>\updates\` |

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use gw_common::fs_meta::{self, EntryKind, FileOwner};
use gw_update::{InstallKind, Target};

use crate::request::{HelperComponent, Refusal};

/// A component file replaced on tarball and zip installs: where it is installed and where it
/// sits in the release archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinarySlot {
    /// Installed path.
    pub installed: PathBuf,
    /// `/`-separated path inside the archive, below its single top-level dir if it has one.
    pub archive: String,
}

/// The install, per kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallLayout {
    /// Files swapped on tarball and zip installs.
    pub binaries: Vec<BinarySlot>,
    /// The server's `woven-bundle` dir (installed path, archive path) on tarball and zip.
    pub bundle: Option<(PathBuf, String)>,
    /// The binary whose `version` subcommand reports the installed version.
    pub version_binary: PathBuf,
    /// Windows: `<install>\UpdateHelper\bin`, holding one dir per helper version.
    pub helper_versions: Option<PathBuf>,
    /// Windows zip: the helper exe inside the archive.
    pub helper_in_archive: Option<String>,
}

/// Every path the helper uses for one component.
#[derive(Debug, Clone)]
pub struct Layout {
    /// The component.
    pub component: HelperComponent,
    /// Parent of the work dirs and the status dir.
    pub state_root: PathBuf,
    /// The component's work dir.
    pub work_dir: PathBuf,
    /// The status dir.
    pub status_dir: PathBuf,
    /// The spool dir.
    pub spool_dir: PathBuf,
    /// Candidate `install-kind` files; exactly one must exist.
    pub install_kind_files: Vec<PathBuf>,
}

impl Layout {
    /// Paths under `state_root` for tests and the platform defaults.
    pub fn new(
        component: HelperComponent,
        state_root: PathBuf,
        spool_dir: PathBuf,
        install_kind_files: Vec<PathBuf>,
    ) -> Self {
        Self {
            component,
            work_dir: state_root.join(component.as_str()),
            status_dir: state_root.join("status"),
            state_root,
            spool_dir,
            install_kind_files,
        }
    }

    /// The published status file.
    pub fn status_file(&self) -> PathBuf {
        self.status_dir.join(format!("{}.json", self.component))
    }

    /// The platform's paths for `component`.
    #[cfg(unix)]
    pub fn platform_default(component: HelperComponent) -> Self {
        let spool = match component {
            HelperComponent::Server => "/var/lib/gameweaver/updates",
            HelperComponent::Woven => "/var/lib/gameweaver-woven/updates",
        };
        Self::new(
            component,
            PathBuf::from("/var/lib/gameweaver-update"),
            PathBuf::from(spool),
            vec![
                PathBuf::from("/opt/gameweaver/install-kind"),
                PathBuf::from("/usr/lib/gameweaver/install-kind"),
            ],
        )
    }

    /// The platform's paths for `component`.
    #[cfg(windows)]
    pub fn platform_default(component: HelperComponent) -> Self {
        let data = program_data().join("Gameweaver");
        Self::new(
            component,
            data.join("UpdateHelper"),
            data.join(component.windows_dir()).join("updates"),
            vec![windows_install_dir(component).join("install-kind")],
        )
    }
}

/// `%ProgramData%`, falling back to `C:\ProgramData`.
#[cfg(windows)]
pub fn program_data() -> PathBuf {
    std::env::var_os("ProgramData").map_or_else(|| PathBuf::from(r"C:\ProgramData"), PathBuf::from)
}

/// `%ProgramFiles%\Gameweaver\<Component>`.
#[cfg(windows)]
pub fn windows_install_dir(component: HelperComponent) -> PathBuf {
    std::env::var_os("ProgramFiles")
        .map_or_else(|| PathBuf::from(r"C:\Program Files"), PathBuf::from)
        .join("Gameweaver")
        .join(component.windows_dir())
}

/// The install layout of `component` installed as `kind` under `root` (`/` on Linux, the
/// component's install dir on Windows).
pub fn install_layout(component: HelperComponent, kind: InstallKind, root: &Path) -> InstallLayout {
    let bin = component.binary();
    match kind {
        InstallKind::Tarball => {
            let opt = root.join("opt").join("gameweaver");
            let mut binaries = vec![BinarySlot {
                installed: opt.join("bin").join(bin),
                archive: format!("bin/{bin}"),
            }];
            if component == HelperComponent::Woven {
                binaries.push(BinarySlot {
                    installed: opt.join("libexec").join("gw-shim"),
                    archive: "libexec/gw-shim".into(),
                });
            }
            binaries.push(BinarySlot {
                installed: opt.join("libexec").join("gw-update-helper"),
                archive: "libexec/gw-update-helper".into(),
            });
            InstallLayout {
                version_binary: opt.join("bin").join(bin),
                bundle: (component == HelperComponent::Server).then(|| {
                    (
                        opt.join("share").join("woven-bundle"),
                        "share/woven-bundle".to_owned(),
                    )
                }),
                binaries,
                helper_versions: None,
                helper_in_archive: None,
            }
        }
        InstallKind::Deb | InstallKind::Rpm => InstallLayout {
            binaries: Vec::new(),
            bundle: None,
            version_binary: root.join("usr").join("bin").join(bin),
            helper_versions: None,
            helper_in_archive: None,
        },
        InstallKind::Zip | InstallKind::Nsis => {
            let exe = format!("{bin}.exe");
            let mut binaries = Vec::new();
            if kind == InstallKind::Zip {
                binaries.push(BinarySlot {
                    installed: root.join(&exe),
                    archive: exe.clone(),
                });
                if component == HelperComponent::Woven {
                    binaries.push(BinarySlot {
                        installed: root.join("gw-shim.exe"),
                        archive: "gw-shim.exe".into(),
                    });
                }
            }
            InstallLayout {
                binaries,
                bundle: (kind == InstallKind::Zip && component == HelperComponent::Server)
                    .then(|| (root.join("woven-bundle"), "woven-bundle".to_owned())),
                version_binary: root.join(&exe),
                helper_versions: Some(root.join("UpdateHelper").join("bin")),
                helper_in_archive: (kind == InstallKind::Zip)
                    .then(|| "gw-update-helper.exe".to_owned()),
            }
        }
    }
}

/// Whether `kind` is installed on the OS family of `target`.
pub fn kind_matches_target(kind: InstallKind, target: Target) -> bool {
    let windows_kind = matches!(kind, InstallKind::Zip | InstallKind::Nsis);
    windows_kind == target.triple().contains("-windows-")
}

/// The target this helper was built for, if it is a release target.
pub fn compiled_target() -> Option<Target> {
    Target::from_triple(env!("GW_TARGET")).or_else(|| {
        // Development builds on glibc map to the musl release target of the same arch.
        let triple = env!("GW_TARGET").replace("-linux-gnu", "-linux-musl");
        Target::from_triple(&triple)
    })
}

/// Accounts trusted to own the `install-kind` file: root on Linux; `SYSTEM`, Administrators
/// and `TrustedInstaller` on Windows. The server and Woven read the file with these.
pub fn trusted_owners() -> Vec<FileOwner> {
    #[cfg(unix)]
    {
        vec![FileOwner::from_uid(0)]
    }
    #[cfg(windows)]
    {
        use crate::service_windows::{ADMINISTRATORS_SID, SYSTEM_SID, service_sid};
        [
            SYSTEM_SID.to_owned(),
            ADMINISTRATORS_SID.to_owned(),
            service_sid("TrustedInstaller"),
        ]
        .iter()
        .filter_map(|sid| FileOwner::from_sid(sid).ok())
        .collect()
    }
    #[cfg(not(any(unix, windows)))]
    {
        Vec::new()
    }
}

/// Reads the root-owned `install-kind` file: exactly one candidate must exist, be a regular
/// file that is not a link, owned by one of `trusted_owners`, and (Linux) not writable by
/// group or others. The kind is never taken from a request.
pub fn read_install_kind(
    candidates: &[PathBuf],
    trusted_owners: &[FileOwner],
) -> Result<InstallKind, Refusal> {
    let mut found = None;
    for path in candidates {
        match std::fs::symlink_metadata(path) {
            Ok(_) if found.is_some() => {
                return Err(Refusal::new(
                    "more than one install-kind file exists; the install kind is ambiguous",
                ));
            }
            Ok(_) => found = Some(path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(Refusal::new(format!("{}: {e}", path.display()))),
        }
    }
    let path = found.ok_or_else(|| {
        Refusal::new("no install-kind file: this install is not managed by an installer")
    })?;
    let file =
        open_no_follow(path).map_err(|e| Refusal::new(format!("{}: {e}", path.display())))?;
    let info = fs_meta::handle_info(&file).map_err(|e| Refusal::new(e.to_string()))?;
    if info.kind != EntryKind::File || info.links != 1 || info.len > 64 {
        return Err(Refusal::new(format!(
            "{} is not a small regular file",
            path.display()
        )));
    }
    let owner = fs_meta::owner(&file).map_err(|e| Refusal::new(e.to_string()))?;
    if !trusted_owners.contains(&owner) {
        return Err(Refusal::new(format!(
            "{} is not owned by an administrator account",
            path.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let mode = file
            .metadata()
            .map_err(|e| Refusal::new(e.to_string()))?
            .mode();
        if mode & 0o022 != 0 {
            return Err(Refusal::new(format!(
                "{} is writable by group or others",
                path.display()
            )));
        }
    }
    let mut text = String::new();
    file.take(64)
        .read_to_string(&mut text)
        .map_err(|e| Refusal::new(e.to_string()))?;
    InstallKind::parse(text.trim())
        .ok_or_else(|| Refusal::new(format!("{} names no known install kind", path.display())))
}

fn open_no_follow(path: &Path) -> std::io::Result<File> {
    let mut options = std::fs::OpenOptions::new();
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
    options.open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tarball_server_swaps_binary_helper_and_bundle() {
        let layout = install_layout(
            HelperComponent::Server,
            InstallKind::Tarball,
            Path::new("/"),
        );
        let archive: Vec<_> = layout.binaries.iter().map(|b| b.archive.as_str()).collect();
        assert_eq!(archive, ["bin/gw-server", "libexec/gw-update-helper"]);
        assert_eq!(
            layout.bundle,
            Some((
                PathBuf::from("/opt/gameweaver/share/woven-bundle"),
                "share/woven-bundle".to_owned()
            ))
        );
        let woven = install_layout(HelperComponent::Woven, InstallKind::Tarball, Path::new("/"));
        assert!(woven.bundle.is_none());
        assert!(
            woven
                .binaries
                .iter()
                .any(|b| b.archive == "libexec/gw-shim")
        );
    }

    #[test]
    fn packages_swap_nothing() {
        for kind in [InstallKind::Deb, InstallKind::Rpm] {
            let layout = install_layout(HelperComponent::Server, kind, Path::new("/"));
            assert!(layout.binaries.is_empty() && layout.bundle.is_none());
            assert_eq!(layout.version_binary, Path::new("/usr/bin/gw-server"));
        }
        let nsis = install_layout(HelperComponent::Server, InstallKind::Nsis, Path::new("/pf"));
        assert!(nsis.binaries.is_empty() && nsis.bundle.is_none());
        assert!(nsis.helper_in_archive.is_none());
    }

    #[test]
    fn kinds_match_their_os() {
        let linux = Target::from_triple("x86_64-unknown-linux-musl").unwrap();
        let windows = Target::from_triple("x86_64-pc-windows-msvc").unwrap();
        assert!(kind_matches_target(InstallKind::Tarball, linux));
        assert!(kind_matches_target(InstallKind::Zip, windows));
        assert!(!kind_matches_target(InstallKind::Nsis, linux));
        assert!(!kind_matches_target(InstallKind::Deb, windows));
    }
}
