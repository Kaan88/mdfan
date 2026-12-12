//! The machine-wide named objects (writer lease, maintenance barrier, engine stop event).
//!
//! They live in `Global\`, where any local user may create a mutex or event first. mdfan
//! creates them with an explicit owner (Administrators) and a DACL for SYSTEM and Administrators
//! only, so no ordinary user can open, hold or signal one mdfan made. When the name exists
//! already, its owner tells who made it: only an administrator or SYSTEM can make
//! Administrators or SYSTEM an object's owner. Any other owner, or an object an elevated mdfan
//! cannot open, means another program took the name first ("squatted"). mdfan then reports
//! that instead of acting as if another mdfan held it.
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, ERROR_INVALID_HANDLE,
    ERROR_INVALID_OWNER, GetLastError, HANDLE, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1, SE_KERNEL_OBJECT,
};
use windows_sys::Win32::Security::{
    EqualSid, GetTokenInformation, IsWellKnownSid, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser, WinBuiltinAdministratorsSid, WinLocalSystemSid,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, GetCurrentProcess, OpenEventW, OpenMutexW, OpenProcessToken,
};

/// Owner Administrators; full access for SYSTEM and Administrators, nobody else; protected from
/// inheriting the namespace's entries.
pub const PRIVATE_SDDL: &str = "O:BAD:P(A;;GA;;;SY)(A;;GA;;;BA)";
pub const READ_CONTROL: u32 = 0x0002_0000;

/// A security descriptor parsed from SDDL, freed on drop.
pub struct Descriptor(PSECURITY_DESCRIPTOR);

impl Descriptor {
    pub fn parse(sddl: &str) -> io::Result<Self> {
        let text = wide(sddl);
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: `text` is NUL-terminated; the descriptor is freed in Drop.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(text.as_ptr(), SDDL_REVISION_1, &mut descriptor, std::ptr::null_mut())
        };
        if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(Self(descriptor)) }
    }

    pub fn as_ptr(&self) -> PSECURITY_DESCRIPTOR {
        self.0
    }

    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: self.0, bInheritHandle: 0 }
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
        unsafe { LocalFree(self.0) };
    }
}

/// SYSTEM or Administrators: owners only an administrator or SYSTEM can assign.
fn privileged(sid: PSID) -> bool {
    // SAFETY: a non-null SID from a security descriptor.
    !sid.is_null() && unsafe {
        IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0 || IsWellKnownSid(sid, WinLocalSystemSid) != 0
    }
}

/// This process's own user. An object it owns came from the same account (an older mdfan run
/// with default security, or an unelevated test), never from another local user.
fn current_user(sid: PSID) -> bool {
    // SAFETY: the token is closed below; the buffer is 8-byte aligned and large enough for a
    // TOKEN_USER with any SID (at most 68 bytes).
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if sid.is_null() || OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 { return false; }
        let mut buffer = [0u64; 32];
        let mut length = 0u32;
        let ok = GetTokenInformation(token, TokenUser, buffer.as_mut_ptr().cast(), size_of_val(&buffer) as u32, &mut length);
        CloseHandle(token);
        ok != 0 && EqualSid((*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid, sid) != 0
    }
}

/// Whether the object behind `handle` (opened with READ_CONTROL) has a trusted owner.
pub fn trusted_owner(handle: &OwnedHandle) -> io::Result<bool> {
    let mut owner: PSID = std::ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: a live handle; `owner` points into `descriptor`, which is freed after the checks.
    let result = unsafe {
        GetSecurityInfo(handle.as_raw_handle(), SE_KERNEL_OBJECT, OWNER_SECURITY_INFORMATION, &mut owner,
            std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), &mut descriptor)
    };
    if result != 0 { return Err(io::Error::from_raw_os_error(result as i32)); }
    let trusted = privileged(owner) || current_user(owner);
    // SAFETY: allocated by GetSecurityInfo.
    unsafe { LocalFree(descriptor) };
    Ok(trusted)
}

#[derive(Debug)]
struct Squatted(String);

impl std::fmt::Display for Squatted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} was created by a program that is not running as an administrator, so mdfan cannot use it. \
            End that program or restart Windows, then start mdfan again.", self.0)
    }
}

impl std::error::Error for Squatted {}

fn squatted(name: &str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, Squatted(name.to_owned()))
}

/// True for the error [`create_mutex`], [`create_event`] or [`find_mutex`] give for a squatted name.
pub fn is_squatted(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|inner| inner.is::<Squatted>())
}

pub enum Created {
    /// This call made the object, with [`PRIVATE_SDDL`].
    New(OwnedHandle),
    /// It existed already and was made by an administrator, SYSTEM or this account.
    Existing(OwnedHandle),
}

/// Creates or opens `name`. The caller runs elevated: every object mdfan makes grants
/// Administrators full access, so an elevated caller denied access found someone else's object.
fn create(name: &str, call: impl Fn(*const SECURITY_ATTRIBUTES, *const u16) -> HANDLE) -> io::Result<Created> {
    let descriptor = Descriptor::parse(PRIVATE_SDDL)?;
    let attributes = descriptor.attributes();
    let text = wide(name);
    let mut handle = call(&attributes, text.as_ptr());
    // SAFETY: read right after the call it belongs to.
    let mut error = unsafe { GetLastError() };
    if handle.is_null() && error == ERROR_INVALID_OWNER {
        // Only an unelevated process cannot name Administrators as owner (the tests). It gets
        // default security, as every mdfan object had before; it owns the object itself.
        handle = call(std::ptr::null(), text.as_ptr());
        // SAFETY: as above.
        error = unsafe { GetLastError() };
    }
    if handle.is_null() {
        // ERROR_INVALID_HANDLE: the name holds another type of object, which mdfan never makes.
        return Err(match error {
            ERROR_ACCESS_DENIED | ERROR_INVALID_HANDLE => squatted(name),
            _ => io::Error::from_raw_os_error(error as i32),
        });
    }
    // SAFETY: a new handle from the create call, owned here.
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    if error != ERROR_ALREADY_EXISTS { return Ok(Created::New(handle)); }
    if trusted_owner(&handle)? { Ok(Created::Existing(handle)) } else { Err(squatted(name)) }
}

pub fn create_mutex(name: &str) -> io::Result<Created> {
    // SAFETY: valid attributes (or null) and a NUL-terminated name; not initially owned.
    create(name, |attributes, name| unsafe { CreateMutexW(attributes, 0, name) })
}

/// A manual-reset event, initially not signalled.
pub fn create_event(name: &str) -> io::Result<Created> {
    // SAFETY: as for create_mutex.
    create(name, |attributes, name| unsafe { CreateEventW(attributes, 1, 0, name) })
}

#[derive(Debug, PartialEq, Eq)]
pub enum Found {
    Absent,
    /// Made by an administrator, SYSTEM or this account.
    Trusted,
    Squatted,
}

/// Whether the mutex `name` exists and who made it, without keeping it open.
pub fn find_mutex(name: &str) -> io::Result<Found> {
    let text = wide(name);
    // SAFETY: a NUL-terminated name; a non-null result is a new handle owned here.
    let handle = unsafe { OpenMutexW(READ_CONTROL, 0, text.as_ptr()) };
    if handle.is_null() {
        let error = io::Error::last_os_error();
        return match error.raw_os_error().map(|code| code as u32) {
            Some(ERROR_FILE_NOT_FOUND) => Ok(Found::Absent),
            Some(ERROR_ACCESS_DENIED | ERROR_INVALID_HANDLE) => Ok(Found::Squatted),
            _ => Err(error),
        };
    }
    // SAFETY: as above.
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    Ok(if trusted_owner(&handle)? { Found::Trusted } else { Found::Squatted })
}

/// Opens the event `name` to signal it, refusing one that someone else made.
pub fn open_event(name: &str, access: u32) -> io::Result<OwnedHandle> {
    let text = wide(name);
    // SAFETY: a NUL-terminated name; a non-null result is a new handle owned here.
    let handle = unsafe { OpenEventW(access | READ_CONTROL, 0, text.as_ptr()) };
    if handle.is_null() {
        let error = io::Error::last_os_error();
        return Err(match error.raw_os_error().map(|code| code as u32) {
            Some(ERROR_ACCESS_DENIED | ERROR_INVALID_HANDLE) => squatted(name),
            _ => error,
        });
    }
    // SAFETY: as above.
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    if trusted_owner(&handle)? { Ok(handle) } else { Err(squatted(name)) }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::GENERIC_ALL;
    use windows_sys::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSidToSidW};
    use windows_sys::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACL, DACL_SECURITY_INFORMATION, GetAce, GetSecurityDescriptorControl, GetSecurityDescriptorDacl,
        GetSecurityDescriptorOwner, SE_DACL_PROTECTED, TOKEN_ELEVATION, TokenElevation,
    };

    const MUTEX_ALL_ACCESS: u32 = 0x001F_0001;

    fn test_name(what: &str) -> String {
        format!("Local\\mdfan-test-object-{what}-{}", std::process::id())
    }

    fn sid_string(sid: PSID) -> String {
        let mut text = std::ptr::null_mut();
        assert_ne!(unsafe { ConvertSidToStringSidW(sid, &mut text) }, 0);
        let value = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, (0..).take_while(|&i| *text.add(i) != 0).count()) });
        unsafe { LocalFree(text.cast()) };
        value
    }

    /// (type, mask, SID) of every entry.
    fn entries(acl: *const ACL) -> Vec<(u8, u32, String)> {
        (0..u32::from(unsafe { (*acl).AceCount })).map(|i| {
            let mut raw = std::ptr::null_mut();
            assert_ne!(unsafe { GetAce(acl, i, &mut raw) }, 0);
            let ace = raw.cast::<ACCESS_ALLOWED_ACE>();
            unsafe { ((*ace).Header.AceType, (*ace).Mask, sid_string((&raw mut (*ace).SidStart).cast())) }
        }).collect()
    }

    fn elevated() -> bool {
        unsafe {
            let mut token = std::ptr::null_mut();
            assert_ne!(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token), 0);
            let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
            let mut length = 0;
            GetTokenInformation(token, TokenElevation, (&raw mut elevation).cast(), size_of::<TOKEN_ELEVATION>() as u32, &mut length);
            CloseHandle(token);
            elevation.TokenIsElevated != 0
        }
    }

    /// A mutex as another program could make it: `sddl` as its security.
    fn squat(name: &str, sddl: &str) -> OwnedHandle {
        let descriptor = Descriptor::parse(sddl).unwrap();
        let attributes = descriptor.attributes();
        let handle = unsafe { CreateMutexW(&attributes, 0, wide(name).as_ptr()) };
        assert!(!handle.is_null());
        unsafe { OwnedHandle::from_raw_handle(handle) }
    }

    #[test]
    fn the_descriptor_names_administrators_owner_and_admits_only_system_and_administrators() {
        let descriptor = Descriptor::parse(PRIVATE_SDDL).unwrap();
        let (mut owner, mut defaulted) = (std::ptr::null_mut(), 0);
        assert_ne!(unsafe { GetSecurityDescriptorOwner(descriptor.as_ptr(), &mut owner, &mut defaulted) }, 0);
        assert_eq!(sid_string(owner), "S-1-5-32-544");
        let (mut present, mut acl, mut control, mut revision) = (0, std::ptr::null_mut(), 0, 0);
        assert_ne!(unsafe { GetSecurityDescriptorDacl(descriptor.as_ptr(), &mut present, &mut acl, &mut defaulted) }, 0);
        assert!(present != 0 && !acl.is_null());
        assert_ne!(unsafe { GetSecurityDescriptorControl(descriptor.as_ptr(), &mut control, &mut revision) }, 0);
        assert_ne!(control & SE_DACL_PROTECTED, 0);
        assert_eq!(entries(acl), [(0, GENERIC_ALL, "S-1-5-18".to_owned()), (0, GENERIC_ALL, "S-1-5-32-544".to_owned())]);
    }

    #[test]
    fn only_system_administrators_or_this_account_are_trusted_owners() {
        for (sid, trusted) in [("S-1-5-18", true), ("S-1-5-32-544", true), ("S-1-5-11", false), ("S-1-1-0", false),
            ("S-1-5-32-545", false), ("S-1-5-21-1-2-3-1001", false), ("S-1-5-4", false)] {
            let mut psid = std::ptr::null_mut();
            assert_ne!(unsafe { ConvertStringSidToSidW(wide(sid).as_ptr(), &mut psid) }, 0);
            assert_eq!(privileged(psid) || current_user(psid), trusted, "{sid}");
            unsafe { LocalFree(psid) };
        }
        assert!(!privileged(std::ptr::null_mut()) && !current_user(std::ptr::null_mut()));
    }

    #[test]
    fn a_created_mutex_carries_the_descriptor_and_a_second_create_finds_it() {
        let name = test_name("dacl");
        let Created::New(handle) = create_mutex(&name).unwrap() else { panic!("fresh name") };
        let (mut owner, mut acl, mut descriptor) = (std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
        assert_eq!(unsafe { GetSecurityInfo(handle.as_raw_handle(), SE_KERNEL_OBJECT, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner, std::ptr::null_mut(), &mut acl, std::ptr::null_mut(), &mut descriptor) }, 0);
        if elevated() {
            assert_eq!(sid_string(owner), "S-1-5-32-544");
            assert_eq!(entries(acl), [(0, MUTEX_ALL_ACCESS, "S-1-5-18".to_owned()), (0, MUTEX_ALL_ACCESS, "S-1-5-32-544".to_owned())]);
        } else {
            assert!(current_user(owner)); // The unelevated fallback: default security.
        }
        unsafe { LocalFree(descriptor) };
        assert!(matches!(create_mutex(&name).unwrap(), Created::Existing(_)));
        assert_eq!(find_mutex(&name).unwrap(), Found::Trusted);
        drop(handle);
        assert_eq!(find_mutex(&name).unwrap(), Found::Absent);
    }

    #[test]
    fn the_kernel_keeps_the_dacl_as_given() {
        // The DACL part alone, so an unelevated run can create it too.
        let name = test_name("roundtrip");
        let handle = squat(&name, &PRIVATE_SDDL[4..]);
        let (mut acl, mut descriptor) = (std::ptr::null_mut(), std::ptr::null_mut());
        assert_eq!(unsafe { GetSecurityInfo(handle.as_raw_handle(), SE_KERNEL_OBJECT, DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(), std::ptr::null_mut(), &mut acl, std::ptr::null_mut(), &mut descriptor) }, 0);
        assert_eq!(entries(acl), [(0, MUTEX_ALL_ACCESS, "S-1-5-18".to_owned()), (0, MUTEX_ALL_ACCESS, "S-1-5-32-544".to_owned())]);
        unsafe { LocalFree(descriptor) };
    }

    #[test]
    fn a_name_someone_else_holds_is_reported_as_squatted() {
        // Locked out: only SYSTEM gets in, and the owner's implicit rights are cut to SYNCHRONIZE.
        let name = test_name("locked");
        let _squatter = squat(&name, "D:P(A;;GA;;;SY)(A;;0x100000;;;OW)");
        let error = create_mutex(&name).err().expect("squatted");
        assert!(is_squatted(&error) && error.to_string().contains(&name), "{error}");
        assert_eq!(find_mutex(&name).unwrap(), Found::Squatted);
        assert!(is_squatted(&open_event(&name, 2).unwrap_err()));
        // Another type of object under the name.
        let name = test_name("type");
        let event = match create_event(&name).unwrap() { Created::New(event) | Created::Existing(event) => event };
        assert!(is_squatted(&create_mutex(&name).err().expect("an event")));
        assert_eq!(find_mutex(&name).unwrap(), Found::Squatted);
        drop(event);
        assert!(!is_squatted(&io::Error::other("other")));
    }
}
