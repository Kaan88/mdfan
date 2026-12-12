//! Opening the hardware at start, retried while the failure may pass. At logon the PawnIO
//! service may not have started yet, its driver may still be loading, or another program may
//! hold the ISA bus: the engine then stays up with nothing controlled, publishes why, and tries
//! again with a backoff. A failure that no retry can fix (an unsupported board or chip, PawnIO
//! missing, a PawnIO DLL others can change) is published once and not retried; the engine stays
//! up for the tray and the window, as before.
//!
//! The process keeps its writer lease while it waits: `fanctl-poc release all` needs the engine
//! exited from the tray first, as in every other recovery. The ISA bus is only held inside an
//! attempt (100 ms around chip detection), never between attempts.

use std::time::{Duration, Instant};

use fanctl_core::board::BoardIdentity;
use fanctl_core::status::{EngineState, StatusBlock};

use crate::daemon::RECOVERY_COMMAND;

/// Why the hardware could not be opened, and whether a later attempt may succeed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenError {
    pub message: String,
    pub retry: bool,
}

impl OpenError {
    pub fn retry(message: impl Into<String>) -> Self {
        OpenError { message: message.into(), retry: true }
    }

    pub fn permanent(message: impl Into<String>) -> Self {
        OpenError { message: message.into(), retry: false }
    }
}

/// The status message of an engine still waiting for its hardware starts with this.
pub const WAITING: &str = "Waiting for the hardware";

const RETRY_EARLY: Duration = Duration::from_secs(2);
const RETRY_MIDDLE: Duration = Duration::from_secs(10);
const RETRY_LATE: Duration = Duration::from_secs(60);
const EARLY_PHASE: Duration = Duration::from_secs(30);
const MIDDLE_PHASE: Duration = Duration::from_secs(300);

/// How long to wait before the next attempt, `failing_for` into a failure: every 2 s for the
/// first 30 s (at logon the driver may come up any moment), every 10 s up to five minutes, then
/// every minute.
pub fn retry_gap(failing_for: Duration) -> Duration {
    if failing_for < EARLY_PHASE {
        RETRY_EARLY
    } else if failing_for < MIDDLE_PHASE {
        RETRY_MIDDLE
    } else {
        RETRY_LATE
    }
}

/// Whether a retry is due for a failure that began at `since` and was last tried at `last`.
pub fn retry_due(since: Instant, last: Instant, now: Instant) -> bool {
    now.saturating_duration_since(last) >= retry_gap(last.saturating_duration_since(since))
}

/// The engine before its hardware opened: what failed, when to try again, and the status block
/// published meanwhile (state `Failed`: nothing is read or controlled, the fans are with the BIOS).
pub struct HardwareWait {
    identity: BoardIdentity,
    since: Instant,
    last: Instant,
    attempts: u32,
    error: OpenError,
    /// The durable hand-back record, as last read: `None` when it could not be read.
    recorded: Option<u32>,
    stopped: bool,
    block: StatusBlock,
    log: fn(&str),
}

impl HardwareWait {
    /// The first attempt failed with `error` at `now`.
    pub fn new(identity: BoardIdentity, error: OpenError, recorded: Option<u32>, now: Instant, log: fn(&str)) -> Self {
        log(&format!("hardware: {}{}", error.message, if error.retry { "; retrying" } else { "" }));
        let mut block = StatusBlock { pid: std::process::id(), ..StatusBlock::default() };
        block.set_board(&identity.name, 0);
        block.state = EngineState::Failed as u32;
        let mut wait = HardwareWait { identity, since: now, last: now, attempts: 1, error, recorded, stopped: false, block, log };
        wait.describe();
        wait
    }

    pub fn identity(&self) -> &BoardIdentity {
        &self.identity
    }

    pub fn retrying(&self) -> bool {
        self.error.retry && !self.stopped
    }

    pub fn due(&self, now: Instant) -> bool {
        self.retrying() && retry_due(self.since, self.last, now)
    }

    /// When an attempt is due, runs `open`; otherwise does nothing. `recorded` reads the
    /// hand-back record again after a failure. Returns the opened board.
    pub fn attempt<B>(&mut self, now: Instant, open: impl FnOnce() -> Result<B, OpenError>, recorded: impl FnOnce() -> Option<u32>) -> Option<B> {
        if !self.due(now) {
            return None;
        }
        self.attempts += 1;
        self.last = now;
        match open() {
            Ok(board) => {
                (self.log)(&format!("hardware opened at attempt {} after {} s", self.attempts, now.duration_since(self.since).as_secs()));
                Some(board)
            }
            Err(error) => {
                if error != self.error {
                    (self.log)(&format!("hardware, attempt {}: {}{}", self.attempts, error.message, if error.retry { "; retrying" } else { "; not retrying" }));
                }
                self.error = error;
                self.recorded = recorded();
                self.describe();
                None
            }
        }
    }

    fn recorded_names(&self) -> Option<String> {
        let mask = self.recorded?;
        let headers = self.identity.description.map_or(&[][..], |board| board.headers);
        let names: Vec<String> = (0..32).filter(|index| mask & (1u32 << index) != 0)
            .map(|index| headers.get(index).map_or_else(|| format!("header index {index}"), |header| header.name.to_string()))
            .collect();
        Some(names.join(", "))
    }

    fn describe(&mut self) {
        let records = match self.recorded_names() {
            Some(names) if names.is_empty() => String::new(),
            Some(names) => format!(" Recorded {names} stay unconfirmed; to release them now, {RECOVERY_COMMAND}."),
            None => format!(" The hand-back record could not be read; to release headers now, {RECOVERY_COMMAND}."),
        };
        let text = if self.error.retry {
            // The status message holds 255 bytes: what to do before the reason, which the log
            // has in full.
            let gap = retry_gap(self.last.saturating_duration_since(self.since)).as_secs();
            format!("{WAITING} (attempt {}, next in {gap} s).{records} {}", self.attempts, self.error.message)
        } else {
            format!("{}{records}", self.error.message)
        };
        self.block.set_message(&text);
    }

    /// The block to publish this tick.
    pub fn block(&mut self, unix_ms: u64) -> StatusBlock {
        self.block.tick += 1;
        self.block.unix_ms = unix_ms;
        self.block
    }

    /// The tray tooltip.
    pub fn tray_text(&self) -> String {
        if self.retrying() {
            return "mdfan · waiting for the hardware".into();
        }
        let short: String = self.error.message.split(". ").next().unwrap_or(&self.error.message).chars().take(100).collect();
        format!("mdfan · {short}")
    }

    /// A stop while waiting: no further attempt, and the `Stopped` block saying nothing was
    /// taken (and what an earlier process left recorded).
    pub fn stop(&mut self, why: &str, unix_ms: u64) -> StatusBlock {
        self.stopped = true;
        let records = match self.recorded_names() {
            Some(names) if names.is_empty() => String::new(),
            Some(names) => format!("; headers recorded by an earlier process ({names}) were not checked: run `fanctl-poc release all` as administrator"),
            None => "; the hand-back record could not be read".into(),
        };
        let text = format!("{why}; mdfan was not controlling any fan{records}");
        (self.log)(&format!("stopped ({text})"));
        self.block.state = EngineState::Stopped as u32;
        self.block.set_message(&text);
        self.block(unix_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fanctl_core::board::MSI_MPG_Z790_CARBON_WIFI as TEST_BOARD;

    fn quiet(_: &str) {}

    fn identity() -> BoardIdentity {
        BoardIdentity::from_strings(TEST_BOARD.manufacturer, TEST_BOARD.product)
    }

    #[test]
    fn opening_is_retried_every_two_seconds_then_ten_then_every_minute() {
        assert_eq!(retry_gap(Duration::ZERO), Duration::from_secs(2));
        assert_eq!(retry_gap(Duration::from_secs(29)), Duration::from_secs(2));
        assert_eq!(retry_gap(Duration::from_secs(30)), Duration::from_secs(10));
        assert_eq!(retry_gap(Duration::from_secs(299)), Duration::from_secs(10));
        assert_eq!(retry_gap(Duration::from_secs(300)), Duration::from_secs(60));
        assert_eq!(retry_gap(Duration::from_secs(36_000)), Duration::from_secs(60));
    }

    #[test]
    fn attempts_follow_the_schedule_over_ten_minutes() {
        let t0 = Instant::now();
        let mut wait = HardwareWait::new(identity(), OpenError::retry("busy"), Some(0), t0, quiet);
        let mut times = Vec::new();
        for second in 1..=600u64 {
            let now = t0 + Duration::from_secs(second);
            if wait.attempt(now, || Err::<(), _>(OpenError::retry("busy")), || Some(0)).is_none() && wait.last == now {
                times.push(second);
            }
        }
        assert_eq!(&times[..3], &[2, 4, 6]);
        assert!(times.contains(&30) && times.contains(&40) && !times.contains(&32));
        assert!(times.windows(2).all(|pair| pair[1] - pair[0] <= 60), "{times:?}");
        let late: Vec<u64> = times.iter().copied().filter(|&second| second > 360).collect();
        assert!(late.windows(2).all(|pair| pair[1] - pair[0] == 60), "{late:?}");
        assert_eq!(wait.attempts as usize, times.len() + 1);
    }

    #[test]
    fn a_permanent_failure_is_published_once_and_never_retried() {
        let t0 = Instant::now();
        let mut wait = HardwareWait::new(identity(), OpenError::permanent("PawnIO is not installed. Install it."), Some(0), t0, quiet);
        assert!(!wait.retrying());
        let opened = wait.attempt(t0 + Duration::from_secs(3600), || -> Result<(), OpenError> { panic!("not retried") }, || Some(0));
        assert!(opened.is_none());
        let block = wait.block(1);
        assert_eq!(block.state(), EngineState::Failed);
        assert_eq!(block.message(), "PawnIO is not installed. Install it.");
        assert_eq!(wait.tray_text(), "mdfan · PawnIO is not installed");
    }

    #[test]
    fn a_retryable_failure_that_turns_permanent_stops_the_retries() {
        let t0 = Instant::now();
        let mut wait = HardwareWait::new(identity(), OpenError::retry("busy"), Some(0), t0, quiet);
        let later = t0 + Duration::from_secs(2);
        assert!(wait.attempt(later, || Err::<(), _>(OpenError::permanent("unsupported board: X")), || Some(0)).is_none());
        assert!(!wait.due(later + Duration::from_secs(600)));
        assert_eq!(wait.block(0).message(), "unsupported board: X");
    }
}
