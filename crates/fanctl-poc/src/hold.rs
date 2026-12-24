//! `hold`: asks the running mdfan engine to hold one header at a fixed duty in place of its
//! curve, keeps the hold renewed and prints what the engine reports each tick.
//!
//! Nothing here reads or writes fan hardware: the engine does, within its own limits (`MSG_HOLD`
//! in fanctl-core's `control`). So this command needs neither PawnIO nor Administrator, and run
//! without elevation its message takes the same way as the window's. When the command is killed
//! instead of ended, the engine ends the hold by itself once its lease runs out.

use std::process::ExitCode;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use fanctl_core::board::BoardDescription;
use fanctl_core::control::{ENGINE_WINDOW_CLASS, HOLD_END, HOLD_SECONDS, MSG_HOLD};
use fanctl_core::section_security::latest_status;
use fanctl_core::status::{EngineState, StatusBlock};
use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW};

use crate::CTRL_C_PRESSED;

/// Default `--for` duration of `hold` (seconds).
pub const DEFAULT_SECONDS: u64 = 30;
/// Maximum `--for` duration of `hold` (seconds).
pub const MAX_SECONDS: u64 = 600;
/// Well inside the engine's lease of [`HOLD_SECONDS`].
const RENEW_EVERY: Duration = Duration::from_secs(2);
/// The engine takes a hold on its next tick, at most five seconds away.
const TAKEN_WITHIN: Duration = Duration::from_secs(HOLD_SECONDS as u64);
/// How long the end of a hold is followed: a tick to end it, two seconds of restart, a tick
/// to report.
const FOLLOW_END: Duration = Duration::from_secs(12);
/// No status for this long: the engine is gone.
const STATUS_WITHIN: Duration = Duration::from_secs(8);
const POLL: Duration = Duration::from_millis(200);

/// Parsed `hold` request (already validated).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HoldRequest {
    pub index: usize,
    pub percent: u8,
    pub seconds: u64,
}

/// Parse and validate `hold <idx> <percent> [--for <seconds>]`.
pub fn parse_hold_args(args: &[String], board: &BoardDescription) -> Result<HoldRequest, String> {
    let usage = "usage: fanctl-poc hold <idx> <percent> [--for <seconds>]  \
                 (percent 0-100, duration 1-600 s, default 30 s)";
    let (index, percent, rest) = match args {
        [index, percent, rest @ ..] => (index, percent, rest),
        _ => return Err(format!("{usage}\n\nexpected: hold <idx> <percent> [--for <seconds>]")),
    };
    let index = index.parse::<usize>().map_err(|_| format!("invalid channel index {index:?}: {usage}"))?;
    if index >= board.headers.len() {
        return Err(format!("invalid channel index {index}: {} has {} headers, starting at index 0", board.name, board.headers.len()));
    }
    let percent = percent.parse::<u8>().ok().filter(|percent| *percent <= 100)
        .ok_or_else(|| format!("invalid percent {percent:?}: {usage}"))?;
    let seconds = match rest {
        [] => DEFAULT_SECONDS.to_string(),
        [one] if one.starts_with("--for=") => one["--for=".len()..].to_string(),
        [flag, value] if flag == "--for" => value.clone(),
        [flag] if flag == "--for" => return Err(format!("--for needs a value in seconds: {usage}")),
        [other, ..] => return Err(format!("unexpected argument {other:?}: {usage}")),
    };
    let seconds = seconds.parse::<u64>().ok().filter(|seconds| (1..=MAX_SECONDS).contains(seconds))
        .ok_or_else(|| format!("invalid duration {seconds:?}: must be 1..={MAX_SECONDS} s. {usage}"))?;
    Ok(HoldRequest { index, percent, seconds })
}

/// One printed line per engine tick: what the header does and the two temperatures.
fn line(seconds: u64, header: &str, block: &StatusBlock, index: usize) -> String {
    let channel = &block.channels[index];
    let percent = |value: f32| if value.is_finite() { format!("{value:.0}%") } else { "-".into() };
    let temp = |value: f32| if value.is_finite() { format!("{value:.0}°C") } else { "-".into() };
    let state = match (channel.held(), channel.identify_seconds()) {
        (_, seconds) if seconds > 0 => "identify",
        (true, _) => "held",
        (false, _) => "curve",
    };
    let rpm = if channel.rpm_valid == 1 { channel.rpm.to_string() } else { "-".into() };
    format!(
        "t+{seconds:>3}s  {header}  {state:<8}  applied {:>4}  curve {:>4}  {rpm:>5} rpm  CPU {}  GPU {}",
        percent(channel.applied_duty),
        percent(channel.target_duty),
        temp(block.cpu_package),
        temp(block.gpu_core),
    )
}

/// Why the engine does not hold the header, as far as its status tells.
fn refusal(block: &StatusBlock, index: usize, header: &str) -> String {
    let message = block.message();
    let said = if message.is_empty() { String::new() } else { format!(" The engine says: {message}") };
    if !matches!(block.state(), EngineState::Running | EngineState::ConfigError) {
        format!("the engine is not controlling the fans, so there is nothing to hold.{said}")
    } else if block.channels[index].controlled == 0 {
        format!("{header} has no profile in the active configuration. The engine holds only headers it controls.")
    } else if message.is_empty() {
        "the engine did not take the hold. An engine older than this fanctl-poc does not know holds.".into()
    } else {
        format!("the engine did not take the hold.{said}")
    }
}

/// `hold`: post, renew, report, end.
pub fn run_hold(board: &BoardDescription, request: HoldRequest) -> Result<ExitCode, String> {
    let HoldRequest { index, percent, seconds } = request;
    let header = board.headers[index];
    let class: Vec<u16> = ENGINE_WINDOW_CLASS.encode_utf16().chain([0]).collect();
    // SAFETY: a NUL-terminated class name and no window name. The HWND belongs to the engine.
    let window = unsafe { FindWindowW(class.as_ptr(), std::ptr::null()) };
    if window.is_null() {
        return Err("the mdfan engine is not running. Start it, then run this again.".into());
    }
    let post = |lparam: isize| {
        // SAFETY: plain integers to a window handle; Windows refuses a handle that is gone.
        if unsafe { PostMessageW(window, MSG_HOLD, index, lparam) } == 0 {
            Err(format!("the engine did not take the message: {}", std::io::Error::last_os_error()))
        } else {
            Ok(())
        }
    };

    println!("Asking the mdfan engine to hold {} (index {index}) at {percent}% for {seconds} s. Ctrl+C ends it.", header.name);
    if percent < header.min_duty() {
        println!("{} can drive a pump: the engine keeps a pump at {}% or more.", header.name, header.min_duty());
    }

    let started = Instant::now();
    let mut renewed: Option<Instant> = None;
    let mut tick = None;
    let mut status_at = started;
    let mut taken = false;
    let mut last = None;
    let outcome: Result<(), String> = loop {
        let now = Instant::now();
        if CTRL_C_PRESSED.load(Ordering::Relaxed) || now.duration_since(started) >= Duration::from_secs(seconds) {
            break if taken { Ok(()) } else { Err(last.as_ref().map_or_else(
                || "the engine published no status in time.".to_string(),
                |block| refusal(block, index, header.name))) };
        }
        if renewed.is_none_or(|at| now.duration_since(at) >= RENEW_EVERY) {
            if let Err(error) = post(isize::from(percent)) {
                break Err(error);
            }
            renewed = Some(now);
        }
        match latest_status() {
            Some(block) => {
                status_at = now;
                if tick != Some(block.tick) {
                    tick = Some(block.tick);
                    println!("{}", line(now.duration_since(started).as_secs(), header.name, &block, index));
                    let held = block.channels[index].held();
                    if taken && !held {
                        let message = block.message();
                        break Err(if message.is_empty() { "the engine ended the hold.".to_string() } else { format!("the engine ended the hold. {message}") });
                    }
                    taken |= held;
                    if !taken && now.duration_since(started) >= TAKEN_WITHIN {
                        break Err(refusal(&block, index, header.name));
                    }
                }
                last = Some(block);
            }
            None if now.duration_since(status_at) >= STATUS_WITHIN => {
                break Err("the engine publishes no status any more. It may have stopped.".into());
            }
            None => {}
        }
        std::thread::sleep(POLL);
    };

    // End it whatever happened: an engine that never took the hold ignores this.
    let ended = post(HOLD_END);
    if taken && outcome.is_ok() && ended.is_ok() {
        let asked = Instant::now();
        loop {
            let now = Instant::now();
            if now.duration_since(asked) >= FOLLOW_END {
                println!("{} still reports the hold. The engine ends it within {HOLD_SECONDS} s by itself.", header.name);
                break;
            }
            if let Some(block) = latest_status().filter(|block| tick != Some(block.tick)) {
                tick = Some(block.tick);
                println!("{}", line(now.duration_since(started).as_secs(), header.name, &block, index));
                if !block.channels[index].held() {
                    println!("{} is back on its curve.", header.name);
                    break;
                }
            }
            std::thread::sleep(POLL);
        }
    }
    match outcome {
        Ok(()) => Ok(ExitCode::SUCCESS),
        Err(why) => {
            eprintln!("error: {why}");
            Ok(ExitCode::FAILURE)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fanctl_core::board::MSI_MPG_Z790_CARBON_WIFI as TEST_BOARD;
    use fanctl_core::status::HELD;

    fn parse(args: &[&str]) -> Result<HoldRequest, String> {
        let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        parse_hold_args(&args, TEST_BOARD)
    }

    #[test]
    fn hold_arguments() {
        assert_eq!(parse(&["2", "40"]), Ok(HoldRequest { index: 2, percent: 40, seconds: DEFAULT_SECONDS }));
        assert_eq!(parse(&["0", "0", "--for", "5"]), Ok(HoldRequest { index: 0, percent: 0, seconds: 5 }));
        assert_eq!(parse(&["7", "100", "--for=600"]), Ok(HoldRequest { index: 7, percent: 100, seconds: 600 }));
        // The pump header parses below its minimum: the engine applies it, not this command.
        assert_eq!(parse(&["1", "10"]).map(|request| request.percent), Ok(10));
        for bad in [
            &[][..], &["2"], &["8", "40"], &["x", "40"], &["2", "101"], &["2", "-1"], &["2", "40.5"],
            &["2", "40", "--for"], &["2", "40", "--for", "0"], &["2", "40", "--for=601"], &["2", "40", "--for", "x"],
            &["2", "40", "30"], &["2", "40", "--for", "5", "x"], &["2", "40", "--for=5", "x"],
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
        assert!(parse(&["8", "40"]).unwrap_err().contains("has 8 headers"));
    }

    #[test]
    fn a_line_says_whether_the_header_is_held_and_what_it_does() {
        let mut block = StatusBlock { cpu_package: 51.6, ..StatusBlock::default() };
        let channel = &mut block.channels[2];
        (channel.rpm, channel.rpm_valid, channel.applied_duty, channel.target_duty) = (812, 1, 40.0, 30.0);
        assert_eq!(line(3, "SYS_FAN1", &block, 2), "t+  3s  SYS_FAN1  curve     applied  40%  curve  30%    812 rpm  CPU 52°C  GPU -");
        block.channels[2].identify = HELD;
        assert!(line(3, "SYS_FAN1", &block, 2).contains("  held  "));
        block.channels[2].identify = HELD | 4;
        assert!(line(3, "SYS_FAN1", &block, 2).contains("  identify  "));
        block.channels[2].rpm_valid = 0;
        block.channels[2].applied_duty = f32::NAN;
        assert!(line(120, "SYS_FAN1", &block, 2).contains("t+120s  SYS_FAN1  identify  applied    -  curve  30%      - rpm"));
    }

    #[test]
    fn a_refusal_names_what_the_status_shows() {
        let mut block = StatusBlock { state: EngineState::Paused as u32, ..StatusBlock::default() };
        block.set_message("Paused: mdfan controls no fan until you resume");
        assert_eq!(refusal(&block, 2, "SYS_FAN1"),
            "the engine is not controlling the fans, so there is nothing to hold. The engine says: Paused: mdfan controls no fan until you resume");
        block.state = EngineState::Running as u32;
        block.set_message("");
        assert!(refusal(&block, 2, "SYS_FAN1").starts_with("SYS_FAN1 has no profile"));
        block.channels[2].controlled = 1;
        assert!(refusal(&block, 2, "SYS_FAN1").contains("older than this fanctl-poc"));
        block.set_message("Holds ended: a temperature reached 100 °C.");
        assert_eq!(refusal(&block, 2, "SYS_FAN1"), "the engine did not take the hold. The engine says: Holds ended: a temperature reached 100 °C.");
    }
}
