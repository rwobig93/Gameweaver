//! Security descriptor calls for the keystore and the Woven data directory.
//!
//! This is an FFI module. Each `unsafe` block calls one Win32 function, or reads memory that
//! function returned, on handles and buffers owned by this module, and states why it is sound.
//! Callers pass open [`File`] handles so the checked object is the one that is later read.
#![allow(unsafe_code)]

use std::ffi::{OsStr, c_void};
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;
use std::ptr;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, HANDLE, LocalFree, WIN32_ERROR,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SDDL_REVISION_1, SE_FILE_OBJECT, SetSecurityInfo,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
    DACL_SECURITY_INFORMATION, GetAce, GetAclInformation, GetSecurityDescriptorControl,
    GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, GetTokenInformation,
    OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    SE_DACL_PROTECTED, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::System::SystemServices::{ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// Kind of an access control entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AceKind {
    /// Grants access.
    Allow,
    /// Denies access.
    Deny,
    /// Any other ACE type (object, callback, audit, ...), by its raw type byte.
    Other(u8),
}

/// One access control entry of a DACL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AceEntry {
    /// Allow, deny or other.
    pub kind: AceKind,
    /// Raw ACE flags (inheritance).
    pub flags: u8,
    /// Access mask; 0 for [`AceKind::Other`].
    pub mask: u32,
    /// Trustee in `S-1-...` form; `None` for [`AceKind::Other`].
    pub sid: Option<String>,
}

/// Owner and DACL of a file or directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityInfo {
    /// Owner SID in `S-1-...` form.
    pub owner: Option<String>,
    /// False for a NULL DACL, which grants everyone full access.
    pub dacl_present: bool,
    /// The DACL does not inherit entries from the parent.
    pub protected: bool,
    /// The DACL entries in order.
    pub aces: Vec<AceEntry>,
}

/// SID of the user the current process token runs as.
pub fn current_user_sid() -> io::Result<String> {
    let mut token: HANDLE = ptr::null_mut();
    // SAFETY: GetCurrentProcess returns a pseudo handle that needs no closing; `token` is a live
    // out-parameter whose handle is closed by `OwnedHandle`.
    let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = OwnedHandle(token);
    let mut needed = 0_u32;
    // SAFETY: a size query: the buffer is null with length 0 and `needed` is a live local.
    let ok =
        unsafe { GetTokenInformation(token.0, TokenUser, ptr::null_mut(), 0, &raw mut needed) };
    if ok == 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(win32_code(ERROR_INSUFFICIENT_BUFFER)) {
            return Err(error);
        }
    }
    // u64 elements keep the pointer fields of TOKEN_USER aligned.
    let mut buffer = vec![0_u64; (needed as usize).div_ceil(8)];
    let length = u32::try_from(buffer.len() * 8).map_err(io::Error::other)?;
    // SAFETY: `buffer` is 8-byte aligned, at least `needed` bytes long and outlives the call;
    // `length` is its size in bytes.
    let ok = unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            length,
            &raw mut needed,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call succeeded, so the buffer starts with an initialized TOKEN_USER whose SID
    // pointer points into the same buffer, which is alive until the end of this function.
    let sid = unsafe { (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    sid_to_string(sid)
}

/// Read the owner and DACL of the object behind `file`, which must be open with
/// `READ_CONTROL`.
pub fn query(file: &File) -> io::Result<SecurityInfo> {
    let mut owner: PSID = ptr::null_mut();
    let mut dacl: *mut ACL = ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
    // SAFETY: the handle stays open for the lifetime of `file`; the out-parameters are live
    // locals; group and SACL are not requested and are null. `owner` and `dacl` point into
    // `descriptor`, which is freed by `LocalBox` at the end of this function.
    let status = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &raw mut owner,
            ptr::null_mut(),
            &raw mut dacl,
            ptr::null_mut(),
            &raw mut descriptor,
        )
    };
    check_status(status)?;
    let descriptor = LocalBox(descriptor);
    let mut control = 0_u16;
    let mut revision = 0_u32;
    // SAFETY: `descriptor.0` is the valid descriptor returned above; both out-parameters are
    // live locals.
    let ok =
        unsafe { GetSecurityDescriptorControl(descriptor.0, &raw mut control, &raw mut revision) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let owner = if owner.is_null() {
        None
    } else {
        Some(sid_to_string(owner)?)
    };
    let aces = if dacl.is_null() {
        Vec::new()
    } else {
        read_aces(dacl)?
    };
    Ok(SecurityInfo {
        owner,
        dacl_present: !dacl.is_null(),
        protected: control & SE_DACL_PROTECTED != 0,
        aces,
    })
}

/// Replace the DACL of the object behind `file` with the protected DACL in `sddl`, and its owner
/// when `sddl` names one. `file` must be open with `WRITE_DAC`, plus `WRITE_OWNER` for an owner.
pub fn apply(file: &File, sddl: &str) -> io::Result<()> {
    let wide = wide_nul(OsStr::new(sddl))?;
    let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
    // SAFETY: `wide` is a NUL-terminated UTF-16 string that outlives the call; the descriptor
    // out-parameter receives a LocalAlloc buffer freed by `LocalBox`; the size out-parameter is
    // optional and null.
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide.as_ptr(),
            SDDL_REVISION_1,
            &raw mut descriptor,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let descriptor = LocalBox(descriptor);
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
    check_status(status)
}

fn read_aces(dacl: *const ACL) -> io::Result<Vec<AceEntry>> {
    let mut size = ACL_SIZE_INFORMATION::default();
    let length = u32::try_from(size_of::<ACL_SIZE_INFORMATION>()).map_err(io::Error::other)?;
    // SAFETY: `dacl` is a valid ACL inside a descriptor the caller keeps alive; `size` is a live
    // local of exactly `length` bytes.
    let ok = unsafe { GetAclInformation(dacl, (&raw mut size).cast(), length, AclSizeInformation) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut aces = Vec::with_capacity(size.AceCount as usize);
    for index in 0..size.AceCount {
        let mut ace: *mut c_void = ptr::null_mut();
        // SAFETY: `index` is below the ACE count of the valid ACL; `ace` is a live out-parameter
        // that receives a pointer into the ACL.
        let ok = unsafe { GetAce(dacl, index, &raw mut ace) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: every ACE starts with an ACE_HEADER; `ace` points into the live ACL.
        let header = unsafe { ace.cast::<ACE_HEADER>().read_unaligned() };
        let kind = match u32::from(header.AceType) {
            ACCESS_ALLOWED_ACE_TYPE => AceKind::Allow,
            ACCESS_DENIED_ACE_TYPE => AceKind::Deny,
            _ => AceKind::Other(header.AceType),
        };
        let (mask, sid) = if matches!(kind, AceKind::Other(_)) {
            (0, None)
        } else {
            let body = ace.cast::<ACCESS_ALLOWED_ACE>();
            // SAFETY: allowed and denied ACEs share the ACCESS_ALLOWED_ACE layout, so the mask is
            // in bounds; the SID starts at `SidStart` and lies inside the ACE (`AceSize`).
            let (mask, sid) = unsafe {
                (
                    (&raw const (*body).Mask).read_unaligned(),
                    (&raw mut (*body).SidStart).cast::<c_void>(),
                )
            };
            (mask, Some(sid_to_string(sid)?))
        };
        aces.push(AceEntry {
            kind,
            flags: header.AceFlags,
            mask,
            sid,
        });
    }
    Ok(aces)
}

fn sid_to_string(sid: PSID) -> io::Result<String> {
    let mut text: *mut u16 = ptr::null_mut();
    // SAFETY: `sid` points to a valid SID inside a buffer the caller keeps alive; `text`
    // receives a LocalAlloc string freed by `LocalBox`.
    let ok = unsafe { ConvertSidToStringSidW(sid, &raw mut text) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let owned = LocalBox(text.cast());
    // SAFETY: ConvertSidToStringSidW returned a NUL-terminated UTF-16 string, so every offset
    // up to and including the terminator is readable; it stays alive until `owned` drops.
    let units = unsafe {
        let mut len = 0;
        while *text.add(len) != 0 {
            len += 1;
        }
        std::slice::from_raw_parts(text, len)
    };
    let value = String::from_utf16(units).map_err(io::Error::other);
    drop(owned);
    value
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

fn check_status(status: WIN32_ERROR) -> io::Result<()> {
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(win32_code(status)))
    }
}

fn win32_code(status: WIN32_ERROR) -> i32 {
    status.cast_signed()
}

/// Memory allocated with `LocalAlloc` by a Win32 call; freed on drop.
struct LocalBox(*mut c_void);

impl Drop for LocalBox {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the pointer came from a LocalAlloc inside a Win32 call and is freed
            // exactly once.
            unsafe { LocalFree(self.0) };
        }
    }
}

/// A kernel handle closed on drop.
struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: the handle came from OpenProcessToken and is closed exactly once.
        unsafe { CloseHandle(self.0) };
    }
}
