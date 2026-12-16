//! LibreHardwareMonitor 920c7823, IT87XX.cs SetControl, TrySaveDefaultFanPwmControl
//! and RestoreDefaultFanPwmControl. The primary chip has no secondary EC gate.
use super::{DUTY, It8689e, LpcPort, MODE};
use std::ptr::{null, null_mut};
use windows_sys::Win32::System::Registry::*;
use windows_sys::w;

const MAIN: u8 = 0x13;

pub(super) trait Registers {
    fn read(&self, index: u8) -> Result<u8, String>;
    fn put(&self, index: u8, value: u8) -> Result<(), String>;

    fn output(&self, i: usize, on: bool) -> Result<(), String> {
        if i < 3 {
            let main = self.read(MAIN)?;
            let mask = 1 << i;
            let next = if on { main | mask } else { main & !mask };
            if next != main {
                self.put(MAIN, next)?;
            }
        }
        Ok(())
    }
}

impl Registers for It8689e<'_> {
    fn read(&self, index: u8) -> Result<u8, String> {
        self.reg(index).map_err(|e| e.to_string())
    }
    fn put(&self, index: u8, value: u8) -> Result<(), String> {
        let p = LpcPort::attach(&self.module, 0x2e, 0x2f);
        let err = |e: crate::pawnio::PawnError| e.to_string();
        p.write_io_port(self.base + 5, index).map_err(err)?;
        if p.read_io_port(self.base + 5).map_err(err)? != index {
            return Err("IT8689E index changed before write".into());
        }
        p.write_io_port(self.base + 6, value).map_err(err)?;
        if p.read_io_port(self.base + 5).map_err(err)? != index || self.read(index)? != value {
            return Err(format!("IT8689E register {index:#04x} write not confirmed"));
        }
        Ok(())
    }
}

pub(super) fn manual(reg: &impl Registers, i: usize, raw: u8) -> Result<(), String> {
    reg.output(i, true)?;
    reg.put(MODE[i], 0x7f)?;
    reg.put(DUTY[i], raw)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Bios {
    index: usize,
    mode: u8,
    duty: u8,
    enabled: bool,
}

impl Bios {
    pub(super) fn capture(reg: &impl Registers, i: usize) -> Result<Self, String> {
        let mode = reg.read(MODE[i])?;
        if mode & 0x80 == 0 {
            return Err("IT8689E header already manual; cannot establish BIOS defaults".into());
        }
        let duty = reg.read(DUTY[i])?;
        let enabled = i < 3 && reg.read(MAIN)? & (1 << i) != 0;
        Ok(Self {
            index: i,
            mode,
            duty,
            enabled,
        })
    }

    pub(super) fn restore(&self, reg: &impl Registers, i: usize) -> Result<(), String> {
        if self.index != i || self.mode & 0x80 == 0 {
            return Err("invalid IT8689E BIOS state".into());
        }
        reg.put(MODE[i], self.mode)?;
        reg.output(i, self.enabled)?;
        reg.put(DUTY[i], self.duty)?;
        // A later write can invalidate an earlier readback. Keep recovery armed on any mismatch.
        if Self::capture(reg, i)? != *self {
            return Err("IT8689E final BIOS state differs from saved state".into());
        }
        Ok(())
    }

    fn packed(self) -> u32 {
        u32::from_le_bytes([
            self.mode,
            self.duty,
            u8::from(self.enabled),
            0xa0 | self.index as u8,
        ])
    }

    fn unpack(i: usize, word: u32) -> Result<Self, String> {
        let [mode, duty, on, tag] = word.to_le_bytes();
        if tag != (0xa0 | i as u8) || mode & 0x80 == 0 || on > 1 || (i >= 3 && on != 0) {
            return Err("invalid IT8689E recovery record".into());
        }
        Ok(Self {
            index: i,
            mode,
            duty,
            enabled: on != 0,
        })
    }

    // The pending mask alone cannot reconstruct the firmware temperature selector.
    // Store the original bytes before arming PendingHeaders. Volatile keys survive a
    // process crash but cannot replay stale defaults after a Windows restart.
    pub(super) fn persist(self) -> Result<(), String> {
        let name = crate::pawnio::to_wide(&format!("Header{}", self.index));
        let mut key = null_mut();
        let word = self.packed();
        // Keep the volatile driver-specific subkey separate from the durable
        // mdfan key used by PendingHeaders, even on a first-ever control.
        let mut parent = null_mut();
        unsafe {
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
                w!("IT8689E"),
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
                return Err(format!("opening IT8689E recovery key: {rc}"));
            }
            let rc = RegSetValueExW(
                key,
                name.as_ptr(),
                0,
                REG_DWORD,
                (&raw const word).cast(),
                4,
            );
            RegCloseKey(key);
            if rc != 0 {
                return Err(format!("saving IT8689E recovery state: {rc}"));
            }
        }
        Ok(())
    }

    pub(super) fn load(i: usize) -> Result<Option<Self>, String> {
        let name = crate::pawnio::to_wide(&format!("Header{i}"));
        let mut word = 0u32;
        let mut size = 4;
        let rc = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                w!("SOFTWARE\\mdfan\\IT8689E"),
                name.as_ptr(),
                RRF_RT_REG_DWORD,
                null_mut(),
                (&raw mut word).cast(),
                &mut size,
            )
        };
        match rc {
            0 if size == 4 => Self::unpack(i, word).map(Some),
            windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND => Ok(None),
            _ => Err(format!("loading IT8689E recovery state: {rc}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    struct Fake {
        bytes: [Cell<u8>; 256],
        fail: Cell<Option<u8>>,
        ignore: Cell<Option<u8>>,
    }
    impl Registers for Fake {
        fn read(&self, r: u8) -> Result<u8, String> {
            Ok(self.bytes[r as usize].get())
        }
        fn put(&self, r: u8, v: u8) -> Result<(), String> {
            if self.fail.get() == Some(r) {
                return Err("injected failure".into());
            }
            if self.ignore.get() != Some(r) {
                self.bytes[r as usize].set(v);
            }
            Ok(())
        }
    }

    #[test]
    fn save_set_retry_and_recover_preserve_other_outputs() {
        for i in 0..5 {
            let f = Fake {
                bytes: std::array::from_fn(|_| Cell::new(0)),
                fail: Cell::new(None),
                ignore: Cell::new(None),
            };
            assert!(Bios::capture(&f, i).is_err());
            f.put(MODE[i], 0x82).unwrap();
            f.put(DUTY[i], 97).unwrap();
            f.put(MAIN, 0xa0).unwrap();
            let b = Bios::capture(&f, i).unwrap();
            assert!(Bios::unpack((i + 1) % 5, b.packed()).is_err());
            assert!(Bios::unpack(i, b.packed() & !0x80).is_err());
            let saved = Bios::unpack(i, b.packed()).unwrap();
            assert_eq!(saved, b);
            f.fail.set(Some(DUTY[i]));
            assert!(manual(&f, i, 160).is_err());
            assert_eq!(f.read(MODE[i]).unwrap(), 0x7f);
            f.fail.set(None);
            manual(&f, i, 160).unwrap();
            assert_eq!(f.read(DUTY[i]).unwrap(), 160);
            assert_eq!(
                f.read(MAIN).unwrap(),
                if i < 3 { 0xa0 | 1 << i } else { 0xa0 }
            );
            f.put(MAIN, f.read(MAIN).unwrap() | 8).unwrap();
            f.fail.set(Some(DUTY[i]));
            assert!(saved.restore(&f, i).is_err());
            f.fail.set(None);
            f.ignore.set(Some(DUTY[i]));
            assert!(saved.restore(&f, i).is_err(), "auto mode alone is not a complete restore");
            f.ignore.set(None);
            saved.restore(&f, i).unwrap();
            assert_eq!(f.read(MAIN).unwrap(), 0xa8);
            assert_eq!(Bios::capture(&f, i).unwrap(), b);
        }
    }
}
