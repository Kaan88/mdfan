//! Hardware access for this machine: PawnIO, the NCT6687D Super I/O (fan RPM, PWM, mode, the
//! manual-control write path and the restore to BIOS auto), the CPU package temperature from the
//! Intel MSRs and the GPU core temperature through NVML.

pub mod cpu_temp;
pub mod gpu_temp;
pub mod isa_mutex;
pub mod nct6687d;
pub mod pawnio;
pub mod superio;
