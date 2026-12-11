//! Validate the kernel object's security before using a named telemetry mapping.
use windows_sys::Win32::Foundation::{HANDLE, LocalFree};
use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_KERNEL_OBJECT};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACL, DACL_SECURITY_INFORMATION, GetAce, IsWellKnownSid,
    OWNER_SECURITY_INFORMATION, PSID, WinBuiltinAdministratorsSid, WinLocalSystemSid,
};

pub const READ_CONTROL_ACCESS: u32 = 0x0002_0000;

fn privileged(sid: PSID) -> bool {
    !sid.is_null() && unsafe {
        IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0 || IsWellKnownSid(sid, WinLocalSystemSid) != 0
    }
}

fn read_access_only(mask: u32) -> bool {
    // GENERIC_READ, READ_CONTROL, SECTION_QUERY and SECTION_MAP_READ.
    mask & !(0x8000_0000 | READ_CONTROL_ACCESS | 0x0001 | 0x0004) == 0
}

/// # Safety
/// The caller owns a live section handle with READ_CONTROL. Only an administrator or
/// SYSTEM can assign one of these owners. A mere matching name/header proves nothing.
pub unsafe fn trusted(handle: HANDLE) -> bool {
    let mut owner = std::ptr::null_mut();
    let mut acl: *mut ACL = std::ptr::null_mut();
    let mut descriptor = std::ptr::null_mut();
    let result = unsafe { GetSecurityInfo(handle, SE_KERNEL_OBJECT, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
        &mut owner, std::ptr::null_mut(), &mut acl, std::ptr::null_mut(), &mut descriptor) };
    if result != 0 { return false; }
    let valid = privileged(owner) && !acl.is_null() && (0..u32::from(unsafe { (*acl).AceCount })).all(|i| {
        let mut raw = std::ptr::null_mut();
        if unsafe { GetAce(acl, i, &mut raw) } == 0 { return false; }
        let ace = raw.cast::<ACCESS_ALLOWED_ACE>();
        // Only the standard allow entries produced by mdfan are accepted.
        unsafe { (*ace).Header.AceType == 0 && (privileged((&raw mut (*ace).SidStart).cast()) || read_access_only((*ace).Mask)) }
    });
    unsafe { LocalFree(descriptor) };
    valid
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ordinary_readers_cannot_change_the_section_or_its_permissions() {
        assert!(read_access_only(0x20005));
        for right in [2, 0x40000, 0x80000, 0x40000000, 0x10000000] {
            assert!(!read_access_only(right | 4));
        }
    }
}
