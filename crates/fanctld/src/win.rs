//! Small Win32 helpers: elevation, message boxes, the single-instance mutex, the engine's hidden
//! window, its timer and the message loop, and the system folders.

use std::path::PathBuf;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_CANCELLED, GetLastError, HANDLE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemInformation::{GetSystemDirectoryW, GetWindowsDirectoryW};
use windows_sys::Win32::System::Threading::{
    ABOVE_NORMAL_PRIORITY_CLASS, CreateEventW, OpenEventW, EVENT_MODIFY_STATE, SetEvent, WaitForSingleObject, GetCurrentProcess, GetCurrentProcessId, OpenProcess,
    OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW, SetPriorityClass,
};
use windows_sys::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    ChangeWindowMessageFilterEx, CreateWindowExW, DestroyWindow, DispatchMessageW, EnumWindows, FindWindowW,
    GetClassNameW, GetMessageW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, KillTimer, MB_ICONERROR,
    MB_ICONINFORMATION, MB_OK, MSG, MSGFLT_ALLOW, MessageBoxW, PostQuitMessage, RegisterClassW,
    RegisterWindowMessageW, SW_RESTORE, SW_SHOWNORMAL, SetForegroundWindow, SetTimer, ShowWindow,
    TranslateMessage, WNDCLASSW, WS_EX_TOOLWINDOW, WS_OVERLAPPED,
};

use fanctl_core::control::{ENGINE_WINDOW_CLASS, image_path_is_window_exe, is_window_title};

pub type WindowProc = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

/// A NUL-terminated UTF-16 copy.
pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Whether this process runs elevated (`TokenElevation`).
pub fn is_elevated() -> bool {
    // SAFETY: the token handle is closed below; GetTokenInformation fills a struct of the size given.
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut returned = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            (&raw mut elevation).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        );
        CloseHandle(token);
        ok != 0 && elevation.TokenIsElevated != 0
    }
}

/// How a relaunch through UAC ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Relaunch {
    Started,
    /// The elevated child was waited for and exited with this code.
    Finished(u32),
    /// The user said no at the UAC prompt.
    Declined,
    Failed(String),
}

/// Quotes one argument for a Windows command line (the simple rules: our arguments have no
/// quotes or trailing backslashes of their own).
pub fn quote_args(args: &[String]) -> String {
    args.iter()
        .map(|arg| if arg.is_empty() || arg.contains([' ', '\t']) { format!("\"{arg}\"") } else { arg.clone() })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Starts this program again, elevated, with the same arguments (the UAC prompt). With `wait`
/// the elevated child is waited for and its exit code returned.
pub fn relaunch_elevated(args: &[String], wait: bool) -> Relaunch {
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, INFINITE};
    use windows_sys::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(error) => return Relaunch::Failed(error.to_string()),
    };
    let verb = wide("runas");
    let file = wide(&exe.to_string_lossy());
    let params = wide(&quote_args(args));
    // SAFETY: every string is NUL-terminated and outlives the call; the struct is zeroed first.
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = if wait { SEE_MASK_NOCLOSEPROCESS } else { 0 };
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = params.as_ptr();
    info.nShow = SW_SHOWNORMAL;
    // SAFETY: a valid, initialised SHELLEXECUTEINFOW.
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        // SAFETY: plain read of the thread's last error.
        let error = unsafe { GetLastError() };
        return if error == ERROR_CANCELLED {
            Relaunch::Declined
        } else {
            Relaunch::Failed(std::io::Error::from_raw_os_error(error as i32).to_string())
        };
    }
    if !wait {
        return Relaunch::Started;
    }
    if info.hProcess.is_null() {
        return Relaunch::Failed("the elevated process could not be waited for".into());
    }
    let mut code = 1u32;
    // SAFETY: hProcess is a process handle owned here and closed below.
    unsafe {
        WaitForSingleObject(info.hProcess, INFINITE);
        if GetExitCodeProcess(info.hProcess, &mut code) == 0 {
            code = 1;
        }
        CloseHandle(info.hProcess);
    }
    Relaunch::Finished(code)
}

pub fn message_box(text: &str, error: bool) {
    let text = wide(text);
    let caption = wide("mdfan");
    let style = MB_OK | if error { MB_ICONERROR } else { MB_ICONINFORMATION };
    // SAFETY: both strings are NUL-terminated.
    unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), caption.as_ptr(), style) };
}

thread_local! {
    static STOP_EVENT: std::cell::RefCell<Option<std::os::windows::io::OwnedHandle>> = const { std::cell::RefCell::new(None) };
}

/// The engine's stop event, open while this lives. Declare it after the writer lease so it
/// closes first: a successor that gets the lease never finds a stale event.
#[must_use]
pub struct StopEvent(());

impl Drop for StopEvent {
    fn drop(&mut self) {
        STOP_EVENT.with_borrow_mut(Option::take);
    }
}

pub fn create_stop_event() -> std::io::Result<StopEvent> {
    create_named_stop_event("Global\\mdfan-request-stop")
}

fn create_named_stop_event(name: &str) -> std::io::Result<StopEvent> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    let name = wide(name);
    let handle = unsafe { CreateEventW(std::ptr::null(), 1, 0, name.as_ptr()) };
    let error = unsafe { GetLastError() };
    if handle.is_null() { return Err(std::io::Error::from_raw_os_error(error as i32)); }
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    if error == ERROR_ALREADY_EXISTS { return Err(std::io::Error::other("conflicting stop event")); }
    STOP_EVENT.with_borrow_mut(|slot| {
        if slot.is_some() { return Err(std::io::Error::other("duplicate stop event")); }
        *slot = Some(handle);
        Ok(StopEvent(()))
    })
}

pub fn stop_requested() -> bool {
    use std::os::windows::io::AsRawHandle;
    STOP_EVENT.with_borrow(|slot| slot.as_ref().is_some_and(|event| unsafe { WaitForSingleObject(event.as_raw_handle(), 0) == 0 }))
}

pub fn signal_stop() -> std::io::Result<()> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle, AsRawHandle};
    let name = wide("Global\\mdfan-request-stop");
    let event = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) };
    if event.is_null() { return Err(std::io::Error::last_os_error()); }
    let event = unsafe { OwnedHandle::from_raw_handle(event) };
    if unsafe { SetEvent(event.as_raw_handle()) } == 0 { return Err(std::io::Error::last_os_error()); }
    Ok(())
}

/// Crisp menus and the right tray icon size on high-DPI screens.
pub fn set_dpi_awareness() {
    // SAFETY: a process-wide setting with a predefined context; failure (already set) is harmless.
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

/// Fan control should keep its pace while the machine is under full load.
pub fn raise_priority() {
    // SAFETY: the pseudo-handle of this process.
    unsafe { SetPriorityClass(GetCurrentProcess(), ABOVE_NORMAL_PRIORITY_CLASS) };
}

/// The engine's hidden top-level window (never shown): it receives sleep and resume, the
/// session's end, the taskbar's restart, the tray icon's clicks and the window's commands.
pub fn create_window(class: &str, proc_: WindowProc) -> Result<HWND, String> {
    let class = wide(class);
    let title = wide("mdfan engine");
    // SAFETY: the class name outlives registration and creation; the procedure is 'static.
    unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(proc_);
        wc.hInstance = instance;
        wc.lpszClassName = class.as_ptr();
        if RegisterClassW(&wc) == 0 {
            return Err(format!("the window class could not be registered: {}", std::io::Error::last_os_error()));
        }
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return Err(format!("the window could not be created: {}", std::io::Error::last_os_error()));
        }
        Ok(hwnd)
    }
}

pub fn destroy_window(hwnd: HWND) {
    // SAFETY: our own window, destroyed once on the thread that made it.
    unsafe { DestroyWindow(hwnd) };
}

pub fn register_message(name: &str) -> u32 {
    let name = wide(name);
    // SAFETY: NUL-terminated name.
    unsafe { RegisterWindowMessageW(name.as_ptr()) }
}

/// Lets these messages through from less privileged processes (UIPI): the window runs
/// unelevated, the engine elevated.
pub fn allow_messages(hwnd: HWND, messages: &[u32]) {
    for &message in messages {
        // SAFETY: our own window; no filter-status struct is wanted.
        if unsafe { ChangeWindowMessageFilterEx(hwnd, message, MSGFLT_ALLOW, std::ptr::null_mut()) } == 0 {
            crate::log::write(&format!(
                "message 0x{message:04X} could not be allowed through: {}",
                std::io::Error::last_os_error()
            ));
        }
    }
}

/// A running engine's window, if any.
pub fn find_engine_window(class: &str) -> Option<HWND> {
    let class = wide(class);
    // SAFETY: NUL-terminated class name; no title filter.
    let hwnd = unsafe { FindWindowW(class.as_ptr(), std::ptr::null()) };
    (!hwnd.is_null()).then_some(hwnd)
}

/// How much of a title or a class name is enough to tell a window by.
const TEXT_CCH: usize = 128;
/// A full image path is at most this many UTF-16 units (the room `GetModuleFileNameW`
/// documents for its own buffer).
const PATH_CCH: usize = 1024;

/// The first top-level window of another `mdfan.exe` process whose title names the mdfan
/// window (`fanctl_core::control::is_window_title`); the engine's own hidden window, whose
/// title starts with "mdfan" too, is excluded by its class. `Some` even when it is minimised.
pub fn find_mdfan_window() -> Option<HWND> {
    let mut found: Option<HWND> = None;
    let lparam: LPARAM = &mut found as *mut Option<HWND> as isize;
    // SAFETY: the callback runs before the call returns and only touches `found`.
    unsafe { EnumWindows(Some(enum_proc), lparam) };
    found
}

/// Restores and brings to the front a minimised window, then gives it the focus.
pub fn raise_window(hwnd: HWND) {
    // SAFETY: a window handle is safe to use even if it has gone away meanwhile.
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }
        SetForegroundWindow(hwnd);
    }
}

/// Whether `pid` runs `mdfan.exe` (whatever folder it lives in).
fn process_is_window_exe(pid: u32) -> bool {
    // SAFETY: the handle is closed below; the query right is the least that works here.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return false;
        }
        let mut path = [0u16; PATH_CCH];
        let mut len = PATH_CCH as u32;
        let ok = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut len);
        CloseHandle(process);
        ok != 0 && image_path_is_window_exe(&path[..(len as usize).min(PATH_CCH)])
    }
}

/// SAFETY: each call reads into buffers of the length given and reports what it wrote, and
/// `lparam` is the `Option<HWND>` the caller passed, alive for the whole enumeration.
unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> i32 {
    unsafe {
        let found = &mut *(lparam as *mut Option<HWND>);
        let mut title = [0u16; TEXT_CCH];
        let len = GetWindowTextW(hwnd, title.as_mut_ptr(), TEXT_CCH as i32) as usize;
        if !is_window_title(&String::from_utf16_lossy(&title[..len.min(TEXT_CCH)])) {
            return 1; // keep enumerating
        }
        let mut class = [0u16; TEXT_CCH];
        let len = GetClassNameW(hwnd, class.as_mut_ptr(), TEXT_CCH as i32) as usize;
        if String::from_utf16_lossy(&class[..len.min(TEXT_CCH)]) == ENGINE_WINDOW_CLASS {
            return 1;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 || pid == GetCurrentProcessId() || !process_is_window_exe(pid) {
            return 1;
        }
        *found = Some(hwnd);
        0 // found: stop
    }
}

/// A child process for a fixed system program, started without the caller's environment.
/// The logon task runs the engine elevated with no consent prompt, so variables the user can set
/// for their own account (`COR_PROFILER`, `PSModulePath`, `__PSLockdownPolicy` and the like)
/// must not reach a program it starts. Only the Windows folder variables are passed, taken from
/// the system, not from the environment.
pub fn system_command(program: &std::path::Path) -> std::io::Result<std::process::Command> {
    let windows = windows_dir().ok_or_else(|| std::io::Error::other("the Windows folder could not be found"))?;
    let system = system_dir().ok_or_else(|| std::io::Error::other("the system folder could not be found"))?;
    let mut command = std::process::Command::new(program);
    command.env_clear().current_dir(&system).env("SystemRoot", &windows).env("windir", &windows);
    if let Some(std::path::Component::Prefix(drive)) = windows.components().next() {
        command.env("SystemDrive", drive.as_os_str());
    }
    Ok(command)
}

/// System32's Windows PowerShell under [`system_command`], with only its own module folder.
pub fn powershell_command() -> std::io::Result<std::process::Command> {
    let system = system_dir().ok_or_else(|| std::io::Error::other("the system folder could not be found"))?;
    let mut command = system_command(&system.join(r"WindowsPowerShell\v1.0\powershell.exe"))?;
    command.env("PSModulePath", system.join(r"WindowsPowerShell\v1.0\Modules"));
    Ok(command)
}

/// (Re)arms the window's timer: `WM_TIMER` every `ms`. Timers are dispatched inside modal loops
/// too (the tray menu, a message box), so the engine keeps ticking while one is open.
pub fn set_timer(hwnd: HWND, id: usize, ms: u32) -> std::io::Result<()> {
    // SAFETY: our own window; no timer procedure, so WM_TIMER goes to the window procedure.
    if unsafe { SetTimer(hwnd, id, ms.max(10), None) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

pub fn kill_timer(hwnd: HWND, id: usize) {
    // SAFETY: our own window and timer id.
    unsafe { KillTimer(hwnd, id) };
}

/// Ends the message loop once the current message is handled.
pub fn post_quit() {
    // SAFETY: posts WM_QUIT to this thread's queue.
    unsafe { PostQuitMessage(0) };
}

/// The thread's message loop, until `WM_QUIT` (or a `GetMessageW` failure).
pub fn message_loop() {
    // SAFETY: a plain message loop on this thread's queue.
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn folder(get: unsafe extern "system" fn(*mut u16, u32) -> u32) -> Option<PathBuf> {
    let mut buffer = [0u16; 260];
    // SAFETY: the buffer and its length match; the call writes at most that many characters.
    let len = unsafe { get(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    (len > 0 && len < buffer.len()).then(|| PathBuf::from(String::from_utf16_lossy(&buffer[..len])))
}

/// `C:\Windows\System32`, from the system, not from the environment.
pub fn system_dir() -> Option<PathBuf> {
    folder(GetSystemDirectoryW)
}

/// `C:\Windows`, from the system.
pub fn windows_dir() -> Option<PathBuf> {
    folder(GetWindowsDirectoryW)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_are_quoted_only_when_needed() {
        let args = vec!["install".to_string(), "a b".to_string(), String::new()];
        assert_eq!(quote_args(&args), "install \"a b\" \"\"");
        assert_eq!(quote_args(&[]), "");
    }

    #[test]
    fn the_stop_event_closes_with_its_guard_so_a_successor_can_create_it() {
        let name = format!("Local\\mdfan-test-stop-{}", std::process::id());
        let first = create_named_stop_event(&name).unwrap();
        assert!(!stop_requested());
        drop(first);
        // Before the fix the handle lived until thread exit: the next engine found it.
        let second = create_named_stop_event(&name).unwrap();
        drop(second);
    }

    #[test]
    fn system_programs_start_without_the_callers_environment() {
        assert!(std::env::var_os("TEMP").is_some(), "the test process has a user environment");
        let cmd = system_dir().unwrap().join("cmd.exe");
        let output = system_command(&cmd).unwrap().args(["/d", "/c", "set"]).output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout).to_ascii_uppercase();
        assert!(text.contains("SYSTEMROOT=") && text.contains("WINDIR="), "{text}");
        for inherited in ["TEMP=", "PATH=", "USERPROFILE=", "PSMODULEPATH="] {
            assert!(!text.lines().any(|line| line.starts_with(inherited)), "{inherited} reached the child: {text}");
        }
        let output = powershell_command().unwrap()
            .args(["-NoProfile", "-NonInteractive", "-Command", "$env:PSModulePath; [Environment]::GetFolderPath('ProgramFiles')"])
            .output().unwrap();
        assert!(output.status.success());
        let text = String::from_utf8_lossy(&output.stdout);
        let mut lines = text.lines();
        assert!(lines.next().unwrap().ends_with(r"WindowsPowerShell\v1.0\Modules"), "{text}");
        assert!(lines.next().unwrap().ends_with("Program Files"), "{text}");
        // schtasks starts in it too (`/?` only prints its usage).
        let schtasks = system_dir().unwrap().join("schtasks.exe");
        assert!(system_command(&schtasks).unwrap().arg("/?").output().unwrap().status.success());
    }

    #[test]
    fn system_folders_are_absolute() {
        let system = system_dir().unwrap();
        assert!(system.is_absolute() && system.join("schtasks.exe").exists());
        assert!(windows_dir().unwrap().join("explorer.exe").exists());
    }
}
