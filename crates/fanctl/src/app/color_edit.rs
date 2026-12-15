//! A themed popup that stages a color until confirmation.
use mdshared_ui::colour_picker::{self as colour, Confirmation, ConfirmationLayout};
use mdshared_ui::gfx::{Painter, Rect};
use mdshared_ui::host::{Button, Event};
use mdshared_ui::keys::KeyName;
use mdshared_ui::theme::Palette;

pub(super) struct ColorEdit<T> {
    pub source: T,
    picker: colour::Picker,
    cache: colour::Cache,
}

impl<T> ColorEdit<T> {
    pub fn new(source: T, color: &str) -> Self {
        Self {
            source,
            picker: colour::Picker::from_text(color, [255; 3]),
            cache: colour::Cache::new(),
        }
    }

    pub fn layout(anchor: Rect, page: Rect) -> ConfirmationLayout {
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

    pub fn event(&mut self, anchor: Rect, page: Rect, e: &Event) -> Confirmation {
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
