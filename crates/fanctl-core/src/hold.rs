//! The sender's side of a hold (`MSG_HOLD` in [`control`](crate::control)): when to post it
//! again, and what the status block says when the engine does not hold.
//!
//! The engine keeps every limit of a hold. A sender only asks, renews, and gives up when the
//! status shows the engine ended it.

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

/// Whether the status shows the engine holding `index` at `duty` percent. A pump header is
/// applied at its minimum when less was asked.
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
        block.channels[2].identify = 0;
        block.set_message("Holds ended: a temperature reached 100 °C.");
        assert_eq!(refusal(&block, 2, "SYS_FAN1"), "the engine did not take the hold. The engine says: Holds ended: a temperature reached 100 °C.");
        assert_eq!(ended(&block), "the engine ended the hold. Holds ended: a temperature reached 100 °C.");
        block.set_message("");
        assert_eq!(ended(&block), "the engine ended the hold.");
    }
}
