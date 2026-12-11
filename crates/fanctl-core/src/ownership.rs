//! Machine-wide write exclusion and recovery state shared by the privileged writers.
use std::io;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, GetLastError};
use windows_sys::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, REG_DWORD, RRF_RT_REG_DWORD, RegGetValueW, RegSetKeyValueW,
};
use windows_sys::Win32::System::Threading::{CreateMutexW, OpenMutexW};
use windows_sys::w;

/// The handle's lifetime is the lease. Opening an existing object never grants ownership.
pub fn acquire() -> io::Result<OwnedHandle> {
    acquire_named(w!("Global\\mdfan-hardware-writer"))
}

/// A new writer checks the maintenance barrier after taking its lease. Setup holds the
/// barrier from before requesting hand-back until every program file is in place.
pub fn acquire_writer() -> io::Result<OwnedHandle> {
    let lease = acquire()?;
    check_maintenance(w!("Global\\mdfan-file-maintenance"))?;
    Ok(lease)
}

fn check_maintenance(name: *const u16) -> io::Result<()> {
    let handle = unsafe { OpenMutexW(0x0010_0000, 0, name) }; // SYNCHRONIZE
    if handle.is_null() {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) { return Ok(()); }
        return Err(error);
    }
    drop(unsafe { OwnedHandle::from_raw_handle(handle) });
    Err(io::Error::other("mdfan installation or removal is in progress"))
}

fn acquire_named(name: *const u16) -> io::Result<OwnedHandle> {
    // SAFETY: name points to a terminated string, Windows returns a new owned handle.
    let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name) };
    let error = unsafe { GetLastError() };
    if handle.is_null() {
        return Err(io::Error::from_raw_os_error(error as i32));
    }
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    if error == ERROR_ALREADY_EXISTS {
        return Err(io::Error::new(io::ErrorKind::WouldBlock, "another mdfan hardware writer is active"));
    }
    Ok(handle)
}

/// Persist the recovery obligation before the first manual write. A killed process cannot
/// accidentally certify hand-back. All callers that change the mask hold the writer lease.
pub fn pending() -> io::Result<u32> {
    let mut mask = 0u32;
    let mut size = 4;
    let result = unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, w!("SOFTWARE\\mdfan"), w!("PendingHeaders"),
            RRF_RT_REG_DWORD, std::ptr::null_mut(), (&raw mut mask).cast(), &mut size)
    };
    match result {
        0 => Ok(mask),
        ERROR_FILE_NOT_FOUND => Ok(0),
        error => Err(io::Error::from_raw_os_error(error as i32)),
    }
}

pub fn mark_header(index: usize, pending_restore: bool) -> io::Result<()> {
    let mask = pending()?;
    let bit = 1u32.checked_shl(index as u32).ok_or_else(|| io::Error::other("invalid header"))?;
    let next = if pending_restore { mask | bit } else { mask & !bit };
    if next == mask { return Ok(()); }
    let result = unsafe {
        RegSetKeyValueW(HKEY_LOCAL_MACHINE, w!("SOFTWARE\\mdfan"), w!("PendingHeaders"),
            REG_DWORD, (&raw const next).cast(), 4)
    };
    if result == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(result as i32)) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn maintenance_blocks_new_writers_until_files_are_in_place() {
        let name: Vec<u16> = format!("Local\\mdfan-test-gate-{}\0", std::process::id()).encode_utf16().collect();
        let gate = acquire_named(name.as_ptr()).unwrap();
        assert!(check_maintenance(name.as_ptr()).is_err());
        drop(gate);
        check_maintenance(name.as_ptr()).unwrap();
    }

    #[test]
    fn another_writer_cannot_enter_until_the_lease_drops() {
        let name: Vec<u16> = format!("Local\\mdfan-test-{}\0", std::process::id()).encode_utf16().collect();
        let first = acquire_named(name.as_ptr()).unwrap();
        assert_eq!(acquire_named(name.as_ptr()).unwrap_err().kind(), io::ErrorKind::WouldBlock);
        drop(first);
        acquire_named(name.as_ptr()).unwrap();
    }
}
