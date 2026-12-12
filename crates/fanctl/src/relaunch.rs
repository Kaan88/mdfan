//! Setup starts this helper after replacing the programs. Explorer opens the new window as
//! the interactive desktop user, even when Setup itself started with an elevated token.
//!
//! Setup runs it hidden and its own log is all Setup keeps of it, so the helper also records
//! what happened in `update-relaunch.txt` beside the programs (`update::relaunch_record`). The
//! next window start reads that record and mentions a failed reopen once.

use std::mem::ManuallyDrop;
use std::os::windows::ffi::OsStrExt;
use std::time::{Duration, Instant};

use fanctl_core::control::WINDOW_MUTEX;
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    IServiceProvider,
};
use windows::Win32::System::Variant::{VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_I4};
use windows::Win32::UI::Shell::{
    IShellBrowser, IShellDispatch2, IShellFolderViewDual, IShellWindows, SID_STopLevelBrowser, SVGIO_BACKGROUND,
    SWC_DESKTOP, SWFO_NEEDDISPATCH, ShellWindows,
};
use windows::core::{BSTR, Interface};

use crate::update;

/// How often the desktop is looked for, and how long apart: Explorer may still be busy
/// right after Setup restarted the engine and its tray icon.
const ATTEMPTS: u32 = 5;
const RETRY: Duration = Duration::from_secs(1);

/// How long the window has to appear once Explorer accepted the request, and how often the
/// helper looks for it.
const APPEAR_LIMIT: Duration = Duration::from_secs(10);
const APPEAR_POLL: Duration = Duration::from_millis(250);

/// `--relaunch-unelevated`: asks Explorer to open the window, records the outcome beside the
/// programs, and returns the process exit code (0 when the window appeared).
pub fn run() -> i32 {
    let outcome = window();
    if let Err(error) = &outcome {
        eprintln!("mdfan: could not reopen the window through Explorer. {error}");
    }
    if let Err(error) = record(&outcome) {
        eprintln!("mdfan: could not record the reopen outcome. {error}");
    }
    i32::from(outcome.is_err())
}

fn record(outcome: &Result<(), String>) -> std::io::Result<()> {
    let path = std::env::current_exe()?.with_file_name(update::RELAUNCH_FILE);
    let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    std::fs::write(path, update::relaunch_record(env!("CARGO_PKG_VERSION"), outcome, at))
}

/// Opens the window through Explorer and waits for it to appear. Explorer's ShellExecute
/// answering success only means it took the request, so the window counts as reopened once its
/// single-instance mutex (`single::claim`, a `Local\` name in this session, which this elevated
/// helper shares with the desktop) exists.
fn window() -> Result<(), String> {
    request()?;
    let start = Instant::now();
    let appeared = wait_for_window(
        || update::mutex_exists(WINDOW_MUTEX) == Some(true),
        || start.elapsed(),
        std::thread::sleep,
        APPEAR_LIMIT,
        APPEAR_POLL,
    );
    if appeared {
        Ok(())
    } else {
        Err(format!(
            "Explorer accepted the request, but the window did not appear within {} s",
            APPEAR_LIMIT.as_secs()
        ))
    }
}

/// Asks Explorer to open the window, trying again briefly while its desktop is not found.
fn request() -> Result<(), String> {
    let mut last = String::new();
    for attempt in 1..=ATTEMPTS {
        match open_through_explorer() {
            Ok(()) => return Ok(()),
            Err(error) => last = error,
        }
        if attempt < ATTEMPTS {
            std::thread::sleep(RETRY);
        }
    }
    Err(format!("{last} (tried {ATTEMPTS} times)"))
}

/// `windows` reports an S_FALSE answer with no object as an error without a code or a message;
/// say what was missing instead.
fn describe(step: &str, error: &windows::core::Error) -> String {
    if error.code().is_ok() {
        format!("{step}: Explorer returned nothing")
    } else {
        format!("{step}: {} ({:#010x})", error.message(), error.code().0)
    }
}

fn open_through_explorer() -> Result<(), String> {
    let path = std::env::current_exe().map_err(|e| format!("the window's path: {e}"))?;
    let executable = BSTR::from_wide(&path.as_os_str().encode_wide().collect::<Vec<_>>());
    let int = |value: i32| VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_I4,
                Anonymous: VARIANT_0_0_0 { lVal: value },
                ..Default::default()
            }),
        },
    };
    let empty = VARIANT::default();
    let show = int(1); // SW_SHOWNORMAL
    // The desktop by its CSIDL, as the documented sample passes it (CSIDL_DESKTOP = 0).
    let desktop_location = int(0);

    // Look up the desktop view's Shell.Application, which runs in Explorer. Creating a
    // Shell.Application directly would use the elevated caller's token.
    // https://devblogs.microsoft.com/oldnewthing/20131118-00/?p=2643
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().map_err(|e| describe("COM", &e))?;
        let result = (|| {
            let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)
                .map_err(|e| describe("Explorer's shell windows", &e))?;
            let desktop = windows
                .FindWindowSW(&desktop_location, &empty, SWC_DESKTOP, &mut 0, SWFO_NEEDDISPATCH)
                .map_err(|e| describe("the desktop window", &e))?;
            let service = desktop.cast::<IServiceProvider>().map_err(|e| describe("the desktop's services", &e))?;
            let browser: IShellBrowser =
                service.QueryService(&SID_STopLevelBrowser).map_err(|e| describe("the desktop browser", &e))?;
            let view: IShellFolderViewDual = browser
                .QueryActiveShellView()
                .and_then(|view| view.GetItemObject(SVGIO_BACKGROUND))
                .map_err(|e| describe("the desktop view", &e))?;
            let shell = view
                .Application()
                .and_then(|app| app.cast::<IShellDispatch2>())
                .map_err(|e| describe("Explorer's Shell.Application", &e))?;
            shell.ShellExecute(&executable, &empty, &empty, &empty, &show).map_err(|e| describe("ShellExecute", &e))
        })();
        CoUninitialize();
        result
    }
}

/// Whether the window appeared: asks `appeared` now and then every `poll`, until it says yes or
/// `elapsed` (time since Explorer accepted the request) reaches `limit`.
fn wait_for_window(
    mut appeared: impl FnMut() -> bool,
    mut elapsed: impl FnMut() -> Duration,
    mut sleep: impl FnMut(Duration),
    limit: Duration,
    poll: Duration,
) -> bool {
    loop {
        if appeared() {
            return true;
        }
        let spent = elapsed();
        if spent >= limit {
            return false;
        }
        sleep(poll.min(limit - spent));
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::time::Duration;

    /// Runs `wait_for_window` on a fake clock: the window appears at `appears_at`, if ever.
    /// Returns the outcome, how many times it looked, and the time spent.
    fn waited(appears_at: Option<Duration>) -> (bool, u32, Duration) {
        let now = Cell::new(Duration::ZERO);
        let probes = Cell::new(0);
        let appeared = super::wait_for_window(
            || {
                probes.set(probes.get() + 1);
                appears_at.is_some_and(|at| now.get() >= at)
            },
            || now.get(),
            |pause| now.set(now.get() + pause),
            Duration::from_secs(10),
            Duration::from_millis(250),
        );
        (appeared, probes.get(), now.get())
    }

    #[test]
    fn the_reopen_waits_for_the_window_and_gives_up_after_the_limit() {
        assert_eq!(waited(Some(Duration::ZERO)), (true, 1, Duration::ZERO), "already open: no wait");
        assert_eq!(waited(Some(Duration::from_millis(600))), (true, 4, Duration::from_millis(750)));
        // Never: it looks every 250 ms for 10 s, including once at the limit, then gives up.
        assert_eq!(waited(None), (false, 41, Duration::from_secs(10)));
        // A poll that does not divide the limit still stops at the limit.
        let now = Cell::new(Duration::ZERO);
        let ok = super::wait_for_window(|| false, || now.get(), |p| now.set(now.get() + p), Duration::from_millis(1000), Duration::from_millis(300));
        assert!(!ok);
        assert_eq!(now.get(), Duration::from_millis(1000));
    }

    #[test]
    fn an_empty_answer_is_named_not_reported_as_success() {
        let empty = windows::core::Error::empty();
        assert_eq!(super::describe("the desktop window", &empty), "the desktop window: Explorer returned nothing");
        let denied = windows::core::Error::from_hresult(windows::core::HRESULT(0x8007_0005_u32 as i32));
        let text = super::describe("ShellExecute", &denied);
        assert!(text.starts_with("ShellExecute: ") && text.ends_with("(0x80070005)"), "{text}");
    }
}
