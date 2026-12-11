//! Intel CPU package temperature via the IntelMSR PawnIO module.
//!
//! Ported from `reference/lhm/IntelMsr.cs` (`ReadMsr` via `ioctl_read_msr`) and
//! `reference/lhm/IntelCpu.cs` (`GetTjMaxFromMsr` :535-550, package temperature
//! :605-618).

use crate::cpu_temp::CpuTemperature;
use crate::pawnio::{INTEL_MSR_BIN, PawnDll, PawnError, PawnModule};

/// `IA32_TEMPERATURE_TARGET` (`IntelCpu.cs:540`, MSR 418 = 0x1A2).
pub const MSR_IA32_TEMPERATURE_TARGET: u32 = 0x1A2;
/// `IA32_PACKAGE_THERM_STATUS` (`IntelCpu.cs:607`, MSR 433 = 0x1B1).
pub const MSR_IA32_PACKAGE_THERM_STATUS: u32 = 0x1B1;

#[derive(Debug)]
pub enum MsrTempError {
    Io(PawnError),
    /// MSR 0x1B1 read succeeded but the valid bit (31) was clear
    /// (`IntelCpu.cs:607`).
    InvalidReadout,
}

impl std::fmt::Display for MsrTempError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MsrTempError::Io(e) => write!(f, "{e}"),
            MsrTempError::InvalidReadout => {
                write!(
                    f,
                    "MSR 0x{:X} readout not valid (valid bit clear)",
                    MSR_IA32_PACKAGE_THERM_STATUS
                )
            }
        }
    }
}

impl std::error::Error for MsrTempError {}

/// Package temperature reader over one loaded IntelMSR module.
pub struct IntelMsr<'a> {
    module: PawnModule<'a>,
}

impl<'a> IntelMsr<'a> {
    pub fn open(dll: &'a PawnDll) -> Result<Self, String> {
        let module = dll
            .open_module(INTEL_MSR_BIN)
            .map_err(|error| format!("the IntelMSR module could not be loaded: {error}"))?;
        Ok(Self { module })
    }

    /// One MSR read through the module (`IntelMsr.cs:11-25`): input = MSR index,
    /// output = the 64-bit MSR value.
    pub fn read_msr(&self, index: u32) -> Result<u64, PawnError> {
        self.module.execute_single(c"ioctl_read_msr", &[u64::from(index)])
    }

    /// CPU package temperature in °C: read TjMax (MSR 0x1A2) and the package
    /// thermal status (MSR 0x1B1), then [`package_temperature_from_raw`].
    fn read_temperature(&self) -> Result<f32, MsrTempError> {
        let tjmax_raw = self.read_msr(MSR_IA32_TEMPERATURE_TARGET).map_err(MsrTempError::Io)?;
        let therm_raw = self.read_msr(MSR_IA32_PACKAGE_THERM_STATUS).map_err(MsrTempError::Io)?;
        package_temperature_from_raw(tjmax_raw, therm_raw).ok_or(MsrTempError::InvalidReadout)
    }
}

impl CpuTemperature for IntelMsr<'_> {
    fn package_temperature(&self) -> Result<f32, String> {
        self.read_temperature().map_err(|error| error.to_string())
    }
}

/// TjMax in °C = bits 23:16 of MSR 0x1A2 (`IntelCpu.cs:542`).
pub fn tjmax_from_raw(raw: u64) -> f32 {
    ((raw >> 16) & 0xFF) as f32
}

/// Package temperature = TjMax − bits 22:16 of MSR 0x1B1, valid only when bit
/// 31 of EAX is set (`IntelCpu.cs:607-612`). `None` when the readout is invalid.
pub fn package_temperature_from_raw(tjmax_raw: u64, therm_raw: u64) -> Option<f32> {
    // Bit 31 of EAX = bit 31 of the 64-bit MSR value.
    if therm_raw & 0x8000_0000 == 0 {
        return None;
    }
    // (eax & 0x7F0000) >> 16 == bits 22:16 of the MSR value.
    let reading = (therm_raw >> 16) & 0x7F;
    Some(tjmax_from_raw(tjmax_raw) - reading as f32)
}

/// Count module calls for a successful package temperature without opening IntelMSR.
#[cfg(any(test, feature = "perf-fixture"))]
pub fn package_temperature_executor_calls() -> usize {
    crate::pawnio::count_idle_calls(|module| {
        assert!(IntelMsr { module }.package_temperature().is_ok());
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_temperature_budget() {
        assert_eq!(package_temperature_executor_calls(), 2);
    }

    #[test]
    fn tjmax_extraction() {
        assert_eq!(tjmax_from_raw(100 << 16), 100.0);
        assert_eq!(tjmax_from_raw(0x69 << 16), 105.0);
        // Bits outside 23:16 are ignored (bits 23:16 of 0x1164ABCD = 0x64).
        assert_eq!(tjmax_from_raw(0x1164_ABCD), 100.0);
    }

    #[test]
    fn package_temperature_math() {
        // TjMax 100 °C, readout 5 → 95 °C.
        assert_eq!(
            package_temperature_from_raw(100 << 16, 0x8000_0000 | (5 << 16)),
            Some(95.0)
        );
        // TjMax 105 °C (0x69), readout 70 → 35 °C; low bits below 22:16 ignored.
        assert_eq!(
            package_temperature_from_raw(105 << 16, 0x8000_0000 | (70 << 16) | 0xFF),
            Some(35.0)
        );
        // Valid bit clear → no reading.
        assert_eq!(package_temperature_from_raw(100 << 16, 5 << 16), None);
    }
}
