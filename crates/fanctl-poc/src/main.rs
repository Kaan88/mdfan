//! fanctl-poc — NCT6687D fan control proof of concept (see PLAN.md).
//!
//! Phase 1: live/one-shot read-only status table (CPU package temp via MSR,
//! GPU core temp via NVML, per-channel RPM / PWM % / control mode).
//! Phase 2: guarded writes — `set` (manual PWM for a bounded time, then
//! restore to BIOS auto) and `release` (hand stuck channels back to the
//! BIOS). The restore runs in a guard's Drop on every exit path.

mod control;
mod log;

use std::io::{self, Write};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crossterm::cursor::MoveTo;
use crossterm::execute;
use crossterm::terminal::{Clear, ClearType};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
};
use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::core::BOOL;

use fanctl_hw::cpu_temp::{self, CpuTemp};
use fanctl_hw::gpu_temp::GpuTemp;
use fanctl_hw::isa_mutex::IsaBusMutex;
use fanctl_hw::nct6687d::{Nct6687D, Snapshot, decode_mode, pwm_percent};
use fanctl_hw::pawnio::{self, PawnDll, PawnError};
use fanctl_hw::superio::{DetectedChip, LpcPort, detect_nct6687d};

/// Fan headers and neutral labels for this board's NCT6687D channels (what is plugged into
/// each header is the user's business, not the tool's).
pub(crate) const CHANNELS: [(&str, &str); 8] = [
    ("CPU_FAN", "CPU cooler"),
    ("PUMP_FAN", "Pump"),
    ("SYS_FAN1", "System 1"),
    ("SYS_FAN2", "System 2"),
    ("SYS_FAN3", "System 3"),
    ("SYS_FAN4", "System 4"),
    ("SYS_FAN5", "System 5"),
    ("SYS_FAN6", "System 6"),
];

const REFRESH_INTERVAL: Duration = Duration::from_secs(1);
/// LHM holds the ISA mutex 100 ms around detection (`Lpc_LpcIO_detection.cs:54`).
pub(crate) const DETECT_MUTEX_TIMEOUT_MS: u32 = 100;
/// LHM uses 10 ms around update/write batches (`Nct677X.cs:691`, `:744`); the
/// PoC takes a little more headroom but still fails visibly instead of blocking.
pub(crate) const UPDATE_MUTEX_TIMEOUT_MS: u32 = 100;
pub(crate) const SLEEP_SLICE: Duration = Duration::from_millis(50);

/// Set when Ctrl+C / Ctrl+Break is caught; every wait loop checks it at least
/// every 100 ms.
static CTRL_C_PRESSED: AtomicBool = AtomicBool::new(false);
/// Set while nothing is pending a restore; cleared by the restore guard when a
/// restore becomes pending and set again once the restore ran. The console
/// control handler waits on this for CTRL_CLOSE_EVENT so Windows does not kill
/// the process before the restore finished.
static RESTORE_DONE: AtomicBool = AtomicBool::new(true);

const HELP: &str = "\
fanctl-poc — NCT6687D fan control PoC (see PLAN.md)

Usage:
  fanctl-poc                              live status table, refresh 1 s (Ctrl+C exits)
  fanctl-poc --once                       print one status snapshot and exit
  fanctl-poc set <idx> <percent> [--for <seconds>]
                                          set a channel to manual <percent>, hold, then
                                          restore the BIOS default (auto)
  fanctl-poc release <idx>|all            hand channels stuck in manual back to the BIOS
  fanctl-poc log <file.csv> [--interval-ms <ms>]
                                          record temperatures and every channel's RPM, PWM
                                          and mode as CSV (read-only; default 1000 ms;
                                          runs fine next to Fan Control)
  fanctl-poc --help, -h                   this help

  idx       fan channel 0-7 (0 CPU_FAN, 1 PUMP_FAN, 2 SYS_FAN1 ... 7 SYS_FAN6)
  percent   20-100; the pump (idx 1) requires 50-100
  duration  1-120 s, default 15 s

Hardware access goes through PawnIO and must run as Administrator.
set and release refuse to run while Fan Control (FanControl.exe) is running.";

/// Console control handler.
/// Ctrl+C / Ctrl+Break: flag the main loops (checked every 50 ms) so the
/// process exits cleanly and the restore guard drops.
/// CTRL_CLOSE_EVENT: the system destroys the console ~5 s after the handler
/// returns, so this blocks (up to 4 s) until the restore guard marks the
/// restore done — otherwise a window close could kill the process mid-write.
unsafe extern "system" fn console_ctrl_handler(ctrl_type: u32) -> BOOL {
    match ctrl_type {
        0 | 1 => {
            // CTRL_C_EVENT | CTRL_BREAK_EVENT
            CTRL_C_PRESSED.store(true, Ordering::Relaxed);
            1 // handled; the main loop will exit on its own
        }
        2 => {
            // CTRL_CLOSE_EVENT
            CTRL_C_PRESSED.store(true, Ordering::Relaxed);
            let deadline = Instant::now() + control::CLOSE_EVENT_WAIT;
            while Instant::now() < deadline {
                if RESTORE_DONE.load(Ordering::Relaxed) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            1
        }
        _ => 0,
    }
}

enum Action {
    Help,
    Status { once: bool },
    Set(control::SetRequest),
    Release(control::ChannelSelection),
    Log(log::LogRequest),
}

fn parse_args(args: &[String]) -> Result<Action, String> {
    let Some(first) = args.first() else {
        return Ok(Action::Status { once: false });
    };
    match first.as_str() {
        "--help" | "-h" | "/?" => Ok(Action::Help),
        "--once" => {
            if args.len() == 1 {
                Ok(Action::Status { once: true })
            } else {
                Err(format!("unexpected argument after --once: {}\n\n{HELP}", args[1]))
            }
        }
        "set" => Ok(Action::Set(control::parse_set_args(&args[1..])?)),
        "release" => Ok(Action::Release(control::parse_release_args(&args[1..])?)),
        "log" => Ok(Action::Log(log::parse_log_args(&args[1..])?)),
        other => Err(format!("unknown argument: {other}\n\n{HELP}")),
    }
}

/// Token elevation check (`TokenElevation`), as required before any PawnIO work.
fn is_elevated() -> bool {
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut return_length: u32 = 0;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            (&raw mut elevation).cast(),
            u32::try_from(size_of::<TOKEN_ELEVATION>()).unwrap_or(0),
            &mut return_length,
        );
        CloseHandle(token);
        ok != 0 && elevation.TokenIsElevated != 0
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let action = match parse_args(&args) {
        Ok(action) => action,
        Err(message) => {
            eprintln!("error: {message}");
            return ExitCode::FAILURE;
        }
    };
    if let Action::Help = action {
        println!("{HELP}");
        return ExitCode::SUCCESS;
    }
    if !is_elevated() {
        eprintln!("fanctl-poc must be run as Administrator.");
        eprintln!("Hardware access goes through the PawnIO kernel driver, which requires elevation.");
        eprintln!("Open an elevated terminal and start fanctl-poc again.");
        return ExitCode::from(1);
    }

    unsafe {
        SetConsoleCtrlHandler(Some(console_ctrl_handler), 1);
    }
    // Nothing is pending a restore yet, so a console close must not block.
    RESTORE_DONE.store(true, Ordering::Relaxed);

    let dll = match PawnDll::load() {
        Ok(dll) => dll,
        Err(err) => {
            eprintln!(
                "error: {}",
                match &err {
                    PawnError::NotInstalled => {
                        "PawnIO is not installed. Install PawnIO (expected in the registry \
                         InstallLocation or C:\\Program Files\\PawnIO) and try again."
                            .to_string()
                    }
                    other => format!("failed to initialise PawnIO: {other}"),
                }
            );
            return ExitCode::FAILURE;
        }
    };
    let isa_mutex = match IsaBusMutex::open() {
        Ok(mutex) => mutex,
        Err(err) => {
            eprintln!("error: failed to open the ISA bus mutex: {err}");
            return ExitCode::FAILURE;
        }
    };

    let result = match action {
        Action::Help => unreachable!("handled above"),
        Action::Status { once } => run_status(&dll, &isa_mutex, once),
        Action::Set(request) => control::run_set(&dll, &isa_mutex, request),
        Action::Release(selection) => control::run_release(&dll, &isa_mutex, selection),
        Action::Log(request) => log::run_log(&dll, &isa_mutex, request),
    };
    match result {
        Ok(code) => code,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

/// Phase 1 status command: live table or `--once` snapshot.
fn run_status(dll: &PawnDll, isa_mutex: &IsaBusMutex, once: bool) -> Result<ExitCode, String> {
    let msr_module = dll
        .open_module(pawnio::INTEL_MSR_BIN)
        .map_err(|err| format!("failed to load the IntelMSR module: {err}"))?;

    // Detection runs under the ISA bus mutex, like LHM's LpcIO constructor
    // (`Lpc_LpcIO_detection.cs:52-63`).
    // The returned LpcIO module is the handle that detected the chip: its slot
    // is selected and its BARs are found, so it is reused for every read.
    let (detected, lpc_module): (DetectedChip, _) = {
        let _guard = isa_mutex
            .lock(DETECT_MUTEX_TIMEOUT_MS)
            .map_err(|err| format!("cannot acquire the ISA bus mutex: {err}"))?;
        detect_nct6687d(dll).map_err(|err| err.to_string())?
    };
    println!(
        "Detected NCT6687D (chip ID 0x{:04X}, revision 0x{:02X}) at 0x{:02X}/0x{:02X}, HWM base 0x{:04X}",
        detected.chip_id,
        detected.revision,
        detected.register_port,
        detected.value_port,
        detected.base_address
    );

    let nct = Nct6687D::new(
        LpcPort::attach(&lpc_module, detected.register_port, detected.value_port),
        detected.base_address,
    );
    let cpu = CpuTemp::new(&msr_module);
    let gpu = GpuTemp::new();

    let started = Instant::now();
    loop {
        let cpu_temp = cpu.package_temperature();
        let gpu_temp = gpu.core_temperature();

        let snapshot = match isa_mutex.lock(UPDATE_MUTEX_TIMEOUT_MS) {
            Ok(_guard) => {
                let snapshot = nct.read_snapshot();
                drop(_guard);
                snapshot
            }
            Err(err) => Snapshot {
                rpm: [None; 8],
                pwm: [None; 8],
                mode_bits: None,
                error: Some(format!("ISA bus mutex: {err}")),
            },
        };

        render(&detected, &cpu_temp, gpu_temp, &snapshot, once, started);
        if once {
            return Ok(ExitCode::SUCCESS);
        }

        // Sleep in slices so Ctrl+C is noticed quickly.
        for _ in 0..(REFRESH_INTERVAL.as_millis() / SLEEP_SLICE.as_millis()) {
            if CTRL_C_PRESSED.load(Ordering::Relaxed) {
                return Ok(ExitCode::SUCCESS);
            }
            std::thread::sleep(SLEEP_SLICE);
        }
    }
}

fn render(
    detected: &DetectedChip,
    cpu_temp: &Result<f32, cpu_temp::MsrTempError>,
    gpu_temp: Option<u32>,
    snapshot: &Snapshot,
    once: bool,
    started: Instant,
) {
    let mut out = io::stdout();
    if !once {
        // Redraw from the top-left corner on each refresh.
        let _ = execute!(out, Clear(ClearType::All), MoveTo(0, 0));
    }

    let cpu_text = match cpu_temp {
        Ok(value) => format!("{value:.1}°C"),
        Err(err) => format!("n/a ({err})"),
    };
    let gpu_text = match gpu_temp {
        Some(value) => format!("{value}°C"),
        None => "n/a".to_string(),
    };

    let mut text = format!(
        "fanctl-poc — t+{}s — NCT6687D rev 0x{:02X}, HWM base 0x{:04X}\nCPU package {}   GPU core {}\n\n",
        started.elapsed().as_secs(),
        detected.revision,
        detected.base_address,
        cpu_text,
        gpu_text
    );
    text.push_str("idx  header    label         RPM    PWM %   mode\n");
    for (index, (header, label)) in CHANNELS.iter().enumerate() {
        let rpm_text = match snapshot.rpm[index] {
            Some(rpm) => rpm.to_string(),
            None => "-".to_string(),
        };
        let pwm_text = match snapshot.pwm[index] {
            Some(raw) => format!("{:.1}", pwm_percent(raw)),
            None => "-".to_string(),
        };
        let mode_text = match snapshot.mode_bits {
            Some(bits) => decode_mode(bits, index).as_str(),
            None => "-",
        };
        text.push_str(&format!(
            "{index:<4} {header:<9} {label:<13} {rpm_text:>6}  {pwm_text:>5}  {mode_text}\n"
        ));
    }
    if let Some(error) = &snapshot.error {
        text.push_str(&format!("\nread error: {error}\n"));
    }

    let _ = write!(out, "{text}");
    let _ = out.flush();
}

#[cfg(test)]
mod tests {
    use super::*;
    use fanctl_hw::nct6687d::FanMode;

    #[test]
    fn channel_table_matches_the_board() {
        let expected = [
            ("CPU_FAN", "CPU cooler"),
            ("PUMP_FAN", "Pump"),
            ("SYS_FAN1", "System 1"),
            ("SYS_FAN2", "System 2"),
            ("SYS_FAN3", "System 3"),
            ("SYS_FAN4", "System 4"),
            ("SYS_FAN5", "System 5"),
            ("SYS_FAN6", "System 6"),
        ];
        assert_eq!(CHANNELS, expected);
        // Table indices match the NCT6687D fan/control indices.
        for (index, _) in CHANNELS.iter().enumerate() {
            assert_eq!(decode_mode(1 << index, index), FanMode::Manual);
        }
    }

    #[test]
    fn argument_parsing() {
        assert!(matches!(
            parse_args(&[]),
            Ok(Action::Status { once: false })
        ));
        assert!(matches!(
            parse_args(&["--once".to_string()]),
            Ok(Action::Status { once: true })
        ));
        assert!(matches!(parse_args(&["--help".to_string()]), Ok(Action::Help)));
        assert!(matches!(parse_args(&["-h".to_string()]), Ok(Action::Help)));
        assert!(parse_args(&["bogus".to_string()]).is_err());
        assert!(parse_args(&["--once".to_string(), "x".to_string()]).is_err());
        // Subcommands parse via control.rs (their own tests cover details).
        assert!(matches!(
            parse_args(&["set".to_string(), "2".to_string(), "40".to_string()]),
            Ok(Action::Set(_))
        ));
        assert!(matches!(
            parse_args(&["release".to_string(), "all".to_string()]),
            Ok(Action::Release(control::ChannelSelection::All))
        ));
        assert!(parse_args(&["set".to_string(), "9".to_string(), "40".to_string()]).is_err());
        assert!(parse_args(&["release".to_string(), "9".to_string()]).is_err());
    }
}
