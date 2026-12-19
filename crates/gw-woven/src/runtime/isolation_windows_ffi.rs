//! Windows calls of game process isolation: Job Objects, logging on as the game account,
//! privileges, process creation with an explicit inherited-handle list, account SIDs, DPAPI
//! and resetting a DACL to inherited entries.
//!
//! This is an FFI module. Each `unsafe` block makes one Win32 call (or adopts one handle or
//! reads memory a call returned) on handles and buffers this module owns for the duration of
//! the call, and states why it is sound.
#![allow(unsafe_code)]

use std::ffi::{OsStr, c_void};
use std::fs::File;
use std::io;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::Path;
use std::ptr;

use windows_sys::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_ALREADY_EXISTS, ERROR_INSUFFICIENT_BUFFER,
    ERROR_MORE_DATA, ERROR_NOT_ALL_ASSIGNED, ERROR_SUCCESS, FILETIME, GetLastError, HANDLE,
    HANDLE_FLAG_INHERIT, LUID, LocalFree, SetHandleInformation, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    SE_FILE_OBJECT, SetSecurityInfo,
};
use windows_sys::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_LOCAL_MACHINE, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData,
    CryptUnprotectData,
};
use windows_sys::Win32::Security::{
    ACL, AdjustTokenPrivileges, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl,
    GetTokenInformation, LOGON32_LOGON_BATCH, LOGON32_PROVIDER_DEFAULT, LUID_AND_ATTRIBUTES,
    LogonUserW, LookupAccountNameW, LookupPrivilegeValueW, PSECURITY_DESCRIPTOR, PSID,
    SE_PRIVILEGE_ENABLED, SID_NAME_USE, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
    TOKEN_USER, TokenUser, UNPROTECTED_DACL_SECURITY_INFORMATION,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JOB_OBJECT_CPU_RATE_CONTROL_ENABLE,
    JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
    JOB_OBJECT_LIMIT_BREAKAWAY_OK, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION,
    JOB_OBJECT_LIMIT_JOB_MEMORY, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_UILIMIT_DESKTOP,
    JOB_OBJECT_UILIMIT_DISPLAYSETTINGS, JOB_OBJECT_UILIMIT_EXITWINDOWS,
    JOB_OBJECT_UILIMIT_GLOBALATOMS, JOB_OBJECT_UILIMIT_HANDLES, JOB_OBJECT_UILIMIT_READCLIPBOARD,
    JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS, JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_BASIC_PROCESS_ID_LIST,
    JOBOBJECT_BASIC_UI_RESTRICTIONS, JOBOBJECT_CPU_RATE_CONTROL_INFORMATION,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOBOBJECTINFOCLASS, JobObjectBasicAccountingInformation,
    JobObjectBasicProcessIdList, JobObjectBasicUIRestrictions, JobObjectCpuRateControlInformation,
    JobObjectExtendedLimitInformation, OpenJobObjectW, QueryInformationJobObject,
    SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    CreateProcessAsUserW, CreateProcessW, DeleteProcThreadAttributeList, GetCurrentProcess,
    GetExitCodeProcess, GetProcessTimes, InitializeProcThreadAttributeList, OpenProcess,
    OpenProcessToken, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, ResumeThread, STARTF_USESTDHANDLES,
    STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
};
use zeroize::Zeroizing;

/// Every UI restriction a game server can live with: no desktop switching, display
/// settings, logoff or shutdown, global atoms, clipboard, system parameters, or USER handles
/// of processes outside the job.
pub const UI_RESTRICTIONS: u32 = JOB_OBJECT_UILIMIT_DESKTOP
    | JOB_OBJECT_UILIMIT_DISPLAYSETTINGS
    | JOB_OBJECT_UILIMIT_EXITWINDOWS
    | JOB_OBJECT_UILIMIT_GLOBALATOMS
    | JOB_OBJECT_UILIMIT_HANDLES
    | JOB_OBJECT_UILIMIT_READCLIPBOARD
    | JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS
    | JOB_OBJECT_UILIMIT_WRITECLIPBOARD;

/// Limits set on a new job.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JobLimits {
    /// Committed memory of all processes together, in bytes.
    pub memory: Option<usize>,
    /// Processes alive at once.
    pub active_processes: Option<u32>,
    /// CPU rate in hundredths of a percent of the machine (1 to 10 000), hard capped.
    pub cpu_rate: Option<u32>,
    /// Kill every process when the last handle to the job closes.
    pub kill_on_close: bool,
    /// Apply [`UI_RESTRICTIONS`].
    pub ui_restrictions: bool,
}

/// What a job reports about its limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobReadback {
    /// `LimitFlags` of the extended limits.
    pub limit_flags: u32,
    /// `JobMemoryLimit`.
    pub job_memory: usize,
    /// `ActiveProcessLimit`.
    pub active_processes: u32,
    /// Hard-capped CPU rate, when enabled.
    pub cpu_rate: Option<u32>,
    /// `UIRestrictionsClass`.
    pub ui: u32,
}

fn wide(text: &OsStr) -> io::Result<Vec<u16>> {
    let wide: Vec<u16> = text.encode_wide().chain(Some(0)).collect();
    if wide[..wide.len() - 1].contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "embedded NUL"));
    }
    Ok(wide)
}

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn set_info<T>(job: &OwnedHandle, class: JOBOBJECTINFOCLASS, info: &T) -> io::Result<()> {
    let size = u32::try_from(size_of::<T>()).map_err(io::Error::other)?;
    // SAFETY: the job handle is live; `info` is a correctly sized, initialised struct of the
    // class's type (the callers pair them) and outlives the call.
    check(unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            class,
            ptr::from_ref(info).cast::<c_void>(),
            size,
        )
    })
}

fn query_info<T: Default>(job: &OwnedHandle, class: JOBOBJECTINFOCLASS) -> io::Result<T> {
    let mut info = T::default();
    let size = u32::try_from(size_of::<T>()).map_err(io::Error::other)?;
    // SAFETY: the job handle is live; `info` is a writable buffer of exactly `size` bytes of
    // the class's type; the returned-length out-parameter is optional and null.
    check(unsafe {
        QueryInformationJobObject(
            job.as_raw_handle(),
            class,
            ptr::from_mut(&mut info).cast::<c_void>(),
            size,
            ptr::null_mut(),
        )
    })?;
    Ok(info)
}

/// Creates a job, named or not, with `limits`. A name that already exists fails with
/// `ERROR_ALREADY_EXISTS` instead of opening the existing job.
pub fn create_job(name: Option<&str>, limits: &JobLimits) -> io::Result<OwnedHandle> {
    let name = name.map(|n| wide(OsStr::new(n))).transpose()?;
    // SAFETY: null attributes give the default security of Woven's token (the game account
    // cannot open the job); `name` is NUL-terminated and outlives the call, or null.
    let raw =
        unsafe { CreateJobObjectW(ptr::null(), name.as_ref().map_or(ptr::null(), Vec::as_ptr)) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: read straight after the call that set it, before any other call on this thread.
    let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    // SAFETY: `raw` is a fresh handle owned here; the OwnedHandle closes it.
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    if existed {
        return Err(io::Error::from_raw_os_error(
            ERROR_ALREADY_EXISTS.cast_signed(),
        ));
    }
    let mut extended = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    let basic = &mut extended.BasicLimitInformation;
    if let Some(memory) = limits.memory {
        basic.LimitFlags |= JOB_OBJECT_LIMIT_JOB_MEMORY;
        extended.JobMemoryLimit = memory;
    }
    let basic = &mut extended.BasicLimitInformation;
    if let Some(count) = limits.active_processes {
        basic.LimitFlags |= JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
        basic.ActiveProcessLimit = count;
    }
    if limits.kill_on_close {
        basic.LimitFlags |= JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    }
    basic.LimitFlags |= JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
    set_info(&job, JobObjectExtendedLimitInformation, &extended)?;
    if let Some(rate) = limits.cpu_rate {
        let mut cpu = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION {
            ControlFlags: JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
            ..JOBOBJECT_CPU_RATE_CONTROL_INFORMATION::default()
        };
        cpu.Anonymous.CpuRate = rate;
        set_info(&job, JobObjectCpuRateControlInformation, &cpu)?;
    }
    if limits.ui_restrictions {
        let ui = JOBOBJECT_BASIC_UI_RESTRICTIONS {
            UIRestrictionsClass: UI_RESTRICTIONS,
        };
        set_info(&job, JobObjectBasicUIRestrictions, &ui)?;
    }
    Ok(job)
}

/// Reads back the limits of `job`.
pub fn query_job(job: &OwnedHandle) -> io::Result<JobReadback> {
    let extended: JOBOBJECT_EXTENDED_LIMIT_INFORMATION =
        query_info(job, JobObjectExtendedLimitInformation)?;
    let cpu: JOBOBJECT_CPU_RATE_CONTROL_INFORMATION =
        query_info(job, JobObjectCpuRateControlInformation)?;
    let ui: JOBOBJECT_BASIC_UI_RESTRICTIONS = query_info(job, JobObjectBasicUIRestrictions)?;
    // SAFETY: with ENABLE and without WEIGHT_BASED or MIN_MAX_RATE the union holds CpuRate;
    // the field is a plain u32 either way.
    let rate = unsafe { cpu.Anonymous.CpuRate };
    let cpu_rate = (cpu.ControlFlags & JOB_OBJECT_CPU_RATE_CONTROL_ENABLE != 0).then_some(rate);
    Ok(JobReadback {
        limit_flags: extended.BasicLimitInformation.LimitFlags,
        job_memory: extended.JobMemoryLimit,
        active_processes: extended.BasicLimitInformation.ActiveProcessLimit,
        cpu_rate,
        ui: ui.UIRestrictionsClass,
    })
}

/// Processes ever assigned to `job` and processes in it now, nested jobs included.
pub fn job_process_counts(job: &OwnedHandle) -> io::Result<(u32, u32)> {
    let info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION =
        query_info(job, JobObjectBasicAccountingInformation)?;
    Ok((info.TotalProcesses, info.ActiveProcesses))
}

/// Opens the named job `name` with `access`.
pub fn open_job(name: &str, access: u32) -> io::Result<OwnedHandle> {
    let name = wide(OsStr::new(name))?;
    // SAFETY: `name` is NUL-terminated and outlives the call; the handle is not inheritable.
    let raw = unsafe { OpenJobObjectW(access, 0, name.as_ptr()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` is a fresh handle owned here.
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

/// Process ids in `job`.
pub fn job_pids(job: &OwnedHandle) -> io::Result<Vec<u32>> {
    let mut capacity = 64_usize;
    loop {
        // Header (two u32) plus `capacity` usize slots, as usize words for alignment.
        let words = 1 + capacity;
        let mut buffer = vec![0_usize; words];
        let bytes = u32::try_from(words * size_of::<usize>()).map_err(io::Error::other)?;
        // SAFETY: the job handle is live; `buffer` is a writable, usize-aligned buffer of
        // `bytes` bytes, which the call fills as a JOBOBJECT_BASIC_PROCESS_ID_LIST.
        let ok = unsafe {
            QueryInformationJobObject(
                job.as_raw_handle(),
                JobObjectBasicProcessIdList,
                buffer.as_mut_ptr().cast::<c_void>(),
                bytes,
                ptr::null_mut(),
            )
        };
        // SAFETY: reads the error of the call above.
        if ok == 0 && unsafe { GetLastError() } != ERROR_MORE_DATA {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the buffer is at least as large and aligned as the list header.
        let list = unsafe { &*buffer.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>() };
        let assigned = list.NumberOfAssignedProcesses as usize;
        let listed = list.NumberOfProcessIdsInList as usize;
        if ok == 0 || listed < assigned {
            capacity = assigned.max(capacity * 2);
            continue;
        }
        return Ok(buffer[1..=listed]
            .iter()
            .filter_map(|pid| u32::try_from(*pid).ok())
            .collect());
    }
}

/// Terminates every process in `job` with `code`.
pub fn terminate_job(job: &OwnedHandle, code: u32) -> io::Result<()> {
    // SAFETY: the job handle is live and opened with JOB_OBJECT_TERMINATE by the caller.
    check(unsafe { TerminateJobObject(job.as_raw_handle(), code) })
}

/// Puts `process` into `job`.
pub fn assign(job: &OwnedHandle, process: &OwnedHandle) -> io::Result<()> {
    // SAFETY: both handles are live; the process handle has the access CreateProcess grants.
    check(unsafe { AssignProcessToJobObject(job.as_raw_handle(), process.as_raw_handle()) })
}

/// Whether `process` is in `job`.
pub fn process_in_job(process: &OwnedHandle, job: &OwnedHandle) -> io::Result<bool> {
    let mut result = 0;
    // SAFETY: both handles are live; `result` is a live out-parameter.
    check(unsafe {
        IsProcessInJob(
            process.as_raw_handle(),
            job.as_raw_handle(),
            &raw mut result,
        )
    })?;
    Ok(result != 0)
}

/// `None` when this process is in no job; otherwise whether its job allows breakaway.
pub fn current_job_breakaway() -> io::Result<Option<bool>> {
    let mut in_job = 0;
    // SAFETY: the pseudo handle of the current process is always valid; a null job asks about
    // any job; `in_job` is a live out-parameter.
    check(unsafe { IsProcessInJob(GetCurrentProcess(), ptr::null_mut(), &raw mut in_job) })?;
    if in_job == 0 {
        return Ok(None);
    }
    let mut extended = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    let size = u32::try_from(size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>())
        .map_err(io::Error::other)?;
    // SAFETY: a null job handle queries the job of the calling process; `extended` is a
    // correctly sized writable struct of the class's type.
    check(unsafe {
        QueryInformationJobObject(
            ptr::null_mut(),
            JobObjectExtendedLimitInformation,
            (&raw mut extended).cast::<c_void>(),
            size,
            ptr::null_mut(),
        )
    })?;
    Ok(Some(
        extended.BasicLimitInformation.LimitFlags & JOB_OBJECT_LIMIT_BREAKAWAY_OK != 0,
    ))
}

/// An inheritable duplicate of `handle` with only `access` (or the same access when `None`).
pub fn duplicate_inheritable(handle: &OwnedHandle, access: Option<u32>) -> io::Result<OwnedHandle> {
    let mut dup: HANDLE = ptr::null_mut();
    // SAFETY: source and target process are this process (pseudo handle); `handle` is live;
    // `dup` is a live out-parameter whose handle is owned below.
    check(unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            handle.as_raw_handle(),
            GetCurrentProcess(),
            &raw mut dup,
            access.unwrap_or(0),
            1,
            if access.is_none() {
                DUPLICATE_SAME_ACCESS
            } else {
                0
            },
        )
    })?;
    // SAFETY: `dup` is a fresh handle owned here.
    Ok(unsafe { OwnedHandle::from_raw_handle(dup) })
}

/// Marks `handle` inheritable, for a handle list.
pub fn set_inheritable(handle: &impl AsRawHandle) -> io::Result<()> {
    // SAFETY: the handle is live for the borrow; only its inherit flag changes.
    check(unsafe {
        SetHandleInformation(
            handle.as_raw_handle(),
            HANDLE_FLAG_INHERIT,
            HANDLE_FLAG_INHERIT,
        )
    })
}

/// Logs on as local account `user` for a batch job and returns its primary token.
pub fn logon_batch(user: &str, password: &str) -> io::Result<OwnedHandle> {
    let user = wide(OsStr::new(user))?;
    let domain = wide(OsStr::new("."))?;
    let password = Zeroizing::new(wide(OsStr::new(password))?);
    let mut token: HANDLE = ptr::null_mut();
    // SAFETY: the three strings are NUL-terminated and outlive the call; `token` is a live
    // out-parameter whose handle is owned below.
    check(unsafe {
        LogonUserW(
            user.as_ptr(),
            domain.as_ptr(),
            password.as_ptr(),
            LOGON32_LOGON_BATCH,
            LOGON32_PROVIDER_DEFAULT,
            &raw mut token,
        )
    })?;
    // SAFETY: `token` is a fresh handle owned here.
    Ok(unsafe { OwnedHandle::from_raw_handle(token) })
}

/// Enables `names` (for example `SeAssignPrimaryTokenPrivilege`) in this process's token.
/// Fails with `ERROR_NOT_ALL_ASSIGNED` when the token does not hold one of them.
pub fn enable_privileges(names: &[&str]) -> io::Result<()> {
    let mut token: HANDLE = ptr::null_mut();
    // SAFETY: the pseudo handle of the current process is always valid; `token` is a live
    // out-parameter whose handle is owned below.
    check(unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &raw mut token,
        )
    })?;
    // SAFETY: `token` is a fresh handle owned here.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    for name in names {
        let name = wide(OsStr::new(name))?;
        let mut luid = LUID::default();
        // SAFETY: a null system name means the local system; `name` is NUL-terminated and
        // outlives the call; `luid` is a live out-parameter.
        check(unsafe { LookupPrivilegeValueW(ptr::null(), name.as_ptr(), &raw mut luid) })?;
        let privileges = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        // SAFETY: the token is live and opened with TOKEN_ADJUST_PRIVILEGES; `privileges` is
        // a complete one-entry struct; the previous-state out-parameters are optional and null.
        check(unsafe {
            AdjustTokenPrivileges(
                token.as_raw_handle(),
                0,
                &raw const privileges,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        })?;
        // SAFETY: reads the error of the successful call above, which reports a privilege the
        // token lacks only this way.
        if unsafe { GetLastError() } == ERROR_NOT_ALL_ASSIGNED {
            return Err(io::Error::from_raw_os_error(
                ERROR_NOT_ALL_ASSIGNED.cast_signed(),
            ));
        }
    }
    Ok(())
}

/// A process created suspended or running.
#[derive(Debug)]
pub struct Spawned {
    /// Process handle (full access).
    pub process: OwnedHandle,
    /// Main thread handle.
    pub thread: OwnedHandle,
    /// Process id.
    pub pid: u32,
}

/// What [`spawn`] starts.
#[derive(Debug)]
pub struct SpawnRequest<'a> {
    /// Primary token of the account to run as; `None` runs as Woven.
    pub token: Option<&'a OwnedHandle>,
    /// The program, never searched for.
    pub application: &'a Path,
    /// The full command line, program first.
    pub command_line: &'a str,
    /// A `CREATE_UNICODE_ENVIRONMENT` block.
    pub env: &'a [u16],
    /// Working directory.
    pub cwd: &'a Path,
    /// The only handles the child inherits; each must be inheritable.
    pub inherit: &'a [RawHandle],
    /// Standard input, output and error, each also in `inherit`.
    pub stdio: Option<[RawHandle; 3]>,
    /// Creation flags; `EXTENDED_STARTUPINFO_PRESENT` and `CREATE_UNICODE_ENVIRONMENT` are
    /// added.
    pub flags: u32,
}

// A PROC_THREAD_ATTRIBUTE_LIST in a usize-aligned buffer, deleted on drop.
struct AttributeList {
    buffer: Vec<usize>,
}

impl AttributeList {
    fn new(count: u32) -> io::Result<Self> {
        let mut size = 0_usize;
        // SAFETY: a null list with a live size out-parameter only queries the needed size; the
        // call fails with ERROR_INSUFFICIENT_BUFFER by design.
        unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), count, 0, &raw mut size) };
        let mut buffer = vec![0_usize; size.div_ceil(size_of::<usize>())];
        // SAFETY: `buffer` holds at least `size` bytes, aligned for the opaque list, and stays
        // allocated (never resized) until Drop deletes the list.
        check(unsafe {
            InitializeProcThreadAttributeList(buffer.as_mut_ptr().cast(), count, 0, &raw mut size)
        })?;
        Ok(Self { buffer })
    }

    fn as_ptr(&mut self) -> *mut c_void {
        self.buffer.as_mut_ptr().cast()
    }
}

impl Drop for AttributeList {
    fn drop(&mut self) {
        // SAFETY: the list was initialised in `new` and is deleted exactly once.
        unsafe { DeleteProcThreadAttributeList(self.buffer.as_mut_ptr().cast()) };
    }
}

/// Creates a process with an explicit list of inherited handles
/// (`PROC_THREAD_ATTRIBUTE_HANDLE_LIST`), so it inherits nothing else Woven holds.
pub fn spawn(request: &SpawnRequest<'_>) -> io::Result<Spawned> {
    use windows_sys::Win32::System::Threading::{
        CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT,
    };
    let application = wide(request.application.as_os_str())?;
    let mut command_line = wide(OsStr::new(request.command_line))?;
    let cwd = wide(request.cwd.as_os_str())?;
    if request.env.len() < 2 || request.env[request.env.len() - 2..] != [0, 0] {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "environment block must end with two NULs",
        ));
    }
    let handles: Vec<HANDLE> = request.inherit.to_vec();
    let mut attributes = AttributeList::new(1)?;
    if !handles.is_empty() {
        // SAFETY: the list is initialised; `handles` is a live array of inheritable handles
        // that outlives the CreateProcess call below (the list keeps only a pointer to it).
        check(unsafe {
            UpdateProcThreadAttribute(
                attributes.as_ptr(),
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                handles.as_ptr().cast::<c_void>(),
                handles.len() * size_of::<HANDLE>(),
                ptr::null_mut(),
                ptr::null(),
            )
        })?;
    }
    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb =
        u32::try_from(size_of::<STARTUPINFOEXW>()).map_err(io::Error::other)?;
    startup.lpAttributeList = attributes.as_ptr();
    // With a token for another account, an empty desktop name makes the child connect to the
    // window station of its own logon session (created on first use) instead of Woven's,
    // which the other account cannot open: user32 would fail to initialise with 0xC0000142.
    // Only the handles in the list are inherited, so no window station handle is either.
    let mut no_desktop = [0_u16];
    if request.token.is_some() {
        startup.StartupInfo.lpDesktop = no_desktop.as_mut_ptr();
    }
    if let Some([stdin, stdout, stderr]) = request.stdio {
        startup.StartupInfo.dwFlags |= STARTF_USESTDHANDLES;
        startup.StartupInfo.hStdInput = stdin;
        startup.StartupInfo.hStdOutput = stdout;
        startup.StartupInfo.hStdError = stderr;
    }
    let flags = request.flags | EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT;
    let inherit = i32::from(!handles.is_empty());
    let mut info = PROCESS_INFORMATION::default();
    let ok = match request.token {
        // SAFETY: the token is a live primary token; every string (including the empty
        // desktop name) is NUL-terminated and outlives the call (`command_line` is a mutable copy, as the call may write to it);
        // `startup` and the attribute list it points to are initialised and live; `info` is a
        // live out-parameter whose handles are owned below.
        Some(token) => unsafe {
            CreateProcessAsUserW(
                token.as_raw_handle(),
                application.as_ptr(),
                command_line.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                inherit,
                flags,
                request.env.as_ptr().cast::<c_void>(),
                cwd.as_ptr(),
                (&raw const startup).cast(),
                &raw mut info,
            )
        },
        // SAFETY: as above, without a token: the child runs as Woven.
        None => unsafe {
            CreateProcessW(
                application.as_ptr(),
                command_line.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                inherit,
                flags,
                request.env.as_ptr().cast::<c_void>(),
                cwd.as_ptr(),
                (&raw const startup).cast(),
                &raw mut info,
            )
        },
    };
    check(ok)?;
    drop(handles);
    // SAFETY: both handles are fresh and owned by the caller from here on.
    let (process, thread) = unsafe {
        (
            OwnedHandle::from_raw_handle(info.hProcess),
            OwnedHandle::from_raw_handle(info.hThread),
        )
    };
    Ok(Spawned {
        process,
        thread,
        pid: info.dwProcessId,
    })
}

/// Resumes a thread created suspended.
pub fn resume(thread: &OwnedHandle) -> io::Result<()> {
    // SAFETY: the thread handle is live with THREAD_SUSPEND_RESUME (CreateProcess grants all).
    if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Terminates `process` with `code`.
pub fn terminate_process(process: &OwnedHandle, code: u32) -> io::Result<()> {
    // SAFETY: the process handle is live with PROCESS_TERMINATE.
    check(unsafe { TerminateProcess(process.as_raw_handle(), code) })
}

/// Waits up to `millis` for `process`; its exit code, or `None` on timeout.
pub fn wait_process(process: &OwnedHandle, millis: u32) -> io::Result<Option<u32>> {
    // SAFETY: the process handle is live with SYNCHRONIZE.
    match unsafe { WaitForSingleObject(process.as_raw_handle(), millis) } {
        WAIT_OBJECT_0 => {
            let mut code = 0_u32;
            // SAFETY: the handle is live; `code` is a live out-parameter.
            check(unsafe { GetExitCodeProcess(process.as_raw_handle(), &raw mut code) })?;
            Ok(Some(code))
        }
        WAIT_TIMEOUT => Ok(None),
        _ => Err(io::Error::last_os_error()),
    }
}

/// The creation time of `process` as a `FILETIME` value.
pub fn created_at(process: &OwnedHandle) -> io::Result<i64> {
    let (mut created, mut exited, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: the handle is live with query access; the four out-parameters are live locals.
    check(unsafe {
        GetProcessTimes(
            process.as_raw_handle(),
            &raw mut created,
            &raw mut exited,
            &raw mut kernel,
            &raw mut user,
        )
    })?;
    let value = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
    i64::try_from(value).map_err(io::Error::other)
}

/// Opens process `pid` for querying and waiting.
pub fn open_process_query(pid: u32) -> io::Result<OwnedHandle> {
    // SAFETY: plain value arguments; the returned handle is owned below.
    let raw = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` is a fresh handle owned here.
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

fn sid_string(sid: PSID) -> io::Result<String> {
    let mut text: *mut u16 = ptr::null_mut();
    // SAFETY: `sid` points to a valid SID for the duration of the call; `text` receives a
    // LocalAlloc string freed below.
    check(unsafe { ConvertSidToStringSidW(sid, &raw mut text) })?;
    let mut len = 0;
    // SAFETY: the string returned above is NUL-terminated.
    while unsafe { *text.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `text` points to `len` initialised u16 values.
    let value = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) });
    // SAFETY: frees the LocalAlloc buffer from ConvertSidToStringSidW exactly once.
    unsafe { LocalFree(text.cast()) };
    Ok(value)
}

/// The user SID of `process` (opened with query access).
pub fn process_user_sid(process: &OwnedHandle) -> io::Result<String> {
    let mut token: HANDLE = ptr::null_mut();
    // SAFETY: the process handle is live; `token` is a live out-parameter owned below.
    check(unsafe { OpenProcessToken(process.as_raw_handle(), TOKEN_QUERY, &raw mut token) })?;
    // SAFETY: `token` is a fresh handle owned here.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut needed = 0_u32;
    // SAFETY: a null buffer of size 0 only asks for the size.
    unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            ptr::null_mut(),
            0,
            &raw mut needed,
        )
    };
    let mut buffer = vec![0_usize; (needed as usize).div_ceil(size_of::<usize>()).max(1)];
    // SAFETY: `buffer` is a writable, aligned buffer of at least `needed` bytes.
    check(unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            needed,
            &raw mut needed,
        )
    })?;
    // SAFETY: the call filled the buffer with a TOKEN_USER whose SID points into the buffer,
    // which outlives `sid_string`.
    let user = unsafe { &*buffer.as_ptr().cast::<TOKEN_USER>() };
    sid_string(user.User.Sid)
}

/// The SID of local account `name` in `S-1-...` form.
pub fn lookup_account_sid(name: &str) -> io::Result<String> {
    let name = wide(OsStr::new(name))?;
    let (mut sid_len, mut domain_len, mut kind) = (0_u32, 0_u32, SID_NAME_USE::default());
    // SAFETY: null buffers with zero sizes only ask for the sizes; `name` is NUL-terminated.
    let ok = unsafe {
        LookupAccountNameW(
            ptr::null(),
            name.as_ptr(),
            ptr::null_mut(),
            &raw mut sid_len,
            ptr::null_mut(),
            &raw mut domain_len,
            &raw mut kind,
        )
    };
    // SAFETY: reads the error of the call above.
    if ok == 0 && unsafe { GetLastError() } != ERROR_INSUFFICIENT_BUFFER {
        return Err(io::Error::last_os_error());
    }
    let mut sid = vec![0_usize; (sid_len as usize).div_ceil(size_of::<usize>()).max(1)];
    let mut domain = vec![0_u16; domain_len.max(1) as usize];
    // SAFETY: `sid` and `domain` are writable buffers of the sizes reported above.
    check(unsafe {
        LookupAccountNameW(
            ptr::null(),
            name.as_ptr(),
            sid.as_mut_ptr().cast(),
            &raw mut sid_len,
            domain.as_mut_ptr(),
            &raw mut domain_len,
            &raw mut kind,
        )
    })?;
    sid_string(sid.as_mut_ptr().cast())
}

fn blob(bytes: &[u8]) -> io::Result<CRYPT_INTEGER_BLOB> {
    Ok(CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(bytes.len()).map_err(io::Error::other)?,
        pbData: bytes.as_ptr().cast_mut(),
    })
}

fn take_blob(out: &CRYPT_INTEGER_BLOB) -> Zeroizing<Vec<u8>> {
    // SAFETY: the DPAPI call returned `cbData` bytes at `pbData`.
    let bytes = Zeroizing::new(
        unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec(),
    );
    // SAFETY: frees the LocalAlloc buffer from the DPAPI call exactly once.
    unsafe { LocalFree(out.pbData.cast()) };
    bytes
}

/// Protects `data` with DPAPI in machine scope (so an installer running as an Administrator
/// and the Woven service read the same blob; the file ACL limits who can read the blob).
pub fn dpapi_protect(data: &[u8], entropy: &[u8]) -> io::Result<Vec<u8>> {
    let (input, extra) = (blob(data)?, blob(entropy)?);
    let mut out = CRYPT_INTEGER_BLOB::default();
    // SAFETY: both input blobs point to live slices for the call; the description, reserved
    // and prompt arguments are optional and null; `out` receives a LocalAlloc buffer.
    check(unsafe {
        CryptProtectData(
            &raw const input,
            ptr::null(),
            &raw const extra,
            ptr::null(),
            ptr::null(),
            CRYPTPROTECT_LOCAL_MACHINE | CRYPTPROTECT_UI_FORBIDDEN,
            &raw mut out,
        )
    })?;
    Ok(take_blob(&out).to_vec())
}

/// Reverses [`dpapi_protect`].
pub fn dpapi_unprotect(data: &[u8], entropy: &[u8]) -> io::Result<Zeroizing<Vec<u8>>> {
    let (input, extra) = (blob(data)?, blob(entropy)?);
    let mut out = CRYPT_INTEGER_BLOB::default();
    // SAFETY: as in `dpapi_protect`; the description out-parameter is optional and null.
    check(unsafe {
        CryptUnprotectData(
            &raw const input,
            ptr::null_mut(),
            &raw const extra,
            ptr::null(),
            ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &raw mut out,
        )
    })?;
    Ok(take_blob(&out))
}

/// Replaces the DACL of the object behind `file` (open with `WRITE_DAC`) with no explicit
/// entries and inheritance enabled, so it carries only what its parent passes down.
pub fn reset_to_inherited(file: &File) -> io::Result<()> {
    let sddl = wide(OsStr::new("D:"))?;
    let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
    // SAFETY: `sddl` is NUL-terminated and outlives the call; `descriptor` receives a
    // LocalAlloc buffer freed below; the size out-parameter is optional and null.
    check(unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &raw mut descriptor,
            ptr::null_mut(),
        )
    })?;
    let (mut present, mut defaulted, mut dacl) = (0, 0, ptr::null_mut::<ACL>());
    // SAFETY: `descriptor` is the valid descriptor from above; `dacl` points into it.
    let ok = unsafe {
        GetSecurityDescriptorDacl(
            descriptor,
            &raw mut present,
            &raw mut dacl,
            &raw mut defaulted,
        )
    };
    let status = if ok == 0 || dacl.is_null() {
        None
    } else {
        // SAFETY: the file handle is live with WRITE_DAC; owner, group and SACL are not set;
        // `dacl` is an empty ACL inside `descriptor`, alive until freed below.
        Some(unsafe {
            SetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | UNPROTECTED_DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                dacl,
                ptr::null(),
            )
        })
    };
    // SAFETY: frees the descriptor from the conversion exactly once.
    unsafe { LocalFree(descriptor.cast()) };
    match status {
        None => Err(io::Error::other("cannot build an empty DACL")),
        Some(ERROR_SUCCESS) => Ok(()),
        Some(code) => Err(io::Error::from_raw_os_error(code.cast_signed())),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn server_jobs_keep_running_when_closed_and_task_jobs_do_not() {
        let server = create_job(
            None,
            &JobLimits {
                memory: Some(256 << 20),
                active_processes: Some(8),
                cpu_rate: Some(5000),
                kill_on_close: false,
                ui_restrictions: true,
            },
        )
        .unwrap();
        let read = query_job(&server).unwrap();
        assert_eq!(read.job_memory, 256 << 20);
        assert_eq!(read.active_processes, 8);
        assert_eq!(read.cpu_rate, Some(5000));
        assert_eq!(read.ui, UI_RESTRICTIONS);
        assert_ne!(read.limit_flags & JOB_OBJECT_LIMIT_JOB_MEMORY, 0);
        assert_ne!(read.limit_flags & JOB_OBJECT_LIMIT_ACTIVE_PROCESS, 0);
        assert_eq!(read.limit_flags & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, 0);

        let task = create_job(
            None,
            &JobLimits {
                kill_on_close: true,
                ..JobLimits::default()
            },
        )
        .unwrap();
        let read = query_job(&task).unwrap();
        assert_ne!(read.limit_flags & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, 0);
        assert_eq!(read.limit_flags & JOB_OBJECT_LIMIT_JOB_MEMORY, 0);
        assert_eq!(read.cpu_rate, None);
        assert_eq!(read.ui, 0);
        assert_eq!(job_pids(&task).unwrap(), Vec::<u32>::new());
    }

    #[test]
    fn a_taken_job_name_is_refused_not_opened() {
        let name = format!(r"Local\gw-isolation-test-{}", uuid::Uuid::new_v4());
        let first = create_job(Some(&name), &JobLimits::default()).unwrap();
        let second = create_job(Some(&name), &JobLimits::default()).unwrap_err();
        assert_eq!(
            second.raw_os_error(),
            Some(ERROR_ALREADY_EXISTS.cast_signed())
        );
        drop(first);
        // Without a handle the name is gone.
        assert!(open_job(&name, 4).is_err());
    }

    #[test]
    fn account_lookups_and_logon_failures_return_their_codes() {
        assert_eq!(lookup_account_sid("SYSTEM").unwrap(), "S-1-5-18");
        let missing = format!(
            "gw-missing-{}",
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        );
        assert_eq!(
            lookup_account_sid(&missing).unwrap_err().raw_os_error(),
            Some(1332)
        );
        let attempt = uuid::Uuid::new_v4().to_string();
        assert_eq!(
            logon_batch(&missing, &attempt).unwrap_err().raw_os_error(),
            Some(1326)
        );
    }

    #[test]
    fn dpapi_round_trips_and_binds_the_entropy() {
        let secret = uuid::Uuid::new_v4().to_string();
        let sealed = dpapi_protect(secret.as_bytes(), b"gw-test").unwrap();
        assert_ne!(sealed, secret.as_bytes());
        assert_eq!(
            dpapi_unprotect(&sealed, b"gw-test").unwrap().as_slice(),
            secret.as_bytes()
        );
        assert!(dpapi_unprotect(&sealed, b"other").is_err());
    }

    #[test]
    fn a_missing_privilege_is_reported_not_ignored() {
        // An unelevated test run does not hold SeTcbPrivilege; SYSTEM (the Windows CI
        // runner) does, so there the call must succeed.
        match enable_privileges(&["SeTcbPrivilege"]) {
            Ok(()) => {}
            Err(e) => assert_eq!(e.raw_os_error(), Some(ERROR_NOT_ALL_ASSIGNED.cast_signed())),
        }
        assert!(enable_privileges(&["SeNoSuchPrivilege"]).is_err());
    }
}
