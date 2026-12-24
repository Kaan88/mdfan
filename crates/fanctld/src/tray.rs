//! The tray icon and its menu.

pub(crate) mod numbers;
use std::cell::Cell;
use fanctl_core::configurations::Name;
use windows_sys::Win32::Foundation::{HWND, POINT};
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_ERROR, NIIF_INFO, NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconFromResourceEx, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos, GetSystemMetrics,
    HICON, LR_DEFAULTCOLOR, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, PostMessageW, SM_CXSMICON, SetForegroundWindow,
    SetMenuDefaultItem, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WM_APP, WM_NULL,
};

use crate::{daemon::StallAlert, win::wide};

/// The tray icon's callback message.
pub const WM_TRAY: u32 = WM_APP + 10;
const TRAY_ID: u32 = 1;

/// TaskbarCreated can arrive while Explorer still owns the same HWND/ID.
/// Refresh an existing registration first. A duplicate ADD alone would fail
/// indefinitely once our local cache has been invalidated.
fn publish_icon(data: &NOTIFYICONDATAW) -> bool {
    // SAFETY: both calls synchronously consume the initialized notification data.
    unsafe { Shell_NotifyIconW(NIM_MODIFY, data) != 0 || Shell_NotifyIconW(NIM_ADD, data) != 0 }
}

static ICON_FILE: &[u8] = include_bytes!("../../../assets/logo/mdfan.ico");

/// One image of an `.ico` file: its pixel size and where its bytes are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IcoEntry {
    pub size: u32,
    pub offset: usize,
    pub len: usize,
}

/// The images of an `.ico` file (the ICONDIR header and its 16-byte entries).
pub fn ico_entries(ico: &[u8]) -> Vec<IcoEntry> {
    let word = |at: usize| ico.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let dword = |at: usize| ico.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    if word(2) != Some(1) {
        return Vec::new();
    }
    let count = usize::from(word(4).unwrap_or(0));
    (0..count)
        .filter_map(|index| {
            let at = 6 + index * 16;
            let width = u32::from(*ico.get(at)?);
            let len = dword(at + 8)? as usize;
            let offset = dword(at + 12)? as usize;
            (offset.checked_add(len)? <= ico.len()).then_some(IcoEntry {
                size: if width == 0 { 256 } else { width },
                offset,
                len,
            })
        })
        .collect()
}

/// The smallest image at least `want` pixels wide, else the largest.
pub fn pick_entry(entries: &[IcoEntry], want: u32) -> Option<IcoEntry> {
    entries
        .iter()
        .filter(|entry| entry.size >= want)
        .min_by_key(|entry| entry.size)
        .or_else(|| entries.iter().max_by_key(|entry| entry.size))
        .copied()
}

fn load_icon() -> HICON {
    // SAFETY: a plain metric query.
    let want = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16) as u32;
    let Some(entry) = pick_entry(&ico_entries(ICON_FILE), want) else {
        return std::ptr::null_mut();
    };
    let bytes = &ICON_FILE[entry.offset..entry.offset + entry.len];
    // SAFETY: `bytes` is one complete icon image (PNG) from the embedded file.
    unsafe {
        CreateIconFromResourceEx(bytes.as_ptr(), bytes.len() as u32, 1, 0x0003_0000, want as i32, want as i32, LR_DEFAULTCOLOR)
    }
}

pub struct Tray {
    hwnd: HWND,
    icon: HICON,
    numbers: numbers::Numbers,
    shown: bool,
    /// The last notification was the update one, so a click on it opens the update.
    update_notice: Cell<bool>,
}

fn copy_tip(dst: &mut [u16], text: &str) {
    dst.fill(0);
    let limit = dst.len() - 1;
    let mut remaining = &mut dst[..limit];
    for ch in text.chars() {
        if ch.len_utf16() > remaining.len() {
            break;
        }
        let (units, rest) = remaining.split_at_mut(ch.len_utf16());
        ch.encode_utf16(units);
        remaining = rest;
    }
}

impl Tray {
    pub fn new(hwnd: HWND) -> Self {
        Tray { hwnd, icon: load_icon(), numbers: Default::default(), shown: false, update_notice: Cell::new(false) }
    }

    fn data(&self, tip: &str) -> NOTIFYICONDATAW {
        // SAFETY: an all-zero NOTIFYICONDATAW is a valid empty struct.
        let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = self.hwnd;
        data.uID = TRAY_ID;
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = WM_TRAY;
        data.hIcon = self.icon;
        copy_tip(&mut data.szTip, tip);
        data
    }

    /// Reconcile registrations after startup or a taskbar recreation notification.
    pub fn add(&mut self, tip: &str) {
        self.numbers.invalidated();
        self.set_tip(tip);
    }

    /// Update the status icon while no sensor icon is known to be visible.
    pub fn set_tip(&mut self, tip: &str) {
        if self.numbers.first_visible().is_some() { return; }
        self.shown = publish_icon(&self.data(tip));
    }

    pub fn stall_alert(&self, alert: &StallAlert) {
        self.balloon(alert.title(), &alert.fan, alert.pump);
    }

    pub fn balloon(&self, title: &str, message: &str, urgent: bool) {
        self.notify(title, message, if urgent { NIIF_ERROR } else { NIIF_WARNING });
    }

    pub fn update_balloon(&self) {
        self.notify("mdfan update available", "Click to open mdfan and install it.", NIIF_INFO);
        self.update_notice.set(true);
    }

    /// Whether the notification just clicked was the update one.
    pub fn take_update_notice(&self) -> bool {
        self.update_notice.take()
    }

    fn notify(&self, title: &str, message: &str, flags: u32) {
        self.update_notice.set(false);
        let mut data = self.data("");
        data.uID = self.numbers.first_visible().unwrap_or(TRAY_ID);
        data.uFlags = NIF_INFO;
        data.dwInfoFlags = flags;
        copy_tip(&mut data.szInfoTitle, title);
        copy_tip(&mut data.szInfo, message);
        // SAFETY: the structure is fully initialized for our tray icon.
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
    }

    pub fn sync_sensors(&mut self, samples: &[numbers::Sample], tip: &str) {
        self.numbers.sync(self.hwnd, samples);
        if self.numbers.first_visible().is_some() {
            if self.shown {
                let data = self.data("");
                // Keep the main icon until a number has been registered with Explorer.
                if unsafe { Shell_NotifyIconW(NIM_DELETE, &data) } != 0 { self.shown = false; }
            }
        } else if !self.shown {
            self.set_tip(tip);
        }
    }

    pub fn remove(&mut self) {
        self.numbers.sync(self.hwnd, &[]);
        let data = self.data("");
        // SAFETY: as in `add`.
        unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
        self.shown = false;
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        if !self.icon.is_null() {
            // SAFETY: the icon was created by CreateIconFromResourceEx and is ours.
            unsafe { DestroyIcon(self.icon) };
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    Open,
    Update,
    Pause,
    Resume,
    Exit,
    Configuration(Name),
}

const ID_OPEN: usize = 1;
const ID_PAUSE: usize = 2;
const ID_RESUME: usize = 3;
const ID_EXIT: usize = 4;
const ID_UPDATE: usize = 5;
const ID_CONFIGURATION: usize = 16;

/// The right-click menu, at the pointer. `paused` picks Pause or Resume; `update` adds the
/// entry for a newer version.
pub fn show_menu(hwnd: HWND, paused: bool, update: bool, names: &[Name], active: Option<&Name>, pending_edits: bool) -> Option<Choice> {
    let open = wide("Open mdfan");
    let available = wide("Update available…");
    let pause = wide("Pause control (fans back to BIOS)");
    let resume = wide("Resume control");
    let exit = wide("Exit (fans back to BIOS)");
    // SAFETY: the menu is created, shown and destroyed here; the strings outlive it.
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return None;
        }
        AppendMenuW(menu, MF_STRING, ID_OPEN, open.as_ptr());
        if update {
            AppendMenuW(menu, MF_STRING, ID_UPDATE, available.as_ptr());
        }
        if paused {
            AppendMenuW(menu, MF_STRING, ID_RESUME, resume.as_ptr());
        } else {
            AppendMenuW(menu, MF_STRING, ID_PAUSE, pause.as_ptr());
        }
        if !names.is_empty() {
            let submenu = CreatePopupMenu();
            if !submenu.is_null() {
                if pending_edits {
                    let pending = wide("Apply or discard pending edits in mdfan");
                    AppendMenuW(submenu, MF_STRING | MF_GRAYED, 0, pending.as_ptr());
                    AppendMenuW(submenu, MF_SEPARATOR, 0, std::ptr::null());
                }
                for (index, name) in names.iter().enumerate() {
                    let label = wide(name.as_str());
                    let checked = if active == Some(name) { MF_CHECKED } else { 0 };
                    let disabled = if pending_edits || checked != 0 { MF_GRAYED } else { 0 };
                    AppendMenuW(submenu, MF_STRING | checked | disabled, ID_CONFIGURATION + index, label.as_ptr());
                }
                let label = wide("Configuration");
                if AppendMenuW(menu, MF_POPUP, submenu as usize, label.as_ptr()) == 0 {
                    DestroyMenu(submenu);
                }
            }
        }
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(menu, MF_STRING, ID_EXIT, exit.as_ptr());
        SetMenuDefaultItem(menu, ID_OPEN as u32, 0);
        let mut point = POINT { x: 0, y: 0 };
        GetCursorPos(&mut point);
        // Without this the menu does not close when the user clicks elsewhere.
        SetForegroundWindow(hwnd);
        let chosen = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, point.x, point.y, 0, hwnd, std::ptr::null());
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(menu);
        match chosen as usize {
            ID_OPEN => Some(Choice::Open),
            ID_UPDATE => Some(Choice::Update),
            ID_PAUSE => Some(Choice::Pause),
            ID_RESUME => Some(Choice::Resume),
            ID_EXIT => Some(Choice::Exit),
            id if id >= ID_CONFIGURATION => names.get(id - ID_CONFIGURATION).cloned().map(Choice::Configuration),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_embedded_icon_has_a_small_image() {
        let entries = ico_entries(ICON_FILE);
        assert!(entries.len() >= 2);
        assert_eq!(pick_entry(&entries, 16).map(|e| e.size), Some(16));
        assert_eq!(pick_entry(&entries, 30).map(|e| e.size), Some(32));
        assert_eq!(pick_entry(&entries, 999).map(|e| e.size), Some(256), "too big: the largest there is");
        let png = &ICON_FILE[entries[0].offset..entries[0].offset + 4];
        assert_eq!(png, b"\x89PNG");
    }

    #[test]
    fn a_broken_file_has_no_images() {
        assert!(ico_entries(b"").is_empty());
        assert!(ico_entries(&[0, 0, 2, 0, 1, 0]).is_empty(), "a cursor file, not an icon");
        assert!(ico_entries(&[0, 0, 1, 0, 1, 0, 16]).is_empty(), "a cut-off entry");
    }

    #[test]
    fn long_tips_are_cut() {
        let mut tip = [1u16; 128];
        copy_tip(&mut tip, &"x".repeat(300));
        assert_eq!(tip[126], u16::from(b'x'));
        assert_eq!(tip[127], 0);
    }
}
