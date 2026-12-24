//! Restrict a dedicated worker thread before it opens any user-controlled paths.
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::Security::{
    DuplicateToken, DuplicateTokenEx, GetTokenInformation, SecurityImpersonation, EqualSid, TOKEN_ELEVATION,
    TOKEN_QUERY, TOKEN_DUPLICATE, TOKEN_USER, TokenElevation, TokenUser,
    TOKEN_ADJUST_DEFAULT, TOKEN_ADJUST_SESSIONID, TOKEN_ASSIGN_PRIMARY, TokenPrimary,
};
use windows_sys::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessWithTokenW, GetCurrentProcess, GetExitCodeProcess, OpenProcess,
    OpenProcessToken, PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, ResumeThread, STARTF_FORCEOFFFEEDBACK, STARTUPINFOW, SetThreadToken,
    TerminateProcess, WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId};

fn elevated(token: HANDLE) -> io::Result<bool> {
    let mut elevation = TOKEN_ELEVATION::default();
    let mut size = 0;
    if unsafe { GetTokenInformation(token, TokenElevation, (&raw mut elevation).cast(),
        size_of::<TOKEN_ELEVATION>() as u32, &mut size) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(elevation.TokenIsElevated != 0)
}

fn user_sid(token: HANDLE, storage: &mut [usize; 128]) -> io::Result<*mut std::ffi::c_void> {
    let mut size = 0;
    if unsafe { GetTokenInformation(token, TokenUser, storage.as_mut_ptr().cast(),
        size_of_val(storage) as u32, &mut size) } == 0 { return Err(io::Error::last_os_error()); }
    Ok(unsafe { (*storage.as_ptr().cast::<TOKEN_USER>()).User.Sid })
}

/// The desktop shell's token opened with `rights` as well: the same account without
/// administrator rights. `None` when this process is not elevated itself.
fn desktop_token(rights: u32) -> io::Result<Option<OwnedHandle>> {
    let mut raw = std::ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let process = unsafe { OwnedHandle::from_raw_handle(raw) };
    if !elevated(process.as_raw_handle())? { return Ok(None); }
    let mut pid = 0;
    let shell = unsafe { GetShellWindow() };
    if shell.is_null() || unsafe { GetWindowThreadProcessId(shell, &mut pid) } == 0 {
        return Err(io::Error::other("desktop shell is unavailable"));
    }
    let shell = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if shell.is_null() { return Err(io::Error::last_os_error()); }
    let shell = unsafe { OwnedHandle::from_raw_handle(shell) };
    if unsafe { OpenProcessToken(shell.as_raw_handle(), TOKEN_QUERY | TOKEN_DUPLICATE | rights, &mut raw) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let limited = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut owner = [0usize; 128];
    let mut desktop = [0usize; 128];
    let owner_sid = user_sid(process.as_raw_handle(), &mut owner)?;
    let desktop_sid = user_sid(limited.as_raw_handle(), &mut desktop)?;
    if elevated(limited.as_raw_handle())? || unsafe { EqualSid(owner_sid, desktop_sid) } == 0 {
        return Err(io::Error::other("a limited desktop token for the same account is required"));
    }
    Ok(Some(limited))
}

pub fn restrict_thread() -> io::Result<()> {
    let Some(limited) = desktop_token(0)? else { return Ok(()) };
    let mut raw = std::ptr::null_mut();
    if unsafe { DuplicateToken(limited.as_raw_handle(), SecurityImpersonation, &mut raw) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let impersonation = unsafe { OwnedHandle::from_raw_handle(raw) };
    if unsafe { SetThreadToken(std::ptr::null(), impersonation.as_raw_handle()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// A program started with the desktop user's rights.
pub struct Started {
    process: OwnedHandle,
    /// Ends the program when this engine does. Only for a watched one.
    _job: Option<OwnedHandle>,
}

impl Started {
    /// The exit code, or `None` when it did not end in time; it is ended then.
    pub fn wait(self, limit: std::time::Duration) -> io::Result<Option<u32>> {
        // SAFETY: a process handle this value owns, and a writable exit code.
        unsafe {
            match WaitForSingleObject(self.process.as_raw_handle(), limit.as_millis() as u32) {
                WAIT_OBJECT_0 => {}
                WAIT_TIMEOUT => {
                    TerminateProcess(self.process.as_raw_handle(), 1);
                    return Ok(None);
                }
                _ => return Err(io::Error::last_os_error()),
            }
            let mut code = 0;
            if GetExitCodeProcess(self.process.as_raw_handle(), &mut code) == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Some(code))
        }
    }
}

/// Starts `exe` with one plain argument as the desktop user, without this process's rights,
/// environment or handles. `watched`: it ends with this engine, so it never outlives a stop
/// for Setup.
pub fn start_as_user(exe: &Path, argument: &str, watched: bool) -> io::Result<Started> {
    let assign = TOKEN_ASSIGN_PRIMARY;
    let shell = desktop_token(assign)?.ok_or_else(|| io::Error::other("the engine is not elevated"))?;
    let mut raw = std::ptr::null_mut();
    let rights = assign | TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_ADJUST_DEFAULT | TOKEN_ADJUST_SESSIONID;
    // SAFETY: a valid token and a writable handle, owned right below.
    let token = unsafe {
        if DuplicateTokenEx(shell.as_raw_handle(), rights, std::ptr::null(), SecurityImpersonation, TokenPrimary, &mut raw) == 0 {
            return Err(io::Error::last_os_error());
        }
        OwnedHandle::from_raw_handle(raw)
    };
    let job = if watched { Some(kill_job()?) } else { None };
    let program: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    let folder: Vec<u16> = exe.parent().unwrap_or(exe).as_os_str().encode_wide().chain([0]).collect();
    let mut line: Vec<u16> = command_line(exe, argument).encode_wide().chain([0]).collect();
    let mut desktop = crate::win::wide("winsta0\\default");
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        lpDesktop: desktop.as_mut_ptr(),
        // The hourly check shows no window, so it must not show the busy pointer either.
        dwFlags: if watched { STARTF_FORCEOFFFEEDBACK } else { 0 },
        ..Default::default()
    };
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: every pointer is a live, NUL-terminated or initialized local for the calls; the
    // environment block is freed here and the returned handles are owned right below.
    let (process, thread) = unsafe {
        let mut environment = std::ptr::null_mut();
        if CreateEnvironmentBlock(&mut environment, token.as_raw_handle(), 0) == 0 {
            return Err(io::Error::last_os_error());
        }
        let flags = CREATE_UNICODE_ENVIRONMENT | if watched { CREATE_SUSPENDED } else { 0 };
        let made = CreateProcessWithTokenW(
            token.as_raw_handle(), 0, program.as_ptr(), line.as_mut_ptr(), flags,
            environment, folder.as_ptr(), &startup, &mut info,
        );
        let error = io::Error::last_os_error();
        DestroyEnvironmentBlock(environment);
        if made == 0 { return Err(error); }
        (OwnedHandle::from_raw_handle(info.hProcess), OwnedHandle::from_raw_handle(info.hThread))
    };
    if let Some(job) = &job {
        // SAFETY: our own job, process and still suspended thread.
        unsafe {
            if AssignProcessToJobObject(job.as_raw_handle(), process.as_raw_handle()) == 0
                || ResumeThread(thread.as_raw_handle()) == u32::MAX
            {
                let error = io::Error::last_os_error();
                TerminateProcess(process.as_raw_handle(), 1);
                return Err(error);
            }
        }
    }
    Ok(Started { process, _job: job })
}

fn command_line(exe: &Path, argument: &str) -> std::ffi::OsString {
    let mut line = std::ffi::OsString::from("\"");
    line.push(exe);
    line.push("\" ");
    line.push(argument);
    line
}

fn kill_job() -> io::Result<OwnedHandle> {
    // SAFETY: a private, non-inheritable job with an initialized limits buffer.
    unsafe {
        let raw = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if raw.is_null() { return Err(io::Error::last_os_error()); }
        let job = OwnedHandle::from_raw_handle(raw);
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(raw, JobObjectExtendedLimitInformation, (&raw const info).cast(), size_of_val(&info) as u32) == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(job)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_program_is_quoted_apart_from_its_argument() {
        let line = command_line(Path::new(r"C:\Program Files\mdfan\mdfan.exe"), "--check-update");
        assert_eq!(line, r#""C:\Program Files\mdfan\mdfan.exe" --check-update"#);
    }

    #[test]
    fn an_unelevated_engine_starts_nothing_this_way() {
        if !crate::win::is_elevated() {
            assert!(start_as_user(Path::new(r"C:\missing\mdfan.exe"), "--check-update", true).is_err());
        }
    }
}