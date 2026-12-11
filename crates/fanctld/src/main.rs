//! `mdfan-engine.exe`: the engine process of mdfan. It reads the CPU and GPU temperatures, runs
//! the engine ported from CoolerControl (`fanctl-engine`), drives a supported board's fan headers,
//! publishes the status block the window (`mdfan.exe`) reads, and owns the tray icon.
//!
//! It runs elevated (PawnIO needs it), started at logon by a Task Scheduler task that
//! `mdfan-engine install` registers. Every fan goes back to BIOS control when it exits from the
//! tray, is uninstalled, pauses, sees Fan Control start, panics, or the session ends. What it
//! cannot cover: being killed (Task Manager, "End task" in Task Scheduler). Then the fans stay
//! on their last speed until the next start or `fanctl-poc release all`.

#![windows_subsystem = "windows"]

mod app;
mod board;
mod config_file;
mod daemon;
mod log;
mod procs;
#[cfg(test)]
mod perf;
mod shm;
mod task;
mod tray;
mod win;

use std::process::ExitCode;
use std::time::{Duration, Instant};

use fanctl_core::control::{ENGINE_WINDOW_CLASS, MSG_EXIT};

const HELP: &str = "mdfan-engine: the engine of mdfan.

mdfan-engine            run the engine (normally started at logon)
mdfan-engine install    start it at every logon, elevated, and start it now
mdfan-engine stop       ask a running engine to stop (the fans go back to BIOS control)
mdfan-engine uninstall  stop it, hand the fans back to the BIOS, and remove the logon task
mdfan-engine --help     this text

install, stop and uninstall accept --quiet, e.g. mdfan-engine install --quiet: no message box,
the result goes to the log (%LOCALAPPDATA%\\mdfan\\engine.log) and the exit code is 0 on
success and 1 on failure. This is for the installer and scripts.

Keep mdfan-engine.exe and mdfan.exe together in one folder. PawnIO must be installed.";

/// Shown or logged when a running engine did not end within 5 s of being asked to.
const DID_NOT_STOP: &str =
    "The running engine did not stop within 5 seconds. Exit it from its tray icon, then try again.";

/// What the command line asked for. `quiet` (--quiet) means: no message boxes, the result goes
/// to the log and the exit code says how it ended. For the installer and scripts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Command {
    Run,
    Install { quiet: bool },
    Stop { quiet: bool },
    Uninstall { quiet: bool },
    Help,
}

fn parse_args(args: &[String]) -> Result<Command, String> {
    match args {
        [] => Ok(Command::Run),
        [one] => match one.as_str() {
            "install" => Ok(Command::Install { quiet: false }),
            "stop" => Ok(Command::Stop { quiet: false }),
            "uninstall" => Ok(Command::Uninstall { quiet: false }),
            "--help" | "-h" | "/?" => Ok(Command::Help),
            other => Err(format!("Unknown argument: {other}")),
        },
        [one, two] if two.as_str() == "--quiet" => match one.as_str() {
            "install" => Ok(Command::Install { quiet: true }),
            "stop" => Ok(Command::Stop { quiet: true }),
            "uninstall" => Ok(Command::Uninstall { quiet: true }),
            other => Err(format!("--quiet cannot be used with {other}.")),
        },
        _ => Err("Too many arguments.".to_string()),
    }
}

/// Asks a running engine to stop (it hands the fans back first) and waits up to 5 s.
fn stop_running_engine() -> bool {
    let Some(hwnd) = win::find_engine_window(ENGINE_WINDOW_CLASS) else { return true };
    win::post(hwnd, MSG_EXIT, 0);
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if win::find_engine_window(ENGINE_WINDOW_CLASS).is_none() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

/// Tells how an install, stop or uninstall ended: a message box, or (with `--quiet`) a line in
/// the log. The exit code follows the result.
fn report(text: &str, quiet: bool, failed: bool) -> ExitCode {
    if quiet {
        // The log folder may not exist yet: normally the engine makes it when it runs.
        log::init();
        log::write(text);
    } else {
        win::message_box(text, failed);
    }
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = match parse_args(&args) {
        Ok(command) => command,
        Err(error) => {
            win::message_box(&format!("{error}\n\n{HELP}"), true);
            return ExitCode::FAILURE;
        }
    };
    if command == Command::Help {
        win::message_box(HELP, false);
        return ExitCode::SUCCESS;
    }
    if !win::is_elevated() {
        return match win::relaunch_elevated(&args) {
            win::Relaunch::Started | win::Relaunch::Declined => ExitCode::SUCCESS,
            win::Relaunch::Failed(error) => {
                win::message_box(&format!("mdfan-engine needs administrator rights and could not get them:\n\n{error}"), true);
                ExitCode::FAILURE
            }
        };
    }
    match command {
        Command::Run => match std::panic::catch_unwind(app::run) {
            Ok(code) => code,
            Err(_) => ExitCode::FAILURE,
        },
        Command::Install { quiet } => {
            if !stop_running_engine() {
                return report(DID_NOT_STOP, quiet, true);
            }
            match task::install() {
                Ok(text) => report(&text, quiet, false),
                Err(error) => report(&format!("mdfan could not be set up to start at logon:\n\n{error}"), quiet, true),
            }
        }
        Command::Stop { quiet } => {
            if stop_running_engine() {
                report("The engine has stopped; the fans are on BIOS control.", quiet, false)
            } else {
                report(DID_NOT_STOP, quiet, true)
            }
        }
        Command::Uninstall { quiet } => {
            if !stop_running_engine() {
                return report(DID_NOT_STOP, quiet, true);
            }
            match task::uninstall() {
                Ok(text) => report(&text, quiet, false),
                Err(error) => report(&format!("The logon task could not be removed:\n\n{error}"), quiet, true),
            }
        }
        Command::Help => unreachable!("handled above"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn parses_the_commands() {
        assert_eq!(parse_args(&args(&[])), Ok(Command::Run));
        assert_eq!(parse_args(&args(&["install"])), Ok(Command::Install { quiet: false }));
        assert_eq!(parse_args(&args(&["stop"])), Ok(Command::Stop { quiet: false }));
        assert_eq!(parse_args(&args(&["uninstall"])), Ok(Command::Uninstall { quiet: false }));
        assert_eq!(parse_args(&args(&["--help"])), Ok(Command::Help));
        assert_eq!(parse_args(&args(&["/?"])), Ok(Command::Help));
        assert!(parse_args(&args(&["start"])).is_err());
        assert!(parse_args(&args(&["install", "now"])).is_err());
    }

    #[test]
    fn parses_quiet() {
        assert_eq!(parse_args(&args(&["install", "--quiet"])), Ok(Command::Install { quiet: true }));
        assert_eq!(parse_args(&args(&["stop", "--quiet"])), Ok(Command::Stop { quiet: true }));
        assert_eq!(parse_args(&args(&["uninstall", "--quiet"])), Ok(Command::Uninstall { quiet: true }));
        // --quiet belongs to install, stop or uninstall: alone, with --help, before the command
        // or doubled it is refused.
        assert!(parse_args(&args(&["--quiet"])).is_err());
        assert!(parse_args(&args(&["--help", "--quiet"])).is_err());
        assert!(parse_args(&args(&["--quiet", "stop"])).is_err());
        assert!(parse_args(&args(&["install", "--quiet", "now"])).is_err());
    }
}
