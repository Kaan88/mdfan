//! `hold`: asks the running mdfan engine to hold one header at a fixed duty in place of its
//! curve, keeps the hold renewed and prints what the engine reports each tick. Also the
//! [`Session`] the other engine commands (`calibrate`, `map`) hold through.
//!
//! Nothing here reads or writes fan hardware: the engine does, within its own limits (`MSG_HOLD`
//! in fanctl-core's `control`). So these commands need neither PawnIO nor Administrator, and run
//! without elevation their messages take the same way as the window's. When a command is killed
//! instead of ended, the engine ends its holds by itself once their lease runs out.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use fanctl_core::board::{BoardDescription, Header, HeaderRole};
use fanctl_core::config::{CHANNEL_COUNT, Channel};
use fanctl_core::control::{ENGINE_WINDOW_CLASS, HOLD_END, HOLD_SECONDS, MSG_HOLD};
use fanctl_core::hold::{Exclusive, Renewal, RunOrigin, applied, ended, refusal};
use fanctl_core::section_security::latest_status;
use fanctl_core::status::StatusBlock;
use serde_json::{Value, json};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW};

use crate::CTRL_C_PRESSED;
use crate::engine::running;
use crate::report::{Answer, Out, degrees, tenth};

/// Default `--for` duration of `hold` (seconds).
pub const DEFAULT_SECONDS: u64 = 30;
/// Maximum `--for` duration of `hold` (seconds).
pub const MAX_SECONDS: u64 = 600;
/// The engine takes a hold on its next tick, at most five seconds away.
const TAKEN_WITHIN: Duration = Duration::from_secs(HOLD_SECONDS as u64);
/// How long the end of a hold is followed: a tick to end it, the longest restart (a Duration of
/// ten seconds and eight more for a fan that does not turn yet), a tick to report.
const FOLLOW_END: Duration = Duration::from_secs(30);
/// No status for this long: the engine is gone.
const STATUS_WITHIN: Duration = Duration::from_secs(8);
/// How long a command waits for its first status from the engine.
pub const FIRST_STATUS: Duration = STATUS_WITHIN;
/// A status that stays the same for this long, three of the longest poll intervals: the engine
/// hangs, or it is gone and the window still keeps its last status readable.
const TICK_WITHIN: Duration = Duration::from_secs(15);
const POLL: Duration = Duration::from_millis(200);

/// The holds a command keeps with the running engine, and the engine's ticks. No other mdfan
/// program holds fans while it lives.
pub struct Session {
    _turn: Exclusive,
    window: HWND,
    want: [Option<u8>; CHANNEL_COUNT],
    renewals: [Renewal; CHANNEL_COUNT],
    tick: Option<(u32, u64)>,
    status_at: Instant,
    tick_at: Instant,
}

impl Session {
    /// Finds the running engine. Ctrl+C is the caller's to arm.
    pub fn open() -> Result<Self, String> {
        let class: Vec<u16> = ENGINE_WINDOW_CLASS.encode_utf16().chain([0]).collect();
        // SAFETY: a NUL-terminated class name and no window name. The HWND belongs to the engine.
        let window = unsafe { FindWindowW(class.as_ptr(), std::ptr::null()) };
        if window.is_null() {
            return Err("the mdfan engine is not running. Start it, then run this again.".into());
        }
        let turn = Exclusive::take()?;
        let now = Instant::now();
        Ok(Self { _turn: turn, window, want: [None; CHANNEL_COUNT], renewals: [Renewal::default(); CHANNEL_COUNT], tick: None, status_at: now, tick_at: now })
    }

    fn post(&self, index: usize, lparam: isize) -> Result<(), String> {
        // SAFETY: plain integers to a window handle; Windows refuses a handle that is gone.
        if unsafe { PostMessageW(self.window, MSG_HOLD, index, lparam) } == 0 {
            Err(format!("the engine did not take the message: {}", std::io::Error::last_os_error()))
        } else {
            Ok(())
        }
    }

    /// Holds `index` at `duty` from now on (`Some`), or ends its hold (`None`).
    pub fn set(&mut self, index: usize, duty: Option<u8>) -> Result<(), String> {
        if self.want[index] == duty {
            return Ok(());
        }
        self.want[index] = duty;
        match duty {
            Some(_) => self.renew(),
            None => {
                self.renewals[index] = Renewal::default();
                self.post(index, HOLD_END)
            }
        }
    }

    fn renew(&mut self) -> Result<(), String> {
        let now = Instant::now();
        for index in 0..CHANNEL_COUNT {
            if let Some(duty) = self.want[index]
                && self.renewals[index].due(duty, now)
            {
                self.post(index, isize::from(duty))?;
            }
        }
        Ok(())
    }

    /// Ends every hold of this session. False when the engine could not be asked: one that is
    /// gone has ended them already.
    pub fn end_all(&mut self) -> bool {
        let mut asked = true;
        for index in 0..CHANNEL_COUNT {
            asked &= self.set(index, None).is_ok();
        }
        asked
    }

    /// Waits for the engine's next tick, keeping the holds renewed. `Ok(None)` when Ctrl+C
    /// was pressed or `until` passed first.
    pub fn next_tick(&mut self, until: Option<Instant>) -> Result<Option<StatusBlock>, String> {
        loop {
            let now = Instant::now();
            if CTRL_C_PRESSED.load(Ordering::Relaxed) || until.is_some_and(|until| now >= until) {
                return Ok(None);
            }
            self.renew()?;
            match latest_status() {
                Some(block) => {
                    self.status_at = now;
                    let tick = (block.pid, block.tick);
                    if self.tick != Some(tick) {
                        self.tick = Some(tick);
                        self.tick_at = now;
                        return Ok(Some(block));
                    }
                    if now.duration_since(self.tick_at) >= TICK_WITHIN {
                        return Err("the engine no longer updates its status. It may have stopped.".into());
                    }
                }
                None if now.duration_since(self.status_at) >= STATUS_WITHIN => {
                    return Err("the engine publishes no status. It may have stopped.".into());
                }
                None => {}
            }
            std::thread::sleep(POLL);
        }
    }

    /// Waits until each header is back on its curve or confirmed on BIOS control. Calls
    /// `each` with every tick and returns the block that confirmed the hand-back, if any.
    pub fn released(&mut self, indices: &[usize], mut each: impl FnMut(&StatusBlock)) -> Option<StatusBlock> {
        let until = Instant::now() + FOLLOW_END;
        while let Ok(Some(block)) = self.next_tick(Some(until)) {
            each(&block);
            if indices.iter().all(|&index| returned(&block, index)) {
                return Some(block);
            }
        }
        None
    }
}

/// An engine that has not opened the hardware reports no header, so it confirms none.
fn returned(block: &StatusBlock, index: usize) -> bool {
    let channel = &block.channels[index];
    index < block.channel_count() && !channel.held() && !channel.after_hold() && channel.identify_seconds() == 0
        && (channel.applied_duty.is_finite() || channel.manual == 0)
}

impl Drop for Session {
    fn drop(&mut self) {
        self.end_all();
    }
}

/// Parsed `hold` request (already validated).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HoldRequest {
    pub index: usize,
    pub percent: u8,
    pub seconds: u64,
}

/// Parse and validate `hold <idx> <percent> [--for <seconds>]`.
pub fn parse_hold_args(args: &[String], board: &BoardDescription) -> Result<HoldRequest, String> {
    let usage = "usage: fanctl-poc hold <idx> <percent> [--for <seconds>] [--json]  \
                 (percent 0-100, duration 1-600 s, default 30 s)";
    let (index, percent, rest) = match args {
        [index, percent, rest @ ..] => (index, percent, rest),
        _ => return Err(format!("{usage}\n\nexpected: hold <idx> <percent> [--for <seconds>]")),
    };
    let index = parse_index(index, board, usage)?;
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

/// A header index of this board.
pub fn parse_index(text: &str, board: &BoardDescription, usage: &str) -> Result<usize, String> {
    let index = text.parse::<usize>().map_err(|_| format!("invalid channel index {text:?}: {usage}"))?;
    if index >= board.headers.len() {
        return Err(format!("invalid channel index {index}: {} has {} headers, starting at index 0", board.name, board.headers.len()));
    }
    Ok(index)
}

/// One printed line per engine tick: what the header does and the two temperatures.
pub fn line(seconds: u64, header: &str, block: &StatusBlock, index: usize) -> String {
    let channel = &block.channels[index];
    let percent = |value: f32| if value.is_finite() { format!("{value:.0}%") } else { "-".into() };
    let state = match (channel.held(), channel.identify_seconds()) {
        (_, seconds) if seconds > 0 => "identify",
        (true, _) => "held",
        _ if channel.after_hold() => "restart",
        _ if channel.applied_duty.is_finite() => "curve",
        _ if channel.manual == 0 && index < block.channel_count() => "BIOS",
        _ => "unknown",
    };
    let rpm = if channel.rpm_valid == 1 { channel.rpm.to_string() } else { "-".into() };
    format!(
        "t+{seconds:>3}s  {header}  {state:<8}  applied {:>4}  curve {:>4}  {rpm:>5} rpm  CPU {}  GPU {}",
        percent(channel.applied_duty),
        percent(channel.target_duty),
        degrees(block.cpu_package),
        degrees(block.gpu_core),
    )
}

/// What a held header does, as JSON.
fn reading(block: &StatusBlock, index: usize) -> Value {
    let channel = &block.channels[index];
    json!({
        "applied_duty": tenth(channel.applied_duty),
        "curve_duty": tenth(channel.target_duty),
        "rpm": (channel.rpm_valid == 1).then_some(channel.rpm),
        "cpu": tenth(block.cpu_package),
        "gpu": tenth(block.gpu_core),
    })
}

/// What to say when the engine was asked to end a hold and does not show that it did.
pub fn unconfirmed(header: &str) -> String {
    format!("the engine did not confirm curve or BIOS control for {header}. A hold that is not renewed ends within {HOLD_SECONDS} s by itself.")
}

/// `hold`: post, renew, report, end.
pub fn run_hold(board: &BoardDescription, request: HoldRequest, out: Out) -> Result<Answer, String> {
    let HoldRequest { index, percent, seconds } = request;
    let header = board.headers[index];
    let mut session = Session::open()?;
    let config = if header.role == HeaderRole::FanOrPump && percent < header.min_duty() {
        let block = session.next_tick(Some(Instant::now() + FIRST_STATUS))?
            .ok_or("the engine published no status in time.")?;
        Some((RunOrigin::from(&block), running(board, &block)?.1))
    } else {
        None
    };
    let channel = config.as_ref().and_then(|(_, config)| config.channels.iter().find(|channel| usize::from(channel.index) == index));
    let expected = expected_duty(header, channel, percent);
    out.line(format!("Asking the mdfan engine to hold {} (index {index}) at {percent}% for {seconds} s. Ctrl+C ends it.", header.name));
    if expected > percent {
        out.line(format!("The engine applies the pump minimum of {expected}%."));
    }
    session.set(index, Some(percent))?;
    let started = Instant::now();
    // The time asked for counts from the first tick that shows the fan at this duty.
    let mut until = started + TAKEN_WITHIN;
    let mut taken = false;
    let mut last = None;
    let mut last_held = None;
    let mut outcome: Result<(), String> = loop {
        let Some(block) = session.next_tick(Some(until))? else {
            break if taken { Ok(()) } else if CTRL_C_PRESSED.load(Ordering::Relaxed) { Err("stopped before the engine took the hold.".into()) } else {
                Err(last.as_ref().map_or_else(|| "the engine published no status in time.".to_string(), |block| refusal(block, index, header.name)))
            };
        };
        out.line(line(started.elapsed().as_secs(), header.name, &block, index));
        // Whether the header drives a pump, and so the duty to expect, came from the configuration.
        if let Some(why) = config.as_ref().and_then(|(origin, _)| origin.changed(&block)) {
            break Err(format!("the hold was ended: {why}"));
        }
        if applied(&block, index, expected) {
            last_held = Some(reading(&block, index));
            if !taken {
                taken = true;
                until = Instant::now() + Duration::from_secs(seconds);
            }
        } else if taken && !block.channels[index].held() {
            break Err(ended(&block));
        }
        last = Some(block);
    };
    // End it whatever happened: an engine that never took the hold ignores this.
    let asked = session.set(index, None);
    let interrupted = CTRL_C_PRESSED.load(Ordering::Relaxed);
    let mut released = None;
    if taken && outcome.is_ok() {
        // Ctrl+C ended the hold, not the wish to see it end.
        CTRL_C_PRESSED.store(false, Ordering::Relaxed);
        let over = asked.ok().and_then(|()| session.released(&[index], |block| {
            out.line(line(started.elapsed().as_secs(), header.name, block, index));
        }));
        if let Some(block) = &over {
            let control = if block.channels[index].applied_duty.is_finite() { "its curve" } else { "BIOS control" };
            out.line(format!("{} is back on {control}.", header.name));
        } else {
            outcome = Err(unconfirmed(header.name));
        }
        released = Some(over.is_some());
    }
    let data = json!({
        "header": { "index": index, "name": header.name },
        "percent": percent,
        "expected_duty": expected,
        "seconds": seconds,
        "held": taken,
        "interrupted": interrupted,
        "released": released,
        "reading": last_held,
    });
    Ok(match outcome {
        Ok(()) => Answer::ok(data),
        Err(why) => {
            out.error(&why);
            Answer::failed(why, data)
        }
    })
}

fn expected_duty(header: Header, channel: Option<&Channel>, percent: u8) -> u8 {
    percent.max(header.configured(channel).min_duty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use fanctl_core::board::MSI_MPG_Z790_CARBON_WIFI as TEST_BOARD;
    use fanctl_core::status::{AFTER_HOLD, HELD};

    fn parse(args: &[&str]) -> Result<HoldRequest, String> {
        let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        parse_hold_args(&args, TEST_BOARD)
    }

    #[test]
    fn hold_takes_the_pump_floor_and_honors_case_fan_only() {
        let board = fanctl_core::board::lookup("Gigabyte Technology Co., Ltd.", "B650 GAMING X AX V2").unwrap();
        let mut config = fanctl_core::config::Config::generic_for(board);
        for (case_fan, duty) in [(false, 50), (true, 20)] {
            config.channels[3].case_fan = case_fan;
            let header = board.headers[3];
            let channel = Some(&config.channels[3]);
            let mut block = StatusBlock::default();
            block.channels[3].identify = HELD;
            block.channels[3].applied_duty = f32::from(duty);
            assert_eq!(expected_duty(header, channel, 20), duty);
            assert!(applied(&block, 3, expected_duty(header, channel, 20)));
        }
    }

    #[test]
    fn release_needs_an_applied_curve_or_confirmed_bios_control() {
        let mut block = StatusBlock::default();
        assert!(!returned(&block, 2), "an engine started since has not opened the hardware");
        block.set_board("board", CHANNEL_COUNT);
        assert!(returned(&block, 2), "confirmed BIOS control");
        block.channels[2].manual = 2;
        assert!(!returned(&block, 2), "the write and hand-back were unconfirmed");
        block.channels[2].manual = 1;
        assert!(!returned(&block, 2), "manual mode but no known duty");
        block.channels[2].applied_duty = 0.0;
        assert!(returned(&block, 2), "a curve can ask the fan to stop");
        for flags in [HELD, AFTER_HOLD, 3] {
            block.channels[2].identify = flags;
            assert!(!returned(&block, 2), "an override is still running");
        }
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
        block.channels[2].identify = AFTER_HOLD;
        assert!(line(3, "SYS_FAN1", &block, 2).contains("  restart  "));
        block.channels[2].identify = HELD | 4;
        assert!(line(3, "SYS_FAN1", &block, 2).contains("  identify  "));
        block.channels[2].rpm_valid = 0;
        block.channels[2].applied_duty = f32::NAN;
        assert!(line(120, "SYS_FAN1", &block, 2).contains("t+120s  SYS_FAN1  identify  applied    -  curve  30%      - rpm"));
        // An engine that has not opened the hardware reports no header: nobody knows who has it.
        block.channels[2].identify = 0;
        assert!(line(3, "SYS_FAN1", &block, 2).contains("  unknown  "));
        block.set_board("board", CHANNEL_COUNT);
        assert!(line(3, "SYS_FAN1", &block, 2).contains("  BIOS  "));
    }
}
