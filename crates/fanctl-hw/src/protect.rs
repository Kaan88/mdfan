//! Native form of the installation ACL policy in `installer/check-install-tree.ps1`
//! (`Assert-ProtectedAcl`, `Assert-ProtectedItem`, `Assert-ProtectedFile`), for files an
//! elevated process loads. No child process: the logon task starts the engine elevated with
//! the user's environment, and an interpreter started from there could load user code.

use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path};

use windows_sys::Win32::Foundation::{ERROR_SUCCESS, LocalFree};
use windows_sys::Win32::Security::Authorization::{ConvertSidToStringSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT};
use windows_sys::Win32::Security::{
    ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce, INHERIT_ONLY_ACE, OWNER_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, GetFileAttributesW, INVALID_FILE_ATTRIBUTES,
};

/// Owners and grantees that may change protected files: SYSTEM, Administrators, TrustedInstaller.
const TRUSTED: [&str; 3] = [
    "S-1-5-18",
    "S-1-5-32-544",
    "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464",
];
const CREATOR_OWNER: &str = "S-1-3-0";
/// Generic all/write, WRITE_OWNER, WRITE_DAC, DELETE, attributes, delete-child and data.
const WRITES: u32 = 0x500D_0156;
/// On folders above the item, creating unrelated siblings does not permit replacing it.
const ANCESTOR_WRITES: u32 = 0x500D_0150;

const ACCESS_ALLOWED: u8 = 0x0;
/// Plain, object and callback deny entries: they never grant anything.
const ACCESS_DENIED: [u8; 4] = [0x1, 0x6, 0xA, 0xC];

/// Why a file was not accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtectionError {
    /// The policy refused the file or a folder above it.
    Refused(String),
    /// The check itself could not run (a missing folder, an API failure).
    Unchecked(String),
}

impl std::fmt::Display for ProtectionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProtectionError::Refused(why) | ProtectionError::Unchecked(why) => f.write_str(why),
        }
    }
}

/// Check `path` (an existing file), its folder and every folder above it: trusted owners, a
/// DACL that gives no write, delete or permission rights to other accounts, no reparse points.
pub fn verify_protected_file(path: &Path) -> Result<(), ProtectionError> {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir)) {
        return Err(ProtectionError::Refused(format!("not a plain absolute path: {}", path.display())));
    }
    let attributes = attributes(path)?;
    if attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
        return Err(ProtectionError::Refused(format!("not a file: {}", path.display())));
    }
    check_item(path, attributes, false)?;
    for (depth, dir) in path.ancestors().skip(1).enumerate() {
        check_item(dir, attributes_of_dir(dir)?, depth > 0)?;
    }
    Ok(())
}

fn attributes_of_dir(dir: &Path) -> Result<u32, ProtectionError> {
    let attributes = attributes(dir)?;
    if attributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
        return Err(ProtectionError::Refused(format!("not a folder: {}", dir.display())));
    }
    Ok(attributes)
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn attributes(path: &Path) -> Result<u32, ProtectionError> {
    let name = wide(path);
    // SAFETY: a NUL-terminated path.
    let attributes = unsafe { GetFileAttributesW(name.as_ptr()) };
    if attributes == INVALID_FILE_ATTRIBUTES {
        let error = std::io::Error::last_os_error();
        return Err(ProtectionError::Unchecked(format!("reading the attributes of {}: {error}", path.display())));
    }
    Ok(attributes)
}

/// A security descriptor returned by `GetNamedSecurityInfoW`, freed on drop.
struct Descriptor(PSECURITY_DESCRIPTOR);

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: allocated by GetNamedSecurityInfoW and released once here.
        unsafe { LocalFree(self.0) };
    }
}

fn sid_string(sid: PSID) -> Option<String> {
    let mut text = std::ptr::null_mut();
    // SAFETY: a SID inside a live descriptor; the string is LocalAlloc'd and freed below.
    unsafe {
        if ConvertSidToStringSidW(sid, &mut text) == 0 {
            return None;
        }
        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
        let value = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text.cast());
        Some(value)
    }
}

fn check_item(path: &Path, attributes: u32, ancestor: bool) -> Result<(), ProtectionError> {
    let shown = path.display();
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(ProtectionError::Refused(format!("Reparse point in the path: {shown}")));
    }
    let name = wide(path);
    let mut owner: PSID = std::ptr::null_mut();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut raw: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: valid out pointers; the descriptor owns the owner SID and DACL.
    let status = unsafe {
        GetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut raw,
        )
    };
    if status != ERROR_SUCCESS {
        let error = std::io::Error::from_raw_os_error(status as i32);
        return Err(ProtectionError::Unchecked(format!("reading the permissions of {shown}: {error}")));
    }
    let _descriptor = Descriptor(raw);
    let owner = if owner.is_null() { None } else { sid_string(owner) };
    if owner.as_deref().is_none_or(|sid| !TRUSTED.contains(&sid)) || dacl.is_null() {
        return Err(ProtectionError::Refused(format!("Unprotected owner or DACL on {shown}")));
    }
    let writes = if ancestor { ANCESTOR_WRITES } else { WRITES };
    // SAFETY: a valid DACL inside the live descriptor.
    let count = unsafe { (*dacl).AceCount };
    for index in 0..u32::from(count) {
        let mut ace = std::ptr::null_mut();
        // SAFETY: index < AceCount; GetAce returns a pointer into the DACL.
        if unsafe { GetAce(dacl, index, &mut ace) } == 0 {
            let error = std::io::Error::last_os_error();
            return Err(ProtectionError::Unchecked(format!("reading the permissions of {shown}: {error}")));
        }
        // SAFETY: every ACE starts with an ACE_HEADER.
        let header = unsafe { ace.cast::<ACE_HEADER>().read_unaligned() };
        if ACCESS_DENIED.contains(&header.AceType) {
            continue;
        }
        let inherit_only = u32::from(header.AceFlags) & INHERIT_ONLY_ACE != 0;
        if header.AceType != ACCESS_ALLOWED {
            // An entry type the policy does not interpret: only inheritable-only entries on
            // folders above the item are harmless.
            if inherit_only && ancestor {
                continue;
            }
            return Err(ProtectionError::Refused(format!("Untrusted write access on {shown}")));
        }
        // ACCESS_ALLOWED_ACE: header, 32-bit mask, then the SID.
        // SAFETY: an allowed ACE is at least header + mask + a SID.
        let (mask, sid) = unsafe { (ace.cast::<u8>().add(4).cast::<u32>().read_unaligned(), ace.cast::<u8>().add(8)) };
        let sid = sid_string(sid.cast()).ok_or_else(|| ProtectionError::Refused(format!("Unreadable entry on {shown}")))?;
        if TRUSTED.contains(&sid.as_str()) || (inherit_only && (ancestor || sid == CREATOR_OWNER)) {
            continue;
        }
        if mask & writes != 0 {
            return Err(ProtectionError::Refused(format!("Untrusted write access on {shown}")));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn a_system_library_passes_and_a_user_writable_one_is_refused() {
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\kernel32.dll");
        verify_protected_file(&system).unwrap();
        let dir = std::env::temp_dir().join(format!("mdfan-pawnio-acl-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let planted = dir.join("PawnIOLib.dll");
        std::fs::write(&planted, b"not a library").unwrap();
        let refused = verify_protected_file(&planted);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(matches!(&refused, Err(ProtectionError::Refused(why)) if why.contains("Unprotected owner") || why.contains("Untrusted write")), "{refused:?}");
        // A missing folder means the check could not run, not that the file was refused.
        assert!(matches!(verify_protected_file(Path::new(r"C:\no such folder\PawnIOLib.dll")), Err(ProtectionError::Unchecked(_))));
        assert!(matches!(verify_protected_file(Path::new(r"C:\Windows\..\Windows\System32\kernel32.dll")), Err(ProtectionError::Refused(_))));
        assert!(matches!(verify_protected_file(&system.with_file_name("")), Err(ProtectionError::Refused(_))));
    }

    #[test]
    fn the_installed_pawnio_library_passes_when_present() {
        let path = Path::new(r"C:\Program Files\PawnIO\PawnIOLib.dll");
        if path.is_file() {
            verify_protected_file(path).unwrap();
        }
    }
}
