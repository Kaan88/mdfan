//! fanctl-poc — board diagnostics and recovery (see docs/ADDING-A-BOARD.md and the README).
//!
//! Phase 1: live/one-shot read-only status table (CPU package temperature,
//! GPU core temp via NVML, per-channel RPM / PWM % / control mode).
//! Phase 2: guarded writes — `set` (manual PWM for a bounded time, then
//! restore to BIOS auto) and `release` (hand stuck channels back to the
//! BIOS). The restore runs in a guard's Drop on every exit path.
//! `hold`, `calibrate` and `map` touch no hardware: they ask the running engine to hold headers
//! (see `hold.rs`). `engine`, `maps`, `presets` and `validate` read what is published or stored,
//! and `presets --save` adds configurations. All of these answer in JSON with `--json` (see
//! `report.rs`).

mod calibrate;
mod control;
mod engine;
mod hold;
mod log;
mod map;
mod presets;
mod report;
mod validate;

use std::io::{self, Write};
use std::path::PathBuf;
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

use fanctl_core::board::{BoardDescription, BoardIdentity, HeaderRole};
use fanctl_hw::chip::{Chip, Snapshot, detect_for_board, pwm_percent};
use fanctl_hw::cpu_temp;
use fanctl_hw::gpu_temp::GpuTemp;
use fanctl_hw::isa_mutex::IsaBusMutex;
use fanctl_hw::pawnio::{PawnDll, PawnError};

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
/// the process before the restore finished. A `map` run clears it too, until its holds are
/// ended and its map is stored.
static RESTORE_DONE: AtomicBool = AtomicBool::new(true);

const HELP: &str = "\
fanctl-poc — board diagnostics and recovery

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
  fanctl-poc hold <idx> <percent> [--for <seconds>]
                                          ask the running mdfan engine to hold a header at
                                          <percent> in place of its curve, show what the
                                          engine reports, then give the header back to its
                                          curve (Ctrl+C ends it early)
  fanctl-poc calibrate <idx>|all          measure a fan through holds of the running engine:
                                          top speed, the lowest duty it keeps turning at and
                                          the duty that starts it; stored for the window
  fanctl-poc engine                       what the running mdfan engine reports: state,
                                          temperatures and every header
  fanctl-poc map <load name> [--limit <°C>]
                                          measure where the temperatures settle at each fan
                                          speed under a load. Start the load yourself and keep
                                          it running evenly until the end: this program never
                                          starts one. Stored under the name
  fanctl-poc maps                         the stored maps and what each group of fans does
  fanctl-poc presets [--save]             build Silent, Balanced and Cool from the active
                                          configuration, the calibrations and the maps. --save
                                          stores them under free names and switches nothing
  fanctl-poc validate <file.toml>         check a configuration for this board and list every
                                          problem; the file is only read
  fanctl-poc --help, -h                   this help

  idx       fan channel index (see fanctl-poc engine, or --once without the engine)
  percent   20-100; pump headers require 50-100
  duration  1-120 s, default 15 s
  hold      percent 0-100 (the engine keeps a pump at 50 or more), 1-600 s, default 30 s
  limit     50-99 °C, default 90: a group is not slowed further once the CPU or GPU reaches it
  --json    for hold, calibrate, engine, map, maps, presets and validate: stdout carries one
            JSON document at the end, with schema, command, ok and, on failure, error.
            Progress goes to stderr. The exit code is 0 only when ok is true

Hardware access goes through PawnIO and must run as Administrator.
set and release refuse to run while Fan Control (FanControl.exe) is running.
hold, calibrate and map read and write no hardware themselves, so they need neither: the
engine does the work, only for a header it controls, and ends a hold by itself if this program
is closed. calibrate and map never run a pump header below 50%. engine, maps, presets and
validate need neither, too.";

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
    Hold(hold::HoldRequest),
    Calibrate(calibrate::Selection),
    Engine,
    Map(map::MapRequest),
    Maps,
    Presets { save: bool },
    Validate(PathBuf),
}

/// The commands that answer in JSON with `--json`. None of them touches hardware.
const JSON_COMMANDS: [&str; 7] = ["hold", "calibrate", "engine", "map", "maps", "presets", "validate"];

/// Takes one `--json` out of the arguments of a command that knows it, and says whether it was
/// there. A second one is left for the command to refuse, as any argument it does not know.
fn take_json(args: &mut Vec<String>) -> bool {
    if !args.first().is_some_and(|command| JSON_COMMANDS.contains(&command.as_str())) {
        return false;
    }
    let at = args.iter().position(|arg| arg == "--json");
    at.map(|at| args.remove(at)).is_some()
}

fn parse_args(args: &[String], identity: &BoardIdentity) -> Result<Action, String> {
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
        "set" => Ok(Action::Set(control::parse_set_args(&args[1..], identity.supported()?)?)),
        "release" => Ok(Action::Release(control::parse_release_args(&args[1..], identity.supported()?)?)),
        "log" => Ok(Action::Log(log::parse_log_args(&args[1..])?)),
        "hold" => Ok(Action::Hold(hold::parse_hold_args(&args[1..], identity.supported()?)?)),
        "calibrate" => Ok(Action::Calibrate(calibrate::parse_calibrate_args(&args[1..], identity.supported()?)?)),
        "engine" | "maps" if args.len() > 1 => Err(format!("unexpected argument {:?}: usage: fanctl-poc {first} [--json]", args[1])),
        "engine" => Ok(Action::Engine),
        "maps" => Ok(Action::Maps),
        "map" => Ok(Action::Map(map::parse_map_args(&args[1..])?)),
        "presets" => Ok(Action::Presets { save: presets::parse_presets_args(&args[1..])? }),
        "validate" => Ok(Action::Validate(validate::parse_validate_args(&args[1..])?)),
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
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let out = report::Out { json: take_json(&mut args) };
    let command = args.first().cloned().unwrap_or_default();
    let identity = BoardIdentity::read();
    let action = match parse_args(&args, &identity) {
        Ok(action) => action,
        Err(message) => return report::finish(&command, out, Err(message)),
    };
    if let Action::Help = action {
        println!("{HELP}");
        return ExitCode::SUCCESS;
    }
    let board = match identity.supported() {
        Ok(board) => board,
        Err(error) => return report::finish(&command, out, Err(error)),
    };
    if let Action::Hold(_) | Action::Calibrate(_) | Action::Map(_) = action {
        // A closed console ends `hold` and `calibrate` at once, and the engine then ends their
        // holds when the lease runs out. `map` has a few seconds to store what it has.
        unsafe {
            SetConsoleCtrlHandler(Some(console_ctrl_handler), 1);
        }
    }
    // No hardware and no elevation: the engine does the work, or files are read.
    let answer = match &action {
        Action::Hold(request) => Some(hold::run_hold(board, *request, out)),
        Action::Calibrate(selection) => Some(calibrate::run_calibrate(board, *selection, out)),
        Action::Engine => Some(engine::run_engine(board, out)),
        Action::Map(request) => Some(map::run_map(board, request, out)),
        Action::Maps => Some(map::run_maps(board, out)),
        Action::Presets { save } => Some(presets::run_presets(board, *save, out)),
        Action::Validate(path) => Some(validate::run_validate(board, path, out)),
        Action::Help | Action::Status { .. } | Action::Set(_) | Action::Release(_) | Action::Log(_) => None,
    };
    if let Some(answer) = answer {
        return report::finish(&command, out, answer);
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

    let result = (|| {
        if matches!(action, Action::Set(_) | Action::Release(_)) {
            control::refuse_if_fan_control_running()?;
        }
        let chip = {
            let _guard = isa_mutex.lock(DETECT_MUTEX_TIMEOUT_MS)
                .map_err(|err| format!("cannot acquire the ISA bus mutex: {err}"))?;
            detect_for_board(&dll, board)?
        };
        match action {
            Action::Help | Action::Hold(_) | Action::Calibrate(_) | Action::Engine | Action::Map(_) | Action::Maps
            | Action::Presets { .. } | Action::Validate(_) => unreachable!("handled above"),
            Action::Status { once } => run_status(&dll, &isa_mutex, board, chip.as_ref(), once),
            Action::Set(request) => control::run_set(chip.as_ref(), &isa_mutex, board, request),
            Action::Release(selection) => control::run_release(chip.as_ref(), &isa_mutex, board, selection),
            Action::Log(request) => log::run_log(&dll, chip.as_ref(), &isa_mutex, board, request),
        }
    })();
    match result {
        Ok(code) => code,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

/// Phase 1 status command: live table or `--once` snapshot.
fn run_status(dll: &PawnDll, isa_mutex: &IsaBusMutex, board: &BoardDescription, chip: &dyn Chip, once: bool) -> Result<ExitCode, String> {
    let cpu = cpu_temp::detect(dll);
    let details = chip.details();
    println!("Detected {details}");
    let gpu = GpuTemp::new();

    let started = Instant::now();
    loop {
        let cpu_temp = cpu.as_ref().map_err(Clone::clone).and_then(|cpu| cpu.package_temperature());
        let gpu_temp = gpu.core_temperature();

        let snapshot = match isa_mutex.lock(UPDATE_MUTEX_TIMEOUT_MS) {
            Ok(_guard) => {
                let snapshot = chip.read_snapshot();
                drop(_guard);
                snapshot
            }
            Err(err) => Snapshot {
                error: Some(format!("ISA bus mutex: {err}")),
                ..Snapshot::default()
            },
        };

        render(board, &details, &cpu_temp, gpu_temp, &snapshot, once, started);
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
    board: &BoardDescription,
    details: &str,
    cpu_temp: &Result<f32, String>,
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
        "fanctl-poc — t+{}s — {} · {details}\nCPU package {}   GPU core {}\n\n",
        started.elapsed().as_secs(),
        board.name,
        cpu_text,
        gpu_text
    );
    text.push_str("idx  header       label           RPM    PWM %   mode\n");
    let mut system_number = 0;
    for (index, header) in board.headers.iter().enumerate() {
        let reading = snapshot.channels[index];
        let rpm_text = match reading.rpm {
            Some(rpm) => rpm.to_string(),
            None => "-".to_string(),
        };
        let pwm_text = match reading.pwm_out {
            Some(raw) => format!("{:.1}", pwm_percent(raw)),
            None => "-".to_string(),
        };
        let mode_text = control::mode_str(reading.manual);
        let label = match header.role {
            HeaderRole::Cpu => "CPU cooler".into(),
            HeaderRole::Pump => "Pump".into(),
            HeaderRole::FanOrPump => "Fan / pump".into(),
            HeaderRole::System => {
                system_number += 1;
                format!("System {system_number}")
            }
        };
        let header = header.name;
        text.push_str(&format!(
            "{index:<4} {header:<12} {label:<13} {rpm_text:>6}  {pwm_text:>5}  {mode_text}\n"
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
    use fanctl_core::board::MSI_MPG_Z790_CARBON_WIFI as TEST_BOARD;

    fn parse_test_args(args: &[String]) -> Result<Action, String> {
        parse_args(args, &BoardIdentity::from_strings(TEST_BOARD.manufacturer, TEST_BOARD.product))
    }


    #[test]
    fn argument_parsing() {
        assert!(matches!(
            parse_test_args(&[]),
            Ok(Action::Status { once: false })
        ));
        assert!(matches!(
            parse_test_args(&["--once".to_string()]),
            Ok(Action::Status { once: true })
        ));
        assert!(matches!(parse_test_args(&["--help".to_string()]), Ok(Action::Help)));
        assert!(matches!(parse_test_args(&["-h".to_string()]), Ok(Action::Help)));
        assert!(parse_test_args(&["bogus".to_string()]).is_err());
        assert!(parse_test_args(&["--once".to_string(), "x".to_string()]).is_err());
        // Subcommands parse via control.rs (their own tests cover details).
        assert!(matches!(
            parse_test_args(&["set".to_string(), "2".to_string(), "40".to_string()]),
            Ok(Action::Set(_))
        ));
        assert!(matches!(
            parse_test_args(&["release".to_string(), "all".to_string()]),
            Ok(Action::Release(control::ChannelSelection::All))
        ));
        assert!(matches!(
            parse_test_args(&["hold".to_string(), "2".to_string(), "0".to_string()]),
            Ok(Action::Hold(hold::HoldRequest { index: 2, percent: 0, seconds: hold::DEFAULT_SECONDS }))
        ));
        assert!(parse_test_args(&["hold".to_string(), "9".to_string(), "40".to_string()]).is_err());
        assert!(parse_test_args(&["set".to_string(), "9".to_string(), "40".to_string()]).is_err());
        assert!(parse_test_args(&["release".to_string(), "9".to_string()]).is_err());
    }

    #[test]
    fn engine_commands_parse_and_only_they_answer_in_json() {
        let parse = |args: &[&str]| parse_test_args(&args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>());
        assert!(matches!(parse(&["engine"]), Ok(Action::Engine)));
        assert!(matches!(parse(&["maps"]), Ok(Action::Maps)));
        assert!(matches!(parse(&["map", "CPU load"]), Ok(Action::Map(_))));
        assert!(matches!(parse(&["presets", "--save"]), Ok(Action::Presets { save: true })));
        assert!(matches!(parse(&["validate", "a.toml"]), Ok(Action::Validate(_))));
        assert!(matches!(parse(&["calibrate", "all"]), Ok(Action::Calibrate(calibrate::Selection::All))));
        assert!(parse(&["engine", "x"]).is_err() && parse(&["maps", "x"]).is_err());
        let take = |args: &[&str]| {
            let mut args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
            let json = take_json(&mut args);
            (json, args.join(" "))
        };
        for command in JSON_COMMANDS {
            assert_eq!(take(&[command, "--json", "x"]), (true, format!("{command} x")));
            assert_eq!(take(&[command, "x"]), (false, format!("{command} x")));
            assert_eq!(take(&[command, "--json", "--json"]), (true, format!("{command} --json")));
        }
        // The hardware commands keep refusing it.
        for command in ["set", "release", "log", "--once"] {
            assert_eq!(take(&[command, "--json"]), (false, format!("{command} --json")));
        }
        assert!(parse(&["--once", "--json"]).is_err() && parse(&["engine", "--json"]).is_err());
    }
}
