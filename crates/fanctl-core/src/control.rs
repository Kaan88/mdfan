//! How the window talks to the engine, beyond the config file and the status block: a few
//! posted messages to the engine's hidden window, and the names both sides use.
//!
//! The engine's window is a hidden top-level window, not a message-only one: Windows sends
//! sleep and resume, shutdown and the taskbar's restart only to top-level windows.
//!
//! The engine runs elevated and the window does not, so Windows' message filter (UIPI) would
//! drop these; the engine lets exactly these messages through with `ChangeWindowMessageFilterEx`.
//! Find the window with `FindWindowW(ENGINE_WINDOW_CLASS, null)` and
//! `PostMessageW` one of the messages below. A message carries no reply: its effect shows in the
//! status block on the next tick (the `Paused` state, a channel's `identify` countdown and
//! its hold flag).
//!
//! Windows lets a message on that list through from any program on the desktop, whatever its
//! rights, and a posted message does not name its sender. So each message is safe to take
//! from anyone: the engine decides what it does and keeps its own limits.

/// The class name of the engine's hidden window.
pub const ENGINE_WINDOW_CLASS: &str = "mdfan-engine";

/// `WM_APP` (0x8000) based, so no system message collides.
const WM_APP: u32 = 0x8000;

/// Run one header at full speed for [`IDENTIFY_SECONDS`], to see which fan it is. `wParam` is
/// the board's header index. An unassigned header is returned to the BIOS afterward.
pub const MSG_IDENTIFY: u32 = WM_APP + 1;
/// Hand every fan back to the BIOS until [`MSG_RESUME`]. No parameters.
pub const MSG_PAUSE: u32 = WM_APP + 2;
/// Take control again after [`MSG_PAUSE`]. No parameters.
pub const MSG_RESUME: u32 = WM_APP + 3;
/// Hand every fan back to the BIOS and exit. Not let through the message filter, so only an
/// elevated process (`mdfan-engine uninstall`) can send it.
pub const MSG_EXIT: u32 = WM_APP + 4;
/// Hold one header at a fixed duty in place of its curve. `wParam` is the board's header
/// index and `lParam` the duty in percent, 0 to 100. Any other `lParam` ([`HOLD_END`]) ends
/// the hold. A hold lasts [`HOLD_SECONDS`]: post the message again to renew it or to change
/// its duty.
///
/// The engine takes a hold only while it controls the fans, and only for a header with a
/// profile. The pump minimum applies; the header's configured minimum, start and stop duties
/// do not. Its curve keeps running unseen and takes over when the hold ends:
/// - when the hold is not renewed or is ended,
/// - when the engine gives the fans back (pause, Fan Control, sleep, exit) or the header
///   loses its profile,
/// - when the header's curve is at its failsafe: its temperature input is missing or at 100 °C,
/// - for every hold, when the CPU reading is missing (or the GPU reading, if the engine ever
///   had one) or either reads 100 °C.
///
/// After 100 °C the headers that were held run at full duty, and no hold is taken, until the
/// CPU and the GPU are below 90 °C: a curve on an average or with a slow response may still ask
/// for little then. A header a hold slowed that reads 0 RPM at the end, or has no speed
/// reading, first runs at full duty for two seconds or the longer Duration set for it, and up
/// to eight more while it still reads 0 RPM, unless its curve wants it stopped. The
/// status block marks a held header with [`HELD`](crate::status::HELD) and one at full duty
/// after a hold with [`AFTER_HOLD`](crate::status::AFTER_HOLD).
///
/// The engine does not tell senders apart, so the last message counts. Programs of mdfan take
/// turns through [`Exclusive`](crate::hold::Exclusive).
pub const MSG_HOLD: u32 = WM_APP + 5;

/// How long an Identify run lasts.
pub const IDENTIFY_SECONDS: u8 = 5;
/// How long a hold lasts unless [`MSG_HOLD`] renews it.
pub const HOLD_SECONDS: u8 = 10;
/// The `lParam` of [`MSG_HOLD`] that ends a hold.
pub const HOLD_END: isize = -1;

/// The duty an `lParam` of [`MSG_HOLD`] asks for; `None` ends the hold.
pub fn hold_duty(lparam: isize) -> Option<u8> {
    u8::try_from(lparam).ok().filter(|duty| *duty <= 100)
}

/// The Task Scheduler task that starts the engine at logon, elevated (`mdfan-engine install`).
/// The window starts a stopped engine with `schtasks /Run /TN "mdfan engine"`.
pub const TASK_NAME: &str = "mdfan engine";

/// The two programs, side by side in one folder.
pub const ENGINE_EXE: &str = "mdfan-engine.exe";
pub const WINDOW_EXE: &str = "mdfan.exe";

/// The main window's title. Both the window's own single-instance check and the engine's tray
/// "Open" find it by this prefix (`is_window_title`); the demo window appends " (demo)", which
/// the real window's check refuses so the two can run side by side.
pub const WINDOW_TITLE: &str = "mdfan";

/// The named mutexes saying a window of this user session is open already: the real one and
/// the demo's, so the demo may run alongside the real window.
pub const WINDOW_MUTEX: &str = "Local\\mdfan-window";
pub const DEMO_WINDOW_MUTEX: &str = "Local\\mdfan-window-demo";
/// Set on the real window while its configuration has pending edits.
pub const CONFIG_EDITS_PROPERTY: &str = "mdfan.ConfigurationEdits";

/// Set by the engine on an open window when the user asks the tray for an update: the window
/// goes to Settings and takes the property off again.
pub const SHOW_UPDATE_PROPERTY: &str = "mdfan.ShowUpdate";
/// Opens the window on Settings with an update check.
pub const SHOW_UPDATE_ARG: &str = "--show-update";
/// `mdfan.exe` without a window, started by the engine with the desktop user's rights: goes
/// online at most once a day and answers with one of the exit codes below. The elevated engine
/// itself never goes online.
pub const CHECK_UPDATE_ARG: &str = "--check-update";
/// Nothing to offer: up to date, or checks are off.
pub const UPDATE_NONE: u8 = 0;
/// A newer version is available and the tray announced it before.
pub const UPDATE_KNOWN: u8 = 10;
/// A newer version is available and was not announced yet.
pub const UPDATE_NEW: u8 = 11;

/// Whether a top-level window's title names the mdfan window (`mdfan`, `mdfan (demo)`, …).
pub fn is_window_title(title: &str) -> bool {
    title.starts_with(WINDOW_TITLE)
}

/// Whether `title` names a real (non-demo) mdfan window.
pub fn is_real_window_title(title: &str) -> bool {
    is_window_title(title) && !is_demo_window_title(title)
}

/// Whether `title` names the demo window.
pub fn is_demo_window_title(title: &str) -> bool {
    title.starts_with(&format!("{WINDOW_TITLE} (demo)"))
}

/// Whether a full image path (UTF-16, no NUL) names the window program, whatever folder it
/// lives in: its file name is `mdfan.exe`, case-insensitively over the ASCII of its name.
pub fn image_path_is_window_exe(path: &[u16]) -> bool {
    const EXE: [char; 9] = ['m', 'd', 'f', 'a', 'n', '.', 'e', 'x', 'e'];
    let name = path.rsplit(|&c| c == b'\\' as u16 || c == b'/' as u16).next().unwrap_or(&[]);
    name.len() == EXE.len()
        && std::iter::zip(name, EXE).all(|(a, b)| {
            char::from_u32(u32::from(*a)).is_some_and(|c| c.to_ascii_lowercase() == b)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_titles_match_by_prefix_and_the_demo_is_told_apart() {
        assert!(is_window_title("mdfan"));
        assert!(is_window_title("mdfan (demo)"));
        assert!(is_window_title("mdfan (demo) \u{b7} Curves"), "a suffix of its own is fine");
        // The prefix is deliberately loose; the finder also checks the process is mdfan.exe.
        assert!(is_window_title("mdfanish"));
        assert!(is_real_window_title("mdfan"));
        assert!(!is_real_window_title("mdfan (demo)"));
        assert!(!is_real_window_title("mdfan (demo) \u{b7} Curves"));
        assert!(!is_real_window_title("not mdfan"));
        assert!(is_demo_window_title("mdfan (demo)"));
        assert!(!is_demo_window_title("mdfan"));
    }

    #[test]
    fn a_hold_carries_a_duty_of_0_to_100_and_anything_else_ends_it() {
        assert_eq!(hold_duty(0), Some(0));
        assert_eq!(hold_duty(100), Some(100));
        assert_eq!(hold_duty(101), None);
        assert_eq!(hold_duty(HOLD_END), None);
        assert_eq!(hold_duty(256), None, "not taken as 0 by truncation");
        assert_eq!(hold_duty(isize::MIN), None);
    }

    #[test]
    fn an_image_path_is_the_window_exe_by_its_file_name_alone() {
        let text = |s: &str| s.encode_utf16().collect::<Vec<_>>();
        assert!(image_path_is_window_exe(&text("C:\\Program Files\\mdfan\\mdfan.exe")));
        assert!(image_path_is_window_exe(&text("C:\\tools\\MDFAN.EXE")));
        assert!(image_path_is_window_exe(&text("mdfan.exe")));
        assert!(image_path_is_window_exe(&text("D:/x/mdfan.exe")));
        assert!(!image_path_is_window_exe(&text("C:\\x\\mdfan-engine.exe")));
        assert!(!image_path_is_window_exe(&text("C:\\x\\mdfanish.exe")));
        assert!(!image_path_is_window_exe(&text("C:\\x\\")));
        assert!(!image_path_is_window_exe(&[]));
    }
}
