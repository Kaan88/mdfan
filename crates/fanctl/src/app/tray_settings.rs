//! Choose numeric tray icons from the unelevated editor. All changes remain
//! pending until Apply. The engine only receives validated sources and colors.
use super::{FanApp, Layout, Message, T};
use fanctl_core::config::{Config, SOURCE_CPU_PACKAGE, SOURCE_GPU_CORE, TraySensor};
use mdshared_ui::controls::{button::Kind, menu_button::MenuButton};
use mdshared_ui::dropdown::InputOutcome;
use mdshared_ui::host::{Cx, Event};
use mdshared_ui::menu::{Item, Menu};
use windows_sys::Win32::UI::Controls::Dialogs::{
    CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW, ChooseColorW,
};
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

#[derive(Clone)]
pub(super) enum Action {
    Toggle(String),
    Color(String),
}

pub(super) struct Picker {
    pub menu: Option<Menu<Action>>,
    button: MenuButton,
}

impl Default for Picker {
    fn default() -> Self {
        Self {
            menu: None,
            button: MenuButton::new("Tray icons", Kind::Secondary),
        }
    }
}

fn items(config: &Config) -> Vec<Item<Action>> {
    let mut items = Vec::new();
    for source in [SOURCE_CPU_PACKAGE, SOURCE_GPU_CORE]
        .into_iter()
        .chain(config.sensors.iter().map(|s| s.name.as_str()))
    {
        let name = match source {
            SOURCE_CPU_PACKAGE => "CPU package",
            SOURCE_GPU_CORE => "GPU core",
            s => s,
        };
        let pin = config.tray_sensors.iter().find(|p| p.source == source);
        items.push(Item::new(Action::Toggle(source.into()), name).checked(pin.is_some()));
        if let Some(pin) = pin {
            items.push(
                Item::new(
                    Action::Color(source.into()),
                    format!("Change {name} color…"),
                )
                .hint(&pin.color),
            );
        }
    }
    items
}

fn toggle(pins: &mut Vec<TraySensor>, source: &str) {
    let rgb = (!pins.iter().any(|p| p.source == source)).then_some(0xffffff);
    set(pins, source, rgb);
}

pub(super) fn event(app: &mut FanApp, cx: &mut Cx<'_, Message>, l: &Layout, e: &Event) -> bool {
    let focused = app.focus.is_focused(T::TraySettings);
    let picker = &mut app.tray_picker;
    let open = picker.menu.is_some();
    let result = picker.button.input_event(
        cx,
        l.tray_settings,
        &mut picker.menu,
        || Menu::new(items(&app.edit), 0.0, 0.0, true).min_width(255.0),
        focused,
        e,
    );
    if open && picker.menu.is_none() && result.taken() {
        cx.forget_click();
    }
    let taken = result.taken();
    match result {
        InputOutcome::Focus => app.set_focus(cx, Some(T::TraySettings)),
        InputOutcome::Chosen(action) => {
            match action {
                Action::Toggle(source) => toggle(&mut app.edit.tray_sensors, &source),
                Action::Color(source) => {
                    choose_color(&mut app.edit.tray_sensors, &source);
                }
            }
            app.after_edit();
            cx.request_redraw_all();
        }
        _ => {}
    }
    taken
}

fn choose_color(pins: &mut Vec<TraySensor>, source: &str) -> bool {
    let hwnd = super::icon::owner();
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
    fn menu_lists_all_sensors_and_keeps_color_separate_from_toggle() {
        let mut cfg = Config::example();
        let count = cfg.sensors.len() + 2;
        assert_eq!(items(&cfg).len(), count);
        toggle(&mut cfg.tray_sensors, SOURCE_CPU_PACKAGE);
        let list = items(&cfg);
        assert!(list[0].checked);
        assert!(matches!(list[1].id, Action::Color(_)));
        toggle(&mut cfg.tray_sensors, SOURCE_CPU_PACKAGE);
        assert_eq!(items(&cfg).len(), count);
        assert!(cfg.tray_sensors.is_empty());
    }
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
