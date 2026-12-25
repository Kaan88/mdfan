//! The sender's side of a hold (`MSG_HOLD` in [`control`](crate::control)): when to post it
//! again, and what the status block says when the engine does not hold.
//!
//! The engine keeps every limit of a hold. A sender only asks, renews, and gives up when the
//! status shows the engine ended it. The engine does not tell senders apart, so the ones of
//! mdfan take turns ([`Exclusive`]).

use std::time::{Duration, Instant};

use crate::status::{EngineState, StatusBlock};

/// How often a sender posts a hold again. Well inside the engine's lease of
/// [`HOLD_SECONDS`](crate::control::HOLD_SECONDS).
pub const RENEW_EVERY: Duration = Duration::from_secs(2);

/// When to post a header's hold: on a new duty, and every [`RENEW_EVERY`] after that.
#[derive(Debug, Clone, Copy, Default)]
pub struct Renewal {
    last: Option<(u8, Instant)>,
}

impl Renewal {
    /// Whether `duty` is due to be posted now. Answering true counts as posted.
    pub fn due(&mut self, duty: u8, now: Instant) -> bool {
        let due = self.last.is_none_or(|(last, at)| last != duty || now.duration_since(at) >= RENEW_EVERY);
        if due {
            self.last = Some((duty, now));
        }
        due
    }
}

/// The most time one tick counts for. The status carries the wall clock, which can be set.
const TICK_MAX_MS: u64 = 5_000;

/// The engine and configuration a measurement was planned from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunOrigin {
    pid: u32,
    revision: u32,
}

impl From<&StatusBlock> for RunOrigin {
    fn from(block: &StatusBlock) -> Self {
        Self { pid: block.pid, revision: block.config_revision }
    }
}

impl RunOrigin {
    pub fn changed(self, block: &StatusBlock) -> Option<&'static str> {
        if self.pid != block.pid {
            Some("the engine was restarted.")
        } else if self.revision != block.config_revision {
            Some("the engine took a changed configuration.")
        } else {
            None
        }
    }
}

/// What a measuring run follows of the status: every engine tick once, on a clock that never
/// jumps, and one engine with one configuration from start to end.
#[derive(Debug, Clone)]
pub(crate) struct Feed {
    tick: Option<u64>,
    unix_ms: u64,
    ms: u64,
    missed: bool,
    origin: RunOrigin,
}

impl Feed {
    pub fn new(origin: RunOrigin) -> Self {
        Self { tick: None, unix_ms: 0, ms: 0, missed: false, origin }
    }

    /// Takes one block. False for a tick already seen.
    pub fn take(&mut self, block: &StatusBlock) -> bool {
        if self.tick == Some(block.tick) {
            return false;
        }
        if let Some(last) = self.tick {
            self.ms += block.unix_ms.saturating_sub(self.unix_ms).min(TICK_MAX_MS);
            self.missed = block.tick != last.wrapping_add(1);
        }
        self.tick = Some(block.tick);
        self.unix_ms = block.unix_ms;
        true
    }

    /// Whether the engine ticked unseen just before the last block: it can poll faster than
    /// the status is read.
    pub fn missed(&self) -> bool {
        self.missed
    }

    /// The run's own time in milliseconds, from 0.
    pub fn ms(&self) -> u64 {
        self.ms
    }

    /// The date of the last tick, in seconds since the Unix epoch.
    pub fn unix_s(&self) -> u64 {
        self.unix_ms / 1000
    }

    /// Why what was read so far no longer belongs to what is read now.
    pub fn changed(&self, block: &StatusBlock) -> Option<&'static str> {
        self.origin.changed(block)
    }
}

/// The turn to hold fans. While one mdfan program measures or holds, no other may start: the
/// engine would take both, and each would change and end the holds of the other. Dropping it
/// gives the turn back, and so does the end of its process.
#[derive(Debug)]
pub struct Exclusive {
    #[cfg(windows)]
    _mutex: std::os::windows::io::OwnedHandle,
}

impl Exclusive {
    /// Refused, with a sentence for the user, while another program has the turn.
    pub fn take() -> Result<Self, String> {
        Self::named("Local\\mdfan-holds")
    }

    #[cfg(windows)]
    fn named(name: &str) -> Result<Self, String> {
        use std::os::windows::io::{FromRawHandle, OwnedHandle};
        use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, GetLastError};

        const BUSY: &str = "Another mdfan program is measuring or holding fans. Wait until it is done, or stop it.";
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        // SAFETY: a NUL-terminated name and default attributes. The error is read right after.
        let (raw, error) = unsafe {
            let raw = windows_sys::Win32::System::Threading::CreateMutexW(std::ptr::null(), 0, wide.as_ptr());
            (raw, GetLastError())
        };
        if raw.is_null() {
            // An elevated program's mutex does not open for one without elevation.
            return Err(if error == ERROR_ACCESS_DENIED { BUSY.into() } else {
                format!("Whether another mdfan program holds fans could not be checked: {}", std::io::Error::from_raw_os_error(error as i32))
            });
        }
        // SAFETY: a handle this call opened and nothing else owns. Its existence is the turn.
        let mutex = unsafe { OwnedHandle::from_raw_handle(raw as _) };
        if error == ERROR_ALREADY_EXISTS { Err(BUSY.into()) } else { Ok(Self { _mutex: mutex }) }
    }

    #[cfg(not(windows))]
    fn named(_name: &str) -> Result<Self, String> {
        Ok(Self {})
    }
}

/// Whether the status shows the engine holding `index` at the expected duty, including any
/// pump minimum.
pub fn applied(block: &StatusBlock, index: usize, duty: u8) -> bool {
    let channel = &block.channels[index];
    channel.held() && channel.identify_seconds() == 0 && (channel.applied_duty - f32::from(duty)).abs() < 0.6
}

/// Why the engine does not hold the header, as far as its status tells.
pub fn refusal(block: &StatusBlock, index: usize, header: &str) -> String {
    let message = block.message();
    let said = if message.is_empty() { String::new() } else { format!(" The engine says: {message}") };
    if !matches!(block.state(), EngineState::Running | EngineState::ConfigError) {
        format!("the engine is not controlling the fans, so there is nothing to hold.{said}")
    } else if block.channels[index].controlled == 0 {
        format!("{header} has no profile in the active configuration. The engine holds only headers it controls.")
    } else if block.channels[index].identify_seconds() > 0 {
        format!("Identify is running on {header}. Try again when it is over.")
    } else if message.is_empty() && block.channels[index].after_hold() {
        format!("{header} runs at full speed after an earlier hold. Try again in a few seconds.")
    } else if message.is_empty() {
        "the engine did not take the hold. An engine older than this program does not know holds.".into()
    } else {
        format!("the engine did not take the hold.{said}")
    }
}

/// What to say when a hold the engine had taken is gone.
pub fn ended(block: &StatusBlock) -> String {
    let message = block.message();
    if message.is_empty() { "the engine ended the hold.".into() } else { format!("the engine ended the hold. {message}") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::HELD;

    #[test]
    fn a_hold_is_posted_on_a_new_duty_and_every_two_seconds() {
        let start = Instant::now();
        let mut renewal = Renewal::default();
        assert!(renewal.due(40, start));
        assert!(!renewal.due(40, start + Duration::from_millis(1900)));
        assert!(renewal.due(30, start + Duration::from_millis(1950)), "a new duty at once");
        assert!(!renewal.due(30, start + Duration::from_millis(3900)));
        assert!(renewal.due(30, start + Duration::from_millis(3950)));
    }

    #[test]
    fn a_feed_takes_each_tick_once_on_a_clock_that_never_jumps() {
        let at = |tick, unix_ms| StatusBlock { tick, unix_ms, pid: 7, config_revision: 3, ..StatusBlock::default() };
        let mut feed = Feed::new(RunOrigin::from(&at(1, 5_000_000)));
        assert!(feed.take(&at(1, 5_000_000)));
        assert!(!feed.take(&at(1, 5_000_000)));
        assert!(feed.take(&at(2, 5_001_000)));
        assert_eq!((feed.ms(), feed.unix_s()), (1_000, 5_001));
        // Set back an hour, then forward two: neither is time that passed.
        assert!(feed.take(&at(3, 1_402_000)) && feed.take(&at(4, 1_403_000)));
        assert_eq!(feed.ms(), 2_000);
        assert!(feed.take(&at(5, 8_604_000)));
        assert_eq!(feed.ms(), 2_000 + TICK_MAX_MS);

        assert_eq!(feed.changed(&at(5, 0)), None);
        assert_eq!(feed.changed(&StatusBlock { config_revision: 4, ..at(6, 0) }), Some("the engine took a changed configuration."));
        assert_eq!(feed.changed(&StatusBlock { pid: 8, ..at(6, 0) }), Some("the engine was restarted."));
        assert_eq!(feed.changed(&at(7, 0)), None);
    }

    #[cfg(windows)]
    #[test]
    fn only_one_program_has_the_turn_to_hold() {
        let name = format!("Local\\mdfan-holds-test-{}", std::process::id());
        let turn = Exclusive::named(&name).unwrap();
        assert!(Exclusive::named(&name).unwrap_err().starts_with("Another mdfan program"));
        assert!(Exclusive::named(&name).is_err(), "a refusal leaves nothing behind that takes the turn");
        drop(turn);
        assert!(Exclusive::named(&name).is_ok());
    }

    #[test]
    fn one_clock_jump_counts_for_at_most_one_poll() {
        let mut feed = Feed::new(RunOrigin::from(&StatusBlock::default()));
        feed.take(&StatusBlock { tick: 1, unix_ms: 10_000, ..StatusBlock::default() });
        feed.take(&StatusBlock { tick: 2, unix_ms: 3_610_000, ..StatusBlock::default() });
        assert_eq!(feed.ms(), 5_000);
    }

    #[test]
    fn applied_needs_the_flag_the_duty_and_no_identify() {
        let mut block = StatusBlock::default();
        block.channels[2].applied_duty = 40.0;
        assert!(!applied(&block, 2, 40), "not held");
        block.channels[2].identify = HELD;
        assert!(applied(&block, 2, 40));
        assert!(!applied(&block, 2, 41));
        block.channels[2].identify = HELD | 3;
        assert!(!applied(&block, 2, 40), "Identify has the header");
        block.channels[2].identify = HELD;
        block.channels[2].applied_duty = f32::NAN;
        assert!(!applied(&block, 2, 40));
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
        assert!(refusal(&block, 2, "SYS_FAN1").contains("older than this program"));
        block.channels[2].identify = 4;
        assert!(refusal(&block, 2, "SYS_FAN1").starts_with("Identify is running"));
        block.channels[2].identify = crate::status::AFTER_HOLD;
        assert!(refusal(&block, 2, "SYS_FAN1").contains("full speed after an earlier hold"));
        assert!(!applied(&block, 2, 100), "that is no hold");
        block.channels[2].identify = 0;
        block.set_message("Holds ended: a temperature reached 100 °C.");
        assert_eq!(refusal(&block, 2, "SYS_FAN1"), "the engine did not take the hold. The engine says: Holds ended: a temperature reached 100 °C.");
        assert_eq!(ended(&block), "the engine ended the hold. Holds ended: a temperature reached 100 °C.");
        block.set_message("");
        assert_eq!(ended(&block), "the engine ended the hold.");
    }
}
