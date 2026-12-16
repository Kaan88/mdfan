//! Guarded write commands (`set`, `release`).
//!
//! Register sequences live in `nct6687d.rs`; this module holds the policy:
//! safety limits, argument parsing, the Fan Control exclusion check, the ISA
//! mutex batching and the restore guard that makes the restore happen on
//! every exit path (normal end, Ctrl+C, panic via unwind, console close).

use std::process::ExitCode;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, ERROR_NO_MORE_FILES, GetLastError, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
    TH32CS_SNAPPROCESS,
};

use fanctl_core::board::BoardDescription;
use fanctl_hw::chip::{ChannelReading, Chip, SavedChannel, pwm_percent};
use fanctl_hw::isa_mutex::IsaBusMutex;
use crate::{CTRL_C_PRESSED, RESTORE_DONE, UPDATE_MUTEX_TIMEOUT_MS};

/// Minimum percent for every channel except the pump.
pub const MIN_PERCENT: f64 = 20.0;
/// Maximum percent for every channel.
pub const MAX_PERCENT: f64 = 100.0;
/// Default `--for` duration of `set` (seconds).
pub const DEFAULT_DURATION_SECS: u64 = 15;
/// Maximum `--for` duration of `set` (seconds).
pub const MAX_DURATION_SECS: u64 = 120;
/// Process name that must not run during `set`/`release`.
pub const FAN_CONTROL_PROCESS: &str = "FanControl.exe";

/// Poll slice for the Ctrl+C check inside the `set` monitor loop
/// (requirement: at least every 100 ms).
const MONITOR_SLICE: Duration = Duration::from_millis(50);
/// How long the CTRL_CLOSE_EVENT handler may block waiting for the restore
/// (Windows kills the process roughly 5 s after the handler returns).
pub(crate) const CLOSE_EVENT_WAIT: Duration = Duration::from_secs(4);

// ---------------------------------------------------------------------------
// Pure validation + parsing (unit-tested)
// ---------------------------------------------------------------------------

/// Percent to raw PWM duty: `round(percent * 255.0 / 100.0)`, clamped to 0..=255.
pub fn percent_to_raw(percent: f64) -> u8 {
    (percent * 255.0 / 100.0).round().clamp(0.0, 255.0) as u8
}

/// Safety limits for `set`: board header index, percent 20..=100 (pump 50..=100),
/// duration 1..=120 s. Returns the raw PWM value on success.
pub fn validate_set_request(board: &BoardDescription, index: usize, percent: f64, seconds: u64) -> Result<u8, String> {
    let header = board.headers.get(index).ok_or_else(|| invalid_index(board, index))?;
    if !percent.is_finite() {
        return Err(format!("invalid percent {percent}: must be a finite number"));
    }
    let min = f64::from(header.min_duty()).max(MIN_PERCENT);
    if !(min..=MAX_PERCENT).contains(&percent) {
        return Err(format!("percent {percent} out of range for {}: must be {min}..={MAX_PERCENT}", header.name));
    }
    if seconds == 0 || seconds > MAX_DURATION_SECS {
        return Err(format!(
            "duration {seconds} s out of range: must be 1..={MAX_DURATION_SECS}"
        ));
    }
    let floor = (u16::from(header.min_duty()) * 255).div_ceil(100) as u8;
    Ok(percent_to_raw(percent).max(floor))
}

/// Which channels `release` targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelSelection {
    All,
    One(usize),
}

/// Parsed `set` request (already validated).
#[derive(Debug, Clone, Copy)]
pub struct SetRequest {
    pub index: usize,
    pub percent: f64,
    pub raw: u8,
    pub seconds: u64,
}

/// Parse and validate `set <idx> <percent> [--for <seconds>]`.
pub fn parse_set_args(args: &[String], board: &BoardDescription) -> Result<SetRequest, String> {
    let usage = "usage: fanctl-poc set <idx> <percent> [--for <seconds>]  \
                 (percent 20-100, pump 50-100, duration 1-120 s, default 15 s)";
    if args.len() < 2 || args.len() > 4 {
        return Err(format!("{usage}\n\nexpected: set <idx> <percent> [--for <seconds>]"));
    }
    let index = args[0]
        .parse::<usize>()
        .map_err(|_| format!("invalid channel index {:?}: {usage}", args[0]))?;
    let percent = args[1]
        .parse::<f64>()
        .map_err(|_| format!("invalid percent {:?}: {usage}", args[1]))?;
    let mut seconds = DEFAULT_DURATION_SECS;
    let mut rest = &args[2..];
    if let Some(first) = rest.first() {
        if let Some(inline) = first.strip_prefix("--for=") {
            seconds = inline
                .parse::<u64>()
                .map_err(|_| format!("invalid duration {:?}: {usage}", inline))?;
            rest = &rest[1..];
        } else if first == "--for" {
            let Some(value) = rest.get(1) else {
                return Err(format!("--for needs a value in seconds: {usage}"));
            };
            seconds = value
                .parse::<u64>()
                .map_err(|_| format!("invalid duration {:?}: {usage}", value))?;
            rest = &rest[2..];
        } else {
            return Err(format!("unknown argument {first:?}: {usage}"));
        }
    }
    if !rest.is_empty() {
        return Err(format!("unexpected argument {:?}: {usage}", rest[0]));
    }
    let raw = validate_set_request(board, index, percent, seconds)?;
    Ok(SetRequest {
        index,
        percent,
        raw,
        seconds,
    })
}

/// Parse and validate `release <idx>|all`.
pub fn parse_release_args(args: &[String], board: &BoardDescription) -> Result<ChannelSelection, String> {
    let usage = "usage: fanctl-poc release <idx>|all";
    if args.len() != 1 {
        return Err(format!("{usage}\n\nexpected exactly one argument: <idx> or all"));
    }
    match args[0].as_str() {
        "all" => Ok(ChannelSelection::All),
        other => {
            let index = other
                .parse::<usize>()
                .map_err(|_| format!("invalid channel index {other:?}: {usage}"))?;
            if index >= board.headers.len() {
                return Err(invalid_index(board, index));
            }
            Ok(ChannelSelection::One(index))
        }
    }
}

// ---------------------------------------------------------------------------
// Fan Control exclusion
// ---------------------------------------------------------------------------

/// True when a process named `FanControl.exe` is running (ToolHelp snapshot,
/// case-insensitive compare).
pub fn is_fan_control_running() -> bool {
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            // Cannot verify — the caller refuses, never writes.
            return true;
        }
        let mut entry = PROCESSENTRY32W {
            dwSize: u32::try_from(size_of::<PROCESSENTRY32W>()).unwrap_or(0),
            cntUsage: 0,
            th32ProcessID: 0,
            th32DefaultHeapID: 0,
            th32ModuleID: 0,
            cntThreads: 0,
            th32ParentProcessID: 0,
            pcPriClassBase: 0,
            dwFlags: 0,
            szExeFile: [0; 260],
        };
        let mut running = true; // failure to start or finish enumeration refuses the command
        if Process32FirstW(snapshot, &mut entry) != 0 {
            loop {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                if name.eq_ignore_ascii_case(FAN_CONTROL_PROCESS) {
                    running = true;
                    break;
                }
                if Process32NextW(snapshot, &mut entry) == 0 {
                    running = GetLastError() != ERROR_NO_MORE_FILES;
                    break;
                }
            }
        }
        CloseHandle(snapshot);
        running
    }
}

// ---------------------------------------------------------------------------
// Restore guard
// ---------------------------------------------------------------------------

/// Makes sure every written channel is restored. `Drop` runs the restore for
/// anything still armed — on normal end it is a no-op because `restore_now`
/// already ran and disarmed; on Ctrl+C, panic (unwind) or `?` error paths it
/// performs the restore.
pub struct RestoreGuard<'a> {
    chip: &'a dyn Chip,
    board: &'a BoardDescription,
    isa_mutex: &'a IsaBusMutex,
    saved: Vec<(usize, SavedChannel)>,
    active: bool,
}

impl<'a> RestoreGuard<'a> {
    pub fn new(chip: &'a dyn Chip, isa_mutex: &'a IsaBusMutex, board: &'a BoardDescription) -> Self {
        Self {
            chip,
            board,
            isa_mutex,
            saved: Vec::new(),
            active: true,
        }
    }

    /// Register a channel whose default was saved (so the restore guard will
    /// restore it). Marks a restore as pending, which unblocks the
    /// CTRL_CLOSE_EVENT handler only after the restore ran.
    pub fn record_saved(&mut self, index: usize, saved: SavedChannel) {
        if !self.saved.iter().any(|&(i, _)| i == index) {
            self.saved.push((index, saved));
            RESTORE_DONE.store(false, Ordering::Relaxed);
        }
    }

    /// Restore all saved channels to BIOS auto, disarm, and mark the restore
    /// as done. Each channel is one mutex-held batch, like LHM's `SetControl`
    /// (`Nct677X.cs:691-739`). Fails (with advice printed) if any restore
    /// failed.
    pub fn restore_now(&mut self) -> Result<(), String> {
        println!();
        println!("Restoring written channel(s) to BIOS auto...");
        let failures = self.restore_saved_channels();
        self.active = false;
        RESTORE_DONE.store(true, Ordering::Relaxed);
        if failures > 0 {
            Err(format!(
                "{failures} restore(s) failed — run `fanctl-poc release all` \
                 (with Fan Control closed) or reboot to hand the header back to the BIOS"
            ))
        } else {
            Ok(())
        }
    }

    /// Run the restore for every saved channel. Returns the failure count;
    /// failures are printed loudly with recovery advice.
    fn restore_saved_channels(&mut self) -> usize {
        let mut failures = 0;
        for (index, saved) in &self.saved {
            let header = self.board.headers[*index].name;
            match self.isa_mutex.lock(UPDATE_MUTEX_TIMEOUT_MS) {
                Ok(_guard) => match self.chip.restore(*index, saved.as_ref())
                    .and_then(|()| self.chip.confirm_auto(*index))
                    .and_then(|()| fanctl_core::ownership::mark_header(*index, false).map_err(|e| e.to_string())) {
                    Ok(()) => println!(
                        "Restored {header} (idx {index}) to BIOS auto"
                    ),
                    Err(err) => {
                        failures += 1;
                        eprintln!("ERROR: failed to restore {header} (idx {index}): {err}");
                        eprintln!(
                            "       Run `fanctl-poc release all` (with Fan Control closed) \
                             or reboot to hand the header back to the BIOS."
                        );
                    }
                },
                Err(err) => {
                    failures += 1;
                    eprintln!("ERROR: ISA bus mutex while restoring idx {index}: {err}");
                    eprintln!(
                        "       Run `fanctl-poc release all` (with Fan Control closed) \
                         or reboot to hand the header back to the BIOS."
                    );
                }
            }
        }
        self.saved.clear();
        failures
    }
}

impl Drop for RestoreGuard<'_> {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        if !self.saved.is_empty() {
            eprintln!();
            eprintln!("fanctl-poc is exiting — restoring written channel(s) to BIOS auto...");
            let _failures = self.restore_saved_channels();
        }
        RESTORE_DONE.store(true, Ordering::Relaxed);
    }
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

/// `fanctl-poc set <idx> <percent> [--for <seconds>]`.
pub fn run_set(chip: &dyn Chip, isa_mutex: &IsaBusMutex, board: &BoardDescription, request: SetRequest) -> Result<ExitCode, String> {
    let _writer = fanctl_core::ownership::acquire_writer().map_err(|e| e.to_string())?;
    let header = board.headers[request.index].name;

    // Arm the restore before switching to manual mode.
    let mut guard = RestoreGuard::new(chip, isa_mutex, board);
    {
        let _lock = isa_mutex
            .lock(UPDATE_MUTEX_TIMEOUT_MS)
            .map_err(|err| format!("cannot acquire the ISA bus mutex: {err}"))?;
        refuse_if_fan_control_running()?;
        let saved = chip.save(request.index)
            .map_err(|err| format!("failed to read the current defaults: {err}"))?;
        fanctl_core::ownership::mark_header(request.index, true).map_err(|e| e.to_string())?;
        guard.record_saved(request.index, saved);
        chip.write(request.index, request.raw)
            .map_err(|err| format!("failed to set the channel: {err}"))?;
    }
    println!(
        "Set {header} (idx {}) to manual {}% (raw {}) for {} s — Ctrl+C restores immediately",
        request.index, request.percent, request.raw, request.seconds
    );

    // Monitor loop: one line per second, Ctrl+C checked every 50 ms.
    let started = Instant::now();
    print_channel_line(chip, isa_mutex, request.index, header, started)?;
    let mut interrupted = false;
    'monitor: for _ in 1..=request.seconds {
        for _ in 0..(Duration::from_secs(1).as_millis() / MONITOR_SLICE.as_millis()) {
            if CTRL_C_PRESSED.load(Ordering::Relaxed) {
                interrupted = true;
                break 'monitor;
            }
            std::thread::sleep(MONITOR_SLICE);
        }
        print_channel_line(chip, isa_mutex, request.index, header, started)?;
    }
    if interrupted {
        println!("Ctrl+C — restoring {} (idx {}) to BIOS auto...", header, request.index);
    }

    // Explicit restore; the guard's Drop is the safety net for anything else.
    guard.restore_now()?;

    // Final state after the restore (one last read).
    let state = read_channel_locked(chip, isa_mutex, request.index)?;
    println!(
        "After restore: {header} (idx {}) mode {}, PWM out {}, RPM {}",
        request.index,
        match state.manual {
            Some(false) => "auto",
            Some(true) => "manual",
            None => "?",
        },
        state
            .pwm_out
            .map_or("-".to_string(), |raw| format!("{:.1}%", pwm_percent(raw))),
        state.rpm.map_or("-".to_string(), |rpm| rpm.to_string())
    );
    Ok(ExitCode::SUCCESS)
}

/// `fanctl-poc release <idx>|all`.
pub fn run_release(
    chip: &dyn Chip,
    isa_mutex: &IsaBusMutex,
    board: &BoardDescription,
    selection: ChannelSelection,
) -> Result<ExitCode, String> {
    let _writer = fanctl_core::ownership::acquire_writer().map_err(|e| e.to_string())?;
    let mut channels: Vec<usize> = match selection {
        ChannelSelection::All => (0..board.headers.len()).collect(),
        ChannelSelection::One(index) => vec![index],
    };

    // A manual IT8689E mode byte does not identify its original temperature
    // selector. Never create a recovery obligation for someone else's fan.
    if chip.name() == "IT8689E" {
        let mask = fanctl_core::ownership::pending().map_err(|e| e.to_string())?;
        channels.retain(|i| mask & (1 << i) != 0);
        if channels.is_empty() {
            println!("No recorded IT8689E headers to restore. No changes made.");
            return Ok(ExitCode::SUCCESS);
        }
    }
    let mut with_bus = |run: &mut dyn FnMut()| -> Result<(), String> {
        let _lock = isa_mutex
            .lock(UPDATE_MUTEX_TIMEOUT_MS)
            .map_err(|err| format!("cannot acquire the ISA bus mutex: {err}"))?;
        run();
        Ok(())
    };
    let mut ledger = |index: usize, pending: bool| fanctl_core::ownership::mark_header(index, pending).map_err(|e| e.to_string());
    let recorded = || fanctl_core::ownership::pending().map_err(|e| e.to_string());
    let failures = release_selected(chip, board, &channels, &mut with_bus, &mut ledger, &recorded, &refuse_if_fan_control_running)?;
    if failures > 0 {
        return Err(format!(
            "{failures} release operation(s) failed — run `fanctl-poc release all` again \
             (with Fan Control closed) or reboot to hand the header back to the BIOS"
        ));
    }
    Ok(ExitCode::SUCCESS)
}

/// Runs a closure while holding the ISA bus mutex.
type WithBus<'a> = dyn FnMut(&mut dyn FnMut()) -> Result<(), String> + 'a;

/// The release batch and report of `run_release`, apart from the bus mutex and the registry.
/// Every requested header is recorded before its release. A record is cleared only when the
/// header's release transaction succeeded and a later readback reports automatic mode; a failed
/// transaction keeps its record even if the mode bit already reads clear. A header that already
/// had a record (`recorded`, read before this run adds its own) gets the complete request
/// transaction even in automatic mode; one without a record and in automatic mode is untouched.
fn release_selected(
    chip: &dyn Chip,
    board: &BoardDescription,
    channels: &[usize],
    with_bus: &mut WithBus<'_>,
    ledger: &mut dyn FnMut(usize, bool) -> Result<(), String>,
    recorded: &dyn Fn() -> Result<u32, String>,
    refuse: &dyn Fn() -> Result<(), String>,
) -> Result<usize, String> {
    let mut failures = 0;
    let mut released: Vec<(usize, Result<bool, String>)> = Vec::new();
    let mut batch: Result<(), String> = Ok(());
    // The whole release is one mutex-held write batch.
    with_bus(&mut || {
        batch = (|| {
            refuse()?;
            // Unreadable records: treat every header as recorded, so none skips its request.
            let earlier = recorded().unwrap_or(u32::MAX);
            // Recovery can discover manual mode left by a previous version with no record.
            // Keep every requested header outstanding until its own readback succeeds.
            for &index in channels {
                ledger(index, true)?;
            }
            for &index in channels {
                let was_recorded = earlier & 1u32.checked_shl(index as u32).unwrap_or(0) != 0;
                released.push((index, chip.release_to_auto(index, was_recorded)));
            }
            Ok(())
        })();
    })?;
    batch?;

    // Before/after report.
    for (index, release) in released {
        let header = board.headers[index].name;
        let was_manual = match release {
            Ok(was_manual) => was_manual,
            Err(err) => {
                failures += 1;
                eprintln!("ERROR: failed to release {header} (idx {index}): {err}; its recovery record is kept");
                continue;
            }
        };
        let mut state = Err(String::new());
        if let Err(error) = with_bus(&mut || state = chip.read_channel(index)) {
            state = Err(error);
        }
        let state = match state {
            Ok(state) => state,
            Err(error) => {
                failures += 1;
                eprintln!("{header} (idx {index}): mode unconfirmed: {error}");
                continue;
            }
        };
        if let Err(error) = fanctl_hw::chip::confirm_auto(state.manual).and_then(|()| ledger(index, false)) {
            failures += 1;
            eprintln!("{header} (idx {index}): {error}");
            continue;
        }
        let after_mode = mode_str(state.manual);
        if was_manual {
            println!(
                "{header} (idx {index}): mode manual → {after_mode} \
                 (handed back to the BIOS; PWM out {}, RPM {})",
                state
                    .pwm_out
                    .map_or("-".to_string(), |raw| format!("{:.1}%", pwm_percent(raw))),
                state.rpm.map_or("-".to_string(), |rpm| rpm.to_string())
            );
        } else {
            println!("{header} (idx {index}): mode {after_mode} (unchanged)");
        }
    }
    Ok(failures)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// "manual" / "auto" / "-" for a mode-bit Option.
pub(crate) fn mode_str(manual: Option<bool>) -> &'static str {
    match manual {
        Some(true) => "manual",
        Some(false) => "auto",
        None => "-",
    }
}

pub(crate) fn refuse_if_fan_control_running() -> Result<(), String> {
    if is_fan_control_running() {
        Err(format!(
            "{FAN_CONTROL_PROCESS} is running. Close Fan Control first, then run the command again."
        ))
    } else {
        Ok(())
    }
}

fn invalid_index(board: &BoardDescription, index: usize) -> String {
    format!("invalid channel index {index}: {} has {} headers, starting at index 0", board.name, board.headers.len())
}

fn read_channel_locked(
    chip: &dyn Chip,
    isa_mutex: &IsaBusMutex,
    index: usize,
) -> Result<ChannelReading, String> {
    let _lock = isa_mutex
        .lock(UPDATE_MUTEX_TIMEOUT_MS)
        .map_err(|err| format!("cannot acquire the ISA bus mutex: {err}"))?;
    chip.read_channel(index)
}

/// One monitor line: elapsed time, RPM, PWM out %, mode.
fn print_channel_line(
    chip: &dyn Chip,
    isa_mutex: &IsaBusMutex,
    index: usize,
    header: &str,
    started: Instant,
) -> Result<(), String> {
    let state = read_channel_locked(chip, isa_mutex, index)?;
    println!(
        "t+{:>2}s  {header} (idx {index}): RPM {:>5}  PWM out {:>6}  mode {}",
        started.elapsed().as_secs(),
        state.rpm.map_or("-".to_string(), |rpm| rpm.to_string()),
        state
            .pwm_out
            .map_or("-".to_string(), |raw| format!("{:.1}%", pwm_percent(raw))),
        mode_str(state.manual)
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use fanctl_core::board::MSI_MPG_Z790_CARBON_WIFI as TEST_BOARD;

    fn parse_set_args(args: &[String]) -> Result<SetRequest, String> {
        super::parse_set_args(args, TEST_BOARD)
    }

    fn parse_release_args(args: &[String]) -> Result<ChannelSelection, String> {
        super::parse_release_args(args, TEST_BOARD)
    }

    #[test]
    fn percent_to_raw_matches_round_times_2_55() {
        assert_eq!(percent_to_raw(0.0), 0);
        assert_eq!(percent_to_raw(20.0), 51); // 51.0
        assert_eq!(percent_to_raw(40.0), 102); // 102.0
        // A half-scale command rounds up, keeping the pump at or above its floor.
        assert_eq!(percent_to_raw(50.0), 128);
        assert_eq!(percent_to_raw(100.0), 255); // 255.0
        assert_eq!(percent_to_raw(33.3), 85); // 84.915 → 85
        assert_eq!(percent_to_raw(75.5), 193); // 192.525 → 193
        // Clamped outside 0..=100 (only reachable from unvalidated input).
        assert_eq!(percent_to_raw(-5.0), 0);
        assert_eq!(percent_to_raw(150.0), 255);
    }

    #[test]
    fn set_request_validation() {
        // Index bounds.
        assert!(validate_set_request(TEST_BOARD, 0, 40.0, 15).is_ok());
        assert!(validate_set_request(TEST_BOARD, 7, 40.0, 15).is_ok());
        assert!(validate_set_request(TEST_BOARD, 8, 40.0, 15).is_err());
        assert!(validate_set_request(TEST_BOARD, 99, 40.0, 15).is_err());
        // Percent bounds per channel.
        assert!(validate_set_request(TEST_BOARD, 2, 20.0, 15).is_ok());
        assert!(validate_set_request(TEST_BOARD, 2, 19.9, 15).is_err());
        assert!(validate_set_request(TEST_BOARD, 2, 100.0, 15).is_ok());
        assert!(validate_set_request(TEST_BOARD, 2, 100.1, 15).is_err());
        // Pump rule: idx 1 needs 50..=100.
        assert!(validate_set_request(TEST_BOARD, 1, 49.9, 15).is_err());
        assert_eq!(validate_set_request(TEST_BOARD, 1, 50.0, 15).unwrap(), 128);
        assert!(validate_set_request(TEST_BOARD, 1, 100.0, 15).is_ok());
        assert!(validate_set_request(TEST_BOARD, 1, 20.0, 15).is_err());
        // Non-pump channels may go below 50.
        assert!(validate_set_request(TEST_BOARD, 2, 20.0, 15).is_ok());
        // Duration bounds.
        assert!(validate_set_request(TEST_BOARD, 2, 40.0, 1).is_ok());
        assert!(validate_set_request(TEST_BOARD, 2, 40.0, MAX_DURATION_SECS).is_ok());
        assert!(validate_set_request(TEST_BOARD, 2, 40.0, 0).is_err());
        assert!(validate_set_request(TEST_BOARD, 2, 40.0, MAX_DURATION_SECS + 1).is_err());
        // Non-finite percent.
        assert!(validate_set_request(TEST_BOARD, 2, f64::NAN, 15).is_err());
        assert!(validate_set_request(TEST_BOARD, 2, f64::INFINITY, 15).is_err());
    }

    #[test]
    fn set_argument_parsing() {
        let args: Vec<String> = ["2", "40"].iter().map(|s| s.to_string()).collect();
        let request = parse_set_args(&args).expect("valid minimal set");
        assert_eq!(request.index, 2);
        assert_eq!((request.percent, request.raw, request.seconds), (40.0, 102, 15));

        // The pump (idx 1) has its own minimum.
        let args: Vec<String> = ["1", "80"].iter().map(|s| s.to_string()).collect();
        let request = parse_set_args(&args).expect("valid pump set");
        assert_eq!(request.index, 1);
        assert_eq!(request.raw, 204); // 80.0 * 2.55 = 204.0

        let args: Vec<String> = ["2", "40", "--for", "30"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let request = parse_set_args(&args).expect("valid --for");
        assert_eq!(request.seconds, 30);

        let args: Vec<String> = ["2", "40", "--for=30"].iter().map(|s| s.to_string()).collect();
        let request = parse_set_args(&args).expect("valid --for=");
        assert_eq!(request.seconds, 30);

        // Invalid cases.
        assert!(parse_set_args(&[]).is_err());
        assert!(parse_set_args(&["1".to_string()]).is_err());
        assert!(parse_set_args(&["8".to_string(), "40".to_string()]).is_err());
        assert!(parse_set_args(&["x".to_string(), "40".to_string()]).is_err());
        assert!(parse_set_args(&["1".to_string(), "abc".to_string()]).is_err());
        assert!(parse_set_args(&["1".to_string(), "10".to_string()]).is_err()); // below 20
        assert!(parse_set_args(&["1".to_string(), "49".to_string()]).is_err()); // pump rule
        assert!(parse_set_args(&["1".to_string(), "150".to_string()]).is_err()); // above 100
        assert!(parse_set_args(&["1".to_string(), "40".to_string(), "--for".to_string(), "0".to_string()]).is_err());
        assert!(parse_set_args(&["1".to_string(), "40".to_string(), "--for".to_string(), "121".to_string()]).is_err());
        assert!(parse_set_args(&["1".to_string(), "40".to_string(), "--for".to_string()]).is_err());
        assert!(parse_set_args(&["1".to_string(), "40".to_string(), "extra".to_string()]).is_err());
    }

    #[test]
    fn release_argument_parsing() {
        let args = ["all".to_string()].into_iter().collect::<Vec<String>>();
        assert_eq!(parse_release_args(&args), Ok(ChannelSelection::All));

        let args = ["2".to_string()].into_iter().collect::<Vec<String>>();
        assert_eq!(parse_release_args(&args), Ok(ChannelSelection::One(2)));

        assert!(parse_release_args(&[]).is_err());
        assert!(parse_release_args(&["9".to_string()]).is_err());
        assert!(parse_release_args(&["-1".to_string()]).is_err());
        assert!(parse_release_args(&["bogus".to_string()]).is_err());
        assert!(parse_release_args(&["all".to_string(), "2".to_string()]).is_err());
    }

    /// A chip whose release of `failing` clears the mode bit and then fails its PWM handshake.
    /// Every request transaction it starts is logged as `(header, recorded)`.
    struct HalfRelease {
        manual: std::cell::Cell<u8>,
        failing: usize,
        transactions: std::cell::RefCell<Vec<(usize, bool)>>,
    }

    impl HalfRelease {
        fn new(manual: u8, failing: usize) -> Self {
            HalfRelease { manual: std::cell::Cell::new(manual), failing, transactions: Default::default() }
        }
    }

    impl Chip for HalfRelease {
        fn detect(_: &fanctl_hw::pawnio::PawnDll) -> Result<Box<dyn Chip + '_>, fanctl_hw::superio::DetectError> {
            unreachable!()
        }
        fn name(&self) -> &'static str { "test" }
        fn channel_count(&self) -> usize { 8 }
        fn read_snapshot(&self) -> fanctl_hw::chip::Snapshot { unreachable!() }
        fn read_channel(&self, channel: usize) -> Result<ChannelReading, String> {
            Ok(ChannelReading { rpm: Some(900), pwm_out: Some(80), manual: Some(self.manual.get() & (1 << channel) != 0) })
        }
        fn save(&self, _: usize) -> Result<SavedChannel, String> { unreachable!() }
        fn write(&self, _: usize, _: u8) -> Result<(), String> { unreachable!() }
        fn restore(&self, _: usize, _: &dyn std::any::Any) -> Result<(), String> { unreachable!() }
        fn release_to_auto(&self, channel: usize, recorded: bool) -> Result<bool, String> {
            let was = self.manual.get() & (1 << channel) != 0;
            if !was && !recorded {
                return Ok(false);
            }
            self.transactions.borrow_mut().push((channel, recorded));
            self.manual.set(self.manual.get() & !(1 << channel));
            if channel == self.failing { Err("PWM command write failed after START".into()) } else { Ok(was) }
        }
    }

    #[test]
    fn a_failed_release_transaction_keeps_its_record_even_when_the_mode_reads_automatic() {
        let mut chip = HalfRelease::new(0b0000_0110, 1);
        let records = std::cell::Cell::new(0b0000_0110u32);
        let mut with_bus = |run: &mut dyn FnMut()| -> Result<(), String> { run(); Ok(()) };
        let mut ledger = |index: usize, pending: bool| -> Result<(), String> {
            records.set(if pending { records.get() | 1 << index } else { records.get() & !(1 << index) });
            Ok(())
        };
        let recorded = || Ok(records.get());
        let failures = release_selected(&chip, TEST_BOARD, &[1, 2], &mut with_bus, &mut ledger, &recorded, &|| Ok(())).unwrap();
        assert_eq!(failures, 1);
        // Header 1 reads automatic, but its transaction failed: the record stays. Header 2 clears.
        assert_eq!(chip.manual.get(), 0);
        assert_eq!(records.get(), 0b0000_0010);

        // The retry finds header 1 automatic but recorded: it completes a transaction before the
        // record clears. Header 3, never recorded and automatic, is left alone.
        chip.failing = 9;
        chip.transactions.borrow_mut().clear();
        let failures = release_selected(&chip, TEST_BOARD, &[1, 3], &mut with_bus, &mut ledger, &recorded, &|| Ok(())).unwrap();
        assert_eq!(failures, 0);
        assert_eq!(*chip.transactions.borrow(), [(1, true)]);
        assert_eq!(records.get(), 0);
    }

    #[test]
    fn fan_control_refusal_happens_under_the_bus_before_any_record_or_write() {
        let chip = HalfRelease::new(0b10, 9);
        let mut held = false;
        let mut with_bus = |run: &mut dyn FnMut()| -> Result<(), String> { held = true; run(); Ok(()) };
        let mut ledger = |_: usize, _: bool| -> Result<(), String> { panic!("no record change") };
        let refused = release_selected(&chip, TEST_BOARD, &[1], &mut with_bus, &mut ledger, &|| Ok(0), &|| Err("Fan Control".into()));
        assert_eq!(refused, Err("Fan Control".into()));
        assert!(held);
        assert_eq!(chip.manual.get(), 0b10);
    }

    #[test]
    fn fan_control_process_check_does_not_panic() {
        // Only exercises the snapshot path; the result depends on the machine.
        let _ = is_fan_control_running();
    }
}
