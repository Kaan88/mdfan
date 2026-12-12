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

use crate::chip::{ChannelReading, Chip, SavedChannel, Snapshot};
use crate::pawnio::{LPC_IO_BIN, PawnDll, PawnError, PawnModule};
use crate::superio::{DetectError, DetectedChip, LpcPort, REGISTER_PORTS, VALUE_PORTS};

const CHIP_ID_REGISTER: u8 = 0x20; // 32, Lpc_LpcIO_detection.cs:20
const CHIP_REVISION_REGISTER: u8 = 0x21; // 33, Lpc_LpcIO_detection.cs:22
const BASE_ADDRESS_REGISTER: u8 = 0x60; // 96, Lpc_LpcIO_detection.cs:16
const DEVICE_SELECT_REGISTER: u8 = 0x07; // 7, LpcPort.cs:11
const WINBOND_NUVOTON_HARDWARE_MONITOR_LDN: u8 = 0x0B; // 11, Lpc_LpcIO_detection.cs:38
/// NCT6687D chip ID: high byte 0xD5 (213), low byte 0x92 (146)
/// (`Lpc_LpcIO_detection.cs:356-362`, `Chip.cs:59`: NCT6687D = 54674 = 0xD592).
const NCT6687D_CHIP_ID: u16 = 0xD592;

const FAN_CHANNELS: usize = 8;

// --- EC-space port offsets from the HWM base address (Nct677X.cs:94-107) ---
const EC_SPACE_PAGE_REGISTER_OFFSET: u16 = 4; // :100
const EC_SPACE_INDEX_REGISTER_OFFSET: u16 = 5; // :102
const EC_SPACE_DATA_REGISTER_OFFSET: u16 = 6; // :104
/// `EC_SPACE_PAGE_SELECT` (`Nct677X.cs:106`).
const EC_SPACE_PAGE_SELECT: u8 = 0xFF;
/// Busy-wait budget for the page register (`Nct677X.cs:1137`).
const EC_BUSY_TIMEOUT: Duration = Duration::from_millis(500);
/// Total time one telemetry snapshot may spend waiting for a busy EC. Each of its 25 byte reads
/// could otherwise wait the full 500 ms on the engine's message thread, delaying hand-back,
/// suspend and stop. Writes and hand-back keep LHM's per-byte wait.
pub const SNAPSHOT_BUDGET: Duration = Duration::from_millis(250);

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

struct Registers<'a> {
    port: LpcPort<'a>,
    base: u16,
}

impl<'a> Registers<'a> {
    pub fn new(port: LpcPort<'a>, base_address: u16) -> Self {
        Self {
            port,
            base: base_address,
        }
    }

    /// EC-space byte read — direct port of `Nct677X.ReadByte`
    /// (`Nct677X.cs:1118-1152`, NCT668x branch).
    fn ec_read_byte(&self, address: u16) -> Result<u8, PawnError> {
        Ok(self.ec_read_byte_by(address, None)?.expect("no deadline"))
    }

    /// [`Self::ec_read_byte`] that gives up, touching no port, when the EC is still busy at
    /// `deadline` (`Ok(None)`). LHM's 500 ms wait still applies within it.
    fn ec_read_byte_by(&self, address: u16, deadline: Option<Instant>) -> Result<Option<u8>, PawnError> {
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
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return Ok(None);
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
        Ok(Some(value))
    }

    /// RPM for one channel (`Nct677X.cs:985-994`).
    fn fan_rpm(&self, index: usize, deadline: Instant) -> Result<Option<u16>, PawnError> {
        let register = FAN_RPM_REGISTERS[index];
        let Some(high) = self.ec_read_byte_by(register, Some(deadline))? else { return Ok(None) };
        let Some(low) = self.ec_read_byte_by(register + 1, Some(deadline))? else { return Ok(None) };
        Ok(Some(rpm_from_bytes(high, low)))
    }

    /// Current PWM output value for one control channel
    /// (`Nct677X.cs:1007`, register `FAN_PWM_OUT_REG[index]`).
    fn pwm_out(&self, index: usize, deadline: Instant) -> Result<Option<u8>, PawnError> {
        self.ec_read_byte_by(FAN_PWM_OUT_FIRST + index as u16, Some(deadline))
    }

    /// Read every channel's RPM, PWM and the shared mode register. Callers must
    /// hold the ISA bus mutex around this batch, exactly like
    /// `Nct677X.Update` (`Nct677X.cs:742-744`).
    pub fn read_snapshot(&self) -> Snapshot {
        self.read_snapshot_within(SNAPSHOT_BUDGET)
    }

    /// The mode register first (ownership), then RPM and PWM, which are dropped once `budget`
    /// is spent waiting for a busy EC.
    fn read_snapshot_within(&self, budget: Duration) -> Snapshot {
        let deadline = Instant::now() + budget;
        let mut error: Option<String> = None;
        let expired = "the EC stayed busy past the snapshot deadline";

        let mut mode_bits = None;
        match self.ec_read_byte_by(FAN_CONTROL_MODE_REGISTER, Some(deadline)) {
            Ok(Some(bits)) => mode_bits = Some(bits),
            Ok(None) => error = Some(format!("mode register: {expired}")),
            Err(e) => error = Some(format!("mode register: {e}")),
        }

        let mut rpm = [None; FAN_CHANNELS];
        for (index, slot) in rpm.iter_mut().enumerate() {
            if Instant::now() >= deadline {
                error.get_or_insert_with(|| format!("fan {index} rpm: {expired}"));
                break;
            }
            match self.fan_rpm(index, deadline) {
                Ok(value) => *slot = value,
                Err(e) if error.is_none() => error = Some(format!("fan {index} rpm: {e}")),
                Err(_) => {}
            }
        }

        let mut pwm = [None; FAN_CHANNELS];
        for (index, slot) in pwm.iter_mut().enumerate() {
            if Instant::now() >= deadline {
                error.get_or_insert_with(|| format!("fan {index} pwm: {expired}"));
                break;
            }
            match self.pwm_out(index, deadline) {
                Ok(value) => *slot = value,
                Err(e) if error.is_none() => error = Some(format!("fan {index} pwm: {e}")),
                Err(_) => {}
            }
        }

        let mut snapshot = Snapshot { error, ..Snapshot::default() };
        for index in 0..FAN_CHANNELS {
            snapshot.channels[index] = ChannelReading {
                rpm: rpm[index],
                pwm_out: pwm[index],
                manual: mode_bits.map(|bits| mode_bit_is_set(bits, index)),
            };
        }
        snapshot
    }

    /// One channel's state for the `set`/`release` command output
    /// (same registers as `read_snapshot`, single channel only).
    pub fn read_channel(&self, index: usize) -> Result<ChannelReading, PawnError> {
        let rpm_register = FAN_RPM_REGISTERS[index];
        let rpm_high = self.ec_read_byte(rpm_register)?;
        let rpm_low = self.ec_read_byte(rpm_register + 1)?;
        let pwm = self.ec_read_byte(FAN_PWM_OUT_FIRST + index as u16)?;
        let mode_bits = self.ec_read_byte(FAN_CONTROL_MODE_REGISTER)?;
        Ok(ChannelReading {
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
        self.request_pwm(|| {
            let mode = self.ec_read_byte(FAN_CONTROL_MODE_REGISTER)?; // :726
            self.ec_write_byte(FAN_CONTROL_MODE_REGISTER, mode_bit_set(mode, index))?; // :727-729
            self.ec_write_byte(FAN_PWM_COMMAND_FIRST + index as u16, value)?; // :730 2600+idx
            Ok(())
        })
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
        self.request_pwm(|| Ok(self.ec_write_byte(FAN_PWM_COMMAND_FIRST + index as u16, saved_pwm_command)?))
    }

    fn request_pwm(&self, write: impl FnOnce() -> Result<(), WriteError>) -> Result<(), WriteError> {
        finish_transaction(|| {
            self.ec_write_byte(FAN_PWM_REQUEST_REGISTER, FAN_PWM_REQUEST_START)?;
            thread::sleep(REQUEST_HANDSHAKE_DELAY);
            write()
        }, || {
            self.ec_write_byte(FAN_PWM_REQUEST_REGISTER, FAN_PWM_REQUEST_COMPLETE)?;
            thread::sleep(REQUEST_HANDSHAKE_DELAY);
            Ok(())
        })
    }

    /// Hand a channel back to the BIOS: if its mode bit is set, clear it, then
    /// run the request handshake writing the *current* PWM command value
    /// back. Returns whether the channel was manual (and got switched).
    /// Built from the `:1362-1373` sequence with the saved value replaced by
    /// the value read just before the switch. A `recorded` header gets the
    /// request handshake even when its bit already reads clear, because an
    /// earlier attempt may have cleared it and failed before COMPLETE.
    pub fn release_to_auto(&self, index: usize, recorded: bool) -> Result<bool, WriteError> {
        if !self.is_nuvoton_vendor() {
            return Err(WriteError::NotNuvotonVendor);
        }
        let mode = self.ec_read_byte(FAN_CONTROL_MODE_REGISTER)?; // :1364
        let manual = mode_bit_is_set(mode, index);
        if !manual && !recorded {
            return Ok(false); // already BIOS auto and never taken; nothing to write
        }
        let current_pwm_command =
            self.ec_read_byte(FAN_PWM_COMMAND_FIRST + index as u16)?; // current value
        if manual {
            self.ec_write_byte(FAN_CONTROL_MODE_REGISTER, mode_bit_clear(mode, index))?; // :1367
        }
        // START, the command and COMPLETE (:1368-1372) through the shared helper: a failed
        // command write still completes the request, and the error reaches the caller.
        self.request_pwm(|| Ok(self.ec_write_byte(FAN_PWM_COMMAND_FIRST + index as u16, current_pwm_command)?))?;
        Ok(manual)
    }
}

pub struct Nct6687D<'dll> {
    module: PawnModule<'dll>,
    detected: DetectedChip,
}

struct SavedNct6687D {
    pwm_command: u8,
}

impl Nct6687D<'_> {
    fn registers(&self) -> Registers<'_> {
        let chip = &self.detected;
        Registers::new(LpcPort::attach(&self.module, chip.register_port, chip.value_port), chip.base_address)
    }
}

impl Chip for Nct6687D<'_> {
    fn detect(dll: &PawnDll) -> Result<Box<dyn Chip + '_>, DetectError> {
        let (detected, module) = detect_nct6687d(dll)?;
        Ok(Box::new(Nct6687D { module, detected }))
    }
    fn name(&self) -> &'static str { "NCT6687D" }
    fn channel_count(&self) -> usize { FAN_CHANNELS }

    fn details(&self) -> String {
        let chip = &self.detected;
        format!("{} (chip ID 0x{:04X}, revision 0x{:02X}) at 0x{:02X}/0x{:02X}, HWM base 0x{:04X}",
            self.name(), chip.chip_id, chip.revision, chip.register_port, chip.value_port, chip.base_address)
    }

    fn read_snapshot(&self) -> Snapshot {
        self.registers().read_snapshot()
    }

    fn read_channel(&self, channel: usize) -> Result<ChannelReading, String> {
        self.registers().read_channel(channel).map_err(|e| e.to_string())
    }

    fn save(&self, channel: usize) -> Result<SavedChannel, String> {
        let (_was_manual, pwm_command) = self.registers().save_default_fan_control(channel).map_err(|e| e.to_string())?;
        Ok(Box::new(SavedNct6687D { pwm_command }))
    }

    fn write(&self, channel: usize, raw: u8) -> Result<(), String> {
        self.registers().set_control_manual(channel, raw).map_err(|e| e.to_string())
    }

    fn restore(&self, channel: usize, saved: &dyn std::any::Any) -> Result<(), String> {
        let saved = saved.downcast_ref::<SavedNct6687D>().ok_or("invalid NCT6687D saved state")?;
        self.registers().restore_default_fan_control(channel, saved.pwm_command).map_err(|e| e.to_string())
    }

    fn release_to_auto(&self, channel: usize, recorded: bool) -> Result<bool, String> {
        self.registers().release_to_auto(channel, recorded).map_err(|e| e.to_string())
    }
}

enum ProbeResult {
    Nothing,
    Unknown(u16),
    Chip(DetectedChip),
}

/// Probe both config ports and accept only the NCT6687D.
///
/// LHM keeps scanning other chip families after a port returns nothing
/// (`Lpc_LpcIO_detection.cs:91-101`); this PoC only ports the Winbond/Nuvoton
/// path and only accepts NCT6687D, so any other readable chip ID is reported
/// as an error.
///
/// Each probed port gets its own LpcIO module handle, like LHM's `LpcPort`
/// constructor (`LpcPort.cs:19-24`: `new LpcIo()` then `SelectSlot`). The
/// LpcIO module only allows `ioctl_pio_*` inside the BARs that
/// `ioctl_find_bars` found for the selected slot, and selecting a slot resets
/// them. So the handle that detected the chip is returned, and all reads must
/// go through it via `LpcPort::attach`, without selecting the slot again.
fn detect_nct6687d(dll: &PawnDll) -> Result<(DetectedChip, PawnModule<'_>), DetectError> {
    let mut unknown: Vec<(u16, u16)> = Vec::new();
    let mut found: Option<(DetectedChip, PawnModule<'_>)> = None;
    for i in 0..REGISTER_PORTS.len() {
        let module = dll.open_module(LPC_IO_BIN).map_err(DetectError::Io)?;
        let result = {
            let port = LpcPort::new(&module, REGISTER_PORTS[i], VALUE_PORTS[i])
                .map_err(DetectError::Io)?;
            probe_port(&port)?
        };
        match result {
            ProbeResult::Nothing => {}
            ProbeResult::Unknown(id) => unknown.push((id, REGISTER_PORTS[i])),
            ProbeResult::Chip(chip) => {
                if found.is_some() {
                    return Err(DetectError::MultipleChips("NCT6687D"));
                }
                found = Some((chip, module));
            }
        }
    }
    match found {
        Some(found) => Ok(found),
        None if unknown.is_empty() => Err(DetectError::NoChip),
        None => Err(DetectError::UnknownChips(unknown)),
    }
}

/// Finish an entered transaction even if one of its intermediate operations failed.
fn finish_transaction<T, E>(body: impl FnOnce() -> Result<T, E>, finish: impl FnOnce() -> Result<(), E>) -> Result<T, E> {
    let result = body();
    let finished = finish();
    result.and_then(|value| finished.map(|()| value))
}

fn probe_port(port: &LpcPort) -> Result<ProbeResult, DetectError> {
    port.enter_config().map_err(DetectError::Io)?;
    let result = probe_entered_port(port);
    // `Lpc_LpcIO_detection.cs:380-388`: a silent port is left untouched. Exit config mode when a
    // chip answered, and also when a read failed midway, so a chip is never left in config mode.
    if matches!(result, Ok(ProbeResult::Nothing)) {
        return result;
    }
    let exited = port.exit_config().map_err(DetectError::Io);
    result.and_then(|value| exited.map(|()| value))
}

fn probe_entered_port(port: &LpcPort) -> Result<ProbeResult, DetectError> {
    let id_high = port.read_byte(CHIP_ID_REGISTER).map_err(DetectError::Io)?;
    let id_low = port
        .read_byte(CHIP_REVISION_REGISTER)
        .map_err(DetectError::Io)?;

    // LHM distinguishes NCT6687D from NCT6687DR by motherboard model (MSI
    // B840/B850/B860/X870/Z890 → DR, `Lpc_LpcIO_detection.cs:356-362`). This
    // board allowlist limits this driver to models known to use NCT6687D.
    if id_high == 0xD5 && id_low == 0x92 {
        return select_and_read_base(port, id_low).map(ProbeResult::Chip);
    }

    // Only report an unknown ID if an actual chip answered.
    if id_high != 0 && id_high != 0xFF {
        return Ok(ProbeResult::Unknown((u16::from(id_high) << 8) | u16::from(id_low)));
    }
    Ok(ProbeResult::Nothing)
}

/// Read the HWM base address from LDN 11
/// (`Lpc_LpcIO_detection.cs:389-460`, `LpcPort.cs:63-66`).
fn select_and_read_base(port: &LpcPort, revision: u8) -> Result<DetectedChip, DetectError> {
    port.find_bars().map_err(DetectError::Io)?; // :389
    port.write_byte(DEVICE_SELECT_REGISTER, WINBOND_NUVOTON_HARDWARE_MONITOR_LDN)
        .map_err(DetectError::Io)?; // :390 Select(11)
    let base_first = port
        .read_word(BASE_ADDRESS_REGISTER)
        .map_err(DetectError::Io)?; // :395
    thread::sleep(Duration::from_millis(1)); // :396
    let base_second = port
        .read_word(BASE_ADDRESS_REGISTER)
        .map_err(DetectError::Io)?; // :397
    // The Nuvoton IO-space lock disable (`:409-430`) does not apply to the
    // NCT6687D; its chip list stops at NCT6796DS.
    // The caller exits configuration mode after this read, including error returns.

    if base_first != base_second {
        return Err(DetectError::AddressVerification {
            register_port: port.register_port(),
        }); // :436-445
    }
    let mut base = base_first;
    if base & 0x7 == 0x5 {
        base &= 0xFFF8; // :446-449
    }
    if is_invalid_runtime_base(base) {
        return Err(DetectError::InvalidBase {
            address: base,
            register_port: port.register_port(),
        }); // :450-460
    }
    Ok(DetectedChip {
        chip_id: NCT6687D_CHIP_ID,
        revision,
        base_address: base,
        register_port: port.register_port(),
        value_port: port.value_port(),
    })
}

/// `Lpc_LpcIO_detection.cs:657-664`.
fn is_invalid_runtime_base(address: u16) -> bool {
    if address < 256 {
        return true;
    }
    address & 0xF007 != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_base_validation_matches_lhm() {
        assert!(is_invalid_runtime_base(0x0000));
        assert!(is_invalid_runtime_base(0x00FF));
        assert!(is_invalid_runtime_base(0x0A30 | 0x0007)); // low bits set
        assert!(is_invalid_runtime_base(0x0A30 | 0xF007));
        assert!(!is_invalid_runtime_base(0x0A30));
        assert!(!is_invalid_runtime_base(0x0290));
    }

    #[test]
    fn base_alignment_mask_matches_lhm() {
        // (base & 7) == 5 → clear the low three bits (:446-449).
        let base: u16 = 0x0A35;
        let base = if base & 0x7 == 0x5 { base & 0xFFF8 } else { base };
        assert_eq!(base, 0x0A30);
    }
}

/// Calibrate the daemon's fake-board budget using the actual snapshot and executor paths.
#[cfg(any(test, feature = "perf-fixture"))]
pub fn idle_snapshot_executor_calls() -> usize {
    crate::pawnio::count_idle_calls(|module| {
        let registers = Registers::new(LpcPort::attach(&module, 0x4e, 0x4f), 0xa20);
        let snap = registers.read_snapshot();
        assert!(snap.error.is_none());
        assert_eq!(snap.channels[7].rpm, Some(0xffff));
    })
}

#[cfg(test)]
mod register_tests {
    use super::*;
    use crate::chip::pwm_percent;

    #[test]
    fn idle_snapshot_budget() {
        assert_eq!(idle_snapshot_executor_calls(), 125, "25 EC bytes, five scalar port operations each");
    }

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

#[cfg(test)]
mod recovery_tests {
    use super::*;
    use crate::pawnio::{FakeEc, with_fake_ec};

    const BASE: u16 = 0xA20;

    fn release(ec: &mut FakeEc, index: usize) -> Result<bool, String> {
        release_with(ec, index, false)
    }

    fn release_with(ec: &mut FakeEc, index: usize, recorded: bool) -> Result<bool, String> {
        let mut result = None;
        with_fake_ec(ec, |module| {
            let registers = Registers::new(LpcPort::attach(&module, 0x4e, 0x4f), BASE);
            result = Some(registers.release_to_auto(index, recorded).map_err(|e| e.to_string()));
        });
        result.unwrap()
    }

    #[test]
    fn a_busy_ec_snapshot_gives_up_at_its_deadline_without_touching_the_ports() {
        let mut ec = FakeEc::new(BASE);
        ec.busy = true;
        let started = Instant::now();
        let mut snapshot = None;
        with_fake_ec(&mut ec, |module| {
            let registers = Registers::new(LpcPort::attach(&module, 0x4e, 0x4f), BASE);
            snapshot = Some(registers.read_snapshot());
        });
        let elapsed = started.elapsed();
        let snapshot = snapshot.unwrap();
        assert!(elapsed < Duration::from_secs(1), "{elapsed:?}: 25 reads at 500 ms each would take 12.5 s");
        assert!(snapshot.channels.iter().all(|c| c.manual.is_none() && c.rpm.is_none() && c.pwm_out.is_none()));
        assert!(snapshot.error.unwrap().contains("snapshot deadline"));
        assert!(ec.port_writes == 0, "no page reset of a busy EC");

        // Idle: the whole snapshot.
        let mut ec = FakeEc::new(BASE);
        ec.memory[usize::from(FAN_CONTROL_MODE_REGISTER)] = 0b10;
        with_fake_ec(&mut ec, |module| {
            let registers = Registers::new(LpcPort::attach(&module, 0x4e, 0x4f), BASE);
            let snapshot = registers.read_snapshot();
            assert!(snapshot.error.is_none());
            assert_eq!(snapshot.channels[1].manual, Some(true));
            assert_eq!(snapshot.channels[7].pwm_out, Some(0));
        });
    }

    #[test]
    fn recovery_release_keeps_the_register_order_and_completes_after_a_failed_command() {
        let mut ec = FakeEc::new(BASE);
        ec.memory[usize::from(FAN_CONTROL_MODE_REGISTER)] = 0b0000_0110;
        ec.memory[usize::from(FAN_PWM_COMMAND_FIRST) + 2] = 77;
        assert_eq!(release(&mut ec, 2), Ok(true));
        assert_eq!(ec.writes, [(2560, 0b0000_0010), (2561, 128), (2602, 77), (2561, 64)]);

        let mut ec = FakeEc::new(BASE);
        ec.memory[usize::from(FAN_CONTROL_MODE_REGISTER)] = 0b0000_0100;
        ec.memory[usize::from(FAN_PWM_COMMAND_FIRST) + 2] = 77;
        ec.fail_write_to = Some(2602);
        assert!(release(&mut ec, 2).is_err());
        // The mode bit already reads automatic, but the request was still completed.
        assert_eq!(ec.writes, [(2560, 0), (2561, 128), (2561, 64)]);

        let mut ec = FakeEc::new(BASE);
        assert_eq!(release(&mut ec, 2), Ok(false));
        assert!(ec.writes.is_empty());
    }

    #[test]
    fn a_recorded_header_in_automatic_mode_still_gets_a_completed_request() {
        // After a release that cleared the bit and then failed, the retry must not stop at
        // the clear bit: it runs START, the current command and COMPLETE again.
        let mut ec = FakeEc::new(BASE);
        ec.memory[usize::from(FAN_CONTROL_MODE_REGISTER)] = 0b0000_0001;
        ec.memory[usize::from(FAN_PWM_COMMAND_FIRST) + 2] = 77;
        assert_eq!(release_with(&mut ec, 2, true), Ok(false));
        assert_eq!(ec.writes, [(2561, 128), (2602, 77), (2561, 64)]);
        assert_eq!(ec.memory[usize::from(FAN_CONTROL_MODE_REGISTER)], 0b0000_0001, "other headers untouched");
        // A recorded manual header: the full sequence.
        let mut ec = FakeEc::new(BASE);
        ec.memory[usize::from(FAN_CONTROL_MODE_REGISTER)] = 0b0000_0100;
        assert_eq!(release_with(&mut ec, 2, true), Ok(true));
        assert_eq!(ec.writes, [(2560, 0), (2561, 128), (2602, 0), (2561, 64)]);
    }
}

#[cfg(test)]
#[test]
fn failed_register_read_still_finishes_the_transaction() {
    let mut exited = false;
    let result = finish_transaction(|| Err::<(), _>("read failed"), || { exited = true; Ok(()) });
    assert_eq!(result, Err("read failed"));
    assert!(exited);
    assert_eq!(finish_transaction(|| Ok(42), || Err("exit failed")), Err("exit failed"));
}
