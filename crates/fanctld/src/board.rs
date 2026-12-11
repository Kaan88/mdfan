//! The real [`Board`]: PawnIO, the NCT6687D, the CPU package temperature (MSR) and the GPU
//! core temperature (NVML).
//!
//! PawnIO's library and modules live as long as the process, so they are leaked once at start:
//! that makes the chip handle `'static` and lets the engine sit in a thread-local the window
//! procedure can reach at shutdown.

use std::time::{Duration, Instant};

use fanctl_hw::cpu_temp::CpuTemp;
use fanctl_hw::gpu_temp::GpuTemp;
use fanctl_hw::isa_mutex::IsaBusMutex;
use fanctl_hw::nct6687d::{Nct6687D, Snapshot};
use fanctl_hw::pawnio::{self, PawnDll, PawnError};
use fanctl_hw::superio::{LpcPort, detect_nct6687d};

use crate::daemon::Board;
use crate::procs;

/// LHM holds the ISA bus mutex 100 ms around detection.
const DETECT_MUTEX_MS: u32 = 100;
/// Waiting for the bus before a read batch; a busy bus skips the read.
const READ_MUTEX_MS: u32 = 100;
/// Waiting for the bus before a write: a little longer, a write that waits is better than none.
const WRITE_MUTEX_MS: u32 = 250;
/// Waiting for the bus before giving a fan back: the longest, since it may be the last chance.
const RESTORE_MUTEX_MS: u32 = 1000;

const FAN_CONTROL_EXE: &str = "FanControl.exe";

pub struct RealBoard {
    isa: IsaBusMutex,
    chip: Nct6687D<'static>,
    cpu: CpuTemp<'static>,
    gpu: Gpu,
}

impl RealBoard {
    /// Loads PawnIO, opens the bus mutex and finds the chip. Needs an elevated process.
    pub fn open() -> Result<Self, String> {
        let dll: &'static PawnDll = Box::leak(Box::new(PawnDll::load().map_err(|error| match error {
            PawnError::NotInstalled => {
                "PawnIO is not installed. Install it from https://pawnio.eu and start mdfan again.".to_string()
            }
            other => format!("PawnIO could not be loaded: {other}"),
        })?));
        let isa = IsaBusMutex::open().map_err(|error| format!("the ISA bus mutex could not be opened: {error}"))?;
        let msr = Box::leak(Box::new(
            dll.open_module(pawnio::INTEL_MSR_BIN).map_err(|error| format!("the IntelMSR module could not be loaded: {error}"))?,
        ));
        let (detected, lpc) = {
            let _guard = isa.lock(DETECT_MUTEX_MS).map_err(|error| format!("the ISA bus is busy: {error}"))?;
            detect_nct6687d(dll).map_err(|error| format!("no NCT6687D found: {error}"))?
        };
        let lpc = Box::leak(Box::new(lpc));
        let chip = Nct6687D::new(LpcPort::attach(lpc, detected.register_port, detected.value_port), detected.base_address);
        crate::log::write(&format!(
            "NCT6687D (chip 0x{:04X} rev 0x{:02X}) at 0x{:02X}, base 0x{:04X}",
            detected.chip_id, detected.revision, detected.register_port, detected.base_address
        ));
        Ok(RealBoard { isa, chip, cpu: CpuTemp::new(msr), gpu: Gpu::new() })
    }
}

impl Board for RealBoard {
    fn cpu_temp(&mut self) -> Option<f32> {
        self.cpu.package_temperature().ok().filter(|value| value.is_finite())
    }

    fn gpu_temp(&mut self, now: Instant) -> Option<f32> {
        self.gpu.read(now)
    }

    fn snapshot(&mut self) -> Option<Snapshot> {
        let guard = self.isa.lock(READ_MUTEX_MS).ok()?;
        let snapshot = self.chip.read_snapshot();
        drop(guard);
        Some(snapshot)
    }

    fn take(&mut self, channel: usize) -> Result<u8, String> {
        let _guard = self.isa.lock(WRITE_MUTEX_MS).map_err(|error| format!("the bus is busy: {error}"))?;
        let (_was_manual, pwm_command) = self.chip.save_default_fan_control(channel).map_err(|error| error.to_string())?;
        Ok(pwm_command)
    }

    fn write(&mut self, channel: usize, raw: u8) -> Result<(), String> {
        let _guard = self.isa.lock(WRITE_MUTEX_MS).map_err(|error| format!("the bus is busy: {error}"))?;
        self.chip.set_control_manual(channel, raw).map_err(|error| error.to_string())
    }

    fn restore(&mut self, channel: usize, saved: u8) -> Result<(), String> {
        let _guard = self.isa.lock(RESTORE_MUTEX_MS).map_err(|error| format!("the bus is busy: {error}"))?;
        self.chip.restore_default_fan_control(channel, saved).map_err(|error| error.to_string())
    }

    fn fan_control_running(&mut self) -> bool {
        procs::is_running(FAN_CONTROL_EXE)
    }
}

/// NVML, retried while it fails: a GPU that stays missing reads as 100 °C and would hold every
/// fan reading it high, so the engine keeps trying to get it back. Every 2 s for the first
/// minute of a failure (at logon the driver may come up any moment), then every 10 s.
struct Gpu {
    nvml: GpuTemp,
    failing_since: Option<Instant>,
    last_init: Option<Instant>,
}

const GPU_RETRY_EARLY: Duration = Duration::from_secs(2);
const GPU_RETRY_LATE: Duration = Duration::from_secs(10);
const GPU_EARLY_PHASE: Duration = Duration::from_secs(60);

/// How long to wait between NVML re-inits, `failing_for` into a failure.
fn gpu_retry_gap(failing_for: Duration) -> Duration {
    if failing_for < GPU_EARLY_PHASE { GPU_RETRY_EARLY } else { GPU_RETRY_LATE }
}

impl Gpu {
    fn new() -> Self {
        Gpu { nvml: GpuTemp::new(), failing_since: None, last_init: None }
    }

    fn read(&mut self, now: Instant) -> Option<f32> {
        if let Some(value) = self.nvml.core_temperature() {
            if self.failing_since.take().is_some() {
                crate::log::write("GPU temperature is back");
            }
            return Some(value as f32);
        }
        let since = *self.failing_since.get_or_insert_with(|| {
            crate::log::write("GPU temperature missing; it counts as 100 °C until it is back");
            now
        });
        let gap = gpu_retry_gap(now.duration_since(since));
        if self.last_init.is_none_or(|at| now.duration_since(at) >= gap) {
            self.last_init = Some(now);
            self.nvml = GpuTemp::new();
            if let Some(value) = self.nvml.core_temperature() {
                self.failing_since = None;
                crate::log::write("GPU temperature is back");
                return Some(value as f32);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nvml_is_retried_often_at_first_then_every_ten_seconds() {
        assert_eq!(gpu_retry_gap(Duration::ZERO), Duration::from_secs(2));
        assert_eq!(gpu_retry_gap(Duration::from_secs(59)), Duration::from_secs(2));
        assert_eq!(gpu_retry_gap(Duration::from_secs(60)), Duration::from_secs(10));
        assert_eq!(gpu_retry_gap(Duration::from_secs(3600)), Duration::from_secs(10));
    }
}
