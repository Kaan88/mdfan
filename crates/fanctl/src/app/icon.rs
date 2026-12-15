//! The window's icon on Windows. The toolkit draws the whole frame itself and sets no icon
//! (its `icon_png` is X11-only) and does not expose the window handle, so this finds the
//! process's own top-level window and hands it the icon embedded as resource 1 (`mdfan.rc`)
//! with `WM_SETICON`, at the system's small and large sizes.
//!
//! [`apply`] is cheap and idempotent: one `EnumWindows` pass until the icon has landed, and
//! nothing at all after that. The host calls it at `start` and from the one-second tick, so it
//! works whether or not the window was shown yet at `start`.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

use fanctl_core::control::CONFIG_EDITS_PROPERTY;

use windows_sys::Win32::Foundation::{HWND, LPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetSystemMetrics, GetWindowLongPtrW, GetWindowTextW, GetWindowThreadProcessId,
    IsWindowVisible, LoadImageW, RemovePropW, SendMessageW, SetPropW, GWL_EXSTYLE, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR,
    SM_CXICON, SM_CXSMICON, SM_CYICON, SM_CYSMICON, WM_SETICON, WS_EX_TOOLWINDOW,
};

/// The resource the build script embeds the icon as.
const RESOURCE: usize = 1;

/// The icon has landed (or been given up on): nothing left to do this run.
static APPLIED: AtomicBool = AtomicBool::new(false);
static WINDOW: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static PENDING: AtomicBool = AtomicBool::new(false);

pub(super) fn owner() -> HWND {
    WINDOW.load(Ordering::Relaxed)
}

pub fn set_config_pending(pending: bool) {
    let hwnd = WINDOW.load(Ordering::Relaxed);
    if hwnd.is_null() || PENDING.load(Ordering::Relaxed) == pending {
        return;
    }
    let property: Vec<u16> = CONFIG_EDITS_PROPERTY.encode_utf16().chain([0]).collect();
    // SAFETY: this is our own window and the property value is an opaque non-null flag.
    let changed = unsafe {
        if pending {
            SetPropW(hwnd, property.as_ptr(), std::ptr::dangling_mut::<c_void>()) != 0
        } else {
            RemovePropW(hwnd, property.as_ptr());
            true
        }
    };
    if changed {
        PENDING.store(pending, Ordering::Relaxed);
    }
}

/// Puts the brand icon on the process's top-level window, once per run. If the window is not up
/// yet the next call looks again; once a window has been found it stops trying, so a missing
/// icon resource costs one pass, not one a second forever.
pub fn apply() {
    if APPLIED.load(Ordering::Relaxed) {
        return;
    }
    // SAFETY: every call is a plain Win32 query, a load from this module's own resources, or a
    // message to the process's own window; the two `HICON`s belong to the window after
    // `WM_SETICON` and are never destroyed here (they live as long as the process).
    unsafe {
        let mut found: HWND = std::ptr::null_mut();
        let mut search = Search { pid: GetCurrentProcessId(), found: &mut found };
        EnumWindows(Some(looking), &mut search as *mut Search as LPARAM);
        if found.is_null() {
            return; // no window up yet: the next tick tries once more
        }
        WINDOW.store(found, Ordering::Relaxed);
        let module = GetModuleHandleW(std::ptr::null());
        let name = RESOURCE as windows_sys::core::PCWSTR; // MAKEINTRESOURCEW(1)
        let small = LoadImageW(
            module,
            name,
            IMAGE_ICON,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            LR_DEFAULTCOLOR,
        );
        let big = LoadImageW(
            module,
            name,
            IMAGE_ICON,
            GetSystemMetrics(SM_CXICON),
            GetSystemMetrics(SM_CYICON),
            LR_DEFAULTCOLOR,
        );
        if !small.is_null() {
            SendMessageW(found, WM_SETICON, ICON_SMALL as usize, small as LPARAM);
        }
        if !big.is_null() {
            SendMessageW(found, WM_SETICON, ICON_BIG as usize, big as LPARAM);
        }
        // Done either way: the resource is not going to appear later in this run.
        APPLIED.store(true, Ordering::Relaxed);
    }
}

/// What the `EnumWindows` walk carries: this process's id and where to leave the window it
/// finds. (The callback cannot borrow, so the `HWND` goes through a raw pointer.)
struct Search {
    pid: u32,
    found: *mut HWND,
}

/// The walk: the first visible window of this process that is not a tool window and is titled
/// "mdfan …" (the window's own title is "mdfan" or "mdfan (demo)"). Returns 0 to stop the
/// enumeration.
unsafe extern "system" fn looking(hwnd: HWND, lparam: LPARAM) -> i32 {
    // SAFETY: the pointer points at the `Search` the enumeration was given, and this runs
    // while `EnumWindows` waits for the answer.
    let search = unsafe { &mut *(lparam as *mut Search) };
    // SAFETY: plain Win32 queries on the window the enumeration handed over.
    unsafe {
        let ours = GetWindowThreadProcessId(hwnd, std::ptr::null_mut()) == search.pid;
        let shown = IsWindowVisible(hwnd) != 0;
        let plain = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & (WS_EX_TOOLWINDOW as isize) == 0;
        if !(ours && shown && plain) {
            return 1;
        }
        let mut title = [0u16; 32]; // "mdfan (demo)" and a NUL fit
        let len = GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32).max(0) as usize;
        let named = String::from_utf16_lossy(&title[..len.min(title.len() - 1)]).starts_with("mdfan");
        if named {
            search.found.write(hwnd);
            0
        } else {
            1
        }
    }
}
