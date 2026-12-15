//! The global ISA bus mutex, ported from `reference/lhm/Mutexes.cs`.
//!
//! Every Super I/O / NCT6687D access batch must run while this global mutex is
//! held, so the PoC does not race HWiNFO, Fan Control or any other tool sharing
//! the same lock (`Mutexes.cs:25`: `Global\Access_ISABUS.HTP.Method`).

use std::ptr;

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, HANDLE, LocalFree, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::System::Threading::{
    CreateMutexExW, MUTEX_ALL_ACCESS, ReleaseMutex, WaitForSingleObject,
};

use crate::pawnio::to_wide;

/// Same mutex name as `Mutexes.cs:25`.
pub const ISA_BUS_MUTEX_NAME: &str = "Global\\Access_ISABUS.HTP.Method";

/// Same DACL as `Mutexes.cs:34` (World SID, full control), written as SDDL so
/// non-elevated processes sharing the lock can still open it.
const SECURITY_DESCRIPTOR_SDDL: &str = "D:(A;;GA;;;WD)";

#[derive(Debug)]
pub enum MutexError {
    Create(&'static str, u32),
    Wait(u32),
    Timeout,
}

impl std::fmt::Display for MutexError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MutexError::Create(name, e) => {
                write!(f, "failed to create/open mutex \"{name}\": Win32 error {e}")
            }
            MutexError::Wait(e) => write!(f, "waiting on the bus mutex failed: Win32 error {e}"),
            MutexError::Timeout => write!(f, "timed out waiting for the bus mutex"),
        }
    }
}

impl std::error::Error for MutexError {}

/// Create-or-open the global ISA bus mutex (`Mutexes.cs:30-51`).
pub struct IsaBusMutex {
    handle: HANDLE,
}

impl IsaBusMutex {
    pub fn open() -> Result<Self, MutexError> {
        Self::named(ISA_BUS_MUTEX_NAME)
    }

    pub(crate) fn named(name: &'static str) -> Result<Self, MutexError> {
        let handle = unsafe { create_or_open_mutex(name)? };
        Ok(Self { handle })
    }

    /// Wait for the mutex with a timeout (`Mutexes.cs:116-134`). An abandoned
    /// mutex is treated as acquired, like LHM's `AbandonedMutexException` catch.
    pub fn lock(&self, timeout_ms: u32) -> Result<IsaBusGuard<'_>, MutexError> {
        match unsafe { WaitForSingleObject(self.handle, timeout_ms) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(IsaBusGuard { mutex: self }),
            WAIT_TIMEOUT => Err(MutexError::Timeout),
            // The only remaining value is WAIT_FAILED; GetLastError says why.
            _ => Err(MutexError::Wait(unsafe { GetLastError() })),
        }
    }
}

/// RAII guard: the mutex is released when the guard is dropped
/// (`Mutexes.cs:71-74`, `ReleaseIsaBus`).
pub struct IsaBusGuard<'a> {
    mutex: &'a IsaBusMutex,
}

impl Drop for IsaBusGuard<'_> {
    fn drop(&mut self) {
        // ReleaseMutex only fails if the calling thread does not own the mutex,
        // which the guard type makes impossible in normal use.
        unsafe {
            ReleaseMutex(self.mutex.handle);
        }
    }
}

impl Drop for IsaBusMutex {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.handle); }
    }
}

unsafe fn create_or_open_mutex(bus: &'static str) -> Result<HANDLE, MutexError> {
    unsafe {
        let sddl = to_wide(SECURITY_DESCRIPTOR_SDDL);
        let mut security_descriptor: *mut core::ffi::c_void = ptr::null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut security_descriptor,
            ptr::null_mut(),
        ) == 0
        {
            return Err(MutexError::Create(bus, GetLastError()));
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: u32::try_from(size_of::<SECURITY_ATTRIBUTES>()).unwrap_or(0),
            lpSecurityDescriptor: security_descriptor,
            bInheritHandle: 0,
        };
        let name = to_wide(bus);
        let handle = CreateMutexExW(&attributes, name.as_ptr(), 0, MUTEX_ALL_ACCESS);
        LocalFree(security_descriptor);
        if handle.is_null() {
            Err(MutexError::Create(bus, GetLastError()))
        } else {
            Ok(handle)
        }
    }
}
