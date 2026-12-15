//! CPU package temperature sources, selected by CPUID vendor.

mod amd;
mod intel;
#[cfg(feature = "perf-fixture")]
pub use intel::package_temperature_executor_calls;

use crate::pawnio::PawnDll;

pub trait CpuTemperature {
    fn package_temperature(&self) -> Result<f32, String>;
}

pub fn detect(dll: &PawnDll) -> Result<Box<dyn CpuTemperature + '_>, String> {
    let vendor = vendor();
    match vendor.as_str() {
        "AuthenticAMD" => Ok(Box::new(amd::Raphael::open(dll)?)),
        "GenuineIntel" => Ok(Box::new(intel::IntelMsr::open(dll)?)),
        _ => Err(format!(
            "unsupported CPU: {vendor} (CPU package temperature unavailable)"
        )),
    }
}

/// Whether this CPU's vendor has a temperature source at all. When it does not, [`detect`] can
/// never succeed and is not worth retrying.
pub fn vendor_supported() -> bool {
    matches!(vendor().as_str(), "GenuineIntel" | "AuthenticAMD")
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn vendor() -> String {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::__cpuid;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::__cpuid;

    let result = __cpuid(0);
    let bytes = [result.ebx, result.edx, result.ecx].map(u32::to_le_bytes).concat();
    String::from_utf8_lossy(&bytes).trim_end_matches('\0').to_owned()
}

#[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
fn vendor() -> String {
    std::env::consts::ARCH.to_owned()
}
