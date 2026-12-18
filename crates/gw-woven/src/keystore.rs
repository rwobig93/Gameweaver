//! Client identity files in `state/identity/`: the private key, the certificate and the CA
//! bundle.
//!
//! Files are written so that only Woven's account can read them: mode 0600 owned by the Woven
//! user on Unix; on Windows a protected DACL for Woven's service SID plus SYSTEM and
//! Administrators. Every read re-checks the protection on the opened file and refuses a file
//! that others can read.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use zeroize::Zeroizing;

use crate::logging::Sensitive;

/// A file in the identity directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityFile {
    /// PEM private key; never leaves the host.
    ClientKey,
    /// PEM client certificate issued by the server CA.
    ClientCert,
    /// PEM CA bundle trusted for the server connection.
    CaBundle,
    /// Raw key that seals the secrets kept in the local databases.
    LocalKey,
}

impl IdentityFile {
    /// Every identity file.
    pub const ALL: [Self; 4] = [
        Self::ClientKey,
        Self::ClientCert,
        Self::CaBundle,
        Self::LocalKey,
    ];

    /// File name inside the identity directory.
    pub fn file_name(self) -> &'static str {
        match self {
            Self::ClientKey => "client.key",
            Self::ClientCert => "client.crt",
            Self::CaBundle => "ca.pem",
            Self::LocalKey => "local.key",
        }
    }
}

/// Failure to read, write or trust an identity file.
#[derive(Debug, thiserror::Error)]
pub enum KeystoreError {
    /// An I/O call failed.
    #[error("cannot access {}: {source}", path.display())]
    Io {
        /// The file or directory.
        path: PathBuf,
        /// The underlying error.
        source: io::Error,
    },
    /// The file or directory can be read or changed by someone other than Woven.
    #[error("{} is not protected: {reason}; Woven refuses to use it", path.display())]
    Insecure {
        /// The file or directory.
        path: PathBuf,
        /// What is wrong with its protection.
        reason: String,
    },
}

/// Whether the host holds a client identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeystoreStatus {
    /// No client key; `gw-woven enroll` has not run.
    NotEnrolled,
    /// The client key exists, is protected and readable.
    Enrolled,
}

/// Whose account the identity files are written for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Principal {
    /// The Woven service account (`NT SERVICE\GameweaverWoven` on Windows, the process user on
    /// Unix, where the service runs as `gameweaver-woven`).
    WovenService,
    /// The user running this process; for development runs against a private state dir.
    CurrentUser,
}

/// Secret file contents, wiped from memory on drop and redacted in output.
pub type SecretBytes = Sensitive<Zeroizing<Vec<u8>>>;

/// The identity directory and its access policy.
#[derive(Debug)]
pub struct Keystore {
    dir: PathBuf,
    policy: platform::Policy,
}

impl Keystore {
    /// Keystore for `dir`, writing files readable by `principal`.
    pub fn new(dir: PathBuf, principal: Principal) -> Result<Self, KeystoreError> {
        let policy = platform::Policy::new(principal).map_err(|source| KeystoreError::Io {
            path: dir.clone(),
            source,
        })?;
        Ok(Self { dir, policy })
    }

    /// The identity directory.
    #[cfg_attr(not(test), allow(dead_code, reason = "used by enrolment"))]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Path of `file` inside the identity directory.
    pub fn path(&self, file: IdentityFile) -> PathBuf {
        self.dir.join(file.file_name())
    }

    /// Check the directory and every identity file present, and read the key to prove it is
    /// usable. An insecure file is an error, never a warning.
    pub fn status(&self) -> Result<KeystoreStatus, KeystoreError> {
        match std::fs::symlink_metadata(&self.dir) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(KeystoreStatus::NotEnrolled);
            }
            Err(source) => {
                return Err(KeystoreError::Io {
                    path: self.dir.clone(),
                    source,
                });
            }
            Ok(_) => self.policy.check_dir(&self.dir)?,
        }
        let mut enrolled = false;
        for file in IdentityFile::ALL {
            if self.read(file)?.is_some() && file == IdentityFile::ClientKey {
                enrolled = true;
            }
        }
        Ok(if enrolled {
            KeystoreStatus::Enrolled
        } else {
            KeystoreStatus::NotEnrolled
        })
    }

    /// Read `file` after checking its protection on the opened handle; `None` when it does not
    /// exist.
    pub fn read(&self, file: IdentityFile) -> Result<Option<SecretBytes>, KeystoreError> {
        let path = self.path(file);
        let mut handle = match self.policy.open_checked(&path) {
            Ok(handle) => handle,
            Err(KeystoreError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let mut bytes = Zeroizing::new(Vec::new());
        handle
            .read_to_end(&mut bytes)
            .map_err(|source| KeystoreError::Io {
                path: path.clone(),
                source,
            })?;
        Ok(Some(Sensitive::new(bytes)))
    }

    /// Make sure `path` exists as a protected file and verify its protection on the opened
    /// handle; the parent directory is created when missing. For files another library opens
    /// afterwards (the databases), so they never exist with default permissions.
    #[cfg_attr(not(test), allow(dead_code, reason = "used by the state store"))]
    pub fn prepare_file(&self, path: &Path) -> Result<(), KeystoreError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(io_at(parent))?;
        }
        match self.policy.create_protected(path) {
            Ok(handle) => {
                handle.sync_all().map_err(io_at(path))?;
            }
            Err(KeystoreError::Io { source, .. })
                if source.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        drop(self.policy.open_checked(path)?);
        Ok(())
    }

    /// Replace `file` atomically with `contents`, protected for the principal.
    #[cfg_attr(not(test), allow(dead_code, reason = "used by enrolment"))]
    pub fn write(&self, file: IdentityFile, contents: &[u8]) -> Result<(), KeystoreError> {
        self.policy.ensure_dir(&self.dir)?;
        let target = self.path(file);
        let temp = self.dir.join(format!(
            ".{}.tmp-{}-{}",
            file.file_name(),
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let io_error = |path: &Path| {
            let path = path.to_path_buf();
            move |source| KeystoreError::Io { path, source }
        };
        let result = (|| {
            let mut handle = self.policy.create_protected(&temp)?;
            handle.write_all(contents).map_err(io_error(&temp))?;
            handle.sync_all().map_err(io_error(&temp))?;
            drop(handle);
            std::fs::rename(&temp, &target).map_err(io_error(&target))?;
            platform::sync_dir(&self.dir).map_err(io_error(&self.dir))
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        result
    }
}

#[cfg_attr(not(test), allow(dead_code, reason = "used by enrolment"))]
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn io_at(path: &Path) -> impl FnOnce(io::Error) -> KeystoreError + '_ {
    move |source| KeystoreError::Io {
        path: path.to_path_buf(),
        source,
    }
}

fn insecure(path: &Path, reason: impl Into<String>) -> KeystoreError {
    KeystoreError::Insecure {
        path: path.to_path_buf(),
        reason: reason.into(),
    }
}

#[cfg(unix)]
mod platform {
    use std::fs::{DirBuilder, File, OpenOptions};
    use std::io;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
    use std::path::Path;

    use rustix::fs::OFlags;

    use super::{KeystoreError, Principal, insecure, io_at};

    /// The process user owns every identity file; nobody else may have any access.
    #[derive(Debug)]
    pub struct Policy {
        uid: u32,
    }

    impl Policy {
        // Fallible on Windows, where the current user SID is looked up.
        #[allow(clippy::unnecessary_wraps)]
        pub fn new(_principal: Principal) -> io::Result<Self> {
            Ok(Self {
                uid: rustix::process::geteuid().as_raw(),
            })
        }

        pub fn check_dir(&self, dir: &Path) -> Result<(), KeystoreError> {
            let meta = std::fs::symlink_metadata(dir).map_err(io_at(dir))?;
            if !meta.is_dir() {
                return Err(insecure(dir, "it is not a directory"));
            }
            check_mode(meta.mode(), meta.uid(), self.uid, 0o700).map_err(|r| insecure(dir, r))
        }

        pub fn open_checked(&self, path: &Path) -> Result<File, KeystoreError> {
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(nofollow())
                .open(path)
                .map_err(|source| {
                    if source.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) {
                        insecure(path, "it is a symbolic link")
                    } else {
                        io_at(path)(source)
                    }
                })?;
            let meta = file.metadata().map_err(io_at(path))?;
            if !meta.is_file() {
                return Err(insecure(path, "it is not a regular file"));
            }
            check_mode(meta.mode(), meta.uid(), self.uid, 0o600).map_err(|r| insecure(path, r))?;
            Ok(file)
        }
    }

    #[cfg_attr(not(test), allow(dead_code, reason = "used by enrolment"))]
    impl Policy {
        pub fn ensure_dir(&self, dir: &Path) -> Result<(), KeystoreError> {
            match DirBuilder::new().mode(0o700).create(dir) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(source) => return Err(io_at(dir)(source)),
            }
            self.check_dir(dir)
        }

        #[allow(clippy::unused_self)]
        pub fn create_protected(&self, path: &Path) -> Result<File, KeystoreError> {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(nofollow())
                .open(path)
                .map_err(io_at(path))
        }
    }

    fn nofollow() -> i32 {
        i32::try_from(OFlags::NOFOLLOW.bits()).unwrap_or(0)
    }

    #[cfg_attr(not(test), allow(dead_code, reason = "used by enrolment"))]
    pub fn sync_dir(dir: &Path) -> io::Result<()> {
        File::open(dir)?.sync_all()
    }

    /// Reject files not owned by `uid` or with any group or other permission bit.
    pub fn check_mode(mode: u32, owner: u32, uid: u32, expected: u32) -> Result<(), String> {
        if owner != uid {
            return Err(format!(
                "it is owned by uid {owner}, not by Woven's uid {uid}"
            ));
        }
        if mode & 0o077 != 0 {
            return Err(format!(
                "its mode is {:04o}; group and others must have no access (expected {expected:04o})",
                mode & 0o7777
            ));
        }
        Ok(())
    }
}

#[cfg(windows)]
mod platform {
    use std::fs::File;
    use std::io;
    use std::path::Path;

    use super::windows_acl::{self, AccessSet, SecurityAccess};
    use super::{KeystoreError, Principal, insecure, io_at};

    /// SYSTEM, Administrators and the principal get full control; nothing is inherited.
    #[derive(Debug)]
    pub struct Policy {
        #[cfg_attr(not(test), allow(dead_code, reason = "used by enrolment"))]
        grant: String,
        allowed: AccessSet,
    }

    impl Policy {
        pub fn new(principal: Principal) -> io::Result<Self> {
            let service = windows_acl::woven_service_sid();
            let current = crate::keystore_windows_ffi::current_user_sid()?;
            let grant = match principal {
                Principal::WovenService => service.clone(),
                Principal::CurrentUser => current.clone(),
            };
            Ok(Self {
                grant,
                allowed: AccessSet::new([service, current]),
            })
        }

        pub fn check_dir(&self, dir: &Path) -> Result<(), KeystoreError> {
            let handle = windows_acl::open_dir(dir, SecurityAccess::Read).map_err(io_at(dir))?;
            windows_acl::check(&handle, &self.allowed).map_err(|r| insecure(dir, r))
        }

        pub fn open_checked(&self, path: &Path) -> Result<File, KeystoreError> {
            let file = windows_acl::open_file(path).map_err(io_at(path))?;
            windows_acl::check(&file, &self.allowed).map_err(|r| insecure(path, r))?;
            Ok(file)
        }
    }

    #[cfg_attr(not(test), allow(dead_code, reason = "used by enrolment"))]
    impl Policy {
        pub fn ensure_dir(&self, dir: &Path) -> Result<(), KeystoreError> {
            match std::fs::create_dir(dir) {
                Ok(()) => {
                    let handle =
                        windows_acl::open_dir(dir, SecurityAccess::Dacl).map_err(io_at(dir))?;
                    crate::keystore_windows_ffi::apply(
                        &handle,
                        &windows_acl::dir_sddl(&self.grant),
                    )
                    .map_err(io_at(dir))?;
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(source) => return Err(io_at(dir)(source)),
            }
            self.check_dir(dir)
        }

        pub fn create_protected(&self, path: &Path) -> Result<File, KeystoreError> {
            let file = windows_acl::create_file(path).map_err(io_at(path))?;
            crate::keystore_windows_ffi::apply(&file, &windows_acl::file_sddl(&self.grant))
                .map_err(io_at(path))?;
            Ok(file)
        }
    }

    /// NTFS persists directory entries without an explicit directory flush.
    #[allow(clippy::unnecessary_wraps)]
    #[cfg_attr(not(test), allow(dead_code, reason = "used by enrolment"))]
    pub fn sync_dir(_dir: &Path) -> io::Result<()> {
        Ok(())
    }
}

/// Windows security descriptor policy shared by the keystore and `service install`. All FFI
/// goes through [`crate::keystore_windows_ffi`].
#[cfg(windows)]
pub mod windows_acl {
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::path::Path;

    use sha1::{Digest, Sha1};
    use windows_sys::Win32::Foundation::GENERIC_WRITE;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, FILE_SHARE_READ, READ_CONTROL, WRITE_DAC, WRITE_OWNER,
    };

    use crate::keystore_windows_ffi::{self, AceKind, SecurityInfo};
    use crate::service::SERVICE_NAME;

    /// `NT AUTHORITY\SYSTEM`.
    pub const SYSTEM_SID: &str = "S-1-5-18";
    /// `BUILTIN\Administrators`.
    pub const ADMINISTRATORS_SID: &str = "S-1-5-32-544";

    /// SIDs that may own or be granted access to a protected object: SYSTEM, Administrators
    /// and the extra SIDs given.
    #[derive(Debug, Clone)]
    pub struct AccessSet(Vec<String>);

    impl AccessSet {
        /// SYSTEM, Administrators and `extra`.
        pub fn new(extra: impl IntoIterator<Item = String>) -> Self {
            let mut sids = vec![SYSTEM_SID.to_owned(), ADMINISTRATORS_SID.to_owned()];
            for sid in extra {
                if !sids.contains(&sid) {
                    sids.push(sid);
                }
            }
            Self(sids)
        }

        /// Whether `sid` is in the set.
        pub fn contains(&self, sid: &str) -> bool {
            self.0.iter().any(|s| s.eq_ignore_ascii_case(sid))
        }
    }

    /// SID of the virtual account `NT SERVICE\<name>`: `S-1-5-80-` followed by the SHA-1 of the
    /// upper-cased UTF-16LE service name as five little-endian `u32`s. It is fixed before the
    /// service exists, so ACLs can name it ahead of `service install`.
    pub fn service_sid(name: &str) -> String {
        let bytes: Vec<u8> = name
            .to_uppercase()
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let digest = Sha1::digest(&bytes);
        let parts: Vec<String> = digest
            .as_chunks::<4>()
            .0
            .iter()
            .map(|chunk| u32::from_le_bytes(*chunk).to_string())
            .collect();
        format!("S-1-5-80-{}", parts.join("-"))
    }

    /// The SID of `NT SERVICE\GameweaverWoven`.
    pub fn woven_service_sid() -> String {
        service_sid(SERVICE_NAME)
    }

    /// Protected DACL for a directory: SYSTEM, Administrators and `grant` get full control,
    /// inherited by new children.
    #[cfg_attr(not(test), allow(dead_code, reason = "used by enrolment"))]
    pub fn dir_sddl(grant: &str) -> String {
        format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{grant})")
    }

    /// Protected DACL for a file: SYSTEM, Administrators and `grant` get full control.
    #[cfg_attr(not(test), allow(dead_code, reason = "used by enrolment"))]
    pub fn file_sddl(grant: &str) -> String {
        format!("D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;{grant})")
    }

    /// What a handle opened for security work may do.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum SecurityAccess {
        /// Read owner and DACL.
        Read,
        /// Also replace the DACL.
        #[cfg_attr(not(test), allow(dead_code, reason = "used by enrolment"))]
        Dacl,
        /// Also replace the DACL and the owner.
        DaclAndOwner,
    }

    /// Open a file or directory for its security descriptor, without following a reparse
    /// point.
    pub fn open_object(path: &Path, access: SecurityAccess) -> io::Result<File> {
        let mask = match access {
            SecurityAccess::Read => READ_CONTROL | FILE_READ_ATTRIBUTES,
            SecurityAccess::Dacl => READ_CONTROL | FILE_READ_ATTRIBUTES | WRITE_DAC,
            SecurityAccess::DaclAndOwner => {
                READ_CONTROL | FILE_READ_ATTRIBUTES | WRITE_DAC | WRITE_OWNER
            }
        };
        let object = OpenOptions::new()
            .access_mode(mask)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        reject_reparse_point(&object)?;
        Ok(object)
    }

    /// [`open_object`] for a path that must be a directory.
    pub fn open_dir(path: &Path, access: SecurityAccess) -> io::Result<File> {
        let dir = open_object(path, access)?;
        if !dir.metadata()?.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "expected a directory",
            ));
        }
        Ok(dir)
    }

    /// Open a file for reading its contents and security, without following a reparse point.
    pub fn open_file(path: &Path) -> io::Result<File> {
        let file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        reject_reparse_point(&file)?;
        Ok(file)
    }

    /// Create a new file whose DACL the caller sets before writing.
    #[cfg_attr(not(test), allow(dead_code, reason = "used by enrolment"))]
    pub fn create_file(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .access_mode(GENERIC_WRITE | WRITE_DAC | READ_CONTROL)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
    }

    fn reject_reparse_point(file: &File) -> io::Result<()> {
        if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "it is a link or junction (reparse point)",
            ));
        }
        Ok(())
    }

    /// Check the object behind `file` against `allowed`.
    pub fn check(file: &File, allowed: &AccessSet) -> Result<(), String> {
        let info = keystore_windows_ffi::query(file)
            .map_err(|e| format!("cannot read its access list: {e}"))?;
        check_descriptor(&info, allowed)
    }

    /// The owner and every allow entry must be in `allowed`; the DACL must be present and
    /// protected. Deny entries only remove access and are accepted.
    pub fn check_descriptor(info: &SecurityInfo, allowed: &AccessSet) -> Result<(), String> {
        if !info.dacl_present {
            return Err("it has no access list, so everyone has full access".to_owned());
        }
        if !info.protected {
            return Err("its access list inherits entries from the parent directory".to_owned());
        }
        match &info.owner {
            Some(owner) if allowed.contains(owner) => {}
            Some(owner) => return Err(format!("it is owned by {owner}")),
            None => return Err("it has no owner".to_owned()),
        }
        for ace in &info.aces {
            match (ace.kind, &ace.sid) {
                (AceKind::Deny, _) => {}
                (AceKind::Allow, Some(sid)) if allowed.contains(sid) => {}
                (AceKind::Allow, sid) => {
                    return Err(format!(
                        "it grants access to {}",
                        sid.as_deref().unwrap_or("an unknown account")
                    ));
                }
                (AceKind::Other(kind), _) => {
                    return Err(format!("it has an access entry of unsupported type {kind}"));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    const PLACEHOLDER: &[u8] = b"placeholder identity bytes";

    fn keystore(dir: &Path) -> Keystore {
        Keystore::new(dir.join("identity"), Principal::CurrentUser).unwrap()
    }

    #[test]
    fn missing_dir_or_key_is_not_enrolled() {
        let state = tempfile::tempdir().unwrap();
        let store = keystore(state.path());
        assert_eq!(store.status().unwrap(), KeystoreStatus::NotEnrolled);
        store.write(IdentityFile::CaBundle, PLACEHOLDER).unwrap();
        assert_eq!(store.status().unwrap(), KeystoreStatus::NotEnrolled);
        assert!(store.read(IdentityFile::ClientKey).unwrap().is_none());
    }

    #[test]
    fn written_files_round_trip_and_mark_the_host_enrolled() {
        let state = tempfile::tempdir().unwrap();
        let store = keystore(state.path());
        store.write(IdentityFile::ClientKey, PLACEHOLDER).unwrap();
        store.write(IdentityFile::ClientCert, b"cert").unwrap();
        assert_eq!(store.status().unwrap(), KeystoreStatus::Enrolled);
        let key = store.read(IdentityFile::ClientKey).unwrap().unwrap();
        assert_eq!(key.expose().as_slice(), PLACEHOLDER);
        assert_eq!(format!("{key:?}"), crate::logging::REDACTED);

        store.write(IdentityFile::ClientKey, b"rotated").unwrap();
        let key = store.read(IdentityFile::ClientKey).unwrap().unwrap();
        assert_eq!(key.expose().as_slice(), b"rotated");
        let leftovers: Vec<_> = std::fs::read_dir(store.dir())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .filter(|n| n.to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[cfg(unix)]
    mod unix {
        use std::os::unix::fs::PermissionsExt;

        use super::*;

        #[test]
        fn files_are_0600_in_a_0700_dir() {
            let state = tempfile::tempdir().unwrap();
            let store = keystore(state.path());
            store.write(IdentityFile::ClientKey, PLACEHOLDER).unwrap();
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&store.path(IdentityFile::ClientKey)), 0o600);
            assert_eq!(mode(store.dir()), 0o700);
        }

        #[test]
        fn world_readable_key_is_refused() {
            let state = tempfile::tempdir().unwrap();
            let store = keystore(state.path());
            store.write(IdentityFile::ClientKey, PLACEHOLDER).unwrap();
            let key = store.path(IdentityFile::ClientKey);
            std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o644)).unwrap();
            let err = store.status().unwrap_err();
            assert!(matches!(err, KeystoreError::Insecure { .. }), "{err}");
            assert!(err.to_string().contains("0644"), "{err}");
            assert!(store.read(IdentityFile::ClientKey).is_err());
        }

        #[test]
        fn group_readable_dir_is_refused() {
            let state = tempfile::tempdir().unwrap();
            let store = keystore(state.path());
            store.write(IdentityFile::ClientKey, PLACEHOLDER).unwrap();
            std::fs::set_permissions(store.dir(), std::fs::Permissions::from_mode(0o750)).unwrap();
            assert!(matches!(
                store.status(),
                Err(KeystoreError::Insecure { .. })
            ));
        }

        #[test]
        fn symlinked_key_is_refused() {
            let state = tempfile::tempdir().unwrap();
            let store = keystore(state.path());
            store.write(IdentityFile::ClientCert, PLACEHOLDER).unwrap();
            std::os::unix::fs::symlink(
                store.path(IdentityFile::ClientCert),
                store.path(IdentityFile::ClientKey),
            )
            .unwrap();
            let err = store.read(IdentityFile::ClientKey).unwrap_err();
            assert!(err.to_string().contains("symbolic link"), "{err}");
        }

        #[test]
        fn foreign_owner_is_refused() {
            let reason = platform::check_mode(0o100_600, 0, 1000, 0o600).unwrap_err();
            assert!(reason.contains("uid 0"), "{reason}");
            assert!(platform::check_mode(0o100_600, 1000, 1000, 0o600).is_ok());
            assert!(platform::check_mode(0o100_604, 1000, 1000, 0o600).is_err());
        }
    }

    #[cfg(windows)]
    mod windows {
        use super::windows_acl::{self, AccessSet, SecurityAccess};
        use super::*;
        use crate::keystore_windows_ffi::{self, AceKind};

        fn allow_sids(path: &Path) -> (keystore_windows_ffi::SecurityInfo, Vec<String>) {
            let handle = windows_acl::open_object(path, SecurityAccess::Read).unwrap();
            allow_sids_of(&handle)
        }

        fn allow_sids_of(
            handle: &std::fs::File,
        ) -> (keystore_windows_ffi::SecurityInfo, Vec<String>) {
            let info = keystore_windows_ffi::query(handle).unwrap();
            let mut sids: Vec<String> = info
                .aces
                .iter()
                .filter(|a| a.kind == AceKind::Allow)
                .map(|a| a.sid.clone().unwrap())
                .collect();
            sids.sort();
            (info, sids)
        }

        #[test]
        fn service_sid_matches_known_values() {
            assert_eq!(
                windows_acl::service_sid("TrustedInstaller"),
                "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464"
            );
            assert_eq!(
                windows_acl::service_sid("GwSpikeWoven"),
                "S-1-5-80-2793880749-3604600478-2700527801-3282788968-2198874468"
            );
        }

        #[test]
        fn written_key_has_a_protected_acl_for_system_admins_and_the_principal() {
            let state = tempfile::tempdir().unwrap();
            let store = keystore(state.path());
            store.write(IdentityFile::ClientKey, PLACEHOLDER).unwrap();
            let me = keystore_windows_ffi::current_user_sid().unwrap();
            let mut expected = vec![
                windows_acl::SYSTEM_SID.to_owned(),
                windows_acl::ADMINISTRATORS_SID.to_owned(),
                me,
            ];
            expected.sort();

            let (info, sids) = allow_sids(&store.path(IdentityFile::ClientKey));
            assert!(info.protected);
            assert_eq!(sids, expected);
            let (info, sids) = allow_sids(store.dir());
            assert!(info.protected);
            assert_eq!(sids, expected);
        }

        #[test]
        fn service_principal_acl_names_the_woven_service_sid() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("client.key");
            std::fs::write(&path, PLACEHOLDER).unwrap();
            let service = windows_acl::woven_service_sid();
            // Access is checked when a handle opens, so this handle can still read the DACL
            // and restore access for clean-up after the test user is no longer granted any.
            let file = windows_acl::open_object(&path, SecurityAccess::Dacl).unwrap();
            keystore_windows_ffi::apply(&file, &windows_acl::file_sddl(&service)).unwrap();
            let (info, sids) = allow_sids_of(&file);
            let me = keystore_windows_ffi::current_user_sid().unwrap();
            keystore_windows_ffi::apply(&file, &windows_acl::file_sddl(&me)).unwrap();
            let mut expected = vec![
                windows_acl::SYSTEM_SID.to_owned(),
                windows_acl::ADMINISTRATORS_SID.to_owned(),
                service.clone(),
            ];
            expected.sort();
            assert_eq!(sids, expected);
            assert!(info.protected);
            let mut checked = info.clone();
            checked.owner = Some(service.clone());
            assert!(windows_acl::check_descriptor(&checked, &AccessSet::new([service])).is_ok());
        }

        #[test]
        fn widened_acl_is_refused() {
            let state = tempfile::tempdir().unwrap();
            let store = keystore(state.path());
            store.write(IdentityFile::ClientKey, PLACEHOLDER).unwrap();
            let me = keystore_windows_ffi::current_user_sid().unwrap();
            let key = store.path(IdentityFile::ClientKey);
            {
                let file = windows_acl::open_object(&key, SecurityAccess::Dacl).unwrap();
                let widened = format!("{}(A;;FR;;;BU)", windows_acl::file_sddl(&me));
                keystore_windows_ffi::apply(&file, &widened).unwrap();
            }
            let err = store.status().unwrap_err();
            assert!(matches!(err, KeystoreError::Insecure { .. }), "{err}");
            assert!(err.to_string().contains("S-1-5-32-545"), "{err}");
        }

        #[test]
        fn inherited_acl_is_refused() {
            let mut info = keystore_windows_ffi::SecurityInfo {
                owner: Some(windows_acl::ADMINISTRATORS_SID.to_owned()),
                dacl_present: true,
                protected: false,
                aces: Vec::new(),
            };
            let allowed = AccessSet::new([]);
            assert!(
                windows_acl::check_descriptor(&info, &allowed)
                    .unwrap_err()
                    .contains("inherits")
            );
            info.protected = true;
            assert!(windows_acl::check_descriptor(&info, &allowed).is_ok());
            info.dacl_present = false;
            assert!(
                windows_acl::check_descriptor(&info, &allowed)
                    .unwrap_err()
                    .contains("everyone")
            );
            info.dacl_present = true;
            info.owner = Some("S-1-5-21-1-2-3-1001".to_owned());
            assert!(
                windows_acl::check_descriptor(&info, &allowed)
                    .unwrap_err()
                    .contains("owned by")
            );
        }
    }
}
