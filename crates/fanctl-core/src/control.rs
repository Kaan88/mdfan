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
//! status block on the next tick (the `Paused` state, a channel's `identify` countdown).

/// The class name of the engine's hidden window.
pub const ENGINE_WINDOW_CLASS: &str = "mdfan-engine";

/// `WM_APP` (0x8000) based, so no system message collides.
const WM_APP: u32 = 0x8000;

/// Run one header at full speed for [`IDENTIFY_SECONDS`], to see which fan it is. `wParam` is
/// the channel index 0..=7; a channel without a profile is ignored.
pub const MSG_IDENTIFY: u32 = WM_APP + 1;
/// Hand every fan back to the BIOS until [`MSG_RESUME`]. No parameters.
pub const MSG_PAUSE: u32 = WM_APP + 2;
/// Take control again after [`MSG_PAUSE`]. No parameters.
pub const MSG_RESUME: u32 = WM_APP + 3;
/// Hand every fan back to the BIOS and exit. Not let through the message filter, so only an
/// elevated process (`mdfan-engine uninstall`) can send it.
pub const MSG_EXIT: u32 = WM_APP + 4;

/// How long an Identify run lasts.
pub const IDENTIFY_SECONDS: u8 = 5;

/// The Task Scheduler task that starts the engine at logon, elevated (`mdfan-engine install`).
/// The window starts a stopped engine with `schtasks /Run /TN "mdfan engine"`.
pub const TASK_NAME: &str = "mdfan engine";

/// The two programs, side by side in one folder.
pub const ENGINE_EXE: &str = "mdfan-engine.exe";
pub const WINDOW_EXE: &str = "mdfan.exe";
