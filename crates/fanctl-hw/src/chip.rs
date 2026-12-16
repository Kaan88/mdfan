//! Chip-neutral fan access. Callers hold the ISA bus mutex around each Super I/O batch.

use std::any::Any;

use fanctl_core::board::BoardDescription;
use fanctl_core::config::CHANNEL_COUNT;

use crate::pawnio::PawnDll;
use crate::superio::DetectError;

#[derive(Clone, Copy, Debug, Default)]
pub struct ChannelReading {
    pub rpm: Option<u16>,
    /// Current PWM duty on a normalized 0..=255 scale.
    pub pwm_out: Option<u8>,
    /// `true` for manual control, `false` for BIOS automatic control.
    pub manual: Option<bool>,
}

#[derive(Debug, Default)]
pub struct Snapshot {
    pub channels: [ChannelReading; CHANNEL_COUNT],
    /// First read error of the batch, if any.
    pub error: Option<String>,
    /// Optional integer temperatures in °C, ordered by config::BOARD_INPUTS.
    pub board_temps: [Option<u8>; 3],
}

/// The driver's saved state for a header. Retain it until restore succeeds.
pub type SavedChannel = Box<dyn Any>;

pub trait Chip {
    fn detect(dll: &PawnDll) -> Result<Box<dyn Chip + '_>, DetectError>
    where
        Self: Sized;

    fn name(&self) -> &'static str;
    fn channel_count(&self) -> usize;
    fn details(&self) -> String {
        self.name().to_owned()
    }

    fn read_snapshot(&self) -> Snapshot;
    fn read_channel(&self, channel: usize) -> Result<ChannelReading, String>;
    fn confirm_auto(&self, channel: usize) -> Result<(), String> {
        confirm_auto(self.read_channel(channel)?.manual)
    }
    fn save(&self, channel: usize) -> Result<SavedChannel, String>;
    /// Write manual PWM duty on a normalized 0..=255 scale.
    fn write(&self, channel: usize, raw: u8) -> Result<(), String>;
    /// Restore a saved header and hand control back to the BIOS.
    fn restore(&self, channel: usize, saved: &dyn Any) -> Result<(), String>;
    /// Recovery after losing the saved state. Returns whether the header was manual. With
    /// `recorded` (the header has a durable hand-back record) the firmware request transaction
    /// runs even when the mode bit already reads automatic: an earlier attempt may have cleared
    /// the bit and failed before completing the request. Without it a header in automatic mode
    /// is left untouched.
    fn release_to_auto(&self, channel: usize, recorded: bool) -> Result<bool, String>;
}

type Detector = for<'a> fn(&'a PawnDll) -> Result<Box<dyn Chip + 'a>, DetectError>;

const DRIVERS: &[Detector] = &[crate::nct6687d::Nct6687D::detect];

pub fn detect(dll: &PawnDll) -> Result<Box<dyn Chip + '_>, DetectError> {
    let mut absent = DetectError::NoChip;
    for driver in DRIVERS {
        match driver(dll) {
            Ok(chip) => return Ok(chip),
            Err(DetectError::NoChip) => {}
            Err(error @ DetectError::UnknownChips(_)) => absent = error,
            Err(error) => return Err(error),
        }
    }
    Err(absent)
}

pub fn probe_for_board<'a>(dll: &'a PawnDll, board: &BoardDescription) -> Result<Box<dyn Chip + 'a>, DetectError> {
    // Never send another vendor's unlock sequence to a known ITE board.
    match board.chip {
        "IT8689E" => crate::it8689e::It8689e::detect(dll),
        _ => detect(dll),
    }
}

pub fn detect_for_board<'a>(dll: &'a PawnDll, board: &BoardDescription) -> Result<Box<dyn Chip + 'a>, String> {
    let chip = probe_for_board(dll, board).map_err(|error| board.unsupported(&error.to_string()))?;
    board.check_chip(chip.name(), chip.channel_count())?;
    Ok(chip)
}

pub fn confirm_auto(manual: Option<bool>) -> Result<(), String> {
    match manual {
        Some(false) => Ok(()),
        Some(true) => Err("header is still manual".into()),
        None => Err("could not read header control mode".into()),
    }
}

/// Hand back a recorded header whose saved state is lost and confirm it. `Ok` only when the release
/// transaction completed and a following read reports automatic mode; a mode bit that reads
/// clear after a failed transaction does not prove the firmware request finished.
pub fn release_confirmed(chip: &dyn Chip, channel: usize) -> Result<bool, String> {
    let was_manual = chip.release_to_auto(channel, true)?;
    chip.confirm_auto(channel)?;
    Ok(was_manual)
}

pub fn pwm_percent(raw: u8) -> f64 {
    f64::from(raw) * 100.0 / 255.0
}

#[cfg(test)]
mod tests {
    #[test]
    fn handback_requires_positive_auto_readback() {
        assert!(super::confirm_auto(Some(false)).is_ok());
        assert!(super::confirm_auto(Some(true)).is_err());
        assert!(super::confirm_auto(None).is_err());
    }
}
