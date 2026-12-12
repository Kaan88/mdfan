//! The real board backed by a detected chip and CPU/GPU temperature sources.
//! The PawnIO DLL lives for the process. Each driver owns its module handle.

use std::time::{Duration, Instant};

use fanctl_core::board::BoardDescription;
use fanctl_hw::chip::{Chip, SavedChannel, Snapshot, detect_for_board};
use fanctl_hw::cpu_temp::{self, CpuTemperature};
use fanctl_hw::gpu_temp::GpuTemp;
use fanctl_hw::isa_mutex::IsaBusMutex;
use fanctl_hw::pawnio::{PawnDll, PawnError};

use crate::daemon::{Board, ReconcileError, Reconciled, WriteFailure};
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
    chip: Box<dyn Chip + 'static>,
    cpu: Option<Box<dyn CpuTemperature + 'static>>,
    gpu: Gpu,
    processes: procs::ProcessList,
}

impl RealBoard {
    /// Loads PawnIO, opens the bus mutex and finds the chip. Needs an elevated process.
    pub fn open(description: &BoardDescription) -> Result<Self, String> {
        let dll: &'static PawnDll = Box::leak(Box::new(PawnDll::load().map_err(|error| match error {
            PawnError::NotInstalled => {
                "PawnIO is not installed. Install it from https://pawnio.eu and start mdfan again.".to_string()
            }
            other => format!("PawnIO could not be loaded: {other}"),
        })?));
        let isa = IsaBusMutex::open().map_err(|error| format!("the ISA bus mutex could not be opened: {error}"))?;
        let chip = {
            let _guard = isa.lock(DETECT_MUTEX_MS).map_err(|error| format!("the ISA bus is busy: {error}"))?;
            detect_for_board(dll, description)?
        };
        crate::log::write(&chip.details());
        let cpu = match cpu_temp::detect(dll) {
            Ok(cpu) => Some(cpu),
            Err(error) => {
                crate::log::write(&error);
                None
            }
        };
        Ok(RealBoard { isa, chip, cpu, gpu: Gpu::new(), processes: procs::ProcessList::default() })
    }
}

impl Board for RealBoard {
    type Saved = SavedChannel;

    fn cpu_temp(&mut self) -> Option<f32> {
        self.cpu.as_ref()?.package_temperature().ok().filter(|value| value.is_finite())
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

    fn write(&mut self, channel: usize, raw: u8, saved: &mut Option<Self::Saved>, resave: bool) -> Result<(), WriteFailure> {
        let _guard = self.isa.lock(WRITE_MUTEX_MS).map_err(|error| format!("the bus is busy: {error}"))?;
        if saved.is_none() || resave {
            // Fan Control may have started while this waited for the bus.
            let running = self.processes.is_running(FAN_CONTROL_EXE);
            if running != Some(false) {
                return Err(WriteFailure::FanControl(running));
            }
            let original = self.chip.save(channel)?;
            fanctl_core::ownership::mark_header(channel, true).map_err(|e| format!("arming recovery: {e}"))?;
            *saved = Some(original);
        }
        Ok(self.chip.write(channel, raw)?)
    }

    fn restore(&mut self, channel: usize, saved: &Self::Saved, wait: Duration) -> Result<(), String> {
        let wait = u32::try_from(wait.as_millis()).unwrap_or(RESTORE_MUTEX_MS).min(RESTORE_MUTEX_MS);
        let _guard = self.isa.lock(wait).map_err(|error| format!("the bus is busy: {error}"))?;
        self.chip.restore(channel, saved.as_ref())?;
        self.chip.confirm_auto(channel)?;
        fanctl_core::ownership::mark_header(channel, false).map_err(|e| format!("recording hand-back: {e}"))
    }

    fn fan_control_running(&mut self) -> Option<bool> {
        self.processes.is_running(FAN_CONTROL_EXE)
    }

    fn reconcile_recorded(&mut self) -> Result<Reconciled, ReconcileError> {
        // The writer lease is held for the whole engine run, so no other mdfan writer changes
        // the mask or these headers meanwhile.
        // A busy bus says nothing about the headers: not checked yet, retried.
        let _guard = self.isa.lock(RESTORE_MUTEX_MS)
            .map_err(|error| ReconcileError::Deferred(format!("the bus is busy: {error}")))?;
        let mask = fanctl_core::ownership::pending()
            .map_err(|error| ReconcileError::Failed(format!("reading recovery records: {error}")))?;
        // Like a first manual write: never while Fan Control runs or cannot be ruled out.
        if mask != 0 {
            match self.processes.is_running(FAN_CONTROL_EXE) {
                Some(false) => {}
                Some(true) => return Err(ReconcileError::Deferred("Fan Control is running".into())),
                None => return Err(ReconcileError::Deferred("the process scan was incomplete".into())),
            }
        }
        Ok((0..32).filter(|index| mask & (1 << index) != 0).map(|index| {
            let outcome = if index >= self.chip.channel_count() {
                Err("not a header of this chip".to_string())
            } else {
                fanctl_hw::chip::release_confirmed(self.chip.as_ref(), index).and_then(|_| {
                    fanctl_core::ownership::mark_header(index, false).map_err(|e| format!("recording hand-back: {e}"))
                })
            };
            (index, outcome)
        }).collect())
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
            crate::log::write("GPU temperature missing; dependent fans use the three-second last-good grace");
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
