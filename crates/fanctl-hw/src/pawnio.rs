//! Minimal safe wrapper over PawnIOLib.dll (kernel access through PawnIO).
//!
//! The C API is declared in `reference/PawnIOLib.h`. Each [`PawnModule`] owns one
//! `pawnio_open` handle with one loaded blob, mirroring how LibreHardwareMonitor's
//! `PawnIo` class opens the PawnIO device once per module
//! (`reference/lhm/PawnIo.cs:79-98`) and closes it on dispose (`PawnIo.cs:100-106`).

use std::ffi::{CStr, c_char, c_void};
use std::path::{Path, PathBuf};
use std::ptr;

use libloading::{Library, Symbol};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows_sys::core::HRESULT;

/// Signed PawnIO module for Super I/O / port I/O (see NOTICE.md).
pub const LPC_IO_BIN: &[u8] = include_bytes!("..\\modules\\LpcIO.bin");
/// Signed PawnIO module for MSR reads (see NOTICE.md).
pub const INTEL_MSR_BIN: &[u8] = include_bytes!("..\\modules\\IntelMSR.bin");

/// Registry key where the PawnIO installer records `InstallLocation`
/// (`reference/lhm/PawnIo.cs:60` reads the same key).
const UNINSTALL_KEY: &str = "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\PawnIO";
const INSTALL_LOCATION_VALUE: &str = "InstallLocation";
const FALLBACK_DLL_PATH: &str = "C:\\Program Files\\PawnIO\\PawnIOLib.dll";

type PawnioOpenFn = unsafe extern "system" fn(handle: *mut HANDLE) -> HRESULT;
type PawnioLoadFn = unsafe extern "system" fn(handle: HANDLE, blob: *const u8, size: usize) -> HRESULT;
type PawnioExecuteFn = unsafe extern "system" fn(
    handle: HANDLE,
    name: *const c_char,
    input: *const u64,
    input_size: usize,
    output: *mut u64,
    output_size: usize,
    return_size: *mut usize,
) -> HRESULT;
type PawnioCloseFn = unsafe extern "system" fn(handle: HANDLE) -> HRESULT;

/// HRESULT failure check (the `FAILED` macro: high bit set).
fn failed(hr: HRESULT) -> bool {
    hr < 0
}

#[derive(Debug)]
pub enum PawnError {
    /// PawnIOLib.dll was found neither in the registry InstallLocation nor at the
    /// fallback path: PawnIO is not installed.
    NotInstalled,
    LoaderPolicy(std::io::Error),
    /// The resolved DLL, or a folder above it, can be changed by non-administrators.
    Unprotected(PathBuf, String),
    /// The DLL's permissions could not be read, so its protection is unknown.
    ProtectionUnchecked(PathBuf, String),
    DllLoad(libloading::Error),
    Symbol(&'static str, libloading::Error),
    Call { function: &'static str, hr: HRESULT },
    ShortReturn { function: &'static str },
}

impl std::fmt::Display for PawnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PawnError::NotInstalled => {
                write!(f, "PawnIO is not installed (PawnIOLib.dll not found)")
            }
            PawnError::LoaderPolicy(e) => write!(f, "cannot restrict DLL search to System32: {e}"),
            PawnError::Unprotected(path, why) => write!(
                f,
                "{} can be changed by non-administrators, so mdfan will not load it ({why}). Reinstall PawnIO into its default Program Files folder",
                path.display()
            ),
            PawnError::ProtectionUnchecked(path, why) => write!(
                f,
                "the permissions of {} could not be checked, so mdfan will not load it ({why})",
                path.display()
            ),
            PawnError::DllLoad(e) => write!(f, "failed to load PawnIOLib.dll: {e}"),
            PawnError::Symbol(name, e) => write!(f, "missing PawnIO export {name}: {e}"),
            PawnError::Call { function, hr } => {
                write!(f, "PawnIO call {function} failed: HRESULT 0x{hr:08X}")
            }
            PawnError::ShortReturn { function } => {
                write!(f, "PawnIO call {function} returned fewer values than expected")
            }
        }
    }
}

impl std::error::Error for PawnError {}

/// UTF-16 (NUL-terminated) string for Win32 wide APIs.
pub(crate) fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Resolve the PawnIOLib.dll path: registry `InstallLocation` first (like LHM reads
/// the PawnIO uninstall key, `PawnIo.cs:58-72`), then the well-known install path.
fn dll_path() -> Option<PathBuf> {
    if let Some(dir) = registry_install_location() {
        let candidate = dir.join("PawnIOLib.dll");
        if candidate.is_absolute() && candidate.is_file() {
            return Some(candidate);
        }
    }
    let fallback = Path::new(FALLBACK_DLL_PATH);
    fallback.is_file().then(|| fallback.to_path_buf())
}

fn protection_error(path: &Path, error: crate::protect::ProtectionError) -> PawnError {
    match error {
        crate::protect::ProtectionError::Refused(why) => PawnError::Unprotected(path.to_owned(), why),
        crate::protect::ProtectionError::Unchecked(why) => PawnError::ProtectionUnchecked(path.to_owned(), why),
    }
}

/// Read `InstallLocation` from `HKLM\...\Uninstall\PawnIO` (REG_SZ).
fn registry_install_location() -> Option<PathBuf> {
    unsafe {
        let mut buffer = [0u16; 512];
        let mut byte_len: u32 = (buffer.len() * 2) as u32;
        let key = to_wide(UNINSTALL_KEY);
        let value = to_wide(INSTALL_LOCATION_VALUE);
        let status = RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            ptr::null_mut(),
            buffer.as_mut_ptr().cast::<c_void>(),
            &mut byte_len,
        );
        if status != 0 {
            return None;
        }
        let end = buffer
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(buffer.len());
        let dir = String::from_utf16_lossy(&buffer[..end]);
        Some(PathBuf::from(dir.trim_end_matches(['\\', '/'])))
    }
}

/// The loaded PawnIOLib.dll. Loaded once per process; the four exported functions
/// are resolved up front and kept as plain function pointers so the `Library` only
/// has to outlive this struct.
pub struct PawnDll {
    open: PawnioOpenFn,
    load: PawnioLoadFn,
    execute: PawnioExecuteFn,
    close: PawnioCloseFn,
    _library: Library,
}

impl PawnDll {
    pub fn load() -> Result<Self, PawnError> {
        crate::gpu_temp::restrict_dll_search().map_err(PawnError::LoaderPolicy)?;
        let path = dll_path().ok_or(PawnError::NotInstalled)?;
        // An elevated process must not load a library an ordinary user could replace.
        crate::protect::verify_protected_file(&path).map_err(|error| protection_error(&path, error))?;
        let library =
            unsafe { Library::new(&path) }.map_err(PawnError::DllLoad)?;
        Self::resolve(library)
    }

    /// Resolve the four PawnIOLib exports from an already loaded `library`.
    fn resolve(library: Library) -> Result<Self, PawnError> {
        unsafe {
            let open: Symbol<PawnioOpenFn> = library
                .get(c"pawnio_open")
                .map_err(|e| PawnError::Symbol("pawnio_open", e))?;
            let load: Symbol<PawnioLoadFn> = library
                .get(c"pawnio_load")
                .map_err(|e| PawnError::Symbol("pawnio_load", e))?;
            let execute: Symbol<PawnioExecuteFn> = library
                .get(c"pawnio_execute")
                .map_err(|e| PawnError::Symbol("pawnio_execute", e))?;
            let close: Symbol<PawnioCloseFn> = library
                .get(c"pawnio_close")
                .map_err(|e| PawnError::Symbol("pawnio_close", e))?;
            Ok(Self {
                open: *open,
                load: *load,
                execute: *execute,
                close: *close,
                _library: library,
            })
        }
    }

    /// Open one PawnIO executor and load `blob` into it
    /// (`pawnio_open` + `pawnio_load`, PawnIOLib.h:22-38).
    pub fn open_module(&self, blob: &[u8]) -> Result<PawnModule<'_>, PawnError> {
        PawnModule::open(self, blob)
    }
}

/// One loaded PawnIO module with its own executor handle. The handle is closed on
/// drop (`pawnio_close`, PawnIOLib.h:139-145).
pub struct PawnModule<'a> {
    dll: &'a PawnDll,
    handle: HANDLE,
}

impl Drop for PawnModule<'_> {
    fn drop(&mut self) {
        unsafe {
            // Nothing useful can be done if closing fails; the handle leaks only in
            // that pathological case.
            let _ = (self.dll.close)(self.handle);
        }
    }
}

impl<'a> PawnModule<'a> {
    fn open(dll: &'a PawnDll, blob: &[u8]) -> Result<Self, PawnError> {
        unsafe {
            let mut handle: HANDLE = ptr::null_mut();
            let hr = (dll.open)(&mut handle);
            if failed(hr) {
                return Err(PawnError::Call {
                    function: "pawnio_open",
                    hr,
                });
            }
            let hr = (dll.load)(handle, blob.as_ptr(), blob.len());
            if failed(hr) {
                let _ = (dll.close)(handle);
                return Err(PawnError::Call {
                    function: "pawnio_load",
                    hr,
                });
            }
            Ok(Self { dll, handle })
        }
    }

    /// Execute a module function into caller-owned storage
    /// (`pawnio_execute`, PawnIOLib.h:40-58). Argument layout follows the calls in
    /// `reference/lhm/PawnIo_LpcIo.cs` and `IntelMsr.cs`.
    pub fn execute(
        &self,
        name: &'static CStr,
        input: &[u64],
        output: &mut [u64],
    ) -> Result<usize, PawnError> {
        unsafe {
            let mut return_size: usize = 0;
            let input_ptr = if input.is_empty() {
                ptr::null()
            } else {
                input.as_ptr()
            };
            let output_ptr = if output.is_empty() {
                ptr::null_mut()
            } else {
                output.as_mut_ptr()
            };
            let hr = (self.dll.execute)(
                self.handle,
                name.as_ptr(),
                input_ptr,
                input.len(),
                output_ptr,
                output.len(),
                &mut return_size,
            );
            if failed(hr) {
                return Err(PawnError::Call { function: name.to_str().unwrap_or("pawnio_execute"), hr });
            }
            if return_size > output.len() {
                return Err(PawnError::ShortReturn { function: name.to_str().unwrap_or("pawnio_execute") });
            }
            Ok(return_size)
        }
    }

    /// Execute a module function that returns exactly one u64.
    pub fn execute_single(&self, name: &'static CStr, input: &[u64]) -> Result<u64, PawnError> {
        let mut output = [0];
        if self.execute(name, input, &mut output)? == 1 {
            Ok(output[0])
        } else {
            Err(PawnError::ShortReturn { function: name.to_str().unwrap_or("pawnio_execute") })
        }
    }
}

/// Run a driver read against in-memory PawnIO exports. Count each executor call and
/// return an idle EC page (0xff) or a valid Intel thermal status for reads.
#[cfg(any(test, feature = "perf-fixture"))]
pub(crate) fn count_idle_calls(read: impl FnOnce(PawnModule<'_>)) -> usize {
    unsafe extern "system" fn execute(
        handle: HANDLE, name: *const c_char, _: *const u64, _: usize, output: *mut u64,
        len: usize, returned: *mut usize,
    ) -> HRESULT {
        // SAFETY: the fake handle points to the counter below. The production wrapper
        // supplies a static name, valid return length and a writable output for reads.
        unsafe {
            *handle.cast::<usize>() += 1;
            *returned = len;
            if len == 1 {
                *output = if CStr::from_ptr(name) == c"ioctl_read_msr" { 0x8000_0000 } else { 0xff };
            }
        }
        0
    }
    unsafe extern "system" fn open(_: *mut HANDLE) -> HRESULT { -1 }
    unsafe extern "system" fn load(_: HANDLE, _: *const u8, _: usize) -> HRESULT { -1 }
    unsafe extern "system" fn close(_: HANDLE) -> HRESULT { 0 }

    let dll = PawnDll {
        open, load, execute, close,
        _library: libloading::os::windows::Library::this().unwrap().into(),
    };
    let mut count = 0usize;
    read(PawnModule { dll: &dll, handle: (&raw mut count).cast() });
    count
}

/// An in-memory EC behind the page/index/data ports at `base + 4..=6`, for driver tests.
#[cfg(test)]
pub(crate) struct FakeEc {
    pub memory: Vec<u8>,
    /// Completed EC-space writes, `(address, value)`, in order.
    pub writes: Vec<(u16, u8)>,
    /// A data-port write to this EC address fails.
    pub fail_write_to: Option<u16>,
    /// The page register never reads idle.
    pub busy: bool,
    /// Every port write, including page and index selection.
    pub port_writes: usize,
    base: u16,
    page: u8,
    index: u8,
}

#[cfg(test)]
impl FakeEc {
    pub fn new(base: u16) -> Self {
        FakeEc { memory: vec![0; 0x10000], writes: Vec::new(), fail_write_to: None, busy: false, port_writes: 0, base, page: 0xFF, index: 0 }
    }

    fn address(&self) -> u16 {
        (u16::from(self.page) << 8) | u16::from(self.index)
    }

    fn port(&mut self, name: &CStr, input: &[u64]) -> Result<u64, ()> {
        let port = input[0] as u16;
        if name == c"ioctl_pio_inb" {
            if port == self.base + 4 && self.busy {
                return Ok(0x00);
            }
            return Ok(if port == self.base + 6 { u64::from(self.memory[usize::from(self.address())]) } else { 0xFF });
        }
        self.port_writes += 1;
        let value = input[1] as u8;
        match port.wrapping_sub(self.base) {
            4 => self.page = value,
            5 => self.index = value,
            6 => {
                if self.fail_write_to == Some(self.address()) {
                    return Err(());
                }
                let address = self.address();
                self.memory[usize::from(address)] = value;
                self.writes.push((address, value));
            }
            _ => {}
        }
        Ok(0)
    }
}

/// Run a driver against [`FakeEc`] through the real module wrapper.
#[cfg(test)]
pub(crate) fn with_fake_ec(ec: &mut FakeEc, run: impl FnOnce(PawnModule<'_>)) {
    unsafe extern "system" fn execute(
        handle: HANDLE, name: *const c_char, input: *const u64, input_len: usize, output: *mut u64,
        len: usize, returned: *mut usize,
    ) -> HRESULT {
        // SAFETY: the fake handle points to the FakeEc below; the wrapper passes valid slices.
        unsafe {
            let ec = &mut *handle.cast::<FakeEc>();
            let input = std::slice::from_raw_parts(input, input_len);
            match ec.port(CStr::from_ptr(name), input) {
                Ok(value) => {
                    *returned = len;
                    if len == 1 {
                        *output = value;
                    }
                    0
                }
                Err(()) => -1,
            }
        }
    }
    unsafe extern "system" fn open(_: *mut HANDLE) -> HRESULT { -1 }
    unsafe extern "system" fn load(_: HANDLE, _: *const u8, _: usize) -> HRESULT { -1 }
    unsafe extern "system" fn close(_: HANDLE) -> HRESULT { 0 }
    let dll = PawnDll {
        open, load, execute, close,
        _library: libloading::os::windows::Library::this().unwrap().into(),
    };
    run(PawnModule { dll: &dll, handle: (ec as *mut FakeEc).cast() });
}

#[cfg(test)]
#[test]
fn a_refused_library_and_a_failed_check_are_reported_differently() {
    use crate::protect::ProtectionError;
    let path = Path::new(r"C:\Program Files\PawnIO\PawnIOLib.dll");
    let refused = protection_error(path, ProtectionError::Refused("Untrusted write access on C:\\Program Files\\PawnIO".into())).to_string();
    assert!(refused.contains("can be changed by non-administrators") && refused.contains("Reinstall PawnIO"), "{refused}");
    let unchecked = protection_error(path, ProtectionError::Unchecked("Access is denied.".into())).to_string();
    assert!(unchecked.contains("could not be checked") && unchecked.contains("Access is denied."), "{unchecked}");
    assert!(!unchecked.contains("non-administrators") && !unchecked.contains("Reinstall"), "{unchecked}");
}

#[cfg(test)]
#[test]
fn a_library_without_the_pawnio_exports_reports_the_first_missing_one() {
    // The test executable itself exports none of the PawnIOLib functions, so no
    // driver or DLL is loaded here.
    let this = libloading::os::windows::Library::this().unwrap().into();
    let Err(error) = PawnDll::resolve(this) else { panic!("the test executable has no PawnIO exports") };
    assert!(matches!(error, PawnError::Symbol("pawnio_open", libloading::Error::GetProcAddress { .. })), "{error:?}");
    assert_eq!(error.to_string(), "missing PawnIO export pawnio_open: GetProcAddress failed");
}
