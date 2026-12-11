//! Restrict a dedicated worker thread before it opens any user-controlled paths.
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Security::{
    DuplicateToken, GetTokenInformation, SecurityImpersonation, EqualSid, TOKEN_ELEVATION,
    TOKEN_QUERY, TOKEN_DUPLICATE, TOKEN_USER, TokenElevation, TokenUser,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken, OpenProcess, SetThreadToken, PROCESS_QUERY_LIMITED_INFORMATION};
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

pub fn restrict_thread() -> io::Result<()> {
    let mut raw = std::ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let process = unsafe { OwnedHandle::from_raw_handle(raw) };
    if !elevated(process.as_raw_handle())? { return Ok(()); }
    let mut pid = 0;
    let shell = unsafe { GetShellWindow() };
    if shell.is_null() || unsafe { GetWindowThreadProcessId(shell, &mut pid) } == 0 {
        return Err(io::Error::other("desktop shell is unavailable"));
    }
    let shell = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if shell.is_null() { return Err(io::Error::last_os_error()); }
    let shell = unsafe { OwnedHandle::from_raw_handle(shell) };
    if unsafe { OpenProcessToken(shell.as_raw_handle(), TOKEN_QUERY | TOKEN_DUPLICATE, &mut raw) } == 0 {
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
    if unsafe { DuplicateToken(limited.as_raw_handle(), SecurityImpersonation, &mut raw) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let impersonation = unsafe { OwnedHandle::from_raw_handle(raw) };
    if unsafe { SetThreadToken(std::ptr::null(), impersonation.as_raw_handle()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
