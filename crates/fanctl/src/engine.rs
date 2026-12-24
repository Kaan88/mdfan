//! Talking to the engine process from the window: the four messages it lets a window that is
//! not elevated post to its hidden window, and starting a stopped engine through its scheduled
//! task. Nothing here reads or writes fan hardware: it names the engine's window and runs
//! `schtasks`.
//!
//! The engine is elevated and the window is not, so Windows would drop its messages; the engine
//! lets exactly these four through its message filter. `MSG_EXIT` is not among them on purpose:
//! only an elevated process may stop the engine that way, so nothing in the window names it.
//! A message carries no reply: its effect shows in the status block on a later tick.

use std::os::windows::process::CommandExt;
use std::process::Command as Process;

use fanctl_core::config::CHANNEL_COUNT;
use fanctl_core::control::{ENGINE_WINDOW_CLASS, HOLD_END, MSG_HOLD, MSG_IDENTIFY, MSG_PAUSE, MSG_RESUME, TASK_NAME};
use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW};

/// What the window can ask the engine to do.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Command {
    /// Run one header at full speed for a few seconds, to see which fan it is.
    Identify(u8),
    /// Hand every fan back to the BIOS until a resume.
    Pause,
    /// Take the fans again after a pause.
    Resume,
    /// Hold one header at a fixed duty in place of its curve (`Some`, posted again to renew
    /// it), or end that hold (`None`). The engine keeps the hold's limits.
    Hold(u8, Option<u8>),
}

impl Command {
    /// The message, `wParam` and `lParam` the engine's window takes for it. An Identify
    /// carries its channel, a hold its channel and duty; the others carry nothing.
    pub fn message(self) -> (u32, usize, isize) {
        match self {
            Command::Identify(channel) => (MSG_IDENTIFY, usize::from(channel), 0),
            Command::Pause => (MSG_PAUSE, 0, 0),
            Command::Resume => (MSG_RESUME, 0, 0),
            Command::Hold(channel, duty) => (MSG_HOLD, usize::from(channel), duty.map_or(HOLD_END, |duty| isize::from(duty.min(100)))),
        }
    }
}

/// The Identify of a header the board has; `None` for any other number, which is not sent.
pub fn identify(channel: u8, channel_count: usize) -> Option<Command> {
    (usize::from(channel) < channel_count.min(CHANNEL_COUNT)).then_some(Command::Identify(channel))
}

/// The program and arguments that start the engine's task, as the window runs it: without a
/// console window, and waited for. System32's schtasks with the system's environment, as the
/// engine starts it, also when the window was started elevated.
pub fn start_command() -> std::io::Result<Process> {
    let system = fanctl_core::child_env::system_dir().ok_or_else(|| std::io::Error::other("the system folder could not be found"))?;
    let mut command = fanctl_core::child_env::system_command(&system.join("schtasks.exe"))?;
    command.args(["/Run", "/TN", TASK_NAME]);
    Ok(command)
}

/// Why `schtasks /Run` could not start the engine, as the banner shows it: what the program
/// printed (or that it printed nothing), its exit code, and how the task is installed.
pub fn start_failure(output: &std::process::Output) -> String {
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let said = text.trim();
    let what = if said.is_empty() {
        format!("exit code {}", output.status.code().unwrap_or(1))
    } else {
        format!("exit code {}: {said}", output.status.code().unwrap_or(1))
    };
    format!(
        "Task Scheduler could not run the task \"{TASK_NAME}\" ({what}). To install the task, run `mdfan-engine install` in an administrator terminal."
    )
}

/// Why `schtasks` could not be run at all.
pub fn start_error(error: &std::io::Error) -> String {
    format!("schtasks could not be started: {error}")
}

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Runs the engine's scheduled task and waits for `schtasks` to answer (it returns as soon as
/// the task is started, not when the engine is up: the status block says when it is). `Err`
/// carries the text the banner shows. Run it off the window's thread: `schtasks` can take a
/// moment to answer.
pub fn start() -> Result<(), String> {
    let output = start_command()
        .map_err(|e| start_error(&e))?
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| start_error(&e))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(start_failure(&output))
    }
}

/// Posts `command` to the engine's hidden top-level window. `Err` when there is no such window
/// (the engine is not running) or Windows refused the message. Nothing is written to hardware
/// here: the engine decides what a message does.
pub fn post(command: Command) -> Result<(), String> {
    let class: Vec<u16> = ENGINE_WINDOW_CLASS.encode_utf16().chain([0]).collect();
    // SAFETY: `class` is a NUL-terminated UTF-16 class name and the window name is a null
    // pointer (any window of the class). The call only looks the window up and takes no handle
    // to release: the HWND belongs to the engine's process.
    let window = unsafe { FindWindowW(class.as_ptr(), std::ptr::null()) };
    if window.is_null() {
        return Err("the engine's window is not there, so the engine is not running".to_string());
    }
    let (message, wparam, lparam) = command.message();
    // SAFETY: `window` is the HWND FindWindowW just answered, a handle Windows keeps valid for
    // the life of the engine's window; the message and its parameters are plain integers.
    let posted = unsafe { PostMessageW(window, message, wparam, lparam) };
    if posted == 0 {
        return Err(format!(
            "Windows would not take the message for the engine: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::process::ExitStatusExt;

    /// The four commands map to the contract's messages, and nothing else is ever sent.
    #[test]
    fn a_command_is_the_message_the_engine_expects() {
        assert_eq!(Command::Identify(2).message(), (MSG_IDENTIFY, 2, 0));
        assert_eq!(Command::Pause.message(), (MSG_PAUSE, 0, 0));
        assert_eq!(Command::Resume.message(), (MSG_RESUME, 0, 0));
        assert_eq!(Command::Hold(3, Some(40)).message(), (MSG_HOLD, 3, 40));
        assert_eq!(Command::Hold(3, Some(0)).message(), (MSG_HOLD, 3, 0));
        assert_eq!(Command::Hold(3, Some(200)).message(), (MSG_HOLD, 3, 100));
        assert_eq!(Command::Hold(3, None).message(), (MSG_HOLD, 3, HOLD_END));
        assert_eq!(fanctl_core::control::hold_duty(Command::Hold(3, None).message().2), None);
        assert_ne!(Command::Pause.message().0, fanctl_core::control::MSG_EXIT);
        assert_ne!(Command::Resume.message().0, fanctl_core::control::MSG_EXIT);
    }

    #[test]
    fn only_a_header_of_the_board_is_identified() {
        let count = fanctl_core::board::MSI_MPG_Z790_CARBON_WIFI.headers.len();
        assert_eq!(identify(0, count), Some(Command::Identify(0)));
        assert_eq!(identify(7, count), Some(Command::Identify(7)));
        assert_eq!(identify(8, count), None);
        assert_eq!(identify(255, count), None);
    }

    #[test]
    fn the_start_runs_the_engines_task_by_name() {
        let command = start_command().unwrap();
        let system = fanctl_core::child_env::system_dir().unwrap();
        assert_eq!(command.get_program(), system.join("schtasks.exe").as_os_str());
        fanctl_core::child_env::assert_clean(&command, &[]);
        let args: Vec<String> = command.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args, ["/Run", "/TN", "mdfan engine"]);
    }

    #[test]
    fn a_failed_start_says_what_schtasks_said() {
        let mut output = std::process::Output {
            stdout: b"ERROR: The system cannot find the file specified.\r\n".to_vec(),
            stderr: Vec::new(),
            status: std::process::ExitStatus::from_raw(1),
        };
        let text = start_failure(&output);
        assert_eq!(
            text,
            "Task Scheduler could not run the task \"mdfan engine\" (exit code 1: ERROR: The system cannot find the file specified.). To install the task, run `mdfan-engine install` in an administrator terminal."
        );
        output.stdout.clear();
        output.status = std::process::ExitStatus::from_raw(0x1234);
        assert!(start_failure(&output).contains("exit code 4660)"), "{}", start_failure(&output));
        assert!(start_error(&std::io::Error::other("not found")).starts_with("schtasks could not be started: not found"));
    }
}
