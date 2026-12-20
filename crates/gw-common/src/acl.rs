//! Owner-only file ACLs for secrets kept on disk, and protected DACLs from SDDL applied
//! through an open handle.
//!
//! This is an FFI module. Each `unsafe` block calls one Win32 function with buffers owned by
//! this module and states why the call is sound.
#![allow(unsafe_code)]

use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::ptr;

use windows_sys::Win32::Foundation::{ERROR_SUCCESS, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1, SE_FILE_OBJECT,
    SetNamedSecurityInfoW, SetSecurityInfo,
};
use windows_sys::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, GetSecurityDescriptorOwner,
    OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
};

/// Protected DACL: full control for `SYSTEM`, `Administrators` and the file owner, nothing
/// inherited. A service that creates the file is its owner, so a virtual service account
/// keeps access while other local users get none.
const OWNER_AND_ADMINS_SDDL: &str = "D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;OW)";

/// Replace the ACL of `path` with a protected DACL granting full control to `SYSTEM`,
/// `Administrators` and the owner only.
pub fn restrict_to_owner_and_admins(path: &Path) -> io::Result<()> {
    let sddl = wide_nul(OsStr::new(OWNER_AND_ADMINS_SDDL))?;
    let target = wide_nul(path.as_os_str())?;
    let mut descriptor = LocalDescriptor(ptr::null_mut());
    // SAFETY: `sddl` is a NUL-terminated UTF-16 string that outlives the call; the descriptor
    // out-parameter receives a LocalAlloc buffer freed by `LocalDescriptor`; the size
    // out-parameter is optional and null.
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &raw mut descriptor.0,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut present = 0;
    let mut defaulted = 0;
    let mut dacl: *mut ACL = ptr::null_mut();
    // SAFETY: `descriptor.0` is the valid self-relative descriptor created above; the three
    // out-parameters are live locals. `dacl` points into the descriptor, which stays alive
    // until the end of this function.
    let ok = unsafe {
        GetSecurityDescriptorDacl(
            descriptor.0,
            &raw mut present,
            &raw mut dacl,
            &raw mut defaulted,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    if present == 0 || dacl.is_null() {
        return Err(io::Error::other("the security descriptor has no DACL"));
    }
    // SAFETY: `target` is a NUL-terminated UTF-16 path that outlives the call; owner, group
    // and SACL are not being set and are null; `dacl` is valid while `descriptor` lives.
    let status = unsafe {
        SetNamedSecurityInfoW(
            target.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            dacl,
            ptr::null(),
        )
    };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status.cast_signed()));
    }
    Ok(())
}

/// Replace the DACL of the object behind `file` with the protected DACL in `sddl`, and its
/// owner when `sddl` names one (`O:`). `file` must be open with `WRITE_DAC`, plus
/// `WRITE_OWNER` for an owner. Working on the handle means the object changed is the one the
/// caller opened (and checked), never whatever the path names a moment later.
pub fn apply_sddl(file: &File, sddl: &str) -> io::Result<()> {
    let wide = wide_nul(OsStr::new(sddl))?;
    let mut descriptor = LocalDescriptor(ptr::null_mut());
    // SAFETY: `wide` is a NUL-terminated UTF-16 string that outlives the call; the descriptor
    // out-parameter receives a LocalAlloc buffer freed by `LocalDescriptor`; the size
    // out-parameter is optional and null.
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide.as_ptr(),
            SDDL_REVISION_1,
            &raw mut descriptor.0,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut present = 0;
    let mut defaulted = 0;
    let mut dacl: *mut ACL = ptr::null_mut();
    // SAFETY: `descriptor.0` is the valid self-relative descriptor created above; the
    // out-parameters are live locals. `dacl` points into the descriptor.
    let ok = unsafe {
        GetSecurityDescriptorDacl(
            descriptor.0,
            &raw mut present,
            &raw mut dacl,
            &raw mut defaulted,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    if present == 0 || dacl.is_null() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the security descriptor has no DACL",
        ));
    }
    let mut owner: PSID = ptr::null_mut();
    // SAFETY: as above; `owner` points into the descriptor or stays null when none is set.
    let ok =
        unsafe { GetSecurityDescriptorOwner(descriptor.0, &raw mut owner, &raw mut defaulted) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut info = DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION;
    if !owner.is_null() {
        info |= OWNER_SECURITY_INFORMATION;
    }
    // SAFETY: the handle stays open for the lifetime of `file`; `owner` and `dacl` point into
    // `descriptor`, which lives until the end of this function; group and SACL are not set and
    // are null.
    let status = unsafe {
        SetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            info,
            owner,
            ptr::null_mut(),
            dacl,
            ptr::null(),
        )
    };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status.cast_signed()));
    }
    Ok(())
}

fn wide_nul(value: &OsStr) -> io::Result<Vec<u16>> {
    let mut wide: Vec<u16> = value.encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "value contains a NUL character",
        ));
    }
    wide.push(0);
    Ok(wide)
}

/// Security descriptor allocated with `LocalAlloc`; freed on drop.
struct LocalDescriptor(PSECURITY_DESCRIPTOR);

impl Drop for LocalDescriptor {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the descriptor came from LocalAlloc inside
            // ConvertStringSecurityDescriptorToSecurityDescriptorW and is freed exactly once.
            unsafe { LocalFree(self.0) };
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    /// DACL of `path` in SDDL form. `icacls /save` writes SDDL rather than account names, so
    /// the check does not depend on the display language.
    fn dacl_sddl(path: &Path) -> String {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("acl.txt");
        let status = std::process::Command::new("icacls")
            .arg(path)
            .arg("/save")
            .arg(&out)
            .arg("/q")
            .status()
            .unwrap();
        assert!(status.success(), "icacls failed: {status}");
        let raw = std::fs::read(&out).unwrap();
        let units: Vec<u16> = raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect();
        let text = String::from_utf16(&units).unwrap();
        text.lines().nth(1).unwrap().trim().to_owned()
    }

    #[test]
    fn restricted_file_has_a_protected_owner_only_dacl_and_stays_readable() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("protected.bin");
        std::fs::write(&file, b"x").unwrap();
        restrict_to_owner_and_admins(&file).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"x");

        let sddl = dacl_sddl(&file);
        let (flags, aces) = sddl
            .strip_prefix("D:")
            .and_then(|rest| rest.split_once('('))
            .unwrap();
        assert!(flags.contains('P'), "DACL is not protected: {sddl}");
        let mut aces: Vec<&str> = aces.trim_end_matches(')').split(")(").collect();
        aces.sort_unstable();
        assert_eq!(aces, ["A;;FA;;;BA", "A;;FA;;;OW", "A;;FA;;;SY"], "{sddl}");
    }

    #[test]
    fn apply_sddl_sets_a_protected_dacl_through_the_handle() {
        use std::os::windows::fs::OpenOptionsExt;
        const WRITE_DAC: u32 = 0x0004_0000;
        const READ_CONTROL: u32 = 0x0002_0000;
        const FILE_READ_DATA: u32 = 0x0001;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("status.json");
        std::fs::write(&path, b"{}").unwrap();
        let handle = std::fs::OpenOptions::new()
            .access_mode(WRITE_DAC | READ_CONTROL | FILE_READ_DATA)
            .open(&path)
            .unwrap();
        apply_sddl(&handle, "D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;OW)").unwrap();
        drop(handle);
        let sddl = dacl_sddl(&path);
        assert!(sddl.starts_with("D:P"), "DACL is not protected: {sddl}");
        assert!(
            sddl.contains("(A;;FR;;;OW)") || sddl.contains(";;FR;;;"),
            "{sddl}"
        );
        let bad = std::fs::File::open(&path).unwrap();
        assert!(apply_sddl(&bad, "no sddl").is_err());
    }

    #[test]
    fn path_with_nul_is_rejected() {
        let err = restrict_to_owner_and_admins(Path::new("a\0b")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }
}
