//! Choose numeric tray icons from the unelevated editor. All changes remain
//! pending until Apply. The engine only receives validated sources and colors.
use fanctl_core::config::{Config, SOURCE_CPU_PACKAGE, SOURCE_GPU_CORE, TraySensor};
use windows_sys::Win32::Foundation::POINT;
use windows_sys::Win32::UI::Controls::Dialogs::{
    CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW, ChooseColorW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, HMENU, MF_POPUP, MF_STRING,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu,
};

struct Menu(HMENU);
impl Menu {
    fn new() -> Option<Self> {
        let handle = unsafe { CreatePopupMenu() };
        (!handle.is_null()).then_some(Self(handle))
    }

    fn append(&self, flags: u32, id: usize, label: &str) -> bool {
        let wide: Vec<_> = label.replace('&', "&&").encode_utf16().chain([0]).collect();
        // SAFETY: the string is terminated; the menu copies it during this call.
        unsafe { AppendMenuW(self.0, flags, id, wide.as_ptr()) != 0 }
    }
}

impl Drop for Menu {
    fn drop(&mut self) {
        // Attached submenus are owned and destroyed by the root menu.
        unsafe {
            DestroyMenu(self.0);
        }
    }
}

fn colorref(value: u32) -> u32 {
    ((value & 255) << 16) | (value & 0xff00) | ((value >> 16) & 255)
}

fn set(pins: &mut Vec<TraySensor>, source: &str, rgb: Option<u32>) {
    let pos = pins.iter().position(|p| p.source == source);
    if let Some(rgb) = rgb {
        let color = format!("#{rgb:06X}");
        if let Some(i) = pos {
            pins[i].color = color;
        } else {
            pins.push(TraySensor {
                source: source.to_owned(),
                color,
            });
        }
    } else if let Some(i) = pos {
        pins.remove(i);
    }
}

pub(super) fn edit(config: &mut Config) -> bool {
    let hwnd = super::icon::owner();
    if hwnd.is_null() {
        return false;
    }
    let Some(menu) = Menu::new() else {
        return false;
    };
    let names: Vec<&str> = [SOURCE_CPU_PACKAGE, SOURCE_GPU_CORE]
        .into_iter()
        .chain(config.sensors.iter().map(|s| s.name.as_str()))
        .collect();
    for (i, &source) in names.iter().enumerate() {
        let label = match source {
            SOURCE_CPU_PACKAGE => "CPU package",
            SOURCE_GPU_CORE => "GPU core",
            s => s,
        };
        let choose = 2 * i + 1;
        if let Some(pin) = config.tray_sensors.iter().find(|p| p.source == source) {
            let Some(sub) = Menu::new() else { return false };
            if !sub.append(MF_STRING, choose, "Change color…")
                || !sub.append(MF_STRING, choose + 1, "Remove from tray")
                || !menu.append(
                    MF_POPUP,
                    sub.0 as usize,
                    &format!("{label}   {}", pin.color),
                )
            {
                return false;
            }
            std::mem::forget(sub);
        } else if !menu.append(MF_STRING, choose, &format!("Show {label}…")) {
            return false;
        }
    }
    let mut point = POINT::default();
    if unsafe { GetCursorPos(&mut point) } == 0 {
        return false;
    }
    // SAFETY: the owner is the current process window, the root menu stays alive.
    let choice = unsafe {
        TrackPopupMenu(
            menu.0,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            point.x,
            point.y,
            0,
            hwnd,
            std::ptr::null(),
        )
    };
    if choice <= 0 {
        return false;
    }
    let Some(&source) = names.get((choice as usize - 1) / 2) else {
        return false;
    };
    let pins = &mut config.tray_sensors;
    if choice % 2 == 0 {
        set(pins, source, None);
        return true;
    }
    let current = pins
        .iter()
        .find(|p| p.source == source)
        .and_then(TraySensor::rgb)
        .unwrap_or(0xffffff);
    let mut palette = [0xffffff; 16];
    for (cell, pin) in palette.iter_mut().zip(pins.iter()) {
        *cell = colorref(pin.rgb().unwrap_or(0xffffff));
    }
    let mut dialog = CHOOSECOLORW {
        lStructSize: size_of::<CHOOSECOLORW>() as u32,
        hwndOwner: hwnd,
        rgbResult: colorref(current),
        lpCustColors: palette.as_mut_ptr(),
        Flags: CC_RGBINIT | CC_FULLOPEN,
        ..Default::default()
    };
    // SAFETY: the 16 writable custom colors remain alive throughout the modal call.
    if unsafe { ChooseColorW(&mut dialog) } == 0 {
        return false;
    }
    set(pins, source, Some(colorref(dialog.rgbResult)));
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn colors_are_independent_and_removal_preserves_other_sources() {
        let mut cfg = Config::example();
        let before = cfg.clone();
        assert_eq!(colorref(0x123456), 0x563412);
        let name = cfg.sensors[0].name.clone();
        set(&mut cfg.tray_sensors, &name, Some(0x123456));
        set(&mut cfg.tray_sensors, SOURCE_GPU_CORE, Some(0x112233));
        set(&mut cfg.tray_sensors, &name, Some(0x0022ff));
        assert!(!crate::logic::pending(&before, &cfg).is_empty());
        crate::logic::rename_sensor(&mut cfg, 0, "Renamed");
        assert_eq!(cfg.tray_sensors[0].source, "Renamed");
        assert_eq!(cfg.tray_sensors[0].color, "#0022FF");
        set(&mut cfg.tray_sensors, SOURCE_GPU_CORE, None);
        assert_eq!(cfg.tray_sensors.len(), 1);
        assert_eq!(Config::from_toml(&cfg.to_toml()).unwrap(), cfg);
    }
}
