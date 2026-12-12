//! Machine-wide write exclusion and recovery state shared by the privileged writers.
use std::io;
use std::os::windows::io::OwnedHandle;
use windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows_sys::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, REG_DWORD, RRF_RT_REG_DWORD, RegGetValueW, RegSetKeyValueW,
};
use windows_sys::w;

use crate::object_security::{self, Created, Found};

pub const WRITER_LEASE: &str = "Global\\mdfan-hardware-writer";
pub const MAINTENANCE_BARRIER: &str = "Global\\mdfan-file-maintenance";

/// The handle's lifetime is the lease. Opening an existing object never grants ownership.
/// A lease another program created first is an error that says so ([`object_security`]).
pub fn acquire() -> io::Result<OwnedHandle> {
    acquire_named(WRITER_LEASE)
}

/// A new writer checks the maintenance barrier after taking its lease. Setup holds the
/// barrier from before requesting hand-back until every program file is in place.
pub fn acquire_writer() -> io::Result<OwnedHandle> {
    let lease = acquire()?;
    check_maintenance(MAINTENANCE_BARRIER)?;
    Ok(lease)
}

/// A barrier that an administrator, SYSTEM or this account did not make is ignored: Setup and
/// the PawnIO helper refuse to start while another program holds the name, so no maintenance
/// can be in progress behind it. Callers run elevated, so "access denied" is such a barrier.
fn check_maintenance(name: &str) -> io::Result<()> {
    match object_security::find_mutex(name)? {
        Found::Absent | Found::Squatted => Ok(()),
        Found::Trusted => Err(io::Error::other("mdfan installation or removal is in progress")),
    }
}

fn acquire_named(name: &str) -> io::Result<OwnedHandle> {
    match object_security::create_mutex(name)? {
        Created::New(handle) => Ok(handle),
        Created::Existing(_) => Err(io::Error::new(io::ErrorKind::WouldBlock, "another mdfan hardware writer is active")),
    }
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
        let name = format!("Local\\mdfan-test-gate-{}", std::process::id());
        let gate = acquire_named(&name).unwrap();
        assert!(check_maintenance(&name).is_err());
        drop(gate);
        check_maintenance(&name).unwrap();
    }

    #[test]
    fn another_writer_cannot_enter_until_the_lease_drops() {
        let name = format!("Local\\mdfan-test-{}", std::process::id());
        let first = acquire_named(&name).unwrap();
        assert_eq!(acquire_named(&name).unwrap_err().kind(), io::ErrorKind::WouldBlock);
        drop(first);
        acquire_named(&name).unwrap();
    }

    #[test]
    fn a_squatted_lease_is_an_error_but_a_squatted_barrier_is_ignored() {
        use std::os::windows::io::FromRawHandle;
        let name = format!("Local\\mdfan-test-squat-{}", std::process::id());
        let descriptor = object_security::Descriptor::parse("D:P(A;;GA;;;SY)(A;;0x100000;;;OW)").unwrap();
        let attributes = windows_sys::Win32::Security::SECURITY_ATTRIBUTES {
            nLength: size_of::<windows_sys::Win32::Security::SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.as_ptr(),
            bInheritHandle: 0,
        };
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let raw = unsafe { windows_sys::Win32::System::Threading::CreateMutexW(&attributes, 0, wide.as_ptr()) };
        assert!(!raw.is_null());
        let _squatter = unsafe { OwnedHandle::from_raw_handle(raw) };
        assert!(object_security::is_squatted(&acquire_named(&name).unwrap_err()));
        check_maintenance(&name).unwrap();
    }
}
