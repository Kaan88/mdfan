//! Choose numeric tray icons from the unelevated editor. All changes remain
//! pending until Apply. The engine only receives validated sources and colors.
use super::{FanApp, Layout, Message, T};
use fanctl_core::config::{Config, SOURCE_CPU_PACKAGE, SOURCE_GPU_CORE, TraySensor};
use mdshared_ui::colour_picker::{self as colour, Confirmation, ConfirmationLayout};
use mdshared_ui::controls::{button::Kind, menu_button::MenuButton};
use mdshared_ui::dropdown::InputOutcome;
use mdshared_ui::gfx::{Painter, Rect};
use mdshared_ui::host::Button;
use mdshared_ui::host::{Cx, Event};
use mdshared_ui::keys::KeyName;
use mdshared_ui::menu::{Item, Menu};
use mdshared_ui::theme::Palette;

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
    pub color: Option<ColorEdit>,
}

impl Default for Picker {
    fn default() -> Self {
        Self {
            menu: None,
            color: None,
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
    if let Some(color) = &mut app.tray_picker.color {
        let (w, h) = cx.size();
        let result = color.event(l.tray_settings, Rect::new(0., 0., w, h), e);
        if let Confirmation::Applied([r, g, b]) = result
            && app
                .edit
                .tray_sensors
                .iter()
                .any(|pin| pin.source == color.source)
        {
            set(
                &mut app.edit.tray_sensors,
                &color.source,
                Some(u32::from_be_bytes([0, r, g, b])),
            );
            app.after_edit();
        }
        if !matches!(result, Confirmation::Open) {
            app.tray_picker.color = None;
            cx.forget_click();
        }
        cx.request_redraw_all();
        return !matches!(
            e,
            Event::Focus(_) | Event::Scale(_) | Event::PressLost { .. }
        );
    }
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
                Action::Toggle(source) => {
                    toggle(&mut app.edit.tray_sensors, &source);
                    app.after_edit();
                }
                Action::Color(source) => {
                    picker.color = app
                        .edit
                        .tray_sensors
                        .iter()
                        .find(|pin| pin.source == source)
                        .map(ColorEdit::new);
                }
            }
            cx.request_redraw_all();
        }
        _ => {}
    }
    taken
}

impl Picker {
    pub fn is_open(&self) -> bool {
        self.menu.is_some() || self.color.is_some()
    }
}

pub(super) struct ColorEdit {
    source: String,
    picker: colour::Picker,
    cache: colour::Cache,
}

impl ColorEdit {
    fn new(pin: &TraySensor) -> Self {
        Self {
            source: pin.source.clone(),
            picker: colour::Picker::from_text(&pin.color, [255; 3]),
            cache: colour::Cache::new(),
        }
    }

    fn layout(anchor: Rect, page: Rect) -> ConfirmationLayout {
        let mut flyout = colour::confirmation_flyout(anchor);
        flyout.place_in(page);
        ConfirmationLayout::new(&flyout)
    }

    pub fn draw(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        anchor: Rect,
        page: Rect,
        high_contrast: bool,
    ) {
        colour::draw_picker_with_confirmation(
            p,
            pal,
            &Self::layout(anchor, page),
            &mut self.picker,
            &mut self.cache,
            colour::ConfirmationLook {
                picker: colour::Look {
                    ring: true,
                    caret_on: true,
                },
                high_contrast,
            },
        );
    }

    fn event(&mut self, anchor: Rect, page: Rect, e: &Event) -> Confirmation {
        let layout = Self::layout(anchor, page);
        match *e {
            Event::Press {
                button: Button::Left,
                x,
                y,
                ..
            } => self.picker.press_with_confirmation(&layout, x, y),
            Event::Release {
                button: Button::Left,
                x,
                y,
            } => self.picker.release_with_confirmation(&layout, x, y),
            Event::PointerMove { x, y } => {
                self.picker.pointer_with_confirmation(&layout, x, y);
                Confirmation::Open
            }
            Event::Key(ref k) => match &k.name {
                Some(key) if !(k.repeat && matches!(key, KeyName::Enter | KeyName::Escape)) => self
                    .picker
                    .key_with_confirmation(key, k.mods, k.text.as_deref()),
                _ => Confirmation::Open,
            },
            Event::Focus(false) => Confirmation::Cancelled,
            Event::PressLost { .. } | Event::Scale(_) => {
                self.picker.let_go();
                Confirmation::Open
            }
            _ => Confirmation::Open,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn picker_previews_until_confirmation_and_cancel_restores_original() {
        let pin = TraySensor {
            source: SOURCE_CPU_PACKAGE.into(),
            color: "#102030".into(),
        };
        let anchor = Rect::new(420., 24., 144., 28.);
        let page = Rect::new(0., 0., 600., 440.);
        let layout = ColorEdit::layout(anchor, page);
        let mut color = ColorEdit::new(&pin);
        for (rect, apply) in [(layout.cancel, false), (layout.apply, true)] {
            color.picker.set_rgb([1, 2, 3]);
            let (x, y) = (rect.x + 5., rect.y + 5.);
            assert!(matches!(
                color.event(
                    anchor,
                    page,
                    &Event::Press {
                        button: Button::Left,
                        x,
                        y,
                        clicks: 1
                    }
                ),
                Confirmation::Open
            ));
            let answer = color.event(
                anchor,
                page,
                &Event::Release {
                    button: Button::Left,
                    x,
                    y,
                },
            );
            if apply {
                assert_eq!(answer, Confirmation::Applied([1, 2, 3]));
            } else {
                assert_eq!(answer, Confirmation::Cancelled);
                assert_eq!(color.picker.rgb(), [16, 32, 48]);
            }
            assert_eq!(pin.color, "#102030");
        }
    }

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
