//! GPU core temperature through NVML (`nvml.dll`, user mode), device 0.
//!
//! If NVML is unavailable or any NVML call fails, temperatures read as `None`
//! and the status table shows `n/a` instead of crashing.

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

pub(crate) fn restrict_dll_search() -> std::io::Result<()> {
    use windows_sys::Win32::System::LibraryLoader::{SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_SYSTEM32};
    if unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

fn nvml_path() -> std::io::Result<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    let mut buf = [0u16; 32768];
    let len = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if len == 0 || len >= buf.len() { return Err(std::io::Error::last_os_error()); }
    Ok(std::path::PathBuf::from(std::ffi::OsString::from_wide(&buf[..len])).join("nvml.dll"))
}


pub struct GpuTemp {
    pub(crate) nvml: Option<Nvml>,
}

impl GpuTemp {
    pub fn new() -> Self {
        #[cfg(feature = "perf-fixture")]
        INITS.set(INITS.get() + 1);
        let init = restrict_dll_search().and_then(|()| {
            let path = nvml_path()?;
            Nvml::builder().lib_path(path.as_os_str()).init().map_err(std::io::Error::other)
        });
        match init {
            Ok(nvml) => Self { nvml: Some(nvml) },
            Err(err) => {
                eprintln!("warning: NVML unavailable, GPU temperature will show n/a ({err})");
                Self { nvml: None }
            }
        }
    }

    /// Release the old NVML reference before loading the driver again.
    /// Assignment alone initializes the new session before dropping the old one.
    pub fn reinitialize(&mut self) {
        reopen(&mut self.nvml, || Self::new().nvml);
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

fn reopen<T>(session: &mut Option<T>, open: impl FnOnce() -> Option<T>) {
    drop(session.take());
    *session = open();
}

impl Default for GpuTemp {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod path_tests {
    #[test]
    fn retry_releases_the_last_library_reference_before_initializing_again() {
        use std::rc::Rc;
        let mut session = Some(Rc::new(()));
        let old = Rc::downgrade(session.as_ref().unwrap());
        super::reopen(&mut session, || {
            assert!(old.upgrade().is_none(), "old NVML session still loaded");
            Some(Rc::new(()))
        });
        assert!(session.is_some());
        super::reopen(&mut session, || None);
        assert!(session.is_none());
    }

    #[test]
    fn nvml_uses_the_system_library_path_without_loading_it() {
        let path = super::nvml_path().unwrap();
        assert!(path.is_absolute());
        assert!(path.to_string_lossy().to_ascii_lowercase().ends_with(r"\system32\nvml.dll"));
    }
}
