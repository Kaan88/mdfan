//! Super I/O detection through the LpcIO PawnIO module.
//!
//! Ported from `reference/lhm/Lpc_LpcIO_detection.cs` (`DetectWinbondFintek`),
//! `reference/lhm/LpcPort.cs` and `reference/lhm/PawnIo_LpcIo.cs` (the
//! `ioctl_*` argument orders).

use std::thread;
use std::time::Duration;

use crate::pawnio::{LPC_IO_BIN, PawnDll, PawnError, PawnModule};

/// Config register ports 0x2E and 0x4E (`Lpc_LpcIO_detection.cs:46`).
pub const REGISTER_PORTS: [u16; 2] = [0x2E, 0x4E];
/// Config value ports 0x2F and 0x4F (`Lpc_LpcIO_detection.cs:48`).
pub const VALUE_PORTS: [u16; 2] = [0x2F, 0x4F];

const CHIP_ID_REGISTER: u8 = 0x20; // 32, Lpc_LpcIO_detection.cs:20
const CHIP_REVISION_REGISTER: u8 = 0x21; // 33, Lpc_LpcIO_detection.cs:22
const BASE_ADDRESS_REGISTER: u8 = 0x60; // 96, Lpc_LpcIO_detection.cs:16
const DEVICE_SELECT_REGISTER: u8 = 0x07; // 7, LpcPort.cs:11
const WINBOND_NUVOTON_HARDWARE_MONITOR_LDN: u8 = 0x0B; // 11, Lpc_LpcIO_detection.cs:38
const ENTER_KEY: u8 = 0x87; // 135, LpcPort.cs:70-71
const EXIT_KEY: u8 = 0xAA; // 170, LpcPort.cs:76

/// NCT6687D chip ID: high byte 0xD5 (213), low byte 0x92 (146)
/// (`Lpc_LpcIO_detection.cs:356-362`, `Chip.cs:59`: NCT6687D = 54674 = 0xD592).
pub const NCT6687D_CHIP_ID: u16 = 0xD592;

#[derive(Debug)]
pub enum DetectError {
    Io(PawnError),
    /// Something other than the NCT6687D answered: `(chip id, config register port)`.
    UnknownChips(Vec<(u16, u16)>),
    /// Neither config port returned a readable chip ID.
    NoChip,
    /// More than one NCT6687D answered; the PoC supports exactly one.
    MultipleChips,
    /// The two base-address reads disagreed (`Lpc_LpcIO_detection.cs:436-445`).
    AddressVerification { register_port: u16 },
    /// The base address failed the sanity check (`:450-460`, `:657-664`).
    InvalidBase { address: u16, register_port: u16 },
}

impl std::fmt::Display for DetectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DetectError::Io(e) => write!(f, "Super I/O detection failed: {e}"),
            DetectError::UnknownChips(chips) => {
                writeln!(f, "Unsupported Super I/O chip detected:")?;
                for (id, port) in chips {
                    writeln!(f, "  chip ID 0x{id:04X} at config port 0x{port:02X}")?;
                }
                write!(f, "fanctl-poc only supports the NCT6687D")
            }
            DetectError::NoChip => {
                write!(f, "no Super I/O chip answered at config ports 0x2E/0x4E")
            }
            DetectError::MultipleChips => {
                write!(f, "more than one NCT6687D found; this PoC supports exactly one")
            }
            DetectError::AddressVerification { register_port } => write!(
                f,
                "base address verification failed at config port 0x{register_port:02X}"
            ),
            DetectError::InvalidBase {
                address,
                register_port,
            } => write!(
                f,
                "invalid hardware monitor base address 0x{address:04X} at config port 0x{register_port:02X}"
            ),
        }
    }
}

impl std::error::Error for DetectError {}

/// One detected Super I/O chip.
pub struct DetectedChip {
    pub chip_id: u16,
    pub revision: u8,
    pub base_address: u16,
    pub register_port: u16,
    pub value_port: u16,
}

/// Port-level access to one Super I/O config port pair over the LpcIO module
/// (`reference/lhm/LpcPort.cs`, `PawnIo_LpcIo.cs`).
pub struct LpcPort<'a> {
    module: &'a PawnModule<'a>,
    register_port: u16,
    value_port: u16,
}

impl<'a> LpcPort<'a> {
    /// Selects the module slot matching the config port pair
    /// (`LpcPort.cs:24`: slot 0 for 0x2E, slot 1 for 0x4E).
    pub fn new(
        module: &'a PawnModule<'a>,
        register_port: u16,
        value_port: u16,
    ) -> Result<Self, PawnError> {
        let slot = u64::from(register_port != 0x2E);
        module.execute("ioctl_select_slot", &[slot], 0)?;
        Ok(Self {
            module,
            register_port,
            value_port,
        })
    }

    /// Wrap a module whose slot was already selected and whose BARs were already
    /// found during detection. Deliberately does not call `ioctl_select_slot`,
    /// which resets the port ranges the LpcIO module allows `ioctl_pio_*` on.
    pub fn attach(module: &'a PawnModule<'a>, register_port: u16, value_port: u16) -> Self {
        Self {
            module,
            register_port,
            value_port,
        }
    }

    pub fn register_port(&self) -> u16 {
        self.register_port
    }

    pub fn value_port(&self) -> u16 {
        self.value_port
    }

    /// `ioctl_pio_inb` (`PawnIo_LpcIo.cs:24-28`): input = port, output = byte.
    pub fn read_io_port(&self, port: u16) -> Result<u8, PawnError> {
        Ok(self
            .module
            .execute_single("ioctl_pio_inb", &[u64::from(port)])? as u8)
    }

    /// `ioctl_pio_outb` (`PawnIo_LpcIo.cs:30-35`): inputs = port, value.
    pub fn write_io_port(&self, port: u16, value: u8) -> Result<(), PawnError> {
        self.module
            .execute("ioctl_pio_outb", &[u64::from(port), u64::from(value)], 0)?;
        Ok(())
    }

    /// `ioctl_superio_inb` (`PawnIo_LpcIo.cs:37-41`): input = config register.
    pub fn read_byte(&self, register: u8) -> Result<u8, PawnError> {
        Ok(self
            .module
            .execute_single("ioctl_superio_inb", &[u64::from(register)])? as u8)
    }

    /// `ioctl_superio_outb` (`PawnIo_LpcIo.cs:49-54`): inputs = config register, value.
    pub fn write_byte(&self, register: u8, value: u8) -> Result<(), PawnError> {
        self.module
            .execute("ioctl_superio_outb", &[u64::from(register), u64::from(value)], 0)?;
        Ok(())
    }

    /// `ioctl_superio_inw` (`PawnIo_LpcIo.cs:43-47`): input = config register.
    pub fn read_word(&self, register: u8) -> Result<u16, PawnError> {
        Ok(self
            .module
            .execute_single("ioctl_superio_inw", &[u64::from(register)])? as u16)
    }

    /// `ioctl_find_bars` (`PawnIo_LpcIo.cs:19-22`), called once per port before
    /// selecting the logical device (`Lpc_LpcIO_detection.cs:389`).
    fn find_bars(&self) -> Result<(), PawnError> {
        self.module.execute("ioctl_find_bars", &[], 0)?;
        Ok(())
    }

    /// `WinbondNuvotonFintekEnter` (`LpcPort.cs:68-72`).
    fn enter_config(&self) -> Result<(), PawnError> {
        self.write_io_port(self.register_port, ENTER_KEY)?;
        self.write_io_port(self.register_port, ENTER_KEY)?;
        Ok(())
    }

    /// `WinbondNuvotonFintekExit` (`LpcPort.cs:74-77`).
    fn exit_config(&self) -> Result<(), PawnError> {
        self.write_io_port(self.register_port, EXIT_KEY)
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
pub fn detect_nct6687d(dll: &PawnDll) -> Result<(DetectedChip, PawnModule<'_>), DetectError> {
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
                    return Err(DetectError::MultipleChips);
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

fn probe_port(port: &LpcPort) -> Result<ProbeResult, DetectError> {
    port.enter_config().map_err(DetectError::Io)?;
    let id_high = port.read_byte(CHIP_ID_REGISTER).map_err(DetectError::Io)?;
    let id_low = port
        .read_byte(CHIP_REVISION_REGISTER)
        .map_err(DetectError::Io)?;

    // LHM distinguishes NCT6687D from NCT6687DR by motherboard model (MSI
    // B840/B850/B860/X870/Z890 → DR, `Lpc_LpcIO_detection.cs:356-362`). This
    // machine is an MSI MPG Z790 CARBON WIFI (PLAN.md), so 0xD5/0x92 is accepted
    // as NCT6687D.
    if id_high == 0xD5 && id_low == 0x92 {
        return select_and_read_base(port, id_low).map(ProbeResult::Chip);
    }

    // `Lpc_LpcIO_detection.cs:380-388`: leave config mode only when an actual
    // chip answered (and report it); a silent port is left untouched.
    if id_high != 0 && id_high != 0xFF {
        port.exit_config().map_err(DetectError::Io)?;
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
    port.exit_config().map_err(DetectError::Io)?; // :435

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
