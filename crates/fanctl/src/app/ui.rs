//! The pieces every page shares: the window's chrome (title row, navigation rail, content card,
//! footer), the small things the toolkit has no widget for (sparklines, the duty bar, quiet
//! chips, a number with its unit, the fan icon) and the brand mark. They are ported from
//! `mockups/src/ui.rs`, the drawing reference for this window, and use the toolkit's widgets
//! wherever it has one.
//!
//! Deliberately not here: the pages (one module each), the layout (`layout`) and every event
//! (`mod`).

use mdshared_ui::controls::display::{self, Axis, draw_card};
use mdshared_ui::gfx::{Face, Painter, Path, Rect, Rgb, rgb};
use mdshared_ui::picture::Picture;
use mdshared_ui::theme::Palette;
use mdshared_text::image::Limits;

use crate::logic;

/// The brand colours of mdfan (`assets/logo`): navy, teal and off-white.
pub const NAVY: Rgb = rgb(0x10162E);
pub const TEAL: Rgb = rgb(0x12B5C9);
pub const OFF_WHITE: Rgb = rgb(0xF4F2EE);

/// The app icon, built into the program: the title row draws it at 24 logical px, so 96 px
/// cover a display scaled up to four times.
pub(super) static LOGO_PNG: &[u8] = include_bytes!("../../../../assets/logo/mdfan.png");
const LOGO_SIDE: u32 = 96;

/// The palette with the brand teal as its accent, made legible the toolkit's way; the system's
/// own colours under a contrast theme.
pub fn palette(dark: bool, high_contrast: bool) -> Palette {
    if high_contrast {
        if dark {
            mdshared_ui::tokens::HIGH_CONTRAST_DARK
        } else {
            mdshared_ui::tokens::HIGH_CONTRAST_LIGHT
        }
    } else {
        let base = if dark { &mdshared_ui::theme::DARK } else { &mdshared_ui::theme::LIGHT };
        mdshared_ui::tokens::accented(base, TEAL)
    }
}

/// The app icon, decoded once and kept small; `None` when it cannot be read, and then the
/// drawn mark stands in.
pub fn load_logo() -> Option<Picture> {
    let image = mdshared_text::image::decode(LOGO_PNG, Limits::DEFAULT).ok()?;
    let small = image.scaled_to_fit(LOGO_SIDE, LOGO_SIDE)?;
    Some(Picture::new(small))
}

// ----------------------------------------------------------------------------------------------
// Icons the toolkit's glyph set does not have (16-unit stroke grid, like `glyph::ALL`).

/// A speedometer: the dial, a needle at two o'clock and its pivot.
pub const GAUGE: &str =
    "M2.5 10.5a5.5 5.5 0 0 1 11 0M8 10.3L10.6 6.4M7.45 10.3a0.55 0.55 0 1 0 1.1 0a0.55 0.55 0 1 0 -1.1 0z";
/// A rising curve with a dot at each end: a fan curve.
pub const CURVE: &str =
    "M2.6 12.9C5.8 12.9 6.6 4.6 9.1 4.6 10.8 4.6 11.3 7 13.4 3.2M2.2 12.9a0.4 0.4 0 1 0 0.8 0a0.4 0.4 0 1 0 -0.8 0zM13 3.2a0.4 0.4 0 1 0 0.8 0a0.4 0.4 0 1 0 -0.8 0z";

/// A fan: three petals a third of a turn apart and the hub, filled, so it reads at 16 px the
/// way the logo's rotor does.
pub fn draw_fan(p: &mut Painter, cx: f32, cy: f32, size: f32, c: Rgb) {
    let petal_r = size * 0.165;
    let petal_d = size * 0.38;
    let hub_r = size * 0.09;
    for k in 0..3 {
        let a = -90.0_f32.to_radians() + k as f32 * 120.0_f32.to_radians();
        disc(p, cx + a.cos() * petal_d, cy + a.sin() * petal_d, petal_r, c);
    }
    disc(p, cx, cy, hub_r, c);
}

/// A filled disc of the given radius (a ring whose stroke covers its own radius).
fn disc(p: &mut Painter, cx: f32, cy: f32, r: f32, c: Rgb) {
    p.ring(cx, cy, r * 0.5, r + 0.5, c, 1.0);
}

/// The brand mark at `r`: the icon when `logo` is there, else the drawn stand-in.
pub fn brand(p: &mut Painter, logo: Option<&mut Picture>, r: Rect) {
    match logo {
        Some(picture) => picture.draw(p, r, 0.0, 1.0),
        None => brand_icon(p, r),
    }
}

/// The app's mark, drawn: a navy rounded square, the teal arc and the off-white rotor. The
/// stand-in for [`load_logo`], kept so the window renders without the icon.
pub fn brand_icon(p: &mut Painter, r: Rect) {
    p.rbox(r, r.w * 0.28, NAVY);
    // The arc over the fan, as the logo has it: from seven o'clock round to two o'clock (the
    // painter takes turns, clockwise from the top).
    let c = r.cx();
    let cy = r.cy() + r.h * 0.04;
    p.arc(c, cy, r.w * 0.42, r.w * 0.085, 200.0 / 360.0, 345.0 / 360.0, TEAL, 1.0);
    let s = r.w * 0.60;
    draw_fan(p, c, cy + r.h * 0.05, s, OFF_WHITE);
}

// ----------------------------------------------------------------------------------------------
// The window around a page.

/// The rail's rectangle in a window `h` tall: it starts at the very top, under the title row,
/// and its first row is put below the title row by the look.
pub fn rail_area(h: f32) -> Rect {
    Rect::new(0.0, 0.0, logic::RAIL, h)
}

/// How the navigation rail is drawn: on the title row's own colour, its rows starting 14 px
/// under the title row.
pub fn rail_look(pal: &Palette, high_contrast: bool) -> mdshared_ui::rail::Look {
    mdshared_ui::rail::Look {
        background: mdshared_ui::rail::Background::Flat(pal.title),
        high_contrast,
        ..mdshared_ui::rail::Look::default()
    }
    .with_pad_top(logic::TITLE + 14.0)
}

/// The caption buttons' rectangles, from the right: close, maximize, minimize.
pub fn caption_rects(w: f32) -> [Rect; 3] {
    std::array::from_fn(|n| {
        Rect::new(w - mdshared_ui::chrome::WIN_BTN_W * (n as f32 + 1.0), 0.0, mdshared_ui::chrome::WIN_BTN_W, logic::TITLE)
    })
}

/// Fills the window: the title row with the brand, the navigation rail on the left with `page`
/// selected, and the content card. Returns the content rectangle.
pub fn frame(
    p: &mut Painter,
    pal: &Palette,
    rail: &mdshared_ui::rail::Rail,
    w: f32,
    h: f32,
    logo: Option<&mut Picture>,
    high_contrast: bool,
) -> Rect {
    p.fill(Rect::new(0.0, 0.0, w, h), pal.title);
    rail.draw(p, pal, rail_area(h), &rail_look(pal, high_contrast));

    // The content card runs off the window at the right and the bottom: only its top-left
    // corner shows round, with a border above and at the left.
    let content = logic::content_rect(w, h);
    p.frame(
        Rect::new(content.x, content.y, content.w + 12.0, content.h + 12.0),
        8.0,
        pal.page,
        pal.line,
    );

    // The brand on the title row, over the rail's ground.
    brand(p, logo, Rect::new(14.0, 12.0, 24.0, 24.0));
    p.text(Face::Semibold, 13.5, 48.0, logic::TITLE / 2.0, "mdfan", pal.text, 150.0);
    content
}

/// A page title with a second, muted line beside it. The second line gets the room up to
/// `sub_right`; returns where the title ends.
pub fn heading(p: &mut Painter, pal: &Palette, x: f32, cy: f32, title: &str, sub: &str, sub_right: f32) -> f32 {
    let w = p.text(Face::Semibold, 20.0, x, cy, title, pal.text, 300.0);
    let room = sub_right - (x + w + 14.0);
    if room > 40.0 {
        p.text(Face::Ui, 12.5, x + w + 14.0, cy + 4.0, sub, pal.muted, room);
    }
    x + w
}

/// A quiet framed card (the toolkit's dashboard tile).
pub fn card(p: &mut Painter, pal: &Palette, r: Rect) {
    draw_card(p, pal, r, false);
}

/// A one-device-pixel line inside a card.
pub fn divider(p: &mut Painter, pal: &Palette, x: f32, y: f32, w: f32) {
    display::draw_divider(p, pal, Rect::new(x, y, w, 1.0), Axis::Horizontal);
}

/// A caption above a group: small and semibold.
pub fn caption(p: &mut Painter, x: f32, cy: f32, text: &str, c: Rgb) {
    p.text(Face::Semibold, 11.0, x, cy, text, c, 400.0);
}

// ----------------------------------------------------------------------------------------------
// Small pieces the toolkit has no widget for.

/// The ink family of a quiet chip.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tone {
    Neutral,
    Warn,
    Outline,
}

/// The width of a quiet chip with `label`.
pub fn chip_w(p: &mut Painter, label: &str) -> f32 {
    p.measure(Face::Ui, 11.5, label) + 16.0
}

/// A small labelled pill, its left edge at `x` and centred on `cy`; returns its width. The
/// toolkit's `controls::chip` is a removable chip only, so these quiet ones are drawn here.
pub fn chip(p: &mut Painter, pal: &Palette, x: f32, cy: f32, label: &str, tone: Tone) -> f32 {
    let (fill, line, ink) = match tone {
        Tone::Neutral => (pal.hover, pal.line, pal.muted),
        Tone::Warn => (pal.warn_bg, pal.warn, pal.warn),
        Tone::Outline => (pal.page, pal.popup_line, pal.muted),
    };
    let w = chip_w(p, label);
    let r = Rect::new(x, cy - 10.0, w, 20.0);
    p.frame(r, 10.0, fill, line);
    p.text_center(Face::Ui, 11.5, r, label, ink);
    w
}

/// The success ink of the palette (from the InfoBar's severity colours).
pub fn ok_ink(pal: &Palette) -> Rgb {
    mdshared_ui::infobar::severity_colors(mdshared_ui::infobar::Severity::Success, pal).ink
}

/// A filled dot with a page-coloured rim, so it reads on any fill.
pub fn dot(p: &mut Painter, pal: &Palette, cx: f32, cy: f32, radius: f32, c: Rgb) {
    p.ring(cx, cy, radius, radius * 2.0 + p.px() * 2.0, c, 1.0);
    p.ring(cx, cy, radius + p.px(), p.px(), pal.page, 1.0);
}

/// A sparkline of a sensor's history: a soft area under a 1.5 px line and a dot on the newest
/// reading, the line broken where a reading was missing. The history fills `r`'s width; `lo`
/// and `hi` are the values at the rectangle's bottom and top ([`logic::History::span`]).
pub fn sparkline(p: &mut Painter, pal: &Palette, r: Rect, history: &logic::History, lo: f32, hi: f32, c: Rgb) {
    let n = history.len();
    if n < 2 || r.w < 8.0 || r.h < 4.0 || !lo.is_finite() || !hi.is_finite() || hi <= lo {
        return;
    }
    let step = r.w / (n - 1) as f32;
    let at = |i: usize| -> Option<(f32, f32)> {
        let value = history.at(i).filter(|v| v.is_finite())?;
        let x = r.x + i as f32 * step;
        let t = ((value - lo) / (hi - lo)).clamp(0.0, 1.0);
        Some((x, r.bottom() - r.h * t))
    };
    let mut area = Path::new();
    let mut line = Path::new();
    let mut open = false;
    let mut last = (0.0, 0.0);
    // One index past the end, so the last run is closed like one broken by a gap.
    for i in 0..=n {
        match at(i) {
            Some(point) => {
                if open {
                    line = line.line_to(point.0, point.1);
                    area = area.line_to(point.0, point.1);
                } else {
                    line = line.move_to(point.0, point.1);
                    area = area.move_to(point.0, r.bottom()).line_to(point.0, point.1);
                    open = true;
                }
                last = point;
            }
            None if open => {
                area = area.line_to(last.0, r.bottom()).close();
                open = false;
            }
            None => {}
        }
    }
    let clip = p.clip(r);
    p.fill_path(&area, c, 0.13);
    p.stroke_path(&line, 1.5, c, 1.0);
    p.restore(clip);
    if let Some((x, y)) = at(n - 1) {
        dot(p, pal, x, y, 2.0, c);
    }
}

/// A sparkline placeholder for when there is nothing to show.
pub fn sparkline_empty(p: &mut Painter, pal: &Palette, r: Rect, text: &str) {
    p.text_center(Face::Ui, 11.5, r, text, pal.faint);
}

/// A duty bar: the track across `r`, the accent fill for `pct` percent. An uncontrolled header
/// gets the bare track.
pub fn duty_bar(p: &mut Painter, pal: &Palette, r: Rect, pct: Option<f32>) {
    use mdshared_ui::slider::{ProgressLook, draw_progress_with};
    let mut look = ProgressLook::default();
    look.height = Some(5.0);
    look.radius = Some(2.5);
    look.min_fill = Some(3.0);
    look.track = Some(pal.hover);
    look.fill = Some(pal.accent);
    draw_progress_with(p, pal, r, pct.unwrap_or(0.0) / 100.0, look);
}

/// A unit written after a number field, small and muted.
pub fn unit(p: &mut Painter, pal: &Palette, field: Rect, text: &str) {
    p.text(Face::Ui, 12.0, field.right() + 8.0, field.cy(), text, pal.muted, 60.0);
}

/// A temperature reading ending at `right`: the number right-aligned, "\u{b0}C" after it in the
/// muted ink. Returns the whole width.
pub fn temp_at(p: &mut Painter, pal: &Palette, right: f32, cy: f32, value: f32, size: f32) -> f32 {
    let unit_size = (size * 0.62).max(10.0);
    let unit_w = p.measure(Face::Ui, unit_size, "\u{b0}C");
    let num_w = p.text_right(Face::Semibold, size, right - unit_w - 5.0, cy, &format!("{value:.1}"), pal.text);
    p.text(Face::Ui, unit_size, right - unit_w, cy + size * 0.1, "\u{b0}C", pal.muted, unit_w + 2.0);
    num_w + unit_w + 5.0
}
