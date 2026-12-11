//! NCT6687D register access via the EC-space page/index/data ports.
//!
//! Ported from the `Chip.NCT6687D` branches of `reference/lhm/Nct677X.cs`.
//! Phase 1: read paths (fan RPM, PWM output value, fan-control mode register).
//! Phase 2: guarded write paths (`SaveDefaultFanControl`, `SetControl`,
//! `RestoreDefaultFanControl` and the PWM request handshake) — every write
//! sequence lives here, the policy (mutex batching, restore guard, safety
//! limits) lives in `control.rs`.

use std::thread;
use std::time::{Duration, Instant};

use crate::pawnio::PawnError;
use crate::superio::LpcPort;

const FAN_CHANNELS: usize = 8;

// --- EC-space port offsets from the HWM base address (Nct677X.cs:94-107) ---
const EC_SPACE_PAGE_REGISTER_OFFSET: u16 = 4; // :100
const EC_SPACE_INDEX_REGISTER_OFFSET: u16 = 5; // :102
const EC_SPACE_DATA_REGISTER_OFFSET: u16 = 6; // :104
/// `EC_SPACE_PAGE_SELECT` (`Nct677X.cs:106`).
const EC_SPACE_PAGE_SELECT: u8 = 0xFF;
/// Busy-wait budget for the page register (`Nct677X.cs:1137`).
const EC_BUSY_TIMEOUT: Duration = Duration::from_millis(500);

// --- NCT6687D register map (EC-space addresses) ---
/// Fan RPM high-byte registers, channels 0-7 (`Nct677X.cs:605-609`; the low
/// byte of each channel lives at register + 1). Direct 16-bit RPM values.
const FAN_RPM_REGISTERS: [u16; FAN_CHANNELS] = [320, 322, 324, 326, 328, 330, 332, 334];
/// Current PWM output, channels 0-7 (`Nct677X.cs:209`: registers 352-359).
const FAN_PWM_OUT_FIRST: u16 = 352;
/// Fan-control mode register, one bit per channel (`Nct677X.cs:211`: register
/// 2560 for every channel; bit index = channel index, see `SaveDefaultFanControl`
/// `Nct677X.cs:1321-1326`).
const FAN_CONTROL_MODE_REGISTER: u16 = 2560;
/// PWM command registers, channels 0-7 (`Nct677X.cs:210`: 2600-2607).
const FAN_PWM_COMMAND_FIRST: u16 = 2600;
/// PWM request register, shared by all channels (`Nct677X.cs:212`).
const FAN_PWM_REQUEST_REGISTER: u16 = 2561;
/// Request value that starts a fan-config update (`Nct677X.cs:724`, `:1368`).
const FAN_PWM_REQUEST_START: u8 = 128;
/// Request value that completes a fan-config update (`Nct677X.cs:731`, `:1371`).
const FAN_PWM_REQUEST_COMPLETE: u8 = 64;
/// Handshake delay around the request register (`Nct677X.cs:725`, `:732`,
/// `:1369`, `:1372`).
const REQUEST_HANDSHAKE_DELAY: Duration = Duration::from_millis(50);
//
// NOTE: LHM's Nct677X constructor for NCT6687D also *writes* EC registers 384
// and 443-447 (`Nct677X.cs:616-625`) as an init step. Those are EC-space data
// writes, not page/index addressing writes, so they are not ported. Phase 1
// hardware verification confirmed the read paths return values matching
// HWiNFO/Fan Control without them.

/// Decoded control mode for one channel.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FanMode {
    Auto,
    Manual,
}

impl FanMode {
    pub fn as_str(self) -> &'static str {
        match self {
            FanMode::Auto => "auto",
            FanMode::Manual => "manual",
        }
    }
}

/// One read-only snapshot of all fan channels.
#[derive(Debug, Default)]
pub struct Snapshot {
    pub rpm: [Option<u16>; FAN_CHANNELS],
    pub pwm: [Option<u8>; FAN_CHANNELS],
    /// Raw mode register byte; one bit per channel.
    pub mode_bits: Option<u8>,
    /// First read error of the batch, if any (already formatted).
    pub error: Option<String>,
}

/// Direct RPM decode used for NCT668x channels: `(high << 8) | low`
/// (`Nct677X.cs:985-994`; the 13-bit pulse-count path only applies to register
/// 2130 = channel 16, which is outside the 8 channels of this PoC).
pub fn rpm_from_bytes(high: u8, low: u8) -> u16 {
    (u16::from(high) << 8) | u16::from(low)
}

/// Mode-bit semantics: `SetControl` sets the channel bit before writing a
/// manual PWM value (`Nct677X.cs:726-729`) and `RestoreDefaultFanControl`
/// clears it again (`Nct677X.cs:1364-1367`) — so a set bit means software
/// (manual) control, a clear bit means the BIOS (automatic) controls the fan.
/// Confirmed on hardware during phase 1 verification.
pub fn decode_mode(mode_bits: u8, index: usize) -> FanMode {
    if mode_bit_is_set(mode_bits, index) {
        FanMode::Manual
    } else {
        FanMode::Auto
    }
}

/// `mode & (1 << index)` (`Nct677X.cs:1324-1325`).
pub fn mode_bit_is_set(mode_bits: u8, index: usize) -> bool {
    (mode_bits >> index) & 1 == 1
}

/// `b2 | (1 << index)` — the manual-bit set in `SetControl`
/// (`Nct677X.cs:727-728`).
pub fn mode_bit_set(mode_bits: u8, index: usize) -> u8 {
    mode_bits | (1 << index)
}

/// `mode & ~(1 << index)` — the bit clear from `RestoreDefaultFanControl`
/// (`Nct677X.cs:1365-1366`, minus the `| initial_mode_bit` this port
/// deliberately drops, see `restore_default_fan_control`).
pub fn mode_bit_clear(mode_bits: u8, index: usize) -> u8 {
    mode_bits & !(1 << index)
}

/// One channel's read state, for the `set` monitor lines and final reports.
#[derive(Debug, Clone, Copy)]
pub struct ChannelState {
    pub rpm: Option<u16>,
    pub pwm_out: Option<u8>,
    pub manual: Option<bool>,
}

#[derive(Debug)]
pub enum WriteError {
    Io(PawnError),
    /// The Nuvoton vendor gate refused the write (`Nct677X.cs:683-686`).
    NotNuvotonVendor,
}

impl std::fmt::Display for WriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WriteError::Io(e) => write!(f, "{e}"),
            WriteError::NotNuvotonVendor => {
                write!(f, "Nuvoton vendor check failed — write refused")
            }
        }
    }
}

impl std::error::Error for WriteError {}

impl From<PawnError> for WriteError {
    fn from(err: PawnError) -> Self {
        WriteError::Io(err)
    }
}

/// Raw PWM (0-255) to percent with fractional precision. LHM displays
/// `raw / 2.55f` rounded to whole percent (`Nct677X.cs:1007-1008`); the PoC
/// shows one decimal of the exact `raw / 255 * 100` value (PLAN.md).
pub fn pwm_percent(raw: u8) -> f64 {
    f64::from(raw) * 100.0 / 255.0
}

/// Read-only view over one detected NCT6687D.
pub struct Nct6687D<'a> {
    port: LpcPort<'a>,
    base: u16,
}

impl<'a> Nct6687D<'a> {
    pub fn new(port: LpcPort<'a>, base_address: u16) -> Self {
        Self {
            port,
            base: base_address,
        }
    }

    /// EC-space byte read — direct port of `Nct677X.ReadByte`
    /// (`Nct677X.cs:1118-1152`, NCT668x branch).
    fn ec_read_byte(&self, address: u16) -> Result<u8, PawnError> {
        let page = (address >> 8) as u8;
        let index = (address & 0xFF) as u8;
        let page_port = self.base + EC_SPACE_PAGE_REGISTER_OFFSET;
        let index_port = self.base + EC_SPACE_INDEX_REGISTER_OFFSET;
        let data_port = self.base + EC_SPACE_DATA_REGISTER_OFFSET;

        // Wait until the page register reads 0xFF (EC idle), at most 500 ms
        // (`Nct677X.cs:1132-1142`). On timeout LHM proceeds anyway; same here.
        let start = Instant::now();
        let mut current;
        loop {
            current = self.port.read_io_port(page_port)?;
            if current == EC_SPACE_PAGE_SELECT || start.elapsed() >= EC_BUSY_TIMEOUT {
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }
        if current != EC_SPACE_PAGE_SELECT {
            self.port.write_io_port(page_port, EC_SPACE_PAGE_SELECT)?; // :1143-1146
        }
        self.port.write_io_port(page_port, page)?; // :1147
        self.port.write_io_port(index_port, index)?; // :1148
        let value = self.port.read_io_port(data_port)?; // :1149
        self.port.write_io_port(page_port, EC_SPACE_PAGE_SELECT)?; // :1150
        Ok(value)
    }

    /// RPM for one channel (`Nct677X.cs:985-994`).
    fn fan_rpm(&self, index: usize) -> Result<u16, PawnError> {
        let register = FAN_RPM_REGISTERS[index];
        let high = self.ec_read_byte(register)?;
        let low = self.ec_read_byte(register + 1)?;
        Ok(rpm_from_bytes(high, low))
    }

    /// Current PWM output value for one control channel
    /// (`Nct677X.cs:1007`, register `FAN_PWM_OUT_REG[index]`).
    fn pwm_out(&self, index: usize) -> Result<u8, PawnError> {
        self.ec_read_byte(FAN_PWM_OUT_FIRST + index as u16)
    }

    /// Read every channel's RPM, PWM and the shared mode register. Callers must
    /// hold the ISA bus mutex around this batch, exactly like
    /// `Nct677X.Update` (`Nct677X.cs:742-744`).
    pub fn read_snapshot(&self) -> Snapshot {
        let mut error: Option<String> = None;

        let mut mode_bits = None;
        match self.ec_read_byte(FAN_CONTROL_MODE_REGISTER) {
            Ok(bits) => mode_bits = Some(bits),
            Err(e) => error = Some(format!("mode register: {e}")),
        }

        let mut rpm = [None; FAN_CHANNELS];
        for (index, slot) in rpm.iter_mut().enumerate() {
            match self.fan_rpm(index) {
                Ok(value) => *slot = Some(value),
                Err(e) if error.is_none() => error = Some(format!("fan {index} rpm: {e}")),
                Err(_) => {}
            }
        }

        let mut pwm = [None; FAN_CHANNELS];
        for (index, slot) in pwm.iter_mut().enumerate() {
            match self.pwm_out(index) {
                Ok(value) => *slot = Some(value),
                Err(e) if error.is_none() => error = Some(format!("fan {index} pwm: {e}")),
                Err(_) => {}
            }
        }

        Snapshot {
            rpm,
            pwm,
            mode_bits,
            error,
        }
    }

    /// One channel's state for the `set`/`release` command output
    /// (same registers as `read_snapshot`, single channel only).
    pub fn read_channel(&self, index: usize) -> Result<ChannelState, PawnError> {
        let rpm_register = FAN_RPM_REGISTERS[index];
        let rpm_high = self.ec_read_byte(rpm_register)?;
        let rpm_low = self.ec_read_byte(rpm_register + 1)?;
        let pwm = self.ec_read_byte(FAN_PWM_OUT_FIRST + index as u16)?;
        let mode_bits = self.ec_read_byte(FAN_CONTROL_MODE_REGISTER)?;
        Ok(ChannelState {
            rpm: Some(rpm_from_bytes(rpm_high, rpm_low)),
            pwm_out: Some(pwm),
            manual: Some(mode_bit_is_set(mode_bits, index)),
        })
    }

    /// EC-space byte write — direct port of `Nct677X.WriteByte`
    /// (`Nct677X.cs:1154-1188`, NCT668x branch `:1167-1187`): the same
    /// page/index protocol as `ec_read_byte`, but writing the data port.
    fn ec_write_byte(&self, address: u16, value: u8) -> Result<(), PawnError> {
        let page = (address >> 8) as u8;
        let index = (address & 0xFF) as u8;
        let page_port = self.base + EC_SPACE_PAGE_REGISTER_OFFSET;
        let index_port = self.base + EC_SPACE_INDEX_REGISTER_OFFSET;
        let data_port = self.base + EC_SPACE_DATA_REGISTER_OFFSET;

        // Same busy-wait as the read path (`Nct677X.cs:1169-1180`).
        let start = Instant::now();
        let mut current;
        loop {
            current = self.port.read_io_port(page_port)?;
            if current == EC_SPACE_PAGE_SELECT || start.elapsed() >= EC_BUSY_TIMEOUT {
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }
        if current != EC_SPACE_PAGE_SELECT {
            self.port.write_io_port(page_port, EC_SPACE_PAGE_SELECT)?; // :1180-1183
        }
        self.port.write_io_port(page_port, page)?; // :1184
        self.port.write_io_port(index_port, index)?; // :1185
        self.port.write_io_port(data_port, value)?; // :1186
        self.port.write_io_port(page_port, EC_SPACE_PAGE_SELECT)?; // :1187
        Ok(())
    }

    /// Nuvoton vendor gate for every write, port of `_isNuvotonVendor` /
    /// `IsNuvotonVendor` (`Nct677X.cs:277`, `:1190-1211`).
    ///
    /// How the C# checks it: for the NCT668x family — NCT6683D, NCT6686D,
    /// NCT6687D, NCT6687DR and NCT6701D (`:1195-1201`) — `IsNuvotonVendor`
    /// returns `true` **by family membership without reading any register**
    /// (`:1210`), because the constructor never assigns vendor-ID registers
    /// for that family (`:206-213`). For every other chip it reads
    /// `(ReadByte(VENDOR_ID_HIGH_REGISTER) << 8) | ReadByte(VENDOR_ID_LOW_REGISTER)`
    /// and compares against `NUVOTON_VENDOR_ID = 23715 = 0x5CA3` (`:108`,
    /// `:1208`; registers 32847/0x804F and 79/0x004F, `:254-255`). This struct
    /// only ever wraps a chip that detection accepted as NCT6687D, so the
    /// family branch always applies — exactly as in the C#.
    // TODO(verify): Nct677X.cs defines no readable vendor register for the
    // 668x family, so the gate cannot be strengthened beyond the detected
    // chip ID without inventing an address.
    pub fn is_nuvoton_vendor(&self) -> bool {
        true
    }

    /// `SaveDefaultFanControl` (`Nct677X.cs:1300-1329`, NCT6687D branch
    /// `:1321-1327`): read the channel's mode bit and PWM command register
    /// before the first write. Returns `(was_manual, initial_pwm_command)`.
    /// The caller keeps the values (LHM stores them in `_initialFanControlMode`
    /// / `_initialFanPwmCommand` and sets `_restoreDefaultFanControlRequired`).
    pub fn save_default_fan_control(&self, index: usize) -> Result<(bool, u8), PawnError> {
        let mode = self.ec_read_byte(FAN_CONTROL_MODE_REGISTER)?; // :1323
        let was_manual = mode_bit_is_set(mode, index); // :1324-1325
        let pwm_command = self.ec_read_byte(FAN_PWM_COMMAND_FIRST + index as u16)?; // :1327
        Ok((was_manual, pwm_command))
    }

    /// `SetControl` for NCT6687D (`Nct677X.cs:681-740`, final `else` branch
    /// `:722-733`). The save step (`:697`) is a separate method here so the
    /// caller can register the restore even when the sequence below fails
    /// halfway. Caller must hold the ISA bus mutex (`:691`).
    pub fn set_control_manual(&self, index: usize, value: u8) -> Result<(), WriteError> {
        if !self.is_nuvoton_vendor() {
            return Err(WriteError::NotNuvotonVendor); // :683-686
        }
        self.ec_write_byte(FAN_PWM_REQUEST_REGISTER, FAN_PWM_REQUEST_START)?; // :724 2561 = 128
        thread::sleep(REQUEST_HANDSHAKE_DELAY); // :725 50 ms
        let mode = self.ec_read_byte(FAN_CONTROL_MODE_REGISTER)?; // :726
        self.ec_write_byte(FAN_CONTROL_MODE_REGISTER, mode_bit_set(mode, index))?; // :727-729
        self.ec_write_byte(FAN_PWM_COMMAND_FIRST + index as u16, value)?; // :730 2600+idx
        self.ec_write_byte(FAN_PWM_REQUEST_REGISTER, FAN_PWM_REQUEST_COMPLETE)?; // :731 2561 = 64
        thread::sleep(REQUEST_HANDSHAKE_DELAY); // :732 50 ms
        Ok(())
    }

    /// `RestoreDefaultFanControl` for NCT6687D (`Nct677X.cs:1331-1375`, final
    /// `else` branch `:1362-1373`) with **one deliberate deviation**: the port
    /// always restores to BIOS auto. The C# writes
    /// `(mode & ~bit) | _initialFanControlMode[index]` (`:1366`), which would
    /// keep a header stuck in manual when Fan Control left it that way — the
    /// exact problem phase 2 fixes on this machine.
    pub fn restore_default_fan_control(
        &self,
        index: usize,
        saved_pwm_command: u8,
    ) -> Result<(), WriteError> {
        let mode = self.ec_read_byte(FAN_CONTROL_MODE_REGISTER)?; // :1364
        // DEVIATION from `:1366`: always clear the channel bit (BIOS auto)
        // instead of `| _initialFanControlMode[index]`.
        self.ec_write_byte(FAN_CONTROL_MODE_REGISTER, mode_bit_clear(mode, index))?; // :1367
        self.ec_write_byte(FAN_PWM_REQUEST_REGISTER, FAN_PWM_REQUEST_START)?; // :1368 2561 = 128
        thread::sleep(REQUEST_HANDSHAKE_DELAY); // :1369 50 ms
        self.ec_write_byte(FAN_PWM_COMMAND_FIRST + index as u16, saved_pwm_command)?; // :1370
        self.ec_write_byte(FAN_PWM_REQUEST_REGISTER, FAN_PWM_REQUEST_COMPLETE)?; // :1371 2561 = 64
        thread::sleep(REQUEST_HANDSHAKE_DELAY); // :1372 50 ms
        Ok(())
    }

    /// Hand a channel back to the BIOS: if its mode bit is set, clear it and
    /// run the request handshake writing the *current* PWM command value
    /// back. Returns whether the channel was manual (and got switched).
    /// Built from the `:1362-1373` sequence with the saved value replaced by
    /// the value read just before the switch.
    pub fn release_to_auto(&self, index: usize) -> Result<bool, WriteError> {
        if !self.is_nuvoton_vendor() {
            return Err(WriteError::NotNuvotonVendor);
        }
        let mode = self.ec_read_byte(FAN_CONTROL_MODE_REGISTER)?; // :1364
        if !mode_bit_is_set(mode, index) {
            return Ok(false); // already BIOS auto; nothing to write
        }
        let current_pwm_command =
            self.ec_read_byte(FAN_PWM_COMMAND_FIRST + index as u16)?; // current value
        self.ec_write_byte(FAN_CONTROL_MODE_REGISTER, mode_bit_clear(mode, index))?; // :1367
        self.ec_write_byte(FAN_PWM_REQUEST_REGISTER, FAN_PWM_REQUEST_START)?; // :1368
        thread::sleep(REQUEST_HANDSHAKE_DELAY); // :1369
        self.ec_write_byte(FAN_PWM_COMMAND_FIRST + index as u16, current_pwm_command)?; // :1370
        self.ec_write_byte(FAN_PWM_REQUEST_REGISTER, FAN_PWM_REQUEST_COMPLETE)?; // :1371
        thread::sleep(REQUEST_HANDSHAKE_DELAY); // :1372
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rpm_direct_decode() {
        assert_eq!(rpm_from_bytes(0x04, 0x60), 1120);
        assert_eq!(rpm_from_bytes(0x03, 0x5D), 861);
        assert_eq!(rpm_from_bytes(0x00, 0x00), 0);
        // The direct path applies no filtering (`Nct677X.cs:993`).
        assert_eq!(rpm_from_bytes(0xFF, 0xFF), 65535);
    }

    #[test]
    fn mode_decode_matches_write_path_semantics() {
        assert_eq!(decode_mode(0b0000_0000, 0), FanMode::Auto);
        assert_eq!(decode_mode(0b0000_0101, 0), FanMode::Manual);
        assert_eq!(decode_mode(0b0000_0101, 1), FanMode::Auto);
        assert_eq!(decode_mode(0b0000_0101, 2), FanMode::Manual);
        assert_eq!(decode_mode(0b1000_0000, 7), FanMode::Manual);
        assert_eq!(decode_mode(0b1000_0000, 6), FanMode::Auto);
    }

    #[test]
    fn mode_bit_math_matches_nct677x_cs() {
        // SetControl: b2 |= (1 << index) (:727-728).
        assert_eq!(mode_bit_set(0b0000_0000, 0), 0b0000_0001);
        assert_eq!(mode_bit_set(0b0000_0001, 0), 0b0000_0001); // idempotent
        assert_eq!(mode_bit_set(0b0000_0000, 7), 0b1000_0000);
        assert_eq!(mode_bit_set(0b0101_0101, 2), 0b0101_0101);
        // Restore: mode & ~(1 << index) (:1365-1366, minus the initial-or).
        assert_eq!(mode_bit_clear(0b0000_0001, 0), 0b0000_0000);
        assert_eq!(mode_bit_clear(0b1111_1111, 3), 0b1111_0111);
        assert_eq!(mode_bit_clear(0b0000_0000, 5), 0b0000_0000); // idempotent
        // set + clear round trip.
        for index in 0..8 {
            assert_eq!(mode_bit_clear(mode_bit_set(0, index), index), 0);
            assert!(mode_bit_is_set(mode_bit_set(0b1000_0000, index), index));
        }
    }

    #[test]
    fn pwm_percent_conversion() {
        assert_eq!(pwm_percent(0), 0.0);
        assert_eq!(pwm_percent(255), 100.0);
        assert!((pwm_percent(128) - 50.196_078).abs() < 1e-5);
        assert_eq!(format!("{:.1}", pwm_percent(90)), "35.3");
        assert_eq!(format!("{:.1}", pwm_percent(255)), "100.0");
    }

    #[test]
    fn register_map_matches_nct677x_cs() {
        // RPM high-byte registers for channels 0-7 (Nct677X.cs:605-609).
        assert_eq!(FAN_RPM_REGISTERS, [320, 322, 324, 326, 328, 330, 332, 334]);
        // PWM out base + 8 channels (Nct677X.cs:209).
        assert_eq!(FAN_PWM_OUT_FIRST, 352);
        // Shared mode register (Nct677X.cs:211).
        assert_eq!(FAN_CONTROL_MODE_REGISTER, 2560);
        // PWM command base + 8 channels (Nct677X.cs:210).
        assert_eq!(FAN_PWM_COMMAND_FIRST, 2600);
        // Shared PWM request register (Nct677X.cs:212).
        assert_eq!(FAN_PWM_REQUEST_REGISTER, 2561);
        // Request handshake values (Nct677X.cs:724/731, :1368/1371).
        assert_eq!(FAN_PWM_REQUEST_START, 128);
        assert_eq!(FAN_PWM_REQUEST_COMPLETE, 64);
        // EC port offsets (Nct677X.cs:100-106).
        assert_eq!(EC_SPACE_PAGE_REGISTER_OFFSET, 4);
        assert_eq!(EC_SPACE_INDEX_REGISTER_OFFSET, 5);
        assert_eq!(EC_SPACE_DATA_REGISTER_OFFSET, 6);
        assert_eq!(EC_SPACE_PAGE_SELECT, 0xFF);
    }
}
