//! The real board backed by a detected chip and CPU/GPU temperature sources.
//! The PawnIO DLL lives for the process. Each driver owns its module handle.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use fanctl_core::board::BoardDescription;
use fanctl_hw::chip::{self, Chip, SavedChannel, Snapshot};
use fanctl_hw::cpu_temp::{self, CpuTemperature};
use fanctl_hw::gpu_temp::GpuTemp;
use fanctl_hw::isa_mutex::IsaBusMutex;
use fanctl_hw::pawnio::{PawnDll, PawnError};
use fanctl_hw::superio::DetectError;

use crate::daemon::{Board, ReconcileError, Reconciled, WriteFailure};
use crate::opening::{OpenError, retry_due};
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

/// The PawnIO DLL, loaded once for the process: a retried open reuses it.
static PAWN_DLL: OnceLock<PawnDll> = OnceLock::new();

pub struct RealBoard {
    isa: IsaBusMutex,
    chip: Box<dyn Chip + 'static>,
    cpu: Cpu,
    gpu: Gpu,
    fans: fanctl_hw::gpu_fan::Fans,
    processes: procs::ProcessList,
}

/// Whether a later attempt may load PawnIO where this one failed. PawnIO missing, a DLL that
/// non-administrators can change (refused on purpose), a loader policy that cannot be set and a
/// DLL without the expected exports need someone to act. A protection check that could not run,
/// a DLL that would not load and a failed driver call (the PawnIO service is not up yet) may pass;
/// every retry runs the protection check again.
pub fn pawn_retryable(error: &PawnError) -> bool {
    match error {
        PawnError::NotInstalled | PawnError::LoaderPolicy(_) | PawnError::Unprotected(..) | PawnError::Symbol(..) => false,
        PawnError::ProtectionUnchecked(..) | PawnError::DllLoad(_) | PawnError::Call { .. } | PawnError::ShortReturn { .. } => true,
    }
}

/// Whether chip detection may succeed later. A driver call that failed, no chip answering, or
/// two address reads that disagreed can be a driver still starting or another program on the
/// bus; an unknown chip or more than one chip is this machine's hardware.
pub fn detect_retryable(error: &DetectError) -> bool {
    match error {
        DetectError::Io(error) => pawn_retryable(error),
        DetectError::NoChip | DetectError::AddressVerification { .. } | DetectError::InvalidBase { .. } => true,
        DetectError::InvalidMonitor(_) | DetectError::UnknownChips(_) | DetectError::MultipleChips(_) => false,
    }
}

fn pawn_dll() -> Result<&'static PawnDll, OpenError> {
    if let Some(dll) = PAWN_DLL.get() {
        return Ok(dll);
    }
    let dll = PawnDll::load().map_err(|error| match error {
        PawnError::NotInstalled => {
            OpenError::permanent("PawnIO is not installed. Install it from https://pawnio.eu and start mdfan again.")
        }
        other => OpenError { retry: pawn_retryable(&other), message: format!("PawnIO could not be loaded: {other}") },
    })?;
    Ok(PAWN_DLL.get_or_init(|| dll))
}

impl RealBoard {
    /// Loads PawnIO, opens the bus mutex and finds the chip. Needs an elevated process. The
    /// error says whether trying again later may help.
    pub fn open(description: &BoardDescription) -> Result<Self, OpenError> {
        let dll = pawn_dll()?;
        let isa = IsaBusMutex::open().map_err(|error| OpenError::retry(format!("the ISA bus mutex could not be opened: {error}")))?;
        let chip = {
            let _guard = isa.lock(DETECT_MUTEX_MS).map_err(|error| OpenError::retry(format!("the ISA bus is busy: {error}")))?;
            let chip = chip::probe_for_board(dll, description).map_err(|error| if detect_retryable(&error) {
                OpenError::retry(error.to_string())
            } else {
                OpenError::permanent(description.unsupported(&error.to_string()))
            })?;
            description.check_chip(chip.name(), chip.channel_count()).map_err(OpenError::permanent)?;
            chip
        };
        crate::log::write(&chip.details());
        let cpu = Cpu::detect(dll, Instant::now());
        Ok(RealBoard { isa, chip, cpu, gpu: Gpu::new(), fans: Default::default(), processes: procs::ProcessList::default() })
    }
}

impl Drop for RealBoard {
    fn drop(&mut self) {
        if let Err(error) = self.fans.apply(&self.gpu.nvml, None) {
            crate::log::write(&format!("NVIDIA automatic control unconfirmed on exit: {error}"));
        }
    }
}

impl Board for RealBoard {
    type Saved = SavedChannel;

    fn cpu_temp(&mut self) -> Option<f32> {
        self.cpu.read(Instant::now())
    }

    fn gpu_temp(&mut self, now: Instant) -> Option<f32> {
        self.gpu.read(now)
    }

    fn recover_gpu(&mut self) -> Result<Option<u32>, String> {
        fanctl_hw::gpu_fan::Fans::recover(&self.gpu.nvml, || self.processes.is_running(FAN_CONTROL_EXE) == Some(false))
    }

    fn gpu_fans(&mut self, duty: Option<u8>) -> Result<(), String> {
        if duty.is_some() && self.processes.is_running(FAN_CONTROL_EXE) != Some(false) {
            self.fans.apply(&self.gpu.nvml, None)?;
            return Err("Fan Control is running or the process scan was incomplete".into());
        }
        let before = self.fans.owned_mask();
        let result = self.fans.apply(&self.gpu.nvml, duty);
        let after = self.fans.owned_mask();
        if result.is_ok() && before != after {
            if let Some(request) = duty {
                crate::log::write(&format!("NVIDIA manual policy confirmed for fan mask {after:#x}; requested {request}%"));
            } else {
                crate::log::write(&format!("NVIDIA automatic policy confirmed for fan mask {before:#x}"));
            }
        }
        result
    }

    fn snapshot(&mut self) -> Option<Snapshot> {
        let guard = self.isa.lock(READ_MUTEX_MS).ok()?;
        let snapshot = self.chip.read_snapshot();
        drop(guard);
        Some(snapshot)
    }

    fn write(&mut self, channel: usize, raw: u8, saved: &mut Option<Self::Saved>, resave: bool) -> Result<(), WriteFailure> {
        let _guard = self.isa.lock(WRITE_MUTEX_MS).map_err(|error| format!("the bus is busy: {error}"))?;
        if saved.is_none() || resave || self.chip.name() == "IT8689E" {
            // Fan Control may have started while this waited for the bus.
            let running = self.processes.is_running(FAN_CONTROL_EXE);
            if running != Some(false) {
                return Err(WriteFailure::FanControl(running));
            }
        }
        if saved.is_none() || resave {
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

/// The CPU package temperature source. A detection that failed on a supported CPU (the MSR
/// module could not be loaded yet) is retried on the hardware-open schedule; until then the
/// engine runs without the CPU reading, so every fan that depends on it gets the missing-sensor
/// failsafe (full duty) and the others are controlled. A CPU vendor without a source is not retried.
struct Cpu {
    dll: &'static PawnDll,
    reader: Option<Box<dyn CpuTemperature + 'static>>,
    /// Since when detection has failed, and its last try.
    failing: Option<(Instant, Instant)>,
}

impl Cpu {
    fn detect(dll: &'static PawnDll, now: Instant) -> Self {
        let mut cpu = Cpu { dll, reader: None, failing: None };
        match cpu_temp::detect(dll) {
            Ok(reader) => cpu.reader = Some(reader),
            Err(error) if cpu_temp::vendor_supported() => {
                crate::log::write(&format!("{error}; retrying"));
                cpu.failing = Some((now, now));
            }
            Err(error) => crate::log::write(&error),
        }
        cpu
    }

    fn read(&mut self, now: Instant) -> Option<f32> {
        if self.reader.is_none()
            && let Some((since, last)) = self.failing
            && retry_due(since, last, now)
        {
            match cpu_temp::detect(self.dll) {
                Ok(reader) => {
                    crate::log::write("CPU temperature source detected");
                    self.reader = Some(reader);
                    self.failing = None;
                }
                Err(_) => self.failing = Some((since, now)),
            }
        }
        self.reader.as_ref()?.package_temperature().ok().filter(|value| value.is_finite())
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
    fn only_failures_that_may_pass_are_retried() {
        use std::path::PathBuf;
        // PawnIO missing or a DLL others can change: someone has to act.
        assert!(!pawn_retryable(&PawnError::NotInstalled));
        assert!(!pawn_retryable(&PawnError::Unprotected(PathBuf::from("x"), "write access".into())));
        assert!(!pawn_retryable(&PawnError::LoaderPolicy(std::io::Error::other("denied"))));
        // The service not started yet, or a check that could not run: try again.
        assert!(pawn_retryable(&PawnError::Call { function: "pawnio_open", hr: 0x8007_0002_u32 as i32 }));
        assert!(pawn_retryable(&PawnError::ShortReturn { function: "pawnio_execute" }));
        assert!(pawn_retryable(&PawnError::ProtectionUnchecked(PathBuf::from("x"), "busy".into())));
        // Chip detection: a driver error follows PawnIO's rule, this machine's chips are final.
        assert!(detect_retryable(&DetectError::Io(PawnError::Call { function: "pawnio_load", hr: -1 })));
        assert!(!detect_retryable(&DetectError::Io(PawnError::NotInstalled)));
        assert!(detect_retryable(&DetectError::NoChip));
        assert!(detect_retryable(&DetectError::AddressVerification { register_port: 0x4E }));
        assert!(detect_retryable(&DetectError::InvalidBase { address: 0, register_port: 0x4E }));
        assert!(!detect_retryable(&DetectError::UnknownChips(vec![(0xD592, 0x4E)])));
        assert!(!detect_retryable(&DetectError::MultipleChips("NCT6687D")));
    }

    #[test]
    fn nvml_is_retried_often_at_first_then_every_ten_seconds() {
        assert_eq!(gpu_retry_gap(Duration::ZERO), Duration::from_secs(2));
        assert_eq!(gpu_retry_gap(Duration::from_secs(59)), Duration::from_secs(2));
        assert_eq!(gpu_retry_gap(Duration::from_secs(60)), Duration::from_secs(10));
        assert_eq!(gpu_retry_gap(Duration::from_secs(3600)), Duration::from_secs(10));
    }
}
