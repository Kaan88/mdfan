//! `mdfan-engine.exe`: the engine process of mdfan. It reads the CPU and GPU temperatures, runs
//! the engine ported from CoolerControl (`fanctl-engine`), drives the NCT6687D's fan headers,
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
mdfan-engine uninstall  stop it, hand the fans back to the BIOS, and remove the logon task
mdfan-engine --help     this text

Keep mdfan-engine.exe and mdfan.exe together in one folder. PawnIO must be installed.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Command {
    Run,
    Install,
    Uninstall,
    Help,
}

fn parse_args(args: &[String]) -> Result<Command, String> {
    match args {
        [] => Ok(Command::Run),
        [one] => match one.as_str() {
            "install" => Ok(Command::Install),
            "uninstall" => Ok(Command::Uninstall),
            "--help" | "-h" | "/?" => Ok(Command::Help),
            other => Err(format!("Unknown argument: {other}")),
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
        Command::Install if !stop_running_engine() => {
            win::message_box("The running engine did not stop within 5 seconds. Exit it from its tray icon, then try again.", true);
            ExitCode::FAILURE
        }
        Command::Install => match task::install() {
            Ok(text) => {
                win::message_box(&text, false);
                ExitCode::SUCCESS
            }
            Err(error) => {
                win::message_box(&format!("mdfan could not be set up to start at logon:\n\n{error}"), true);
                ExitCode::FAILURE
            }
        },
        Command::Uninstall => {
            if !stop_running_engine() {
                win::message_box("The running engine did not stop within 5 seconds. Exit it from its tray icon, then try again.", true);
                return ExitCode::FAILURE;
            }
            match task::uninstall() {
                Ok(text) => {
                    win::message_box(&text, false);
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    win::message_box(&format!("The logon task could not be removed:\n\n{error}"), true);
                    ExitCode::FAILURE
                }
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
        assert_eq!(parse_args(&args(&["install"])), Ok(Command::Install));
        assert_eq!(parse_args(&args(&["uninstall"])), Ok(Command::Uninstall));
        assert_eq!(parse_args(&args(&["--help"])), Ok(Command::Help));
        assert_eq!(parse_args(&args(&["/?"])), Ok(Command::Help));
        assert!(parse_args(&args(&["start"])).is_err());
        assert!(parse_args(&args(&["install", "now"])).is_err());
    }
}
