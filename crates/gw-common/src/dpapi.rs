//! Windows Data Protection API (DPAPI) and owner-only file ACLs for secrets kept on disk.
//!
//! This is an FFI module. Each `unsafe` block calls one Win32 function with buffers owned by
//! this module and states why the call is sound. Buffers that DPAPI returns are zeroed before
//! they are freed.
#![allow(unsafe_code)]

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr;

use windows_sys::Win32::Foundation::{ERROR_SUCCESS, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1, SE_FILE_OBJECT,
    SetNamedSecurityInfoW,
};
use windows_sys::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_LOCAL_MACHINE, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData,
    CryptUnprotectData,
};
use windows_sys::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, PROTECTED_DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR,
};
use zeroize::{Zeroize, Zeroizing};

/// Protected DACL: full control for `SYSTEM`, `Administrators` and the file owner, nothing
/// inherited. A service that creates the file is its owner, so a virtual service account
/// keeps access while other local users get none.
const OWNER_AND_ADMINS_SDDL: &str = "D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;OW)";

/// Which key DPAPI binds the protected data to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// Only the account that protected the data can unprotect it.
    CurrentUser,
    /// Any account on this machine can unprotect it, so the file ACL is the access control;
    /// the data cannot be read on another machine.
    LocalMachine,
}

/// Encrypt `data` with DPAPI. `entropy` is an application-specific value that must be
/// passed again to [`unprotect`]; it is not secret.
pub fn protect(data: &[u8], entropy: &[u8], scope: Scope) -> io::Result<Vec<u8>> {
    let input = borrowed_blob(data)?;
    let entropy_blob = borrowed_blob(entropy)?;
    let flags = CRYPTPROTECT_UI_FORBIDDEN
        | match scope {
            Scope::CurrentUser => 0,
            Scope::LocalMachine => CRYPTPROTECT_LOCAL_MACHINE,
        };
    let mut output = LocalBlob::empty();
    // SAFETY: `input` and `entropy_blob` point at live slices of the stated lengths that DPAPI
    // only reads; the description, reserved and prompt arguments may be null; `output.0` is a
    // valid out-parameter that DPAPI fills with a LocalAlloc buffer which `LocalBlob` frees.
    let ok = unsafe {
        CryptProtectData(
            &raw const input,
            ptr::null(),
            &raw const entropy_blob,
            ptr::null(),
            ptr::null(),
            flags,
            &raw mut output.0,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(output.as_slice().to_vec())
}

/// Decrypt a blob produced by [`protect`] with the same `entropy`.
///
/// The plaintext is returned in a buffer that is zeroed on drop.
pub fn unprotect(blob: &[u8], entropy: &[u8]) -> io::Result<Zeroizing<Vec<u8>>> {
    let input = borrowed_blob(blob)?;
    let entropy_blob = borrowed_blob(entropy)?;
    let mut output = LocalBlob::empty();
    // SAFETY: as in `protect`: the inputs are live read-only slices, the optional arguments
    // are null (so no description string is allocated), and `output.0` receives a LocalAlloc
    // buffer owned and freed by `LocalBlob`.
    let ok = unsafe {
        CryptUnprotectData(
            &raw const input,
            ptr::null_mut(),
            &raw const entropy_blob,
            ptr::null(),
            ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &raw mut output.0,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Zeroizing::new(output.as_slice().to_vec()))
}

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

/// Describe `data` to DPAPI without copying; DPAPI never writes through input blobs.
fn borrowed_blob(data: &[u8]) -> io::Result<CRYPT_INTEGER_BLOB> {
    let len = u32::try_from(data.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "data too large for DPAPI"))?;
    Ok(CRYPT_INTEGER_BLOB {
        cbData: len,
        pbData: data.as_ptr().cast_mut(),
    })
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

/// Output blob allocated by DPAPI with `LocalAlloc`; zeroed and freed on drop.
struct LocalBlob(CRYPT_INTEGER_BLOB);

impl LocalBlob {
    fn empty() -> Self {
        Self(CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: ptr::null_mut(),
        })
    }

    fn as_slice(&self) -> &[u8] {
        if self.0.pbData.is_null() || self.0.cbData == 0 {
            return &[];
        }
        // SAFETY: DPAPI set `pbData` to a buffer of `cbData` initialised bytes that stays
        // valid until `drop` frees it, and nothing else aliases it mutably.
        unsafe { std::slice::from_raw_parts(self.0.pbData, self.0.cbData as usize) }
    }
}

impl Drop for LocalBlob {
    fn drop(&mut self) {
        if self.0.pbData.is_null() {
            return;
        }
        // SAFETY: the buffer is the DPAPI allocation described above and is exclusively
        // owned here; it is zeroed before release because it may hold plaintext.
        let bytes =
            unsafe { std::slice::from_raw_parts_mut(self.0.pbData, self.0.cbData as usize) };
        bytes.zeroize();
        // SAFETY: `pbData` came from LocalAlloc inside DPAPI and is freed exactly once.
        unsafe { LocalFree(self.0.pbData.cast()) };
    }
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

    const ENTROPY: &[u8] = b"gw-common-dpapi-test";

    fn sample() -> Vec<u8> {
        (0_u8..32)
            .map(|i| i.wrapping_mul(37).wrapping_add(11))
            .collect()
    }

    #[test]
    fn round_trips_in_both_scopes() {
        let data = sample();
        for scope in [Scope::CurrentUser, Scope::LocalMachine] {
            let blob = protect(&data, ENTROPY, scope).unwrap();
            assert_ne!(blob, data);
            assert_eq!(
                unprotect(&blob, ENTROPY).unwrap().as_slice(),
                data.as_slice()
            );
        }
    }

    #[test]
    fn wrong_entropy_or_corrupt_blob_fails() {
        let blob = protect(&sample(), ENTROPY, Scope::LocalMachine).unwrap();
        assert!(unprotect(&blob, b"other").is_err());
        let mut corrupt = blob.clone();
        let last = corrupt.len() - 1;
        corrupt[last] ^= 0xFF;
        assert!(unprotect(&corrupt, ENTROPY).is_err());
    }

    #[test]
    fn restricted_file_stays_readable_by_its_owner() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("protected.bin");
        std::fs::write(&file, b"x").unwrap();
        restrict_to_owner_and_admins(&file).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"x");
    }
}
