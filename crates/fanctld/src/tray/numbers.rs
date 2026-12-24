//! Small transparent numeric icons. No font or UI toolkit in the engine.
use super::*;
use fanctl_core::config::{Config, SOURCE_CPU_PACKAGE, SOURCE_GPU_CORE};
use fanctl_engine::{Inputs, TickOutput};

#[derive(Default, Clone, PartialEq)]
pub(crate) struct Sample {
    name: String,
    color: u32,
    value: Option<i16>,
}

pub(crate) fn sample(out: &mut Vec<Sample>, config: &Config, inputs: &Inputs, tick: &TickOutput) {
    out.resize_with(config.tray_sensors.len(), Sample::default);
    for (slot, pin) in out.iter_mut().zip(&config.tray_sensors) {
        let value = match pin.source.as_str() {
            SOURCE_CPU_PACKAGE => inputs.cpu_package,
            SOURCE_GPU_CORE => inputs.gpu_core,
            name => tick
                .sensors
                .iter()
                .enumerate()
                .find(|(_, s)| s.0 == name)
                .filter(|(i, _)| tick.sensor_valid.get(*i) == Some(&true))
                .and_then(|(_, s)| s.1),
        };
        if slot.name != pin.source {
            slot.name.clone_from(&pin.source);
        }
        slot.color = pin.rgb().unwrap_or(0xffffff);
        slot.value = value
            .filter(|v| v.is_finite() && (-99.0..=999.0).contains(v))
            .map(|v| v.round() as i16);
    }
}

// Three-by-five digit masks, most significant pixel first.
const DIGITS: [u16; 11] = [
    0b111_101_101_101_111,
    0b010_110_010_010_111,
    0b111_001_111_100_111,
    0b111_001_111_001_111,
    0b101_101_111_001_001,
    0b111_100_111_001_111,
    0b111_100_111_101_111,
    0b111_001_010_010_010,
    0b111_101_111_101_111,
    0b111_101_111_001_111,
    0b000_000_111_000_000,
];

const SIDE: usize = 16;
const MASK: usize = 40 + SIDE * SIDE * 4;
fn bitmap(text: &str, rgb: u32) -> [u8; MASK + SIDE * 4] {
    // BITMAPINFOHEADER, bottom-up BGRA pixels, then the DWORD-aligned AND mask.
    let mut bytes = [0u8; MASK + SIDE * 4];
    for (offset, n) in [(0, 40u32), (4, 16), (8, 32), (12, 0x00200001)] {
        bytes[offset..offset + 4].copy_from_slice(&n.to_le_bytes());
    }
    bytes[MASK..].fill(255);
    let sx = if text.len() > 2 { 1 } else { 2 };
    let left = (SIDE - (text.len() * 4 - 1) * sx) / 2;
    for (col, ch) in text.bytes().enumerate() {
        let glyph = DIGITS[if ch == b'-' {
            10
        } else {
            usize::from(ch - b'0')
        }];
        for y in 0..10 {
            for x in 0..3 * sx {
                if glyph & (1 << (14 - (y / 2 * 3 + x / sx))) == 0 {
                    continue;
                }
                let px = left + col * 4 * sx + x;
                let row = 12 - y;
                let offset = 40 + (row * 16 + px) * 4;
                bytes[offset..offset + 4].copy_from_slice(&(0xff000000 | rgb).to_le_bytes());
                bytes[MASK + row * 4 + px / 8] &= !(0x80 >> (px % 8));
            }
        }
    }
    bytes
}

#[derive(Default)]
pub(super) struct Numbers {
    visible: Vec<Option<Sample>>,
    digits: String,
    tooltip: String,
}

fn notify(hwnd: HWND, slot: usize) -> NOTIFYICONDATAW {
    // SAFETY: the shell accepts a zero-initialized notification with size and ID.
    let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = hwnd;
    data.uID = TRAY_ID + 1 + slot as u32;
    data
}

impl Numbers {
    pub(super) fn sync(&mut self, hwnd: HWND, samples: &[Sample]) {
        for i in samples.len()..self.visible.len() {
            let data = notify(hwnd, i);
            unsafe {
                Shell_NotifyIconW(NIM_DELETE, &data);
            }
        }
        self.visible.resize_with(samples.len(), || None);
        for (i, (cached, s)) in self.visible.iter_mut().zip(samples).enumerate() {
            if cached.as_ref() == Some(s) {
                continue;
            }
            use std::fmt::Write;
            let text = &mut self.digits;
            text.clear();
            match s.value {
                Some(v) => write!(text, "{v}").unwrap(),
                None => text.push('-'),
            }
            let bytes = bitmap(text, s.color);
            let size = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16);
            // SAFETY: a complete icon resource lives through the synchronous call.
            let icon = unsafe {
                CreateIconFromResourceEx(
                    bytes.as_ptr(),
                    bytes.len() as u32,
                    1,
                    0x00030000,
                    size,
                    size,
                    LR_DEFAULTCOLOR,
                )
            };
            if icon.is_null() {
                continue;
            }
            let mut data = notify(hwnd, i);
            data.uFlags = NIF_ICON | NIF_TIP | NIF_MESSAGE;
            data.uCallbackMessage = WM_TRAY;
            data.hIcon = icon;
            let name = match s.name.as_str() {
                SOURCE_CPU_PACKAGE => "CPU package",
                SOURCE_GPU_CORE => "GPU core",
                other => other,
            };
            let tip = &mut self.tooltip;
            tip.clear();
            match s.value {
                Some(v) => write!(tip, "{name} · {v} °C").unwrap(),
                None => write!(tip, "{name} · unavailable").unwrap(),
            }
            copy_tip(&mut data.szTip, tip);
            let ok = publish_icon(&data);
            // SAFETY: Explorer copies the icon before return. Drop our copy on every path.
            unsafe { DestroyIcon(icon) };
            if ok {
                let previous = cached.get_or_insert_default();
                previous.name.clone_from(&s.name);
                previous.color = s.color;
                previous.value = s.value;
            } else {
                *cached = None;
            }
        }
    }

    pub(super) fn first_visible(&self) -> Option<u32> {
        self.visible.iter().position(Option::is_some).map(|i| TRAY_ID + 1 + i as u32)
    }

    pub(super) fn invalidated(&mut self) {
        self.visible.fill(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn windows_accepts_the_generated_resource_at_two_scales() {
        let bytes = bitmap("42", 0x1267ab);
        for size in [16, 32] {
            // Headless resource validation. No notification is sent to Explorer.
            let icon = unsafe {
                CreateIconFromResourceEx(bytes.as_ptr(), bytes.len() as u32, 1, 0x00030000, size, size, LR_DEFAULTCOLOR)
            };
            assert!(!icon.is_null());
            assert_ne!(unsafe { DestroyIcon(icon) }, 0);
        }
    }

    #[test]
    fn only_successfully_added_icons_replace_the_main_icon() {
        let mut icons = Numbers { visible: vec![None, Some(Sample::default())], ..Default::default() };
        assert_eq!(icons.first_visible(), Some(TRAY_ID+2));
        icons.invalidated();
        assert_eq!(icons.first_visible(), None);
        assert_eq!(Numbers::default().first_visible(), None);
    }

    #[test]
    fn color_alpha_digit_width_and_missing_icon() {
        for label in ["-", "0", "47", "100", "-99", "999"] {
            let bytes = bitmap(label, 0x123456);
            let mut ink = 0;
            for (i, &px) in bytes[40..MASK].as_chunks::<4>().0.iter().enumerate() {
                let transparent = bytes[MASK + (i / 16) * 4 + i % 16 / 8] & (0x80 >> (i % 8)) != 0;
                if transparent {
                    assert_eq!(px, [0; 4]);
                } else {
                    ink += 1;
                    assert_eq!(px, [0x56, 0x34, 0x12, 255]);
                }
            }
            assert!(ink > 0 && ink < 256);
        }
        assert_ne!(bitmap("-", 1), bitmap("0", 1));
    }
    #[test]
    fn missing_sensor_is_never_shown_as_a_failsafe_temperature() {
        use fanctl_core::config::TraySensor;
        let mut cfg = Config::example();
        let mut engine = fanctl_engine::Engine::new(&cfg);
        cfg.tray_sensors = [SOURCE_CPU_PACKAGE, SOURCE_GPU_CORE, &cfg.sensors[0].name]
            .map(|source| TraySensor {
                source: source.into(),
                color: "#123ABC".into(),
            })
            .to_vec();
        let mut icons = vec![];
        let inputs = Inputs {
            cpu_package: None,
            gpu_core: Some(42.6),
        };
        sample(&mut icons, &cfg, &inputs, engine.tick(0.0, &inputs));
        assert_eq!(
            icons.iter().map(|s| s.value).collect::<Vec<_>>(),
            [None, Some(43), None]
        );
        assert_eq!(icons[1].color, 0x123abc);
        cfg.tray_sensors.clear();
        sample(&mut icons, &cfg, &inputs, engine.tick(1.0, &inputs));
        assert!(icons.is_empty());
    }

    #[test]
    #[ignore = "uses the interactive Windows notification area with a temporary hidden window"]
    fn shell_reconciles_retained_and_lost_icons() {
        use windows_sys::Win32::Foundation::RECT;
        use windows_sys::Win32::UI::Shell::{NOTIFYICONIDENTIFIER, Shell_NotifyIconGetRect};
        use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow};
        use std::ptr::null_mut;

        // SAFETY: STATIC is a system window class. The window stays hidden and
        // lives on this test thread. No daemon or hardware access is involved.
        let hwnd = unsafe {
            CreateWindowExW(0, wide("STATIC").as_ptr(), null_mut(), 0, 0, 0, 0, 0,
                null_mut(), null_mut(), null_mut(), null_mut())
        };
        assert!(!hwnd.is_null());
        struct Cleanup(Tray);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                self.0.remove();
                // SAFETY: this test owns the window on the current thread.
                unsafe { DestroyWindow(self.0.hwnd) };
            }
        }
        let mut guard = Cleanup(Tray::new(hwnd));
        let tray = &mut guard.0;
        let registered = |id| {
            let key = NOTIFYICONIDENTIFIER {
                cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32, hWnd: hwnd, uID: id, ..Default::default()
            };
            // SAFETY: valid identifier and writable rectangle for this call.
            unsafe { Shell_NotifyIconGetRect(&key, &mut RECT::default()) >= 0 }
        };
        let state = || [TRAY_ID, TRAY_ID + 1, TRAY_ID + 2].map(registered);
        let mut samples = [
            Sample { name: "Test CPU".into(), color: 0xff0000, value: Some(63) },
            Sample { name: "Test GPU".into(), color: 0x00ff00, value: None },
        ];
        tray.add("Test starting");
        tray.sync_sensors(&samples, "Test running");
        assert_eq!(state(), [false, true, true]);

        // A taskbar recreation notification does not guarantee all IDs disappeared.
        tray.add("Test restarting");
        samples[0].value = Some(47);
        samples[1].value = Some(50);
        tray.sync_sensors(&samples, "Test running");
        assert_eq!(state(), [false, true, true], "Explorer retained the old numbers");
        assert_eq!(tray.numbers.visible[1].as_ref().unwrap().value, Some(50));

        tray.sync_sensors(&[], "Test paused");
        assert_eq!(state(), [true, false, false]);
        tray.add("Test still paused");
        tray.sync_sensors(&samples, "Test resumed");
        assert_eq!(state(), [false, true, true], "Explorer retained the main icon");

        tray.remove();
        assert_eq!(state(), [false, false, false]);
        tray.add("Test clean restart");
        tray.sync_sensors(&samples, "Test running");
        assert_eq!(state(), [false, true, true]);
    }
}
