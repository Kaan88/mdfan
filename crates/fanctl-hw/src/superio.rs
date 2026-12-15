//! Super I/O detection through the LpcIO PawnIO module.
//!
//! Ported from `reference/lhm/Lpc_LpcIO_detection.cs` (`DetectWinbondFintek`),
//! `reference/lhm/LpcPort.cs` and `reference/lhm/PawnIo_LpcIo.cs` (the
//! `ioctl_*` argument orders).

use crate::pawnio::{PawnError, PawnModule};

/// Config register ports 0x2E and 0x4E (`Lpc_LpcIO_detection.cs:46`).
pub const REGISTER_PORTS: [u16; 2] = [0x2E, 0x4E];
/// Config value ports 0x2F and 0x4F (`Lpc_LpcIO_detection.cs:48`).
pub const VALUE_PORTS: [u16; 2] = [0x2F, 0x4F];

const ENTER_KEY: u8 = 0x87; // 135, LpcPort.cs:70-71
const EXIT_KEY: u8 = 0xAA; // 170, LpcPort.cs:76

#[derive(Debug)]
pub enum DetectError {
    Io(PawnError),
    /// A chip without a matching driver answered: `(chip id, config register port)`.
    UnknownChips(Vec<(u16, u16)>),
    /// Neither config port returned a readable chip ID.
    NoChip,
    InvalidMonitor(&'static str),
    /// More than one chip matched a single-chip driver.
    MultipleChips(&'static str),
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
                write!(f, "no registered driver matched")
            }
            DetectError::InvalidMonitor(reason) => write!(f, "invalid hardware monitor: {reason}"),
            DetectError::NoChip => {
                write!(f, "no Super I/O chip answered at config ports 0x2E/0x4E")
            }
            DetectError::MultipleChips(chip) => {
                write!(f, "more than one {chip} found; the driver supports exactly one")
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
        module.execute(c"ioctl_select_slot", &[slot], &mut [])?;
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
            .execute_single(c"ioctl_pio_inb", &[u64::from(port)])? as u8)
    }

    /// `ioctl_pio_outb` (`PawnIo_LpcIo.cs:30-35`): inputs = port, value.
    pub fn write_io_port(&self, port: u16, value: u8) -> Result<(), PawnError> {
        self.module
            .execute(c"ioctl_pio_outb", &[u64::from(port), u64::from(value)], &mut [])?;
        Ok(())
    }

    /// `ioctl_superio_inb` (`PawnIo_LpcIo.cs:37-41`): input = config register.
    pub fn read_byte(&self, register: u8) -> Result<u8, PawnError> {
        Ok(self
            .module
            .execute_single(c"ioctl_superio_inb", &[u64::from(register)])? as u8)
    }

    /// `ioctl_superio_outb` (`PawnIo_LpcIo.cs:49-54`): inputs = config register, value.
    pub fn write_byte(&self, register: u8, value: u8) -> Result<(), PawnError> {
        self.module
            .execute(c"ioctl_superio_outb", &[u64::from(register), u64::from(value)], &mut [])?;
        Ok(())
    }

    /// `ioctl_superio_inw` (`PawnIo_LpcIo.cs:43-47`): input = config register.
    pub fn read_word(&self, register: u8) -> Result<u16, PawnError> {
        Ok(self
            .module
            .execute_single(c"ioctl_superio_inw", &[u64::from(register)])? as u16)
    }

    /// `ioctl_find_bars` (`PawnIo_LpcIo.cs:19-22`), called once per port before
    /// selecting the logical device (`Lpc_LpcIO_detection.cs:389`).
    pub(crate) fn find_bars(&self) -> Result<(), PawnError> {
        self.module.execute(c"ioctl_find_bars", &[], &mut [])?;
        Ok(())
    }

    /// `WinbondNuvotonFintekEnter` (`LpcPort.cs:68-72`).
    pub(crate) fn enter_config(&self) -> Result<(), PawnError> {
        self.write_io_port(self.register_port, ENTER_KEY)?;
        self.write_io_port(self.register_port, ENTER_KEY)?;
        Ok(())
    }

    /// `WinbondNuvotonFintekExit` (`LpcPort.cs:74-77`).
    pub(crate) fn exit_config(&self) -> Result<(), PawnError> {
        self.write_io_port(self.register_port, EXIT_KEY)
    }
}
