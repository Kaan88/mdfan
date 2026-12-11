//! The status block's named shared memory, created by the engine.
//!
//! The engine runs elevated and the window does not, so the section gets an explicit security
//! descriptor: full access for SYSTEM and Administrators, read for interactive users. Without it
//! the elevated token's default DACL would keep the window out. The name is in the `Local\`
//! namespace, so only processes of this logon session see it at all.

use fanctl_core::status::{SHM_NAME, StatusBlock, publish};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
};

/// SYSTEM and Administrators: all; interactive users: read.
const SDDL: &str = "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GR;;;IU)";

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

pub struct Section {
    map: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
}

impl Section {
    pub fn create() -> Result<Self, String> {
        let sddl = wide(SDDL);
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: `sddl` is NUL-terminated; the descriptor is freed with LocalFree below.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut descriptor, std::ptr::null_mut())
        };
        if ok == 0 {
            return Err(format!("the status block's security descriptor failed: {}", std::io::Error::last_os_error()));
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let name = wide(SHM_NAME);
        let size = size_of::<StatusBlock>() as u32;
        // SAFETY: a pagefile-backed section of `size` bytes; the name and attributes outlive the call.
        let map = unsafe { CreateFileMappingW(INVALID_HANDLE_VALUE, &attributes, PAGE_READWRITE, 0, size, name.as_ptr()) };
        let create_error = std::io::Error::last_os_error();
        // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
        unsafe { LocalFree(descriptor) };
        if map.is_null() {
            return Err(format!("the status block could not be created: {create_error}"));
        }
        // SAFETY: `map` is the section just created; the view is unmapped in Drop.
        let view = unsafe { MapViewOfFile(map, FILE_MAP_WRITE, 0, 0, 0) };
        if view.Value.is_null() {
            let error = std::io::Error::last_os_error();
            // SAFETY: the handle is ours.
            unsafe { CloseHandle(map) };
            return Err(format!("the status block could not be mapped: {error}"));
        }
        let section = Section { map, view };
        section.publish(&StatusBlock { pid: std::process::id(), ..StatusBlock::default() });
        Ok(section)
    }

    pub fn publish(&self, block: &StatusBlock) {
        // SAFETY: the view is a writable mapping of at least size_of::<StatusBlock>() bytes,
        // page-aligned, and only this process writes it.
        unsafe { publish(self.view.Value.cast::<StatusBlock>(), block) };
    }
}

impl Drop for Section {
    fn drop(&mut self) {
        // SAFETY: both were created in `create` and are released once.
        unsafe {
            UnmapViewOfFile(self.view);
            CloseHandle(self.map);
        }
    }
}
