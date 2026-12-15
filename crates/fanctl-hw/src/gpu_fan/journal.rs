//! Same-boot recovery under the machine-wide writer lease.
use std::ptr::{null, null_mut};
use windows_sys::Win32::{Foundation::ERROR_FILE_NOT_FOUND, System::Registry::*};
use windows_sys::w;
const VALUE: *const u16 = w!("PendingV1");
const SIZE: usize = 44; // GPU- plus UUID, then little-endian fan mask

fn decode(b: &[u8]) -> Result<(&str, u32), String> {
    if b.len() != SIZE
        || !b.starts_with(b"GPU-")
        || !b[4..40].iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => c.is_ascii_hexdigit(),
        })
    {
        return Err("invalid NVIDIA recovery record or UUID".into());
    }
    let mask = u32::from_le_bytes(b[40..].try_into().unwrap());
    if !(1..=0xffff).contains(&mask) {
        return Err("invalid NVIDIA recovery mask".into());
    }
    Ok((std::str::from_utf8(&b[..40]).unwrap(), mask))
}
pub(super) fn load() -> Result<Option<(String, u32)>, String> {
    let mut bytes = [0u8; SIZE];
    let mut len = SIZE as u32;
    // SAFETY: the output length matches the fixed buffer.
    let rc = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\mdfan\\NvidiaRecovery"),
            VALUE,
            RRF_RT_REG_BINARY,
            null_mut(),
            bytes.as_mut_ptr().cast(),
            &mut len,
        )
    };
    match rc {
        ERROR_FILE_NOT_FOUND => Ok(None),
        0 if len as usize == SIZE => decode(&bytes).map(|(id, mask)| Some((id.into(), mask))),
        _ => Err(format!(
            "reading NVIDIA recovery record ({rc}, {len} bytes)"
        )),
    }
}
pub(super) fn store(uuid: &str, mask: u32) -> Result<(), String> {
    let mut bytes = [0u8; SIZE];
    if uuid.len() != 40 {
        return Err("invalid NVIDIA UUID length".into());
    }
    bytes[..40].copy_from_slice(uuid.as_bytes());
    bytes[40..].copy_from_slice(&mask.to_le_bytes());
    if mask != 0 {
        decode(&bytes)?;
    }
    let mut parent = null_mut();
    let mut key = null_mut();
    // SAFETY: constant NUL-terminated names; close all opened handles. Keep the
    // shared parent durable and only the GPU-specific child volatile.
    let rc = unsafe {
        let rc = RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\mdfan"),
            0,
            null(),
            REG_OPTION_NON_VOLATILE,
            KEY_CREATE_SUB_KEY,
            null(),
            &mut parent,
            null_mut(),
        );
        if rc != 0 {
            return Err(format!("opening mdfan recovery key: {rc}"));
        }
        let rc = RegCreateKeyExW(
            parent,
            w!("NvidiaRecovery"),
            0,
            null(),
            REG_OPTION_VOLATILE,
            KEY_SET_VALUE,
            null(),
            &mut key,
            null_mut(),
        );
        RegCloseKey(parent);
        if rc != 0 {
            return Err(format!("opening NVIDIA recovery key: {rc}"));
        }
        let rc = if mask == 0 {
            RegDeleteValueW(key, VALUE)
        } else {
            RegSetValueExW(key, VALUE, 0, REG_BINARY, bytes.as_ptr(), SIZE as u32)
        };
        RegCloseKey(key);
        rc
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(format!("updating NVIDIA recovery record: {rc}"))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_malformed_identity_and_masks() {
        let mut b = *b"GPU-12345678-1234-1234-1234-123456789abc\x03\0\0\0";
        assert_eq!(decode(&b).unwrap().1, 3);
        assert!(decode(&b[..43]).is_err());
        b[9] = 0;
        assert!(decode(&b).is_err());
        b[9] = b'1';
        for m in [0u32, 65536] {
            b[40..].copy_from_slice(&m.to_le_bytes());
            assert!(decode(&b).is_err());
        }
    }
}
