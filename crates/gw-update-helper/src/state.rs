//! The helper's own directories: the root- or SYSTEM-only work dir holding the authoritative
//! `state.json`, and the published status file the component can read but not write.
//!
//! Both are created and their ownership and permissions repaired on every start before
//! anything else. `state.json` and the status file are replaced atomically after every state
//! change, status after state, so the published copy never runs ahead of the authoritative
//! one.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use gw_common::atomic;
use gw_common::paths::Confined;
use gw_update::InstallKind;
use gw_update::records::{CachedPrevious, HelperState, Record};
use serde::{Deserialize, Serialize};

use crate::layout::Layout;
use crate::request::HelperComponent;

/// Why the helper's own state could not be prepared, read or written.
#[derive(Debug, thiserror::Error)]
pub enum StateError {
    /// File system failure.
    #[error("{context}: {source}")]
    Io {
        /// What was being done.
        context: String,
        /// Cause.
        #[source]
        source: io::Error,
    },
    /// Record failure.
    #[error("{0}")]
    Record(#[from] gw_update::records::RecordError),
    /// Confined access failure.
    #[error("{0}")]
    Fs(#[from] gw_common::paths::FsError),
    /// A directory or file has an owner or kind the helper does not accept.
    #[error("{0}")]
    Untrusted(String),
}

impl StateError {
    pub(crate) fn io(context: impl Into<String>) -> impl FnOnce(io::Error) -> Self {
        let context = context.into();
        move |source| Self::Io { context, source }
    }
}

/// Sets ownership and permissions of the helper's directories and status file. The OS
/// implementations are [`SystemSecurer`]; [`PlainSecurer`] only creates directories, for
/// tests and unprivileged runs.
pub trait Securer: Send + Sync {
    /// The state root (root 0755, or SYSTEM and Administrators).
    fn secure_root(&self, path: &Path) -> Result<(), StateError>;
    /// The work dir (root 0700, or SYSTEM and Administrators only).
    fn secure_work_dir(&self, path: &Path) -> Result<(), StateError>;
    /// The status dir (root 0755, or SYSTEM and Administrators).
    fn secure_status_dir(&self, path: &Path) -> Result<(), StateError>;
    /// The status file (root:`<component group>` 0640, or plus read for the component's
    /// service SID).
    fn secure_status_file(&self, path: &Path) -> Result<(), StateError>;
}

/// Creates directories only.
#[derive(Debug, Default, Clone, Copy)]
pub struct PlainSecurer;

impl Securer for PlainSecurer {
    fn secure_root(&self, path: &Path) -> Result<(), StateError> {
        create_dir(path)
    }

    fn secure_work_dir(&self, path: &Path) -> Result<(), StateError> {
        create_dir(path)
    }

    fn secure_status_dir(&self, path: &Path) -> Result<(), StateError> {
        create_dir(path)
    }

    fn secure_status_file(&self, _path: &Path) -> Result<(), StateError> {
        Ok(())
    }
}

fn create_dir(path: &Path) -> Result<(), StateError> {
    match fs::create_dir(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(StateError::io(format!("creating {}", path.display()))(e)),
    }
    let meta = fs::symlink_metadata(path)
        .map_err(StateError::io(format!("reading {}", path.display())))?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(StateError::Untrusted(format!(
            "{} is not a directory",
            path.display()
        )));
    }
    Ok(())
}

/// The OS securer: root ownership and modes on Linux, protected DACLs on Windows.
pub use os::SystemSecurer;

#[cfg(unix)]
mod os {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, lchown};
    use std::path::Path;

    use super::{Securer, StateError, create_dir};
    use crate::accounts;
    use crate::request::HelperComponent;

    /// Root ownership and modes.
    #[derive(Debug, Clone)]
    pub struct SystemSecurer {
        status_gid: u32,
    }

    impl SystemSecurer {
        /// Looks up the component account's primary group for the status file.
        pub fn new(component: HelperComponent) -> Result<Self, StateError> {
            let account =
                accounts::lookup_user(component.account()).map_err(StateError::Untrusted)?;
            Ok(Self {
                status_gid: account.gid,
            })
        }
    }

    fn own(path: &Path, gid: u32, mode: u32) -> Result<(), StateError> {
        let meta = fs::symlink_metadata(path)
            .map_err(StateError::io(format!("reading {}", path.display())))?;
        if meta.file_type().is_symlink() {
            return Err(StateError::Untrusted(format!(
                "{} is a link",
                path.display()
            )));
        }
        lchown(path, Some(0), Some(gid))
            .map_err(StateError::io(format!("chown {}", path.display())))?;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .map_err(StateError::io(format!("chmod {}", path.display())))
    }

    impl Securer for SystemSecurer {
        fn secure_root(&self, path: &Path) -> Result<(), StateError> {
            create_dir(path)?;
            own(path, 0, 0o755)
        }

        fn secure_work_dir(&self, path: &Path) -> Result<(), StateError> {
            create_dir(path)?;
            own(path, 0, 0o700)
        }

        fn secure_status_dir(&self, path: &Path) -> Result<(), StateError> {
            create_dir(path)?;
            own(path, 0, 0o755)
        }

        fn secure_status_file(&self, path: &Path) -> Result<(), StateError> {
            own(path, self.status_gid, 0o640)
        }
    }
}

#[cfg(windows)]
mod os {
    use std::fs::{File, OpenOptions};
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::path::Path;

    use gw_common::fs_meta::{self, FileOwner};

    use super::{Securer, StateError};
    use crate::request::HelperComponent;
    use crate::service_windows::{
        ADMINISTRATORS_SID, SYSTEM_SID, admin_dir_sddl, service_sid, status_file_sddl,
    };
    use crate::spool::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    };

    const READ_CONTROL: u32 = 0x0002_0000;
    const WRITE_DAC: u32 = 0x0004_0000;
    const WRITE_OWNER: u32 = 0x0008_0000;
    const FILE_READ_ATTRIBUTES: u32 = 0x0080;

    /// Protected DACLs: SYSTEM and Administrators, plus read on the status file for the
    /// component's service SID.
    #[derive(Debug, Clone)]
    pub struct SystemSecurer {
        component_sid: String,
        trusted: Vec<FileOwner>,
    }

    impl SystemSecurer {
        /// For `component`.
        pub fn new(component: HelperComponent) -> Result<Self, StateError> {
            let trusted = [SYSTEM_SID, ADMINISTRATORS_SID]
                .into_iter()
                .map(str::to_owned)
                .chain([service_sid("TrustedInstaller")])
                .filter_map(|sid| FileOwner::from_sid(&sid).ok())
                .collect();
            Ok(Self {
                component_sid: service_sid(component.windows_service()),
                trusted,
            })
        }

        fn secure_dir(&self, path: &Path) -> Result<(), StateError> {
            let created = match std::fs::create_dir(path) {
                Ok(()) => true,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => false,
                Err(e) => {
                    return Err(StateError::io(format!("creating {}", path.display()))(e));
                }
            };
            let handle = open_for_dacl(path, true)?;
            if !created {
                self.require_trusted_owner(&handle, path)?;
            }
            gw_common::acl::apply_sddl(&handle, &admin_dir_sddl())
                .map_err(StateError::io(format!("securing {}", path.display())))
        }

        fn require_trusted_owner(&self, handle: &File, path: &Path) -> Result<(), StateError> {
            let owner = fs_meta::owner(handle).map_err(StateError::io(format!(
                "reading the owner of {}",
                path.display()
            )))?;
            if self.trusted.contains(&owner) {
                Ok(())
            } else {
                Err(StateError::Untrusted(format!(
                    "{} already exists and is owned by {owner}, not by SYSTEM or Administrators; remove it or take ownership as an administrator",
                    path.display()
                )))
            }
        }
    }

    fn open_for_dacl(path: &Path, dir: bool) -> Result<File, StateError> {
        let mut flags = FILE_FLAG_OPEN_REPARSE_POINT;
        if dir {
            flags |= FILE_FLAG_BACKUP_SEMANTICS;
        }
        let handle = OpenOptions::new()
            .access_mode(READ_CONTROL | WRITE_DAC | WRITE_OWNER | FILE_READ_ATTRIBUTES)
            .custom_flags(flags)
            .open(path)
            .map_err(StateError::io(format!("opening {}", path.display())))?;
        let meta = handle
            .metadata()
            .map_err(StateError::io(format!("reading {}", path.display())))?;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || meta.is_dir() != dir {
            return Err(StateError::Untrusted(format!(
                "{} is a link or has the wrong type",
                path.display()
            )));
        }
        Ok(handle)
    }

    impl Securer for SystemSecurer {
        fn secure_root(&self, path: &Path) -> Result<(), StateError> {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(StateError::io(format!("creating {}", parent.display())))?;
            }
            self.secure_dir(path)
        }

        fn secure_work_dir(&self, path: &Path) -> Result<(), StateError> {
            self.secure_dir(path)
        }

        fn secure_status_dir(&self, path: &Path) -> Result<(), StateError> {
            self.secure_dir(path)
        }

        fn secure_status_file(&self, path: &Path) -> Result<(), StateError> {
            let handle = open_for_dacl(path, false)?;
            gw_common::acl::apply_sddl(&handle, &status_file_sddl(&self.component_sid))
                .map_err(StateError::io(format!("securing {}", path.display())))
        }
    }
}

/// The cached package or installer of the version that is installed now (deb, rpm, NSIS), so
/// the next update can cache it as the previous version. Private to the work dir.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledPackage {
    /// The cached file.
    #[serde(flatten)]
    pub file: CachedPrevious,
}

impl Record for InstalledPackage {
    const FILE_NAME: &'static str = "installed.json";
}

/// The SHA-256 of the last request handled, so a request left in the spool is not run twice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastRequest {
    /// Lower-case hex SHA-256 of the request file.
    pub sha256: String,
}

impl Record for LastRequest {
    const FILE_NAME: &'static str = "last-request.json";
}

/// The work dir and status file.
pub struct Store {
    work: Confined,
    status_dir: Confined,
    status_name: String,
    securer: Box<dyn Securer>,
}

impl Store {
    /// Creates and repairs the state root, the work dir and the status dir, and the status
    /// file's permissions when it exists. Runs first on every start.
    pub fn prepare(layout: &Layout, securer: Box<dyn Securer>) -> Result<Self, StateError> {
        securer.secure_root(&layout.state_root)?;
        securer.secure_work_dir(&layout.work_dir)?;
        securer.secure_status_dir(&layout.status_dir)?;
        let status = layout.status_file();
        if fs::symlink_metadata(&status).is_ok() {
            securer.secure_status_file(&status)?;
        }
        Ok(Self {
            work: Confined::open_root(&layout.work_dir)?,
            status_dir: Confined::open_root(&layout.status_dir)?,
            status_name: format!("{}.json", layout.component),
            securer,
        })
    }

    /// The work dir.
    pub fn work(&self) -> &Confined {
        &self.work
    }

    /// The work dir path.
    pub fn work_path(&self) -> &Path {
        self.work.root()
    }

    /// Reads `state.json`, or starts a fresh state. A state written for another install
    /// kind keeps its trust state but drops the cached previous version, which belongs to
    /// the old kind.
    pub fn load(
        &self,
        component: HelperComponent,
        kind: InstallKind,
    ) -> Result<HelperState, StateError> {
        let mut state = HelperState::load(&self.work)?
            .unwrap_or_else(|| HelperState::new(component.component(), kind));
        if state.component != component.component() {
            return Err(StateError::Untrusted(format!(
                "state.json in the {component} work dir is for {}",
                state.component.as_str()
            )));
        }
        if state.install_kind != kind {
            state.install_kind = kind;
            state.cached_previous = None;
            self.remove_private::<InstalledPackage>();
        }
        Ok(state)
    }

    /// Writes `state.json`, then publishes the status file and secures it.
    pub fn save(&self, state: &HelperState) -> Result<(), StateError> {
        state.store(&self.work)?;
        let bytes = serde_json::to_vec_pretty(&state.published())
            .map_err(|e| StateError::Untrusted(e.to_string()))?;
        atomic::write(&self.status_dir, &self.status_name, &bytes)?;
        let path = self.status_dir.root().join(&self.status_name);
        self.securer.secure_status_file(&path)
    }

    /// Reads a private work-dir record.
    pub fn private<R: Record>(&self) -> Result<Option<R>, StateError> {
        Ok(R::load(&self.work)?)
    }

    /// Writes a private work-dir record.
    pub fn set_private<R: Record>(&self, record: &R) -> Result<(), StateError> {
        Ok(record.store(&self.work)?)
    }

    /// Removes a private work-dir record if present.
    pub fn remove_private<R: Record>(&self) {
        let _ = self.work.remove(R::FILE_NAME);
    }

    /// Replaces `rel` in the work dir with a new empty directory and returns its path.
    pub fn fresh_dir(&self, rel: &str) -> Result<PathBuf, StateError> {
        if self.work.kind(rel)?.is_some() {
            self.work.remove(rel)?;
        }
        self.work.create_dir_all(rel)?;
        Ok(self.work.resolve(rel)?)
    }
}
