//! Shared pieces of the mockups: the window around a page (title row, navigation rail,
//! footer), the small hand-drawn pieces the toolkit has no widget for, and the icons the
//! toolkit's `glyph` set is missing (fan, gauge, curve), on the same 16-unit stroke grid.

use mdshared_ui::chrome::{WIN_BTN_W, WinButton, draw_win_button};
use mdshared_ui::controls::display::{self, Axis, draw_card};
use mdshared_ui::gfx::{Face, Painter, Path, Rect, Rgb, rgb};
use mdshared_ui::picture::Picture;
use mdshared_ui::theme::Palette;
use mdshared_text::image::Limits;
use std::path::PathBuf as FsPathBuf;

/// The window's chrome: the title row and the navigation rail's width.
pub const TITLE: f32 = 48.0;
pub const RAIL: f32 = 200.0;
/// The footer strip with the Apply/Revert buttons.
pub const FOOTER: f32 = 56.0;
pub const BUTTON_H: f32 = 32.0;

/// The brand colours of mdfan (assets/logo): navy, teal, off-white.
pub const NAVY: Rgb = rgb(0x10162E);
pub const TEAL: Rgb = rgb(0x12B5C9);
pub const OFF_WHITE: Rgb = rgb(0xF4F2EE);

// ----------------------------------------------------------------------------------------------
// Icons the toolkit's glyph set does not have (16-unit stroke grid, like `glyph::ALL`).

/// A speedometer: the dial, a needle at two o'clock and its pivot.
pub const GAUGE: &str =
    "M2.5 10.5a5.5 5.5 0 0 1 11 0M8 10.3L10.6 6.4M7.45 10.3a0.55 0.55 0 1 0 1.1 0a0.55 0.55 0 1 0-1.1 0z";
/// A rising curve with a dot at each end: a fan curve.
pub const CURVE: &str =
    "M2.6 12.9C5.8 12.9 6.6 4.6 9.1 4.6 10.8 4.6 11.3 7 13.4 3.2M2.2 12.9a0.4 0.4 0 1 0 0.8 0a0.4 0.4 0 1 0-0.8 0zM13 3.2a0.4 0.4 0 1 0 0.8 0a0.4 0.4 0 1 0-0.8 0z";

/// The toolkit's fan: three petals a third of a turn apart and the hub, filled, so it reads
/// at 16 px the way the logo's rotor does. The proportions keep a gap between the petals.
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

/// The app icon from the repo's assets, decoded once: the title row and the tray draw it.
/// `None` when the file is missing or unreadable; the drawn mark stands in.
pub fn load_logo() -> Option<Picture> {
    let path = FsPathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../assets/logo/mdfan.png");
    let bytes = std::fs::read(path).ok()?;
    Picture::load(&bytes, Limits::DEFAULT, None).ok()
}

/// The brand mark at `r`: the real icon when `logo` is there, else the drawn stand-in.
pub fn brand(p: &mut Painter, logo: Option<&mut Picture>, r: Rect) {
    match logo {
        Some(pic) => pic.draw(p, r, 0.0, 1.0),
        None => brand_icon(p, r),
    }
}

/// The app's mark, drawn: a navy rounded square, the teal arc and the off-white rotor. The
/// stand-in for [`load_logo`], kept so the mockups render without the asset file.
pub fn brand_icon(p: &mut Painter, r: Rect) {
    p.rbox(r, r.w * 0.28, NAVY);
    // The arc over the fan, as the logo has it: from seven o'clock to two o'clock.
    let c = r.cx();
    let cy = r.cy() + r.h * 0.04;
    p.arc(c, cy, r.w * 0.42, r.w * 0.085, 200.0, 345.0, TEAL, 1.0);
    let s = r.w * 0.60;
    draw_fan(p, c, cy + r.h * 0.05, s, OFF_WHITE);
}

// ----------------------------------------------------------------------------------------------
// The window around a page.

/// Fills the window: title row with the brand and the caption buttons, the navigation rail on
/// the left with `page` selected, the content card. `unsaved` puts a count on the rail item of
/// the page that has edits not applied yet, so they are not lost from sight on another page.
/// Returns the content rectangle.
#[allow(clippy::too_many_arguments)] // the window: its size, its pages, the brand and the badge
pub fn frame(
    p: &mut Painter,
    pal: &Palette,
    w: f32,
    h: f32,
    page: usize,
    pages: &[(&'static str, &'static str)],
    logo: Option<&mut Picture>,
    unsaved: Option<(usize, u64)>,
) -> Rect {
    use mdshared_ui::rail::{Background, Badge, Look, Rail, Item};

    p.fill(Rect::new(0.0, 0.0, w, h), pal.title);

    let items = pages
        .iter()
        .enumerate()
        .map(|(i, (glyph, label))| {
            let item = Item::new(i as u32, glyph, *label);
            match unsaved {
                Some((at, count)) if at == i => item.badge(Badge::accent(count)),
                _ => item,
            }
        })
        .collect();
    let mut rail = Rail::new(items);
    rail.set_selected(page as u32);
    let look = Look {
        background: Background::Flat(pal.title),
        ..Look::default()
    }
    .with_pad_top(TITLE + 14.0);
    rail.draw(p, pal, Rect::new(0.0, 0.0, RAIL, h), &look);

    // The content card runs off the window at the right and the bottom: only its top-left
    // corner shows round, with a border above and at the left.
    let content = Rect::new(RAIL, TITLE, w - RAIL, h - TITLE);
    p.frame(
        Rect::new(content.x, content.y, content.w + 12.0, content.h + 12.0),
        8.0,
        pal.page,
        pal.line,
    );

    // The brand on the title row, over the rail's ground.
    brand(p, logo, Rect::new(14.0, 12.0, 24.0, 24.0));
    p.text(Face::Semibold, 13.5, 48.0, TITLE / 2.0, "mdfan", pal.text, 100.0);
    let buttons = [WinButton::Min, WinButton::Max, WinButton::Close];
    for (i, b) in buttons.into_iter().enumerate() {
        let x = w - WIN_BTN_W * (3 - i) as f32;
        draw_win_button(p, pal, b, Rect::new(x, 0.0, WIN_BTN_W, TITLE), false, false, false);
    }
    content
}

/// A page title with a second, muted line beside it.
pub fn heading(p: &mut Painter, pal: &Palette, x: f32, cy: f32, title: &str, sub: &str) {
    let w = p.text(Face::Semibold, 20.0, x, cy, title, pal.text, 300.0);
    p.text(Face::Ui, 12.5, x + w + 14.0, cy + 4.0, sub, pal.muted, 700.0);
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
pub fn caption(p: &mut Painter, _pal: &Palette, x: f32, cy: f32, text: &str, c: Rgb) {
    p.text(Face::Semibold, 11.0, x, cy, text, c, 400.0);
}

// ----------------------------------------------------------------------------------------------
// Small pieces the toolkit has no widget for.

/// A small labelled pill; returns its width. `tone` picks the ink family.
#[derive(Clone, Copy, PartialEq)]
pub enum Tone {
    Neutral,
    Warn,
    Outline,
}

pub fn chip_w(p: &mut Painter, label: &str) -> f32 {
    p.measure(Face::Ui, 11.5, label) + 16.0
}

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

/// A sparkline: a soft area under a 1.5 px line, with a dot on the last reading. The series
/// fills `r`'s whole width; `lo` and `hi` are the values at its bottom and top.
pub fn sparkline(p: &mut Painter, pal: &Palette, r: Rect, s: &[f32], lo: f32, hi: f32, c: Rgb) {
    let n = s.len();
    if n < 2 || r.w < 8.0 || r.h < 4.0 || hi <= lo {
        return;
    }
    let at = |i: usize| {
        let x = r.x + r.w * i as f32 / (n - 1) as f32;
        let t = ((s[i] - lo) / (hi - lo)).clamp(0.0, 1.0);
        (x, r.bottom() - r.h * t)
    };
    let mut area = Path::new();
    let mut line = Path::new();
    let first = at(0);
    area = area.move_to(first.0, r.bottom());
    line = line.move_to(first.0, first.1);
    area = area.line_to(first.0, first.1);
    for i in 1..n {
        let (x, y) = at(i);
        line = line.line_to(x, y);
        area = area.line_to(x, y);
    }
    area = area.line_to(at(n - 1).0, r.bottom()).close();
    let clip = p.clip(r);
    p.fill_path(&area, c, 0.13);
    p.stroke_path(&line, 1.5, c, 1.0);
    p.restore(clip);
    let (x, y) = at(n - 1);
    dot(p, pal, x, y, 2.0, c);
}

/// A sparkline placeholder for when there is nothing to show.
pub fn sparkline_empty(p: &mut Painter, pal: &Palette, r: Rect) {
    p.text_center(Face::Ui, 11.5, r, "no data yet", pal.faint);
}

/// A duty bar: the track across `r`, the accent fill for `pct` percent. An uncontrolled
/// header gets the bare track.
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

/// A temperature reading ending at `right`: the number right-aligned, "°C" after it in the
/// muted ink. Returns the whole width.
pub fn temp_at(p: &mut Painter, pal: &Palette, right: f32, cy: f32, value: f32, size: f32) -> f32 {
    let unit_size = (size * 0.62).max(10.0);
    let unit_w = p.measure(Face::Ui, unit_size, "°C");
    let num_w = p.text_right(
        Face::Semibold,
        size,
        right - unit_w - 5.0,
        cy,
        &format!("{value:.1}"),
        pal.text,
    );
    p.text(Face::Ui, unit_size, right - unit_w, cy + size * 0.1, "°C", pal.muted, unit_w + 2.0);
    num_w + unit_w + 5.0
}
