//! The running engine: the window procedure that ticks the [`Daemon`] on a timer, and the way
//! out that always hands the fans back to the BIOS.
//!
//! Everything runs on one thread. The tick is driven by `WM_TIMER`, not by the message loop:
//! timers are dispatched inside modal loops too (the tray menu, a message box), so fan control
//! never stops while one is open. The daemon, the status section, the tray and the config file
//! sit in thread-locals so the window procedure can reach them; at the end of the Windows
//! session the fans must be given back before that procedure returns, because the process may
//! be killed right after. A tick never dispatches messages while it holds the daemon, and every
//! shell call (the tray) happens after the borrow ends, so a message arriving then finds the
//! state free.

use std::cell::{Cell, RefCell};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use fanctl_core::board::BoardIdentity;
use fanctl_core::configurations::Name;
use fanctl_core::control::{CONFIG_EDITS_PROPERTY, ENGINE_WINDOW_CLASS, MSG_EXIT, MSG_HOLD, MSG_IDENTIFY, MSG_PAUSE, MSG_RESUME, SHOW_UPDATE_ARG, SHOW_UPDATE_PROPERTY, WINDOW_EXE, hold_duty};
use fanctl_core::status::{EngineState, StatusBlock};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::Shell::NIN_BALLOONUSERCLICK;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, GetPropW, SetPropW, PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND, WM_CLOSE, WM_ENDSESSION, WM_LBUTTONUP, WM_POWERBROADCAST,
    WM_QUERYENDSESSION, WM_RBUTTONUP, WM_TIMER,
};

use crate::board::RealBoard;
use crate::config_worker::ConfigWorker;
use crate::daemon::{ConfigLoad, Daemon, Mode, Request, StopOutcome};
use crate::opening::{HardwareWait, OpenError};
use crate::shm::{HistorySection, Section};
use crate::tray::{self, Choice, Tray, WM_TRAY};
use crate::update_check::{self, Answer};
use crate::{log, win};

const TICK_TIMER: usize = 1;
const CONFIG_TIMER: usize = 2;
const CONFIG_POLL_MS: u32 = 500;

thread_local! {
    static DAEMON: RefCell<Option<Daemon<RealBoard>>> = const { RefCell::new(None) };
    static SECTION: RefCell<Option<Section>> = const { RefCell::new(None) };
    static HISTORY: RefCell<Option<HistorySection>> = const { RefCell::new(None) };
    static CONFIG_FILE: RefCell<Option<ConfigWorker>> = const { RefCell::new(None) };
    static SAMPLES: RefCell<Vec<tray::numbers::Sample>> = const { RefCell::new(Vec::new()) };
    static TRAY: RefCell<Option<Tray>> = const { RefCell::new(None) };
    static REQUESTS: RefCell<Vec<Request>> = const { RefCell::new(Vec::new()) };
    /// The hardware could not be opened yet: its block is published every tick instead, and
    /// the open is retried while the failure may pass.
    static WAITING: RefCell<Option<HardwareWait>> = const { RefCell::new(None) };
    /// Configurations loaded while waiting for the hardware, for the daemon once it exists.
    static PENDING_CONFIG: RefCell<Vec<ConfigLoad>> = const { RefCell::new(Vec::new()) };
    /// The tray's update check, and whether its last answer was a newer version.
    static UPDATES: RefCell<Option<std::sync::mpsc::Receiver<Answer>>> = const { RefCell::new(None) };
    static UPDATE_AVAILABLE: Cell<bool> = const { Cell::new(false) };
    static TIP: RefCell<String> = const { RefCell::new(String::new()) };
    static TIMER_MS: Cell<u32> = const { Cell::new(0) };
    static SCHEDULE: RefCell<TickSchedule> = const { RefCell::new(TickSchedule { last: None, due: None }) };
    static IN_TICK: Cell<bool> = const { Cell::new(false) };
    static QUIT_REASON: Cell<&'static str> = const { Cell::new("the message loop ended") };
    /// How the stop was asked for; `None` until something asks.
    static QUIT_KIND: Cell<Option<Stop>> = const { Cell::new(None) };
    /// How the hand-back at shutdown ended; a panic in it is retried once.
    static STOP_OUTCOME: Cell<StopOutcome> = const { Cell::new(StopOutcome::Clean) };
}

/// A header was still under manual control after the hand-back at shutdown.
static HEADERS_LEFT_MANUAL: AtomicBool = AtomicBool::new(false);
static PAUSED: AtomicBool = AtomicBool::new(false);
/// The taskbar restarted while the tray was in use: the next tick adds the icon again.
static TRAY_RECREATE: AtomicBool = AtomicBool::new(false);
static SHUT_DOWN: AtomicBool = AtomicBool::new(false);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

fn unix_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn publish(block: &StatusBlock) {
    SECTION.with_borrow(|section| {
        if let Some(section) = section {
            section.publish(block);
        }
    });
}

/// Queues a request and applies it at once when the daemon is free (it always is outside a
/// tick); otherwise the next tick applies it.
fn request(request: Request) {
    REQUESTS.with_borrow_mut(|requests| requests.push(request));
    DAEMON.with(|cell| {
        if let Ok(mut daemon) = cell.try_borrow_mut()
            && let Some(daemon) = daemon.as_mut()
        {
            apply_requests(daemon, Instant::now());
            PAUSED.store(matches!(daemon.mode(), Mode::Paused(_)), Ordering::SeqCst);
        }
    });
}

fn apply_requests(daemon: &mut Daemon<RealBoard>, now: Instant) {
    for request in REQUESTS.take() {
        daemon.request(request, now);
    }
}

/// Why the engine stops. A deliberate stop (the tray's Exit, `stop`/`uninstall`/Setup through
/// the stop event or the uninstaller's message, the end of the session) exits 0 even when a
/// header could not be handed back: the logon task restarts the engine after a failed exit
/// (RestartOnFailure), and that restart would take the writer lease from the recovery tool or
/// resume control after the user stopped it. The log, the status block and the HKLM
/// `PendingHeaders` record carry an unconfirmed hand-back instead, and `stop`, `uninstall` and
/// Setup check that record, not this exit code. The exception is a hand-back that panicked and
/// whose retry left a recorded header unconfirmed: that exits 1, like any other panic, and the
/// restarted engine hands the recorded headers back before anything else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    Deliberate,
    /// A panic in the window procedure or the control timer could not be armed.
    Failed,
}

/// The process exit code. A panic out of the message loop, a failure, or a loop that ended
/// without anything asking it to (`GetMessageW` failed) is 1, so the logon task restarts the
/// engine; a deliberate stop is 0 whatever the hand-back result, unless the hand-back panicked
/// and its retry could not confirm every recorded header. A panicked hand-back whose retry
/// confirmed them all keeps the deliberate stop's 0: a restart would only undo the stop.
fn exit_code(requested: Option<Stop>, loop_panicked: bool, stop: StopOutcome) -> u8 {
    match (requested, loop_panicked, stop) {
        (_, _, StopOutcome::PanicUnconfirmed) => 1,
        (Some(Stop::Deliberate), false, _) => 0,
        _ => 1,
    }
}

fn any_header_manual(block: &StatusBlock) -> bool {
    block.channels.iter().any(|channel| channel.manual != 0)
}

/// Ends the message loop. A failure is sticky: a deliberate request after it does not turn
/// the exit code back to 0, and its reason stays the one logged.
fn quit(reason: &'static str, stop: Stop) {
    if stop == Stop::Deliberate { crate::supervise::stopping(); }
    record_quit(reason, stop);
    win::post_quit();
}

fn record_quit(reason: &'static str, stop: Stop) {
    if QUIT_KIND.get() != Some(Stop::Failed) {
        QUIT_REASON.set(reason);
        QUIT_KIND.set(Some(stop));
    }
}

/// Every fan back to the BIOS and `Stopped` published, once. Safe to call from the window
/// procedure: when a tick holds the daemon at that moment (it never should), it is skipped and
/// logged rather than panicking. A panic in the hand-back is caught in [`Daemon::stop`], which
/// retries once from the durable record; the outcome goes to [`exit_code`]. Nothing here can be
/// poisoned: the daemon is in a `RefCell`, which unwinding releases, and the ISA bus guard is
/// dropped while unwinding (a Windows mutex the same thread could take again anyway). The
/// writer lease stays held by [`run`] throughout. The retry allows one bus timeout for the
/// motherboard, then a separate bounded wait for NVIDIA recovery.
fn shutdown(reason: &str) {
    if SHUT_DOWN.swap(true, Ordering::SeqCst) {
        return;
    }
    let block = DAEMON.with(|cell| match cell.try_borrow_mut() {
        Ok(mut daemon) => Some(daemon.as_mut().map(|daemon| {
            let (outcome, block) = daemon.stop(reason);
            STOP_OUTCOME.set(outcome);
            block
        })),
        Err(_) => {
            log::write("shutdown: the engine was busy; the fans could not be handed back from here");
            SHUT_DOWN.store(false, Ordering::SeqCst);
            None
        }
    });
    match block {
        Some(Some(block)) => {
            if any_header_manual(&block) {
                HEADERS_LEFT_MANUAL.store(true, Ordering::SeqCst);
            }
            publish(&block);
        }
        Some(None) => {
            // No daemon (the hardware has not opened): nothing was taken, and no attempt follows.
            let waiting = WAITING.with_borrow_mut(|wait| wait.as_mut().map(|wait| wait.stop(reason, unix_ms())));
            let block = waiting.unwrap_or_else(|| {
                let mut block = StatusBlock { pid: std::process::id(), unix_ms: unix_ms(), ..StatusBlock::default() };
                block.state = EngineState::Stopped as u32;
                block.set_message(&format!("{reason}; mdfan was not controlling any fan"));
                log::write(&format!("stopped ({reason})"));
                block
            });
            publish(&block);
        }
        None => {}
    }
}

/// Opens the window, unelevated: an mdfan window that is open already is raised (restored when
/// minimised and brought to the front) instead of a second one being started. Otherwise
/// `explorer.exe` (by its full path, never one from this folder) hands the start to the running
/// shell, which is not elevated, so the window does not inherit this process's rights. A
/// missing window is logged and shown in the status, not in a message box: this runs inside the
/// window procedure.
fn open_window() {
    if let Some(hwnd) = win::find_mdfan_window() {
        win::raise_window(hwnd);
        return;
    }
    let Some(path) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(|dir| dir.join(WINDOW_EXE))) else {
        return;
    };
    if !path.exists() {
        let text = format!("{} is missing: put mdfan.exe next to mdfan-engine.exe", path.display());
        log::write(&text);
        DAEMON.with(|cell| {
            if let Ok(mut daemon) = cell.try_borrow_mut()
                && let Some(daemon) = daemon.as_mut()
            {
                daemon.report(Instant::now(), text);
            }
        });
        return;
    }
    let Some(explorer) = win::windows_dir().map(|dir| dir.join("explorer.exe")) else {
        log::write("the Windows folder could not be found, so the window was not opened");
        return;
    };
    // Explorer hands the path to the user's running shell; it gets no inherited environment.
    if let Err(error) = win::system_command(&explorer).and_then(|mut explorer| explorer.arg(&path).spawn()) {
        log::write(&format!("opening the window failed: {error}"));
    }
}

/// Opens the window on its update. An open one is asked through a window property, which an
/// unelevated window can read. Starting one can wait for a Windows service, so not here.
fn open_update() {
    if let Some(hwnd) = win::find_mdfan_window() {
        let property = win::wide(SHOW_UPDATE_PROPERTY);
        // SAFETY: a NUL-terminated name and an opaque non-null flag on a top-level window.
        unsafe { SetPropW(hwnd, property.as_ptr(), std::ptr::dangling_mut()) };
        win::raise_window(hwnd);
        return;
    }
    let opener = std::thread::Builder::new().name("open-update".into()).spawn(|| {
        let started = std::env::current_exe()
            .and_then(|exe| crate::user_io::start_as_user(&exe.with_file_name(WINDOW_EXE), SHOW_UPDATE_ARG, false));
        if let Err(error) = started {
            log::write(&format!("opening the update failed, so the window opens as usual: {error}"));
            open_window();
        }
    });
    if opener.is_err() {
        open_window();
    }
}

fn update_notice_clicked() -> bool {
    TRAY.with(|tray| tray.try_borrow().is_ok_and(|tray| tray.as_ref().is_some_and(Tray::take_update_notice)))
}

/// The tray's part of an answer from the update check.
fn poll_updates() {
    let answer = UPDATES.with_borrow(|updates| updates.as_ref().and_then(|updates| updates.try_recv().ok()));
    let Some(answer) = answer else { return };
    UPDATE_AVAILABLE.set(answer != Answer::None);
    if answer == Answer::New {
        TRAY.with_borrow(|tray| {
            if let Some(tray) = tray { tray.update_balloon(); }
        });
    }
}

fn window_has_pending_edits() -> bool {
    win::find_mdfan_window().is_some_and(|hwnd| {
        let property = win::wide(CONFIG_EDITS_PROPERTY);
        // SAFETY: a property lookup on a top-level window and a NUL-terminated name.
        !unsafe { GetPropW(hwnd, property.as_ptr()) }.is_null()
    })
}

fn tray_menu(hwnd: HWND) {
    let (names, active) = CONFIG_FILE.with_borrow(|file| {
        file.as_ref().map(ConfigWorker::menu).unwrap_or_default()
    });
    match tray::show_menu(hwnd, PAUSED.load(Ordering::SeqCst), UPDATE_AVAILABLE.get(), &names, active.as_ref(), window_has_pending_edits()) {
        Some(Choice::Open) => open_window(),
        Some(Choice::Update) => open_update(),
        Some(Choice::Pause) => request(Request::Pause),
        Some(Choice::Resume) => request(Request::Resume),
        Some(Choice::Exit) => quit("exit from the tray", Stop::Deliberate),
        Some(Choice::Configuration(name)) => switch_from_tray(hwnd, &name),
        None => {}
    }
}

fn switch_from_tray(hwnd: HWND, name: &Name) {
    if window_has_pending_edits() {
        open_window();
        return;
    }
    let result = CONFIG_FILE.with_borrow(|file| file.as_ref().map(|file| file.switch(name)));
    match result {
        Some(Ok(())) => on_config_tick(hwnd),
        Some(Err(error)) => {
            let message = format!("{name}.toml: {error}");
            log::write(&format!("configuration switch refused: {message}"));
            TRAY.with_borrow(|tray| {
                if let Some(tray) = tray {
                    tray.balloon("Configuration could not be switched", &message, false);
                }
            });
        }
        None => {}
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let handled = std::panic::catch_unwind(|| handle(hwnd, message, wparam, lparam));
    match handled {
        Ok(Some(result)) => result,
        Ok(None) => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
        Err(_) => {
            // The panic hook has logged it. A broken tick must not leave the fans to a stopped
            // engine: end, which hands them back to the BIOS.
            log::write(&format!("the window procedure panicked on message 0x{message:04X}; stopping"));
            IN_TICK.set(false);
            quit("the engine hit an error", Stop::Failed);
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
    }
}

fn handle(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    match message {
        WM_TIMER if wparam == TICK_TIMER => on_tick(hwnd),
        WM_TIMER if wparam == CONFIG_TIMER => on_config_tick(hwnd),
        MSG_IDENTIFY => {
            request(Request::Identify(wparam));

        }
        MSG_HOLD => request(Request::Hold(wparam, hold_duty(lparam))),
        MSG_PAUSE => request(Request::Pause),
        MSG_RESUME => request(Request::Resume),
        MSG_EXIT => quit("stopped by the uninstaller", Stop::Deliberate),
        WM_TRAY => match (lparam as u32) & 0xFFFF {
            WM_LBUTTONUP => open_window(),
            // The menu runs a modal loop; the tick timer keeps firing inside it.
            WM_RBUTTONUP => tray_menu(hwnd),
            NIN_BALLOONUSERCLICK if update_notice_clicked() => open_update(),
            _ => {}
        },
        WM_POWERBROADCAST => {
            if wparam == PBT_APMSUSPEND as usize {
                request(Request::Suspending);
            } else if wparam == PBT_APMRESUMEAUTOMATIC as usize {
                request(Request::ResumedFromSleep);
            }
            return Some(1);
        }
        WM_QUERYENDSESSION => return Some(1),
        WM_ENDSESSION => {
            if wparam != 0 {
                crate::supervise::stopping();
                shutdown("Windows is ending the session");
                quit("Windows is ending the session", Stop::Deliberate);
            }
        }
        WM_CLOSE => {}
        other if other != 0 && other == TASKBAR_CREATED.load(Ordering::SeqCst) => {
            // Explorer restarted: the icon is gone, add it again. This is a sent message, so it
            // can arrive while a tick is inside a tray call: then the next tick does it.
            let tip = TIP.with_borrow(Clone::clone);
            TRAY.with(|cell| match cell.try_borrow_mut() {
                Ok(mut tray) => {
                    if let Some(tray) = tray.as_mut() {
                        tray.add(&tip);
                    }
                }
                Err(_) => TRAY_RECREATE.store(true, Ordering::SeqCst),
            });
        }
        _ => return None,
    }
    Some(0)
}

/// The control tick's watchdog: a due tick runs even if its `WM_TIMER` is late, and so does one
/// that ends a hold before the next poll.
fn run_due_tick(hwnd: HWND) {
    if IN_TICK.get() || SHUT_DOWN.load(Ordering::SeqCst) {
        return;
    }
    let now = Instant::now();
    if SCHEDULE.with_borrow(|schedule| schedule.is_due(now)) || DAEMON.with_borrow(|daemon| daemon.as_ref().is_some_and(|daemon| daemon.hold_due(now))) {
        TIMER_MS.set(0);
        on_tick(hwnd);
    }
}

/// Check the selector independently of the hardware poll interval (which can be five seconds).
fn on_config_tick(hwnd: HWND) {
    if win::stop_requested() {
        crate::supervise::stopping();
        shutdown("maintenance requested a stop");
        quit("maintenance requested a stop", Stop::Deliberate);
        return;
    }
    if IN_TICK.get() || SHUT_DOWN.load(Ordering::SeqCst) {
        return;
    }
    DAEMON.with_borrow_mut(|daemon| {
        if let Some(daemon) = daemon.as_mut() {
            daemon.check_between_ticks(Instant::now());
            PAUSED.store(matches!(daemon.mode(), Mode::Paused(_)), Ordering::SeqCst);
        }
    });
    let identify = DAEMON.with_borrow_mut(|d| d.as_mut().and_then(|d| d.identify_tick(Instant::now(), unix_ms())));
    if let Some(block) = identify { publish(&block); }
    if let Some(load) = CONFIG_FILE.with_borrow_mut(|file| file.as_mut().and_then(ConfigWorker::poll)) {

        DAEMON.with_borrow_mut(|daemon| {
            if let Some(daemon) = daemon.as_mut() {
                daemon.apply_config(load);
            } else {
                if let Err(error) = &load {
                    log::write(&format!("configuration refused: {error}"));
                }
                PENDING_CONFIG.with_borrow_mut(|loads| stash(loads, load));
            }
        });
        let interval = DAEMON.with_borrow(|d| d.as_ref().map(Daemon::poll_interval));
        if let Some(interval) = interval {
            // Keep the absolute deadline: an edit can bring the next tick forward, never later.
            let delay = SCHEDULE.with_borrow_mut(|schedule| schedule.reconfigured(Instant::now(), interval));
            TIMER_MS.set(0);
            if !arm_tick_timer(hwnd, timer_ms(delay)) {
                return;
            }
        }
    }
    run_due_tick(hwnd);
    // Last, as in a tick: it may call the shell.
    poll_updates();
}

/// When the next control tick is due. A configuration reload with a new poll interval re-arms
/// the timer for the earlier of the pending deadline and the last tick plus the new interval,
/// so a stream of edits can never postpone sampling, writes or the missing-sensor failsafe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TickSchedule {
    last: Option<Instant>,
    due: Option<Instant>,
}

impl TickSchedule {
    fn ticked(&mut self, now: Instant, interval: Duration) {
        self.last = Some(now);
        self.due = Some(now + interval);
    }

    /// The delay to arm the timer with after a reload.
    fn reconfigured(&mut self, now: Instant, interval: Duration) -> Duration {
        let candidate = self.last.map_or(now + interval, |last| last + interval);
        let due = self.due.map_or(candidate, |due| due.min(candidate));
        self.due = Some(due);
        due.saturating_duration_since(now)
    }

    fn is_due(&self, now: Instant) -> bool {
        self.due.is_some_and(|due| now >= due)
    }
}

fn timer_ms(delay: Duration) -> u32 {
    delay.as_millis().clamp(10, u128::from(u32::MAX)) as u32
}

/// One tick: the daemon under its borrow, then (borrow released) the status block, the timer's
/// interval and the tray's tooltip.
fn on_tick(hwnd: HWND) {
    if SHUT_DOWN.load(Ordering::SeqCst) || IN_TICK.replace(true) {
        return; // never nested
    }
    let now = Instant::now();
    open_when_due(now);
    let mut published = None;
    let mut text = None;
    let mut alerts = None;
    let mut interval_ms = 1000;
    DAEMON.with_borrow_mut(|daemon| {
        let Some(daemon) = daemon.as_mut() else { return };
        apply_requests(daemon, now);
        CONFIG_FILE.with_borrow(|file| {
            if let Some(file) = file { daemon.set_files(file.files.snapshot(now)); }
        });
        published = HISTORY.with_borrow(|section| {
            Some(*daemon.tick(now, unix_ms(), section.as_ref().map(HistorySection::block)))
        });
        alerts = Some(daemon.take_stall_alerts());
        text = Some(daemon.tray_text());
        SAMPLES.with_borrow_mut(|samples| daemon.swap_tray_samples(samples));
        PAUSED.store(matches!(daemon.mode(), Mode::Paused(_)), Ordering::SeqCst);
        interval_ms = timer_ms(daemon.poll_interval());
    });
    // A request sent while the daemon was borrowed (suspend, pause) is applied now rather
    // than a whole poll later.
    if REQUESTS.with_borrow(|requests| !requests.is_empty()) {
        DAEMON.with_borrow_mut(|daemon| {
            if let Some(daemon) = daemon.as_mut() {
                apply_requests(daemon, Instant::now());
                PAUSED.store(matches!(daemon.mode(), Mode::Paused(_)), Ordering::SeqCst);
            }
        });
    }
    if published.is_none() {
        // No daemon: the hardware has not opened. Keep publishing why, so the window does not
        // take this for a dead engine.
        REQUESTS.take();
        published = WAITING.with_borrow_mut(|wait| {
            wait.as_mut().map(|wait| {
                text = Some(wait.tray_text());
                wait.block(unix_ms())
            })
        });
    }
    if let Some(block) = published {
        publish(&block);
    }
    SCHEDULE.with_borrow_mut(|schedule| schedule.ticked(now, Duration::from_millis(u64::from(interval_ms))));
    if !arm_tick_timer(hwnd, interval_ms) {
        IN_TICK.set(false);
        return;
    }
    // Last: the shell calls may dispatch sent messages to the window procedure.
    if TRAY_RECREATE.swap(false, Ordering::SeqCst) {
        let tip = TIP.with_borrow(Clone::clone);
        TRAY.with_borrow_mut(|tray| {
            if let Some(tray) = tray {
                tray.add(&tip);
            }
        });
    }
    SAMPLES.with_borrow(|samples| TRAY.with_borrow_mut(|tray| {
        if let Some(tray) = tray { TIP.with_borrow(|tip| tray.sync_sensors(samples, tip)); }
    }));
    if let Some(text) = text.filter(|text| TIP.with_borrow(|tip| tip != text)) {
        TIP.with_borrow_mut(|tip| tip.clone_from(&text));
        TRAY.with_borrow_mut(|tray| {
            if let Some(tray) = tray {
                tray.set_tip(&text);
            }
        });
    }
    if let Some(alerts) = alerts {
        TRAY.with_borrow(|tray| {
            if let Some(tray) = tray.as_ref() {
                for alert in alerts.into_iter().flatten() {
                    tray.stall_alert(&alert);
                }
            }
        });
    }
    IN_TICK.set(false);
}

/// Runs the engine until it is told to stop. The fans go back to the BIOS on every way out
/// this process controls: the tray's Exit, the uninstaller, the end of the session, a panic.
pub fn run() -> ExitCode {
    log::init();
    log::write(&format!("mdfan-engine {} starting", env!("CARGO_PKG_VERSION")));
    std::panic::set_hook(Box::new(|info| log::write(&format!("panic: {info}"))));
    win::set_dpi_awareness();
    win::raise_priority();

    if let Err(error) = Section::check_previous_version() {
        log::write(&error);
        win::message_box(&format!("mdfan's engine could not start:\n\n{error}"), true);
        return ExitCode::FAILURE;
    }
    // Another engine holding the lease is a quiet exit; a name another program took is shown.
    let refused = |error: std::io::Error| {
        log::write(&error.to_string());
        if fanctl_core::object_security::is_squatted(&error) {
            win::message_box(&format!("mdfan's engine could not start, and the fans stay under BIOS control:\n\n{error}"), true);
        }
        ExitCode::FAILURE
    };
    let _writer = match fanctl_core::ownership::acquire_writer() {
        Ok(lease) => lease,
        Err(error) => return refused(error),
    };
    // Declared after the lease, so it closes before the lease on every return below.
    let _stop_event = match win::create_stop_event() {
        Ok(event) => event,
        Err(error) => return refused(error),
    };
    match Section::create() {
        Ok(section) => SECTION.with_borrow_mut(|slot| *slot = Some(section)),
        Err(error) => {
            log::write(&error);
            win::message_box(&format!("mdfan's engine could not start:\n\n{error}"), true);
            return ExitCode::FAILURE;
        }
    }
    let hwnd = match win::create_window(ENGINE_WINDOW_CLASS, window_proc) {
        Ok(hwnd) => hwnd,
        Err(error) => {
            log::write(&error);
            win::message_box(&format!("mdfan's engine could not start:\n\n{error}"), true);
            return ExitCode::FAILURE;
        }
    };
    crate::supervise::armed();
    let taskbar_created = win::register_message("TaskbarCreated");
    TASKBAR_CREATED.store(taskbar_created, Ordering::SeqCst);
    // Not MSG_EXIT: only an elevated process may stop the engine that way.
    win::allow_messages(hwnd, &[MSG_IDENTIFY, MSG_PAUSE, MSG_RESUME, MSG_HOLD, taskbar_created]);

    let mut tray = Tray::new(hwnd);
    tray.add("mdfan · starting");
    TIP.with_borrow_mut(|tip| *tip = "mdfan · starting".to_string());
    TRAY.with_borrow_mut(|slot| *slot = Some(tray));

    let outcome = std::panic::catch_unwind(|| {
        start(hwnd);
        // Windows makes a timer message only when no other one waits, and any program may post
        // some to this window. However many it posts, a control tick that is due runs.
        win::message_loop(|| run_due_tick(hwnd));
    });
    win::kill_timer(hwnd, TICK_TIMER);
    win::kill_timer(hwnd, CONFIG_TIMER);
    let reason = if outcome.is_err() { "the engine hit an error" } else { QUIT_REASON.get() };
    shutdown(reason);
    let code = exit_code(QUIT_KIND.get(), outcome.is_err(), STOP_OUTCOME.get());
    if code == 0 && STOP_OUTCOME.get() == StopOutcome::PanicRecovered {
        log::write("exiting with code 0 (a deliberate stop): the hand-back panicked, and its retry confirmed every recorded header on BIOS control");
    }
    if code == 0 && HEADERS_LEFT_MANUAL.load(Ordering::SeqCst) {
        // Exit 0 so the logon task does not restart the engine before the recovery tool runs.
        log::write("exiting with code 0 (a deliberate stop) although a header is unconfirmed on BIOS control; run `fanctl-poc release all` as administrator");
    } else if code != 0 {
        log::write(&format!("exiting with code {code} ({reason}); the logon task may restart the engine"));
    }
    if let Some(mut tray) = TRAY.with_borrow_mut(Option::take) {
        tray.remove();
    }
    DAEMON.with_borrow_mut(Option::take);
    win::destroy_window(hwnd);
    log::flush();
    ExitCode::from(code)
}

fn checked_interval(cached: &Cell<u32>, ms: u32, arm: impl FnOnce() -> std::io::Result<()>) -> std::io::Result<()> {
    if cached.get() != ms {
        arm()?;
        cached.set(ms);
    }
    Ok(())
}

fn timer_failed(error: std::io::Error) {
    let reason = "the control timer could not be armed";
    log::write(&format!("{reason}: {error}"));
    shutdown(reason);
    quit(reason, Stop::Failed);
}

fn arm_tick_timer(hwnd: HWND, ms: u32) -> bool {
    match TIMER_MS.with(|cache| checked_interval(cache, ms, || win::set_timer(hwnd, TICK_TIMER, ms))) {
        Ok(()) => true,
        Err(error) => { timer_failed(error); false }
    }
}


/// Keeps loads that arrive before the daemon exists: a good one supersedes everything before
/// it, and only the latest refusal after it is kept, so the daemon gets the last good
/// configuration and the current error.
fn stash(loads: &mut Vec<ConfigLoad>, load: ConfigLoad) {
    if load.is_ok() {
        loads.clear();
    } else {
        loads.retain(Result::is_ok);
    }
    loads.push(load);
}

fn recorded_headers() -> Option<u32> {
    fanctl_core::ownership::pending().ok()
}

fn open_board(identity: &BoardIdentity) -> Result<RealBoard, OpenError> {
    RealBoard::open(identity.supported().map_err(OpenError::permanent)?)
}

/// The hardware is open: the daemon, which reconciles the hand-back record on its first tick
/// before anything else, then controls as after any start.
fn install_daemon(board: RealBoard, identity: &BoardIdentity) {
    match HistorySection::create() {
        Ok(section) => HISTORY.with_borrow_mut(|slot| *slot = Some(section)),
        Err(error) => log::write(&error),
    }
    let mut config = fanctl_core::config::Config::generic();
    config.channels.clear();
    let error = Some("Waiting for the selected configuration.".into());
    let mut daemon = Daemon::new(board, identity, config, 0, error, Instant::now(), log::write);
    for load in PENDING_CONFIG.take() {
        daemon.apply_config(load);
    }
    DAEMON.with_borrow_mut(|slot| *slot = Some(daemon));
}

/// While the hardware has not opened: one attempt when it is due. An opened board replaces
/// the wait with the daemon.
fn open_when_due(now: Instant) {
    let opened = WAITING.with_borrow_mut(|wait| {
        let wait = wait.as_mut().filter(|wait| wait.due(now))?;
        let identity = wait.identity().clone();
        wait.attempt(now, || open_board(&identity), recorded_headers).map(|board| (board, identity))
    });
    if let Some((board, identity)) = opened {
        WAITING.with_borrow_mut(Option::take);
        install_daemon(board, &identity);
    }
}

/// Arm both recurring timers before allowing the first control transaction.
fn start(hwnd: HWND) {
    let identity = BoardIdentity::read();
    let config_file = ConfigWorker::start(identity.description);
    CONFIG_FILE.with_borrow_mut(|slot| *slot = Some(config_file));
    UPDATES.with_borrow_mut(|slot| *slot = Some(update_check::start()));
    if let Err(error) = win::set_timer(hwnd, CONFIG_TIMER, CONFIG_POLL_MS) {
        timer_failed(error);
        return;
    }
    if !arm_tick_timer(hwnd, fanctl_core::config::Config::generic().poll_interval_ms) {
        return;
    }
    match open_board(&identity) {
        Ok(board) => install_daemon(board, &identity),
        Err(error) => {
            let wait = HardwareWait::new(identity, error, recorded_headers(), Instant::now(), log::write);
            WAITING.with_borrow_mut(|slot| *slot = Some(wait));
        }
    }
    on_tick(hwnd);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `seconds` of a 4 s poll with a reload alternating 5 s and 4 s every `edit` ms and
    /// returns the tick times, firing the timer at the delay it was last armed with.
    fn ticks_under_edits(seconds: u64, edit: u64) -> Vec<u64> {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut schedule = TickSchedule { last: None, due: None };
        schedule.ticked(at(0), Duration::from_secs(4));
        let mut fires = 4000;
        let mut ticks = Vec::new();
        let mut next_edit = edit / 2;
        let mut flip = false;
        for ms in 0..seconds * 1000 {
            if ms == next_edit {
                let interval = Duration::from_secs(if flip { 4 } else { 5 });
                flip = !flip;
                fires = ms + schedule.reconfigured(at(ms), interval).as_millis() as u64;
                next_edit += edit;
            }
            if ms == fires || schedule.is_due(at(ms)) {
                ticks.push(ms);
                schedule.ticked(at(ms), Duration::from_secs(4));
                fires = ms + 4000;
            }
        }
        ticks
    }

    #[test]
    fn repeated_interval_edits_never_postpone_a_due_control_tick() {
        let ticks = ticks_under_edits(30, 1000);
        assert!(ticks.len() >= 7, "{ticks:?}");
        assert!(ticks.windows(2).all(|pair| pair[1] - pair[0] <= 4000), "{ticks:?}");
        assert_eq!(ticks[0], 4000);
    }

    #[test]
    fn a_faster_interval_brings_the_next_tick_forward_and_a_slower_one_keeps_it() {
        let t0 = Instant::now();
        let mut schedule = TickSchedule { last: None, due: None };
        schedule.ticked(t0, Duration::from_secs(5));
        let now = t0 + Duration::from_secs(2);
        assert_eq!(schedule.reconfigured(now, Duration::from_secs(10)), Duration::from_secs(3));
        assert_eq!(schedule.reconfigured(now, Duration::from_secs(1)), Duration::ZERO);
        assert!(schedule.is_due(now));
        assert_eq!(timer_ms(Duration::ZERO), 10);
    }
    #[test]
    fn a_failed_timer_arm_preserves_the_last_verified_interval_and_retries() {
        for initial in [0, 5000] {
            let cache = Cell::new(initial);
            assert!(checked_interval(&cache, 500, || Err(std::io::Error::other("no timer"))).is_err());
            assert_eq!(cache.get(), initial);
            checked_interval(&cache, 500, || Ok(())).unwrap();
            assert_eq!(cache.get(), 500);
        }
    }

    #[test]
    fn only_a_failure_exits_non_zero_so_the_logon_task_never_undoes_a_deliberate_stop() {
        // A deliberate stop with a header left manual: the hand-back result is not an input.
        let mut block = StatusBlock::default();
        block.channels[0].manual = 1;
        assert!(any_header_manual(&block));
        let clean = StopOutcome::Clean;
        assert_eq!(exit_code(Some(Stop::Deliberate), false, clean), 0);
        // A deliberate stop with every header handed back.
        assert!(!any_header_manual(&StatusBlock::default()));
        assert_eq!(exit_code(Some(Stop::Deliberate), false, clean), 0);
        // A panic: out of the message loop, or caught in the window procedure.
        assert_eq!(exit_code(Some(Stop::Deliberate), true, clean), 1);
        assert_eq!(exit_code(None, true, clean), 1);
        assert_eq!(exit_code(Some(Stop::Failed), false, clean), 1);
        // The control timer could not be armed (Stop::Failed), or the loop ended unasked.
        assert_eq!(exit_code(None, false, clean), 1);
    }

    #[test]
    fn a_panicked_hand_back_exits_non_zero_unless_its_retry_confirmed_every_header() {
        // Stop event or end of session: the retry confirmed every recorded header.
        assert_eq!(exit_code(Some(Stop::Deliberate), false, StopOutcome::PanicRecovered), 0);
        // The retry left one unconfirmed: a failed exit, so the restarted engine hands it back.
        assert_eq!(exit_code(Some(Stop::Deliberate), false, StopOutcome::PanicUnconfirmed), 1);
        // A failure stays a failure whatever the retry did.
        assert_eq!(exit_code(Some(Stop::Failed), false, StopOutcome::PanicRecovered), 1);
        assert_eq!(exit_code(Some(Stop::Deliberate), true, StopOutcome::PanicRecovered), 1);
        assert_eq!(exit_code(None, false, StopOutcome::PanicUnconfirmed), 1);
    }

    #[test]
    fn configurations_loaded_while_waiting_keep_the_last_good_one_and_the_latest_error() {
        let good = |n: u32| -> ConfigLoad {
            let mut config = fanctl_core::config::Config::example();
            config.poll_interval_ms = n;
            Ok((config, u64::from(n), Name::default()))
        };
        let mut loads = Vec::new();
        stash(&mut loads, Err("first".into()));
        stash(&mut loads, good(1000));
        stash(&mut loads, Err("second".into()));
        stash(&mut loads, Err("third".into()));
        assert_eq!(loads.len(), 2);
        assert!(matches!(&loads[0], Ok((config, 1000, _)) if config.poll_interval_ms == 1000));
        assert!(matches!(&loads[1], Err(error) if error == "third"));
        stash(&mut loads, good(2000));
        assert_eq!(loads.len(), 1);
        assert!(matches!(&loads[0], Ok((_, 2000, _))));
    }

    #[test]
    fn a_failure_stays_the_reason_after_a_later_deliberate_request() {
        // Thread-locals: this test thread starts with nothing recorded.
        record_quit("exit from the tray", Stop::Deliberate);
        assert_eq!((QUIT_KIND.get(), QUIT_REASON.get()), (Some(Stop::Deliberate), "exit from the tray"));
        record_quit("the control timer could not be armed", Stop::Failed);
        record_quit("Windows is ending the session", Stop::Deliberate);
        assert_eq!(QUIT_REASON.get(), "the control timer could not be armed");
        assert_eq!(exit_code(QUIT_KIND.get(), false, StopOutcome::Clean), 1);
    }
}
