//! GPU core temperature through NVML (`nvml.dll`, user mode), device 0.
//!
//! If NVML is unavailable or any NVML call fails, temperatures read as `None`
//! and the status table shows `n/a` instead of crashing (PLAN.md).

use nvml_wrapper::Nvml;
use nvml_wrapper::enum_wrappers::device::TemperatureSensor;

pub struct GpuTemp {
    nvml: Option<Nvml>,
}

impl GpuTemp {
    pub fn new() -> Self {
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
        let device = nvml.device_by_index(0).ok()?;
        device.temperature(TemperatureSensor::Gpu).ok()
    }
}

impl Default for GpuTemp {
    fn default() -> Self {
        Self::new()
    }
}
