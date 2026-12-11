//! One main window: a named mutex per kind (the real window and the demo each have their own,
//! so the demo may run alongside the real one). A second start finds the window that is
//! already open — another process's `mdfan.exe`, its title naming the mdfan window, the
//! engine's hidden window excluded by its class — restores it if it is minimised, brings it to
//! the front, and exits.
//!
//! The engine's tray "Open" runs the same finder (`fanctld`'s `win`); the pure half of the
//! decision lives in `fanctl_core::control`.

use std::ptr;

use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcessId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, SetForegroundWindow,
    ShowWindow, SW_RESTORE,
};

use fanctl_core::control::{
    ENGINE_WINDOW_CLASS, image_path_is_window_exe, is_demo_window_title, is_real_window_title,
};

/// How much of a title or a class name is enough to tell a window by.
const TEXT_CCH: usize = 128;
/// A full image path is at most this many UTF-16 units (the same room `GetModuleFileNameW`
/// documents for its own buffer).
const PATH_CCH: usize = 1024;

/// How claiming the mutex ended.
pub enum Claim {
    /// This process holds it: run the window.
    Held(Guard),
    /// Another window of this kind is open already: it was raised; exit.
    Other,
    /// Exclusion or activation could not be confirmed.
    Failed(String),
}

/// Holds the mutex for the window's whole life.
pub struct Guard(HANDLE);

impl Drop for Guard {
    fn drop(&mut self) {
        // SAFETY: our own handle, closed once.
        unsafe { CloseHandle(self.0) };
    }
}

/// Claims `name` for this process. On [`Claim::Other`] the window already open under that
/// mutex has been raised.
pub fn claim(name: &str) -> Claim {
    let wide_name: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: the name is NUL-terminated; default security, not initially owned.
    let handle = unsafe { CreateMutexW(ptr::null(), 0, wide_name.as_ptr()) };
    // SAFETY: read right after the call it belongs to.
    let error = unsafe { GetLastError() };
    if handle.is_null() {
        return Claim::Failed(format!("Could not claim the editor lock: {}", std::io::Error::from_raw_os_error(error as i32)));
    }
    if error == ERROR_ALREADY_EXISTS {
        // SAFETY: our own handle.
        unsafe { CloseHandle(handle) };
        return if wait_for_window(|| raise_open_window(name.ends_with("demo")), || std::thread::sleep(std::time::Duration::from_millis(100))) {
            Claim::Other
        } else { Claim::Failed("Another editor holds the lock, but its window did not become available.".into()) };
    }
    Claim::Held(Guard(handle))
}

/// Restores and brings to the front the already-open window of this kind, if there is one.
fn raise_open_window(demo: bool) -> bool {
    if let Some(hwnd) = find(demo) {
        // SAFETY: a window handle is safe to use even if it has gone away meanwhile.
        unsafe {
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            SetForegroundWindow(hwnd);
        }
        return true;
    }
    false
}

fn wait_for_window(mut activate: impl FnMut() -> bool, mut wait: impl FnMut()) -> bool {
    for _ in 0..30 {
        if activate() { return true; }
        wait();
    }
    activate()
}

/// The first window of another `mdfan.exe` process whose title names this kind of mdfan
/// window: the real one (`demo = false`) or the demo's. The engine's own hidden window (its
/// title starts with "mdfan" too) is excluded by its class.
fn find(demo: bool) -> Option<HWND> {
    let mut finder = Finder { demo, found: None };
    let lparam: LPARAM = &mut finder as *mut Finder as isize;
    // SAFETY: the callback runs before the call returns and only touches `finder`.
    unsafe { EnumWindows(Some(enum_proc), lparam) };
    finder.found
}

struct Finder {
    demo: bool,
    found: Option<HWND>,
}

unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> i32 {
    // SAFETY: each call reads into buffers of the length given and reports what it wrote, and
    // `lparam` is the `Finder` the caller passed, alive for the whole enumeration.
    unsafe {
        let finder = &mut *(lparam as *mut Finder);
        let mut title = [0u16; TEXT_CCH];
        let len = GetWindowTextW(hwnd, title.as_mut_ptr(), TEXT_CCH as i32) as usize;
        let title = String::from_utf16_lossy(&title[..len.min(TEXT_CCH)]);
        let ours = if finder.demo { is_demo_window_title(&title) } else { is_real_window_title(&title) };
        if !ours {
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
        finder.found = Some(hwnd);
        0 // found: stop
    }
}

/// Whether `pid` runs `mdfan.exe` (whatever folder it lives in).
fn process_is_window_exe(pid: u32) -> bool {
    // SAFETY: the handle is closed below; the query right is the least that works unelevated.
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

#[cfg(test)]
mod tests {
    use fanctl_core::control::{image_path_is_window_exe, is_demo_window_title, is_real_window_title};

    #[test]
    fn activation_waits_for_startup_and_times_out() {
        let mut calls = 0;
        assert!(super::wait_for_window(|| { calls += 1; calls == 4 }, || {}));
        let mut waits = 0;
        assert!(!super::wait_for_window(|| false, || waits += 1));
        assert_eq!(waits, 30);
    }

    #[test]
    fn the_real_and_the_demo_window_are_told_apart() {
        assert!(is_real_window_title("mdfan"));
        assert!(!is_real_window_title("mdfan (demo)"));
        assert!(is_demo_window_title("mdfan (demo)"));
        assert!(!is_demo_window_title("mdfan"));
    }

    #[test]
    fn an_image_path_is_the_window_exe_by_its_file_name_alone() {
        let text = |s: &str| s.encode_utf16().collect::<Vec<_>>();
        assert!(image_path_is_window_exe(&text("C:\\Program Files\\mdfan\\mdfan.exe")));
        assert!(!image_path_is_window_exe(&text("C:\\x\\mdfan-engine.exe")));
    }
}
