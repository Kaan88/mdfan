//! IT8689E readings and control. LibreHardwareMonitor 920c7823, Hardware/Motherboard/Lpc/
//! LpcIO.cs (DetectIT87), IT87XX.cs (Update), KernelDriver/PawnIo/LpcPort.cs
//! and KernelDriver/RawSuperIoRegister.cs. Caller holds the ISA mutex throughout.
use crate::chip::{ChannelReading, Chip, SavedChannel, Snapshot};
use crate::pawnio::{LPC_IO_BIN, PawnDll, PawnModule};
use crate::superio::{DetectError, LpcPort};
use std::any::Any;

// Only the five wired channels on B650 GAMING X AX V2.
const TACH: [u8; 5] = [0x0d, 0x0e, 0x0f, 0x80, 0x82];
const HIGH: [u8; 5] = [0x18, 0x19, 0x1a, 0x81, 0x83];
const MODE: [u8; 5] = [0x15, 0x16, 0x17, 0x7f, 0xa7];
const DUTY: [u8; 5] = [0x63, 0x6b, 0x73, 0x7b, 0xa3];
mod control;
use control::{Bios, Registers};
pub struct It8689e<'a> {
    module: PawnModule<'a>,
    base: u16,
    revision: u8,
}

fn probe(port: &LpcPort<'_>) -> Result<(u16, u8), DetectError> {
    use DetectError::Io;
    let id = port.read_word(0x20).map_err(Io)?;
    match id {
        0x8689 => {}
        0 | 0xffff => return Err(DetectError::NoChip),
        _ => return Err(DetectError::UnknownChips(vec![(id, 0x2e)])),
    }
    port.find_bars().map_err(Io)?;
    port.write_byte(7, 4).map_err(Io)?;
    let base = port.read_word(0x60).map_err(Io)?;
    std::thread::sleep(std::time::Duration::from_millis(1));
    if port.read_word(0x60).map_err(Io)? != base {
        return Err(DetectError::AddressVerification {
            register_port: 0x2e,
        });
    }
    if base < 0x100 || base & 0xf007 != 0 {
        return Err(DetectError::InvalidBase {
            address: base,
            register_port: 0x2e,
        });
    }
    Ok((base, port.read_byte(0x22).map_err(Io)? & 0xf))
}

// Only the five channels on revision 2 have been physically verified (PR #25).
fn verified_channel(revision: u8, index: usize) -> bool {
    revision == 2 && index < 5 && index < TACH.len()
}

impl It8689e<'_> {
    fn reg(&self, index: u8) -> Result<u8, DetectError> {
        use DetectError::Io;
        let p = LpcPort::attach(&self.module, 0x2e, 0x2f);
        p.write_io_port(self.base + 5, index).map_err(Io)?;
        let data = p.read_io_port(self.base + 6).map_err(Io)?;
        if p.read_io_port(self.base + 5).map_err(Io)? != index {
            return Err(DetectError::InvalidMonitor("register index changed"));
        }
        Ok(data)
    }

    fn ensure_control(&self, i: usize) -> Result<(), String> {
        if !verified_channel(self.revision, i) {
            return Err("unsupported IT8689E revision or channel".into());
        }
        self.check().map_err(|e| e.to_string())
    }

    fn check(&self) -> Result<(), DetectError> {
        if self.reg(6)? & 0x60 != 0
            || !matches!(self.reg(0x58)?, 0x90 | 0x7f)
            || self.reg(0)? & 0x10 == 0
        {
            return Err(DetectError::InvalidMonitor(
                "unexpected IT8689E bank, vendor or configuration",
            ));
        }
        Ok(())
    }
}

// IT87XX.cs Update reads signed bytes starting at 0x29. Reject
// disconnected, negative, zero and saturated inputs independently of fan reads.
fn temperatures(mut read: impl FnMut(u8) -> Option<u8>) -> [Option<u8>; 3] {
    fanctl_core::config::BOARD_INPUTS.map(|input| {
        read(0x29 + input - 1).filter(|value| (1..=126).contains(value))
    })
}

fn sample(
    i: usize,
    mut read: impl FnMut(u8) -> Result<u8, DetectError>,
) -> Result<ChannelReading, DetectError> {
    if i >= TACH.len() {
        return Err(DetectError::InvalidMonitor("unwired channel"));
    }
    let rpm = if i >= 3 && read(0x0c)? & (1 << (i + 1)) == 0 {
        None
    } else {
        match u16::from_le_bytes([read(TACH[i])?, read(HIGH[i])?]) {
            0..=63 => None,
            0xffff => Some(0),
            count => Some((675000.0 / f64::from(count)).round() as u16),
        }
    };
    let manual = read(MODE[i])? & 0x80 == 0;
    // In auto mode the extended register is not the live output.
    let pwm_out = if manual { Some(read(DUTY[i])?) } else { None };
    Ok(ChannelReading {
        rpm,
        pwm_out,
        manual: Some(manual),
    })
}

impl Chip for It8689e<'_> {
    fn detect(dll: &PawnDll) -> Result<Box<dyn Chip + '_>, DetectError> {
        use DetectError::Io;
        let module = dll.open_module(LPC_IO_BIN).map_err(Io)?;
        let port = LpcPort::new(&module, 0x2e, 0x2f).map_err(Io)?;
        let result = (|| {
            for key in [0x87, 1, 0x55, 0x55] {
                port.write_io_port(0x2e, key).map_err(Io)?;
            }
            probe(&port)
        })();
        port.write_byte(2, 2).map_err(Io)?;
        let (base, revision) = result?;
        let chip = It8689e {
            module,
            base,
            revision,
        };
        chip.check()?;
        Ok(Box::new(chip))
    }
    fn name(&self) -> &'static str {
        "IT8689E"
    }
    fn details(&self) -> String {
        format!(
            "IT8689E rev {:X}, port 0x2E, base {:#06X}",
            self.revision, self.base
        )
    }
    fn channel_count(&self) -> usize {
        TACH.len()
    }
    fn read_channel(&self, i: usize) -> Result<ChannelReading, String> {
        self.check()
            .and_then(|()| sample(i, |r| self.reg(r)))
            .map_err(|e| e.to_string())
    }
    fn read_snapshot(&self) -> Snapshot {
        let mut s = Snapshot::default();
        if let Err(e) = self.check() {
            s.error = Some(e.to_string());
            return s;
        }
        s.board_temps = temperatures(|reg| self.reg(reg).ok());
        for i in 0..self.channel_count() {
            match sample(i, |r| self.reg(r)) {
                Ok(c) => s.channels[i] = c,
                Err(e) => {
                    s.error.get_or_insert_with(|| e.to_string());
                }
            }
        }
        s
    }
    fn save(&self, i: usize) -> Result<SavedChannel, String> {
        self.ensure_control(i)?;
        let bios = Bios::capture(self, i)?;
        bios.persist()?;
        Ok(Box::new(bios))
    }

    fn write(&self, i: usize, raw: u8) -> Result<(), String> {
        self.ensure_control(i)?;
        control::manual(self, i, raw)
    }

    fn restore(&self, i: usize, saved: &dyn Any) -> Result<(), String> {
        self.ensure_control(i)?;
        saved
            .downcast_ref::<Bios>()
            .ok_or("wrong IT8689E saved state")?
            .restore(self, i)
    }

    fn release_to_auto(&self, i: usize, recorded: bool) -> Result<bool, String> {
        self.ensure_control(i)?;
        let manual = self.read(MODE[i])? & 0x80 == 0;
        // Never guess the automatic temperature selector from the manual value 0x7f.
        if recorded && let Some(bios) = Bios::load(i)? {
            bios.restore(self, i)?;
        } else if manual {
            return Err("no saved IT8689E BIOS state for this boot; restart the computer".into());
        }
        Ok(manual)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn motherboard_temperature_registers_are_read_only_and_independent() {
        assert_eq!(temperatures(|r| match r {
            0x29 => Some(34), 0x2a => Some(48), 0x2d => Some(43), _ => panic!(),
        }), [Some(34), Some(48), Some(43)]);
        for invalid in [None, Some(0), Some(127), Some(128), Some(255)] {
            assert_eq!(temperatures(|r| if r == 0x2a { invalid } else { Some(40) }),
                [Some(40), None, Some(40)]);
        }
    }

    #[test]
    fn only_revision_two_and_the_five_verified_headers_allow_control() {
        for revision in 0..=15 {
            for index in 0..=6 {
                assert_eq!(verified_channel(revision, index), revision == 2 && index <= 4);
            }
        }
    }

    #[test]
    fn rpm_duty_and_mode() {
        let mut r = [0u8; 256];
        r[0x0c] = 0x20;
        r[0x82] = 0xa3;
        r[0x83] = 2;
        r[0xa3] = 128;
        let s = sample(4, |a| Ok(r[a as usize])).unwrap();
        assert_eq!(
            (s.rpm, s.manual, s.pwm_out),
            (Some(1000), Some(true), Some(128))
        );
        r[0xa7] = 0x80;
        r[0x82] = 255;
        r[0x83] = 255;
        let s = sample(4, |a| Ok(r[a as usize])).unwrap();
        assert_eq!((s.rpm, s.manual, s.pwm_out), (Some(0), Some(false), None));
        assert_eq!(sample(3, |a| Ok(r[a as usize])).unwrap().rpm, None);
        assert_eq!(sample(0, |_| Ok(0)).unwrap().rpm, None);
        assert!(sample(5, |_| panic!()).is_err());
        assert!(sample(2, |_| Err(DetectError::NoChip)).is_err());
    }
}
