#![expect(unsafe_code, reason = "Win32 handles and process creation require FFI")]

use std::{
    mem::{size_of, size_of_val},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle as StdOwnedHandle},
    ptr,
};
use windows_sys::Win32::{
    Foundation::{
        self as f, DUPLICATE_SAME_ACCESS, DuplicateHandle, GetLastError, HANDLE,
        HANDLE_FLAG_INHERIT, SetHandleInformation,
    },
    Security::SECURITY_ATTRIBUTES,
    Storage::FileSystem::{self as fs, CreateFileW, GetFileAttributesW, ReadFile},
    System::{
        Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE},
        JobObjects as job,
        Pipes::{CreatePipe, PeekNamedPipe},
        Threading::{
            self as th, CreateProcessW, GetCurrentProcess, PROCESS_INFORMATION, STARTUPINFOEXW,
            STARTUPINFOW,
        },
    },
};

pub(super) type Handle = HANDLE;
pub(super) type OwnedHandle = StdOwnedHandle;
pub(super) use f::{
    ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_HANDLE_EOF, ERROR_INVALID_PARAMETER,
    ERROR_NOT_ENOUGH_MEMORY,
};
pub(super) use fs::FILE_ATTRIBUTE_DIRECTORY;
pub(super) use th::{
    CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CREATE_SUSPENDED, DETACHED_PROCESS,
};
pub(super) const STILL_ACTIVE: u32 = f::STILL_ACTIVE as u32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct WinError(pub u32);

impl WinError {
    pub(super) fn code(self) -> u32 {
        self.0
    }
    fn last() -> Self {
        Self(unsafe { GetLastError() })
    }
}

fn checked(ok: i32) -> Result<(), WinError> {
    if ok == 0 { Err(WinError::last()) } else { Ok(()) }
}

fn owned(handle: HANDLE) -> OwnedHandle {
    // SAFETY: the caller received a new, uniquely owned kernel handle from Win32.
    unsafe { OwnedHandle::from_raw_handle(handle) }
}

pub(super) trait HandleRef {
    fn handle(&self) -> Handle;
}
impl HandleRef for OwnedHandle {
    fn handle(&self) -> Handle {
        self.as_raw_handle()
    }
}

pub(super) fn u32_to_usize(value: u32) -> usize {
    value as usize
}

#[derive(Clone, Copy)]
pub(super) struct WideCStr<'a>(&'a [u16]);
impl<'a> WideCStr<'a> {
    pub(super) fn new(units: &'a [u16]) -> Option<Self> {
        if units.last() == Some(&0) && !units[..units.len() - 1].contains(&0) {
            Some(Self(units))
        } else {
            None
        }
    }
    fn as_ptr(self) -> *const u16 {
        self.0.as_ptr()
    }
}

pub(super) fn get_file_attributes(path: WideCStr<'_>) -> Result<u32, WinError> {
    let attrs = unsafe { GetFileAttributesW(path.as_ptr()) };
    if attrs == fs::INVALID_FILE_ATTRIBUTES { Err(WinError::last()) } else { Ok(attrs) }
}

pub(super) enum StdStream {
    Input,
    Output,
    Error,
}
pub(super) mod console {
    use super::*;
    pub(in crate::win_linked) fn std_handle(stream: StdStream) -> Result<Option<Handle>, WinError> {
        let id = match stream {
            StdStream::Input => STD_INPUT_HANDLE,
            StdStream::Output => STD_OUTPUT_HANDLE,
            StdStream::Error => STD_ERROR_HANDLE,
        };
        let h = unsafe { GetStdHandle(id) };
        if h == f::INVALID_HANDLE_VALUE {
            Err(WinError::last())
        } else if h.is_null() {
            Ok(None)
        } else {
            Ok(Some(h))
        }
    }
}

pub(super) fn duplicate_inheritable(source: Handle) -> Result<OwnedHandle, WinError> {
    if source.is_null() || source == f::INVALID_HANDLE_VALUE {
        return Err(WinError(f::ERROR_INVALID_HANDLE));
    }
    let mut result = ptr::null_mut();
    let current = unsafe { GetCurrentProcess() };
    checked(unsafe {
        DuplicateHandle(current, source, current, &mut result, 0, 1, DUPLICATE_SAME_ACCESS)
    })?;
    Ok(owned(result))
}

pub(super) fn open_null_device(writable: bool, inheritable: bool) -> Result<OwnedHandle, WinError> {
    let name = ['N' as u16, 'U' as u16, 'L' as u16, 0];
    let attrs = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: ptr::null_mut(),
        bInheritHandle: i32::from(inheritable),
    };
    let access = if writable { f::GENERIC_WRITE } else { f::GENERIC_READ };
    let h = unsafe {
        CreateFileW(
            name.as_ptr(),
            access,
            fs::FILE_SHARE_READ | fs::FILE_SHARE_WRITE,
            &attrs,
            fs::OPEN_EXISTING,
            0,
            ptr::null_mut(),
        )
    };
    if h == f::INVALID_HANDLE_VALUE { Err(WinError::last()) } else { Ok(owned(h)) }
}

pub(super) fn create_pipe_pair(
    size: u32,
    read_inheritable: bool,
    write_inheritable: bool,
) -> Result<(OwnedHandle, OwnedHandle), WinError> {
    let mut r = ptr::null_mut();
    let mut w = ptr::null_mut();
    checked(unsafe { CreatePipe(&mut r, &mut w, ptr::null(), size) })?;
    let read = owned(r);
    let write = owned(w);
    if read_inheritable {
        checked(unsafe { SetHandleInformation(r, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) })?;
    }
    if write_inheritable {
        checked(unsafe { SetHandleInformation(w, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) })?;
    }
    Ok((read, write))
}

pub(super) fn peek_pipe_available(pipe: Handle) -> Result<u32, WinError> {
    let mut available = 0;
    checked(unsafe {
        PeekNamedPipe(pipe, ptr::null_mut(), 0, ptr::null_mut(), &mut available, ptr::null_mut())
    })?;
    Ok(available)
}

pub(super) fn read_file_sync(file: Handle, bytes: &mut [u8]) -> Result<usize, WinError> {
    let len = bytes.len().min(u32::MAX as usize) as u32;
    let mut count = 0;
    checked(unsafe { ReadFile(file, bytes.as_mut_ptr(), len, &mut count, ptr::null_mut()) })?;
    Ok(count as usize)
}

pub(super) struct JobLimits {
    pub(crate) kill_on_close: bool,
    pub(crate) die_on_unhandled_exception: bool,
    pub(crate) active_process_limit: Option<u32>,
    pub(crate) job_memory_limit: Option<usize>,
    pub(crate) process_memory_limit: Option<usize>,
    pub(crate) job_time_limit_100ns: Option<i64>,
    pub(crate) restrict_ui: bool,
}
pub(super) struct JobObject(OwnedHandle);
impl JobObject {
    pub(super) fn create_with_limits(l: JobLimits) -> Result<Self, WinError> {
        let h = unsafe { job::CreateJobObjectW(ptr::null(), ptr::null()) };
        if h.is_null() {
            return Err(WinError::last());
        }
        let this = Self(owned(h));
        let mut info: job::JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        let basic = &mut info.BasicLimitInformation;
        if l.kill_on_close {
            basic.LimitFlags |= job::JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        }
        if l.die_on_unhandled_exception {
            basic.LimitFlags |= job::JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
        }
        if let Some(n) = l.active_process_limit {
            basic.LimitFlags |= job::JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
            basic.ActiveProcessLimit = n;
        }
        if let Some(n) = l.job_memory_limit {
            basic.LimitFlags |= job::JOB_OBJECT_LIMIT_JOB_MEMORY;
            info.JobMemoryLimit = n;
        }
        if let Some(n) = l.process_memory_limit {
            basic.LimitFlags |= job::JOB_OBJECT_LIMIT_PROCESS_MEMORY;
            info.ProcessMemoryLimit = n;
        }
        if let Some(n) = l.job_time_limit_100ns {
            basic.LimitFlags |= job::JOB_OBJECT_LIMIT_JOB_TIME;
            basic.PerJobUserTimeLimit = n;
        }
        checked(unsafe {
            job::SetInformationJobObject(
                h,
                job::JobObjectExtendedLimitInformation,
                (&info as *const job::JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of_val(&info) as u32,
            )
        })?;
        if l.restrict_ui {
            let ui = job::JOBOBJECT_BASIC_UI_RESTRICTIONS {
                UIRestrictionsClass: job::JOB_OBJECT_UILIMIT_HANDLES
                    | job::JOB_OBJECT_UILIMIT_READCLIPBOARD
                    | job::JOB_OBJECT_UILIMIT_WRITECLIPBOARD
                    | job::JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS
                    | job::JOB_OBJECT_UILIMIT_DISPLAYSETTINGS
                    | job::JOB_OBJECT_UILIMIT_DESKTOP
                    | job::JOB_OBJECT_UILIMIT_EXITWINDOWS
                    | job::JOB_OBJECT_UILIMIT_GLOBALATOMS,
            };
            checked(unsafe {
                job::SetInformationJobObject(
                    h,
                    job::JobObjectBasicUIRestrictions,
                    (&ui as *const job::JOBOBJECT_BASIC_UI_RESTRICTIONS).cast(),
                    size_of_val(&ui) as u32,
                )
            })?;
        }
        Ok(this)
    }
    pub(super) fn assign_process(&self, process: Handle) -> Result<(), WinError> {
        checked(unsafe { job::AssignProcessToJobObject(self.0.handle(), process) })
    }
    pub(super) fn terminate(&self, code: u32) -> Result<(), WinError> {
        checked(unsafe { job::TerminateJobObject(self.0.handle(), code) })
    }
}

pub(super) enum Wait {
    Signaled,
    Abandoned,
    TimedOut,
}
pub(super) fn wait_for_single_object(h: Handle, timeout: u32) -> Result<Wait, WinError> {
    match unsafe { th::WaitForSingleObject(h, timeout) } {
        f::WAIT_OBJECT_0 => Ok(Wait::Signaled),
        f::WAIT_ABANDONED => Ok(Wait::Abandoned),
        f::WAIT_TIMEOUT => Ok(Wait::TimedOut),
        f::WAIT_FAILED => Err(WinError::last()),
        other => Err(WinError(other)),
    }
}
pub(super) fn process_exit_code(h: Handle) -> Result<Option<u32>, WinError> {
    let mut code = 0;
    checked(unsafe { th::GetExitCodeProcess(h, &mut code) })?;
    Ok((code != STILL_ACTIVE).then_some(code))
}
pub(super) fn terminate_process(h: Handle, code: u32) -> Result<(), WinError> {
    checked(unsafe { th::TerminateProcess(h, code) })
}
pub(super) fn resume_thread(h: Handle) -> Result<u32, WinError> {
    let result = unsafe { th::ResumeThread(h) };
    if result == u32::MAX { Err(WinError::last()) } else { Ok(result) }
}
#[cfg(test)]
pub(super) fn is_process_alive(pid: u32) -> Result<bool, WinError> {
    if pid == 0 {
        return Ok(false);
    }
    let mut h = unsafe { th::OpenProcess(th::PROCESS_SYNCHRONIZE, 0, pid) };
    let query_only = h.is_null() && WinError::last().code() == ERROR_ACCESS_DENIED;
    if query_only {
        h = unsafe { th::OpenProcess(th::PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    }
    if h.is_null() {
        return match WinError::last() {
            WinError(f::ERROR_INVALID_PARAMETER) => Ok(false),
            WinError(ERROR_ACCESS_DENIED) => Ok(true),
            err => Err(err),
        };
    }
    let owned = owned(h);
    if query_only {
        Ok(process_exit_code(owned.handle())?.is_none())
    } else {
        match wait_for_single_object(owned.handle(), 0)? {
            Wait::Signaled => Ok(false),
            Wait::TimedOut => Ok(true),
            Wait::Abandoned => Err(WinError(f::WAIT_ABANDONED)),
        }
    }
}

pub(super) struct SpawnStdio<'a> {
    pub(crate) application: Option<WideCStr<'a>>,
    pub(crate) command_line: &'a mut [u16],
    pub(crate) environment: Option<&'a [u16]>,
    pub(crate) current_dir: Option<WideCStr<'a>>,
    pub(crate) flags: u32,
    pub(crate) std_handles: Option<[Handle; 3]>,
    pub(crate) inherit_handles: &'a [Handle],
}
pub(super) struct SpawnedProcess {
    pub(crate) process: OwnedHandle,
    pub(crate) thread: OwnedHandle,
    pub(crate) pid: u32,
}
struct AttrGuard(th::LPPROC_THREAD_ATTRIBUTE_LIST);
impl Drop for AttrGuard {
    fn drop(&mut self) {
        unsafe { th::DeleteProcThreadAttributeList(self.0) };
    }
}
pub(super) fn spawn_with_stdio(spec: SpawnStdio<'_>) -> Result<SpawnedProcess, WinError> {
    if spec.command_line.len() > 32767
        || spec.command_line.last() != Some(&0)
        || spec.environment.is_some_and(|env| !env.ends_with(&[0, 0]))
    {
        return Err(WinError(ERROR_INVALID_PARAMETER));
    }
    let mut flags = spec.flags;
    if spec.environment.is_some() {
        flags |= th::CREATE_UNICODE_ENVIRONMENT;
    }
    let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    if let Some([stdin, stdout, stderr]) = spec.std_handles {
        if ![stdin, stdout, stderr].iter().all(|h| spec.inherit_handles.contains(h)) {
            return Err(WinError(ERROR_INVALID_PARAMETER));
        }
        startup.StartupInfo.dwFlags = th::STARTF_USESTDHANDLES;
        startup.StartupInfo.hStdInput = stdin;
        startup.StartupInfo.hStdOutput = stdout;
        startup.StartupInfo.hStdError = stderr;
    }
    let mut attr_buf = [0usize; 16];
    let mut guard = None;
    if !spec.inherit_handles.is_empty() {
        if spec.inherit_handles.iter().any(|h| h.is_null() || (*h as usize) >= usize::MAX - 5) {
            return Err(WinError(f::ERROR_INVALID_HANDLE));
        }
        flags |= th::EXTENDED_STARTUPINFO_PRESENT;
        let mut needed = 0;
        unsafe { th::InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &mut needed) };
        if needed == 0 || needed > size_of_val(&attr_buf) {
            return Err(WinError(f::ERROR_INSUFFICIENT_BUFFER));
        }
        let list = attr_buf.as_mut_ptr().cast();
        checked(unsafe { th::InitializeProcThreadAttributeList(list, 1, 0, &mut needed) })?;
        guard = Some(AttrGuard(list));
        checked(unsafe {
            th::UpdateProcThreadAttribute(
                list,
                0,
                th::PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                spec.inherit_handles.as_ptr().cast(),
                size_of_val(spec.inherit_handles),
                ptr::null_mut(),
                ptr::null(),
            )
        })?;
        startup.lpAttributeList = list;
    }
    startup.StartupInfo.cb = if guard.is_some() {
        size_of::<STARTUPINFOEXW>() as u32
    } else {
        size_of::<STARTUPINFOW>() as u32
    };
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    checked(unsafe {
        CreateProcessW(
            spec.application.map_or(ptr::null(), WideCStr::as_ptr),
            spec.command_line.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            i32::from(guard.is_some()),
            flags,
            spec.environment.map_or(ptr::null(), |s| s.as_ptr().cast()),
            spec.current_dir.map_or(ptr::null(), WideCStr::as_ptr),
            &startup.StartupInfo,
            &mut pi,
        )
    })?;
    Ok(SpawnedProcess {
        process: owned(pi.hProcess),
        thread: owned(pi.hThread),
        pid: pi.dwProcessId,
    })
}
