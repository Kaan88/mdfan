//! Raphael Tctl/Tdie. LibreHardwareMonitor 920c7823: Amd17Cpu.cs,
//! KernelDriver/PawnIo/AmdFamily17.cs and Hardware/Mutexes.cs.
use super::CpuTemperature;
use crate::isa_mutex::IsaBusMutex;
use crate::pawnio::{PawnDll, PawnModule};

pub(super) struct Raphael<'a> {
    module: PawnModule<'a>,
    pci: IsaBusMutex,
}

fn raphael(signature: u32) -> bool {
    // Extended family A + base F, extended model 6 and base 1, any stepping.
    signature & 0x0fff_0ff0 == 0x00a6_0f10
}

impl<'a> Raphael<'a> {
    pub fn open(dll: &'a PawnDll) -> Result<Self, String> {
        #[cfg(target_arch = "x86_64")]
        let signature = std::arch::x86_64::__cpuid(1).eax;
        #[cfg(not(target_arch = "x86_64"))]
        let signature = 0;
        if !raphael(signature) {
            return Err(format!(
                "unsupported AMD processor signature {signature:#x} (expected family 19h model 61h)"
            ));
        }
        Ok(Self {
            module: dll
                .open_module(include_bytes!("../../modules/AMDFamily17.bin"))
                .map_err(|e| e.to_string())?,
            pci: IsaBusMutex::named("Global\\Access_PCI").map_err(|e| e.to_string())?,
        })
    }
}

fn decode(raw: u32) -> Option<f32> {
    let offset = raw & 0x80000 != 0 || raw & 0x30000 == 0x30000;
    let t = (raw >> 21) as f32 * 0.125 - if offset { 49.0 } else { 0.0 };
    (t > 0.0 && t <= 125.0).then_some(t)
}

impl CpuTemperature for Raphael<'_> {
    fn package_temperature(&self) -> Result<f32, String> {
        let _guard = self.pci.lock(10).map_err(|e| e.to_string())?;
        let raw = self
            .module
            .execute_single(c"ioctl_read_smn", &[0x59800])
            .map_err(|e| e.to_string())?;
        decode(raw as u32).ok_or_else(|| format!("invalid AMD Tctl/Tdie reading {raw:#x}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepts_only_raphael() {
        assert!(raphael(0x00a60f12));
        assert!(!raphael(0x00a70f10));
        assert!(!raphael(0x00860f10));
    }
    #[test]
    fn tctl_range_and_invalid_reads() {
        assert_eq!(decode(401 << 21), Some(50.125));
        for flag in [0x80000, 0x30000] {
            assert_eq!(decode((800 << 21) | flag), Some(51.0));
        }
        for raw in [0, u32::MAX, 1 << 19, 1100 << 21] {
            assert_eq!(decode(raw), None);
        }
    }
}
