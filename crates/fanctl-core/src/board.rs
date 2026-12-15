//! Motherboard identities and the mapping from chip channels to physical headers.

use crate::config::{CHANNEL_COUNT, Channel, PUMP_MIN_DUTY};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeaderRole {
    Cpu,
    Pump,
    /// Dual-purpose connector. Treat as a pump until explicitly assigned a case fan.
    FanOrPump,
    System,
}

#[derive(Clone, Copy, Debug)]
pub struct Header {
    pub name: &'static str,
    /// Whether this header supports a tachometer signal from a connected fan.
    pub has_tach: bool,
    pub role: HeaderRole,
}

impl Header {
    pub fn has_speed_signal(&self, channel: Option<&Channel>) -> bool {
        self.has_tach && channel.is_none_or(|channel| channel.tach)
    }

    pub fn configured(mut self, channel: Option<&Channel>) -> Self {
        if self.role == HeaderRole::FanOrPump {
            self.role = if channel.is_some_and(|c| c.case_fan) { HeaderRole::System } else { HeaderRole::Pump };
        }
        self
    }

    pub fn min_duty(self) -> u8 {
        if matches!(self.role, HeaderRole::Pump | HeaderRole::FanOrPump) {
            PUMP_MIN_DUTY
        } else {
            0
        }
    }
}

#[derive(Debug)]
pub struct BoardDescription {
    pub name: &'static str,
    pub manufacturer: &'static str,
    pub product: &'static str,
    pub chip: &'static str,
    /// In the chip driver's channel order.
    pub headers: &'static [Header],
}

pub static BOARDS: &[BoardDescription] = &[BoardDescription {
    name: "MSI MPG Z790 Carbon WiFi",
    manufacturer: "Micro-Star International Co., Ltd.",
    product: "MPG Z790 CARBON WIFI (MS-7D89)",
    chip: "NCT6687D",
    headers: &[
        Header {
            name: "CPU_FAN",
            has_tach: true,
            role: HeaderRole::Cpu,
        },
        Header {
            name: "PUMP_FAN",
            has_tach: true,
            role: HeaderRole::Pump,
        },
        Header {
            name: "SYS_FAN1",
            has_tach: true,
            role: HeaderRole::System,
        },
        Header {
            name: "SYS_FAN2",
            has_tach: true,
            role: HeaderRole::System,
        },
        Header {
            name: "SYS_FAN3",
            has_tach: true,
            role: HeaderRole::System,
        },
        Header {
            name: "SYS_FAN4",
            has_tach: true,
            role: HeaderRole::System,
        },
        Header {
            name: "SYS_FAN5",
            has_tach: true,
            role: HeaderRole::System,
        },
        Header {
            name: "SYS_FAN6",
            has_tach: true,
            role: HeaderRole::System,
        },
    ],
}, BoardDescription {
    name: "Gigabyte B650 GAMING X AX V2",
    manufacturer: "Gigabyte Technology Co., Ltd.",
    product: "B650 GAMING X AX V2",
    chip: "IT8689E",
    // V2 has five connectors. See docs/boards/gigabyte-b650-gaming-x-ax-v2.md.
    headers: &[
        Header { name: "CPU_FAN", has_tach: true, role: HeaderRole::Cpu },
        Header { name: "SYS_FAN1", has_tach: true, role: HeaderRole::System },
        Header { name: "SYS_FAN2", has_tach: true, role: HeaderRole::System },
        Header { name: "SYS_FAN3_PUMP", has_tach: true, role: HeaderRole::FanOrPump },
        Header { name: "CPU_OPT", has_tach: true, role: HeaderRole::FanOrPump },
    ],
}];

/// Reference board for the demo, parity replay and existing test fixtures.
pub const MSI_MPG_Z790_CARBON_WIFI: &BoardDescription = &BOARDS[0];

impl BoardDescription {
    pub fn check_chip(&self, chip: &str, channels: usize) -> Result<(), String> {
        if self.chip != chip {
            return Err(self.unsupported(&format!("expected {}, detected {chip}", self.chip)));
        }
        if self.headers.len() > channels || self.headers.len() > CHANNEL_COUNT {
            return Err(self.unsupported("the driver or status block has too few channels"));
        }
        Ok(())
    }

    pub fn unsupported(&self, reason: &str) -> String {
        format!("{} ({reason})", unsupported_board(self.name))
    }
}

pub fn lookup(manufacturer: &str, product: &str) -> Option<&'static BoardDescription> {
    BOARDS.iter().find(|board| {
        board.manufacturer.eq_ignore_ascii_case(manufacturer.trim())
            && board.product.eq_ignore_ascii_case(product.trim())
    })
}

pub fn by_name(name: &str) -> Option<&'static BoardDescription> {
    BOARDS.iter().find(|board| board.name == name)
}

pub fn unsupported_board(name: &str) -> String {
    format!("unsupported board: {name}. See docs/ADDING-A-BOARD.md")
}

#[derive(Clone, Debug)]
pub struct BoardIdentity {
    pub name: String,
    pub description: Option<&'static BoardDescription>,
}

impl BoardIdentity {
    pub fn from_strings(manufacturer: &str, product: &str) -> Self {
        let description = lookup(manufacturer, product);
        let name = match description {
            Some(board) => board.name.to_owned(),
            None if !product.trim().is_empty() => product.trim().to_owned(),
            None if !manufacturer.trim().is_empty() => manufacturer.trim().to_owned(),
            None => "unknown motherboard".to_owned(),
        };
        Self { name, description }
    }

    #[cfg(windows)]
    pub fn read() -> Self {
        let manufacturer = bios_value("BaseBoardManufacturer");
        let product = bios_value("BaseBoardProduct");
        Self::from_strings(&manufacturer, &product)
    }

    pub fn supported(&self) -> Result<&'static BoardDescription, String> {
        self.description.ok_or_else(|| unsupported_board(&self.name))
    }
}

#[cfg(windows)]
fn bios_value(name: &str) -> String {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};

    let wide = |text: &str| text.encode_utf16().chain(std::iter::once(0)).collect::<Vec<_>>();
    let key = wide(r"HARDWARE\DESCRIPTION\System\BIOS");
    let name = wide(name);
    let mut data = [0u16; 512];
    let mut bytes = size_of_val(&data) as u32;
    // SAFETY: key and name are terminated and data has room for the reported input capacity.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            data.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if status != 0 {
        return String::new();
    }
    decode_identity(&data, bytes as usize).unwrap_or_default()
}

#[cfg(any(windows, test))]
fn decode_identity(data: &[u16], bytes: usize) -> Option<String> {
    if !bytes.is_multiple_of(2) { return None; }
    let stored = data.get(..bytes / 2)?;
    let end = stored.iter().position(|&unit| unit == 0)?;
    if stored[end..].iter().any(|&unit| unit != 0) { return None; }
    String::from_utf16(&stored[..end]).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_registry_identities_never_match_a_supported_prefix() {
        assert_eq!(decode_identity(&[65, 0, 0, 66], 6).as_deref(), Some("A"));
        for (units, bytes) in [(&[65, 0, 66][..], 6), (&[65, 0], 3), (&[65], 2), (&[0xd800, 0], 4), (&[65], 8)] {
            assert!(decode_identity(units, bytes).is_none());
        }
    }

    #[test]
    fn finds_the_registered_board_and_its_roles() {
        let board = lookup("Micro-Star International Co., Ltd.", "MPG Z790 CARBON WIFI (MS-7D89)").unwrap();
        assert_eq!(board.name, MSI_MPG_Z790_CARBON_WIFI.name);
        let facts: Vec<_> = board
            .headers
            .iter()
            .map(|header| (header.name, header.has_tach))
            .collect();
        assert_eq!(
            facts,
            [
                ("CPU_FAN", true),
                ("PUMP_FAN", true),
                ("SYS_FAN1", true),
                ("SYS_FAN2", true),
                ("SYS_FAN3", true),
                ("SYS_FAN4", true),
                ("SYS_FAN5", true),
                ("SYS_FAN6", true),
            ]
        );
        assert_eq!(board.headers[0].role, HeaderRole::Cpu);
        assert_eq!(board.headers[1].role, HeaderRole::Pump);
        assert!(board.check_chip("NCT6687D", 8).is_ok());
        assert!(board.check_chip("NCT6687DR", 8).is_err());
        assert!(board.check_chip("NCT6687D", 7).is_err());
    }

    #[test]
    fn gigabyte_v2_identity_and_channel_limits() {
        let vendor = "Gigabyte Technology Co., Ltd.";
        let b = lookup(vendor, "b650 gaming x ax v2").unwrap();
        assert!(lookup(vendor, "B650 GAMING X AX").is_none());
        assert!(lookup("Gigabyte", b.product).is_none());
        assert!(b.check_chip("IT8689E", 5).is_ok());
        assert!(b.check_chip("IT8688E", 6).is_err());
        assert!(b.check_chip("IT8689E", 4).is_err());
        let mut cfg = crate::config::Config::generic_for(b);
        assert_eq!(cfg.channels.len(), 5);
        assert_eq!(cfg.channels[4].profile.as_deref(), Some("Pump"));
        cfg.channels[4].min_duty = 49;
        assert!(cfg.validate_for_board(Some(b)).is_err());
        cfg.channels[4].min_duty = 60;
        assert!(cfg.channels[1].profile.is_none());
        assert_eq!(cfg.channels[3].min_duty, 60);
        cfg.validate_for_board(Some(b)).unwrap();
        cfg.channels[3].min_duty = 49;
        assert!(cfg.validate_for_board(Some(b)).is_err());
    }

    #[test]
    fn unknown_boards_are_refused() {
        let id = BoardIdentity::from_strings("Micro-Star International Co., Ltd.", "Unknown model");
        assert!(id.supported().unwrap_err().contains("unsupported board: Unknown model"));
        assert!(lookup("Other manufacturer", MSI_MPG_Z790_CARBON_WIFI.product).is_none());
    }

    #[test]
    fn matching_is_case_insensitive() {
        assert_eq!(
            lookup("micro-STAR international co., ltd.", "mpg z790 carbon wifi (ms-7d89)")
                .unwrap()
                .name,
            MSI_MPG_Z790_CARBON_WIFI.name
        );
    }
}
