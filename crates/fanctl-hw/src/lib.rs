//! Hardware access through PawnIO, including Super I/O (fan RPM, PWM, mode, the
//! manual-control write path and the restore to BIOS auto), the CPU package temperature from the
//! Intel MSRs or AMD SMN and the GPU core temperature through NVML.

pub mod chip;
pub mod cpu_temp;
pub mod gpu_temp;
pub mod gpu_fan;
pub mod isa_mutex;
pub mod it8689e;
pub mod nct6687d;
pub mod pawnio;
pub mod protect;
pub mod superio;
