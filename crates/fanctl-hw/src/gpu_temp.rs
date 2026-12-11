//! GPU core temperature through NVML (`nvml.dll`, user mode), device 0.
//!
//! If NVML is unavailable or any NVML call fails, temperatures read as `None`
//! and the status table shows `n/a` instead of crashing (PLAN.md).

use nvml_wrapper::Nvml;
use nvml_wrapper::enum_wrappers::device::TemperatureSensor;

#[cfg(feature = "perf-fixture")]
thread_local! {
    static INITS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static LOOKUPS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static TEMPERATURES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// NVML calls made by the current benchmark thread.
#[cfg(feature = "perf-fixture")]
pub fn call_counts() -> [u64; 3] {
    [INITS.get(), LOOKUPS.get(), TEMPERATURES.get()]
}

pub struct GpuTemp {
    nvml: Option<Nvml>,
}

impl GpuTemp {
    pub fn new() -> Self {
        #[cfg(feature = "perf-fixture")]
        INITS.set(INITS.get() + 1);
        match Nvml::init() {
            Ok(nvml) => Self { nvml: Some(nvml) },
            Err(err) => {
                eprintln!("warning: NVML unavailable, GPU temperature will show n/a ({err})");
                Self { nvml: None }
            }
        }
    }

    /// Core temperature of GPU device 0 in °C, or `None` when NVML fails.
    pub fn core_temperature(&self) -> Option<u32> {
        let nvml = self.nvml.as_ref()?;
        #[cfg(feature = "perf-fixture")]
        LOOKUPS.set(LOOKUPS.get() + 1);
        let device = nvml.device_by_index(0).ok()?;
        #[cfg(feature = "perf-fixture")]
        TEMPERATURES.set(TEMPERATURES.get() + 1);
        device.temperature(TemperatureSensor::Gpu).ok()
    }
}

impl Default for GpuTemp {
    fn default() -> Self {
        Self::new()
    }
}
