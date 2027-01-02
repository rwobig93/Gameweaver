//! Windows file identity, owner and deletion through open handles.
//!
//! This is an FFI module. Each `unsafe` block calls one Win32 function on a handle borrowed
//! from a live `File`, with buffers owned by this module, and states why the call is sound.
#![allow(unsafe_code)]

use std::ffi::{OsStr, c_void};
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;
use std::ptr;

use windows_sys::Wdk::Storage::FileSystem::{
    FILE_RENAME_INFORMATION, FILE_RENAME_INFORMATION_0, FileRenameInformation,
    FileRenameInformationEx, NtSetInformationFile,
};
use windows_sys::Win32::Foundation::{
    ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED, ERROR_SUCCESS, LocalFree,
    NTSTATUS, RtlNtStatusToDosError, STATUS_INVALID_INFO_CLASS, STATUS_NOT_SUPPORTED,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, GetSecurityInfo, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_TAG_INFO, FILE_DISPOSITION_FLAG_DELETE,
    FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
    FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX, FileAttributeTagInfo, FileDispositionInfo,
    FileDispositionInfoEx, GetFileInformationByHandle, GetFileInformationByHandleEx,
    SetFileInformationByHandle,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

/// Fields of `BY_HANDLE_FILE_INFORMATION` used by `fs_meta`.
pub(crate) struct ByHandle {
    pub attributes: u32,
    pub links: u32,
    pub size: u64,
    pub volume: u32,
    pub index: u64,
}

/// Attributes, link count, size and identity of the object behind `file`.
pub(crate) fn by_handle(file: &File) -> io::Result<ByHandle> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle belongs to `file`, which outlives the call; `info` is a live,
    // correctly sized out-parameter.
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &raw mut info) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(ByHandle {
        attributes: info.dwFileAttributes,
        links: info.nNumberOfLinks,
        size: (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow),
        volume: info.dwVolumeSerialNumber,
        index: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    })
}

/// Reparse tag of the object behind `file`, which must have been opened with
/// `FILE_FLAG_OPEN_REPARSE_POINT`. Zero for an object that is no reparse point.
pub(crate) fn reparse_tag(file: &File) -> io::Result<u32> {
    // The struct holds two u32 values, so the cast cannot truncate.
    #[allow(clippy::cast_possible_truncation)]
    const SIZE: u32 = size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32;
    let mut info = FILE_ATTRIBUTE_TAG_INFO::default();
    // SAFETY: the handle belongs to `file`, which outlives the call; `info` is a live
    // FILE_ATTRIBUTE_TAG_INFO and the size passed is its exact size.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileAttributeTagInfo,
            (&raw mut info).cast::<c_void>(),
            SIZE,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info.ReparseTag)
}

/// Gives the file or empty directory `path` a reparse point with the Microsoft `tag`.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn set_reparse_tag(path: &std::path::Path, tag: u32) -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;

    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;

    const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
    // REPARSE_DATA_BUFFER: tag, data length, reserved, then 8 bytes of data.
    const SIZE: u32 = 16;
    let file = std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let data: [u32; 4] = [tag, 8, 0, 0];
    let mut returned = 0;
    // SAFETY: the handle belongs to `file`, which outlives the call; `data` is a live, aligned
    // buffer of `SIZE` bytes; the control code writes no output, so that buffer is null with size
    // zero; `returned` is a live out-parameter, and without OVERLAPPED the call is synchronous.
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_REPARSE_POINT,
            data.as_ptr().cast::<c_void>(),
            SIZE,
            ptr::null_mut(),
            0,
            &raw mut returned,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Owner SID of the object behind `file` in string form (`S-1-5-...`).
pub(crate) fn owner_sid(file: &File) -> io::Result<String> {
    let mut owner: PSID = ptr::null_mut();
    let mut descriptor = LocalDescriptor(ptr::null_mut());
    // SAFETY: the handle belongs to `file`, which outlives the call; only the owner is
    // requested, so the group, DACL and SACL out-parameters are null; `owner` points into the
    // descriptor, which `LocalDescriptor` frees after the last use of `owner` below.
    let status = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &raw mut owner,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &raw mut descriptor.0,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status.cast_signed()));
    }
    if owner.is_null() {
        return Err(io::Error::other("the security descriptor has no owner"));
    }
    let mut text = LocalWide(ptr::null_mut());
    // SAFETY: `owner` is a valid SID inside `descriptor`, which is still alive; the out-parameter
    // receives a LocalAlloc string freed by `LocalWide`.
    let ok = unsafe { ConvertSidToStringSidW(owner, &raw mut text.0) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut len = 0;
    // SAFETY: ConvertSidToStringSidW returned a NUL-terminated UTF-16 string; the loop stops at
    // the terminator, so every read is inside the allocation.
    while unsafe { *text.0.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `len` units starting at `text.0` were just read and lie inside the allocation,
    // which stays alive until `text` is dropped after this copy.
    let wide = unsafe { std::slice::from_raw_parts(text.0, len) };
    String::from_utf16(wide).map_err(|_| io::Error::other("the owner SID is not valid UTF-16"))
}

/// Deletes the object behind `file` (a file, an empty directory or a link itself). The handle
/// must have been opened with `DELETE` access and, for links, `FILE_FLAG_OPEN_REPARSE_POINT`, so
/// the entry removed is exactly the one that was opened and inspected.
pub(crate) fn delete_by_handle(file: &File) -> io::Result<()> {
    // Both structs hold a single u32 or u8, so the casts cannot truncate.
    #[allow(clippy::cast_possible_truncation)]
    const EX_SIZE: u32 = size_of::<FILE_DISPOSITION_INFO_EX>() as u32;
    #[allow(clippy::cast_possible_truncation)]
    const BASIC_SIZE: u32 = size_of::<FILE_DISPOSITION_INFO>() as u32;
    let ex = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_FLAG_DELETE
            | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS
            | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
    };
    // SAFETY: the handle belongs to `file`, which outlives the call; `ex` is a live
    // FILE_DISPOSITION_INFO_EX and the size passed is its exact size.
    let ok = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfoEx,
            (&raw const ex).cast::<c_void>(),
            EX_SIZE,
        )
    };
    if ok != 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    // File systems without POSIX delete semantics (FAT, older NTFS) reject the extended class.
    if !is_unsupported(&error) {
        return Err(error);
    }
    let basic = FILE_DISPOSITION_INFO { DeleteFile: 1 };
    // SAFETY: as above, with a live FILE_DISPOSITION_INFO and its exact size.
    let ok = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&raw const basic).cast::<c_void>(),
            BASIC_SIZE,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

// FILE_RENAME_INFORMATION_EX flags (ntifs.h); windows-sys does not export them.
const FILE_RENAME_REPLACE_IF_EXISTS: u32 = 0x1;
const FILE_RENAME_POSIX_SEMANTICS: u32 = 0x2;
const FILE_RENAME_IGNORE_READONLY_ATTRIBUTE: u32 = 0x40;

/// Renames the object behind `file` to the single component `name` inside the directory
/// behind `target_dir`. Both ends are handles, so neither the source nor the destination path
/// is resolved again. `file` must have been opened with `DELETE` access (and, for links,
/// `FILE_FLAG_OPEN_REPARSE_POINT`). An existing destination is replaced only when `replace`
/// is set; a read-only destination is replaced as well.
///
/// This calls `NtSetInformationFile` directly: the Win32 `SetFileInformationByHandle` turns
/// the name into a full DOS path, which the kernel rejects together with a root directory.
pub(crate) fn rename_by_handle(
    file: &File,
    target_dir: &File,
    name: &OsStr,
    replace: bool,
) -> io::Result<()> {
    let name: Vec<u16> = name.encode_wide().collect();
    if name.is_empty() || name.contains(&0) || name.contains(&u16::from(b'\\')) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "rename target must be one non-empty name",
        ));
    }
    let name_bytes = name.len() * size_of::<u16>();
    let name_len = u32::try_from(name_bytes).map_err(io::Error::other)?;
    // The whole struct plus the name, in u64 units so the buffer is aligned for the HANDLE.
    let total = size_of::<FILE_RENAME_INFORMATION>() + name_bytes;
    let total_u32 = u32::try_from(total).map_err(io::Error::other)?;
    let mut flags = FILE_RENAME_POSIX_SEMANTICS | FILE_RENAME_IGNORE_READONLY_ATTRIBUTE;
    if replace {
        flags |= FILE_RENAME_REPLACE_IF_EXISTS;
    }
    let attempt = |class, head: FILE_RENAME_INFORMATION_0| -> NTSTATUS {
        let mut buf = vec![0u64; total.div_ceil(size_of::<u64>())];
        let info = buf.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
        // SAFETY: `buf` is zeroed, 8-byte aligned and at least `total` bytes long, which covers
        // the struct and `name.len()` UTF-16 units starting at the FileName offset. Writes go
        // through raw place projections of `info`, so they stay inside the allocation and no
        // reference to the short `[u16; 1]` field is created.
        unsafe {
            (&raw mut (*info).Anonymous).write(head);
            (&raw mut (*info).RootDirectory).write(target_dir.as_raw_handle());
            (&raw mut (*info).FileNameLength).write(name_len);
            let dst = (&raw mut (*info).FileName).cast::<u16>();
            ptr::copy_nonoverlapping(name.as_ptr(), dst, name.len());
        }
        let mut status = IO_STATUS_BLOCK::default();
        // SAFETY: the handle belongs to `file`, which outlives the call; `buf` holds a complete
        // FILE_RENAME_INFORMATION of `total_u32` bytes whose RootDirectory handle belongs to
        // `target_dir`, also alive for the call; `status` is a live out-parameter.
        unsafe {
            NtSetInformationFile(
                file.as_raw_handle(),
                &raw mut status,
                buf.as_ptr().cast::<c_void>(),
                total_u32,
                class,
            )
        }
    };
    let status = attempt(
        FileRenameInformationEx,
        FILE_RENAME_INFORMATION_0 { Flags: flags },
    );
    if status >= 0 {
        return Ok(());
    }
    let error = nt_error(status);
    // File systems without POSIX rename semantics (FAT, older NTFS) reject the extended class.
    if !is_unsupported(&error)
        && status != STATUS_INVALID_INFO_CLASS
        && status != STATUS_NOT_SUPPORTED
    {
        return Err(error);
    }
    let status = attempt(
        FileRenameInformation,
        FILE_RENAME_INFORMATION_0 {
            ReplaceIfExists: u8::from(replace),
        },
    );
    if status >= 0 {
        return Ok(());
    }
    Err(nt_error(status))
}

fn nt_error(status: NTSTATUS) -> io::Error {
    // SAFETY: RtlNtStatusToDosError only maps a status value.
    let code = unsafe { RtlNtStatusToDosError(status) };
    io::Error::from_raw_os_error(code.cast_signed())
}

/// Whether `error` means the extended information class is not supported by the file system.
fn is_unsupported(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error().map(i32::cast_unsigned),
        Some(ERROR_INVALID_PARAMETER | ERROR_NOT_SUPPORTED | ERROR_INVALID_FUNCTION)
    )
}

/// Security descriptor allocated with `LocalAlloc`; freed on drop.
struct LocalDescriptor(PSECURITY_DESCRIPTOR);

impl Drop for LocalDescriptor {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the descriptor came from LocalAlloc inside GetSecurityInfo and is freed
            // exactly once.
            unsafe { LocalFree(self.0) };
        }
    }
}

/// UTF-16 string allocated with `LocalAlloc`; freed on drop.
struct LocalWide(*mut u16);

impl Drop for LocalWide {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the string came from LocalAlloc inside ConvertSidToStringSidW and is freed
            // exactly once.
            unsafe { LocalFree(self.0.cast()) };
        }
    }
}
