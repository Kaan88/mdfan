//! `mdfan-engine.exe`: the engine process of mdfan. It reads the CPU and GPU temperatures, runs
//! the engine ported from CoolerControl (`fanctl-engine`), drives a supported board's fan headers,
//! publishes the status block the window (`mdfan.exe`) reads, and owns the tray icon.
//!
//! It runs elevated (PawnIO needs it), started at logon by a Task Scheduler task that
//! `mdfan-engine install` registers. Every fan goes back to BIOS control when it exits from the
//! tray, is uninstalled, pauses, sees Fan Control start, panics, or the session ends. A supervisor
//! monitors the controller and the controller runs NVML in a separate job. Killing the entire
//! process tree can leave fans manual until the next start or recovery.

#![windows_subsystem = "windows"]

mod app;
mod gpu;
mod supervise;
mod board;
mod config_file;
mod config_worker;
mod update_check;
mod user_io;
mod daemon;
mod file_inputs;
mod log;
mod opening;
mod procs;
#[cfg(test)]
mod perf;
mod shm;
mod task;
mod tray;
mod win;

use std::process::ExitCode;
use std::time::{Duration, Instant};

use fanctl_core::control::ENGINE_WINDOW_CLASS;

const HELP: &str = "mdfan-engine: the engine of mdfan.

mdfan-engine            run the engine (normally started at logon)
mdfan-engine install    register or refresh the task, preserving sign-in settings, and start now
mdfan-engine signin off|0..3600 --quiet    change only the logon trigger (seconds)
mdfan-engine stop       ask a running engine to stop (the fans go back to BIOS control)
mdfan-engine uninstall  stop it, hand the fans back to the BIOS, and remove the logon task
mdfan-engine --help     this text

install, stop and uninstall accept --quiet, e.g. mdfan-engine install --quiet: no message box,
the result goes to the log (%LOCALAPPDATA%\\mdfan\\engine.log) and the exit code is 0 on
success and 1 on failure. This is for the installer and scripts. Without administrator rights
install, stop and uninstall ask for them, wait for the elevated copy and return its exit code;
declining the prompt is a failure.

Keep mdfan-engine.exe and mdfan.exe together in one folder. PawnIO must be installed.";

/// What the command line asked for. `quiet` (--quiet) means: no message boxes, the result goes
/// to the log and the exit code says how it ended. For the installer and scripts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Command {
    Run,
    SignIn(fanctl_core::signin::SignIn),
    Install { quiet: bool },
    Stop { quiet: bool },
    Uninstall { quiet: bool },
    Help,
}

impl Command {
    fn quiet(self) -> bool {
        matches!(self, Command::SignIn(_) | Command::Install { quiet: true } | Command::Stop { quiet: true } | Command::Uninstall { quiet: true })
    }
}

/// The exit code of an unelevated invocation: maintenance reports its elevated copy's result,
/// and a declined or failed elevation is a failure. Starting the engine itself is not waited for.
fn relaunch_exit(command: Command, outcome: &win::Relaunch) -> u8 {
    match outcome {
        win::Relaunch::Finished(code) => u8::try_from(*code).unwrap_or(1),
        win::Relaunch::Started => 0,
        win::Relaunch::Declined if command == Command::Run => 0,
        win::Relaunch::Declined | win::Relaunch::Failed(_) => 1,
    }
}

fn parse_args(args: &[String]) -> Result<Command, String> {
    match args {
        [] => Ok(Command::Run),
        [cmd, value, flag] if cmd == "signin" && flag == "--quiet" => {
            fanctl_core::signin::SignIn::parse(value).map(Command::SignIn)
        }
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

/// Coordinate across sessions, then check the durable per-header restore obligations while
/// holding the writer lease. An absent process alone cannot confirm hand-back after a crash.
fn stop_running_engine() -> Result<&'static str, String> {
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut requested = false;
    loop {
        match supervise::acquire_idle() {
            Ok(_exclusive) => {
                if win::find_engine_window(ENGINE_WINDOW_CLASS).is_some() {
                    return Err("An older engine is active. Exit it and verify BIOS hand-back before maintenance.".into());
                }
                let mask = fanctl_core::ownership::pending().map_err(|e| e.to_string())?;
                if mask != 0 {
                    let headers: Vec<_> = (0..32).filter(|i| mask & (1 << i) != 0).collect();
                    return Err(format!("Unconfirmed hand-back for header indices {headers:?}. Run fanctl-poc release all before maintenance."));
                }
                if fanctl_hw::gpu_fan::Fans::pending()? {
                    return Err("NVIDIA automatic control is unconfirmed. Restart Windows before maintenance.".into());
                }
                return Ok(if requested { "Engine stopped. All recorded hand-backs are complete." }
                    else { "Engine absent. There are no recorded outstanding hand-backs." });
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(format!("Cannot check machine-wide ownership: {error}")),
        }
        // A replacement controller can register a fresh manual-reset event.
        match win::signal_stop() {
            Ok(()) => requested = true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("Cannot request engine stop: {error}")),
        }
        if Instant::now() >= deadline { return Err("Timed out waiting for the engine supervisor and hardware writer to exit.".into()); }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Tells how an install, stop or uninstall ended: a message box, or (with `--quiet`) a line in
/// the log. The exit code follows the result.
fn report(text: &str, quiet: bool, failed: bool) -> ExitCode {
    if quiet {
        // The log folder may not exist yet: normally the engine makes it when it runs.
        log::init();
        log::write(text);
        log::flush();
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
    // Private children never request elevation on behalf of a caller.
    if let [mode] = args.as_slice() {
        match mode.as_str() {
            "--gpu-worker" if win::is_elevated() => return gpu::worker(),
            "--control" if win::is_elevated() => return supervise::control(),
            "--gpu-worker" | "--control" => return ExitCode::FAILURE,
            _ => {}
        }
    }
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
        // Maintenance waits for its elevated copy, so scripts see the real result.
        let wait = command != Command::Run;
        let outcome = win::relaunch_elevated(&args, wait);
        if let win::Relaunch::Failed(error) = &outcome
            && !command.quiet()
        {
            win::message_box(&format!("mdfan-engine needs administrator rights and could not get them:\n\n{error}"), true);
        }
        if outcome == win::Relaunch::Declined && wait && !command.quiet() {
            win::message_box("The administrator prompt was declined, so nothing was changed.", true);
        }
        return ExitCode::from(relaunch_exit(command, &outcome));
    }
    match command {
        Command::Run => supervise::run(),
        Command::SignIn(mode) => match task::change_signin(mode) {
            Ok(text) => report(&text, true, false),
            Err(error) => report(&error, true, true),
        },
        Command::Install { quiet } => {
            if let Err(error) = stop_running_engine() {
                return report(&error, quiet, true);
            }
            match task::install() {
                Ok(text) => report(&text, quiet, false),
                Err(error) => report(&format!("mdfan could not be set up to start at logon:\n\n{error}"), quiet, true),
            }
        }
        Command::Stop { quiet } => {
            match stop_running_engine() {
                Ok(result) => report(result, quiet, false),
                Err(error) => report(&error, quiet, true),
            }
        }
        Command::Uninstall { quiet } => {
            if let Err(error) = stop_running_engine() {
                return report(&error, quiet, true);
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
        assert_eq!(parse_args(&args(&["signin", "60", "--quiet"])),
            Ok(Command::SignIn(fanctl_core::signin::SignIn::After(60))));
        assert!(parse_args(&args(&["signin", "3601", "--quiet"])).is_err());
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
    fn unelevated_maintenance_returns_the_elevated_result_and_fails_when_declined() {
        use win::Relaunch;
        let stop = Command::Stop { quiet: true };
        assert_eq!(relaunch_exit(stop, &Relaunch::Declined), 1);
        assert_eq!(relaunch_exit(stop, &Relaunch::Finished(0)), 0);
        assert_eq!(relaunch_exit(stop, &Relaunch::Finished(1)), 1);
        assert_eq!(relaunch_exit(stop, &Relaunch::Finished(0xC000_0005)), 1);
        assert_eq!(relaunch_exit(Command::Uninstall { quiet: false }, &Relaunch::Failed("x".into())), 1);
        assert_eq!(relaunch_exit(Command::Install { quiet: false }, &Relaunch::Declined), 1);
        // The engine itself keeps running elevated; its launcher is not waited for.
        assert_eq!(relaunch_exit(Command::Run, &Relaunch::Started), 0);
        assert_eq!(relaunch_exit(Command::Run, &Relaunch::Declined), 0);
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
