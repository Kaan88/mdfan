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
use mdshared_ui::live_chart::{Plot, draw_line};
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

/// Collects the sparkline's samples oldest-first into `buf`, returning the filled slice.
/// Includes the one outgoing sample at the left edge when the history is full and sliding
/// (`offset > 0.0`).
fn sparkline_values<'a>(
    history: &logic::History,
    offset: f64,
    buf: &'a mut [f64; logic::HISTORY + 1],
) -> &'a [f64] {
    let n = history.len();
    let mut count = 0;
    if n > logic::HISTORY {
        let keep = if offset > 0.0 {
            (logic::HISTORY + 1).min(n)
        } else {
            logic::HISTORY
        };
        for i in (n - keep)..n {
            buf[count] = f64::from(history.at(i).unwrap_or(f32::NAN));
            count += 1;
        }
    } else {
        if offset > 0.0
            && n == logic::HISTORY
            && let Some(out) = history.outgoing()
        {
            buf[count] = f64::from(out);
            count += 1;
        }
        for i in 0..n {
            buf[count] = f64::from(history.at(i).unwrap_or(f32::NAN));
            count += 1;
        }
    }
    &buf[..count]
}

/// The endpoint dot position at the right edge of `plot`.
///
/// Settled (`offset == 0.0`) sits on the newest finite reading. While sliding (`offset > 0.0`),
/// interpolates along the segment crossing the right edge only when both samples flanking the
/// edge are finite, so a NaN gap or an off-plot reading never produces a floating dot.
fn sparkline_endpoint(plot: Plot, values: &[f64]) -> Option<(f32, f32)> {
    if values.is_empty()
        || !plot.offset.is_finite()
        || plot.offset < 0.0
        || plot.offset >= values.len() as f64
    {
        return None;
    }
    let sample = |age: usize| -> Option<(f32, f32)> {
        let index = values.len().checked_sub(1 + age)?;
        plot.point(age, values[index])
    };
    if plot.offset == 0.0 {
        return sample(0);
    }
    let k = plot.offset.floor() as usize;
    let frac = plot.offset - k as f64;
    if frac == 0.0 {
        let (_, y) = sample(k)?;
        let _ = sample(k.checked_sub(1)?)?;
        Some((plot.area.right(), y))
    } else {
        let (_, y_left) = sample(k + 1)?;
        let (_, y_right) = sample(k)?;
        let t = (1.0 - frac) as f32;
        Some((plot.area.right(), y_left + (y_right - y_left) * t))
    }
}

/// A sparkline of a sensor's history: a soft area under a 1.5 px line and a dot on the newest
/// reading, the line broken where a reading was missing. Uses fixed `logic::HISTORY - 1`
/// intervals right-aligned in `r`; `span` gives the values at the rectangle's bottom and top
/// ([`logic::History::span`]), and `offset` is the remaining scroll in sample intervals (1 -> 0).
pub fn sparkline(
    p: &mut Painter,
    pal: &Palette,
    r: Rect,
    history: &logic::History,
    span: (f32, f32),
    c: Rgb,
    offset: f64,
) {
    let (lo, hi) = span;
    if history.len() == 0
        || r.w < 8.0
        || r.h < 4.0
        || !lo.is_finite()
        || !hi.is_finite()
        || hi <= lo
        || !offset.is_finite()
        || offset < 0.0
    {
        return;
    }
    let plot = Plot {
        area: r,
        intervals: logic::HISTORY - 1,
        offset,
        min: f64::from(lo),
        max: f64::from(hi),
    };
    let mut buf = [0.0_f64; logic::HISTORY + 1];
    let values = sparkline_values(history, offset, &mut buf);

    let mut area = Path::new();
    let mut has_area = false;
    let mut first: Option<(f32, f32)> = None;
    let mut last = (0.0_f32, 0.0_f32);
    let mut opened = false;
    // One index past the end, so the last run is closed like one broken by a gap.
    for i in 0..=values.len() {
        let point = values
            .get(i)
            .and_then(|&v| plot.point(values.len() - 1 - i, v));
        match point {
            Some((x, y)) => {
                if opened {
                    area = area.line_to(x, y);
                } else if let Some((fx, fy)) = first {
                    area = area.move_to(fx, r.bottom()).line_to(fx, fy).line_to(x, y);
                    opened = true;
                    has_area = true;
                } else {
                    first = Some((x, y));
                }
                last = (x, y);
            }
            None => {
                if opened {
                    area = area.line_to(last.0, r.bottom()).close();
                    opened = false;
                }
                first = None;
            }
        }
    }

    if has_area {
        let clip = p.clip(r);
        p.fill_path(&area, c, 0.13);
        p.restore(clip);
    }
    draw_line(p, r, plot, values, 1.5, c);
    if let Some((x, y)) = sparkline_endpoint(plot, values) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use mdshared_text::Bitmap;
    use mdshared_ui::gfx::Gfx;

    fn painted(bmp: &Bitmap, bg: &[u8], x: u32, y: u32) -> bool {
        let i = ((y * bmp.width + x) * 4) as usize;
        bmp.pixels[i..i + 3] != bg[i..i + 3]
    }

    fn render_sparkline(
        w: u32,
        h: u32,
        r: Rect,
        history: &logic::History,
        span: (f32, f32),
        offset: f64,
    ) -> (Bitmap, Vec<u8>) {
        let pal = palette(false, false);
        let mut bmp = Bitmap::new(w, h);
        let mut gfx = Gfx::new();
        {
            let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
            p.fill(Rect::new(0.0, 0.0, w as f32, h as f32), pal.page);
        }
        let bg = bmp.pixels.clone();
        {
            let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
            sparkline(&mut p, &pal, r, history, span, pal.accent, offset);
        }
        (bmp, bg)
    }

    #[test]
    fn sparkline_right_aligns_partial_history_over_fixed_intervals() {
        let mut history = logic::History::new(logic::HISTORY);
        for _ in 0..10 {
            history.push(50.0);
        }
        let r = Rect::new(10.0, 10.0, (logic::HISTORY - 1) as f32, 40.0);
        let (bmp, bg) = render_sparkline(140, 60, r, &history, (40.0, 60.0), 0.0);

        // Fixed intervals keep the 10 samples at the right; the left stays clear.
        assert!(!painted(&bmp, &bg, 30, 30));
        assert!(!painted(&bmp, &bg, 30, 42));
        // Inside the active right tail: line at y=30, area tint below, clear above.
        assert!(painted(&bmp, &bg, 125, 30));
        assert!(painted(&bmp, &bg, 125, 42));
        assert!(!painted(&bmp, &bg, 125, 15));
        // Endpoint dot sits on r.right() = 129 and extends slightly outside the plot clip.
        assert!(painted(&bmp, &bg, 129, 30));
        assert!(painted(&bmp, &bg, 130, 30));
        assert!(!painted(&bmp, &bg, 138, 30));
    }

    #[test]
    fn sparkline_breaks_line_and_area_across_nan_gap() {
        let mut history = logic::History::new(logic::HISTORY);
        for i in 0..logic::HISTORY {
            history.push(if (50..70).contains(&i) { f32::NAN } else { 50.0 });
        }
        let r = Rect::new(10.0, 10.0, (logic::HISTORY - 1) as f32, 40.0);
        let (bmp, bg) = render_sparkline(140, 60, r, &history, (40.0, 60.0), 0.0);

        assert!(painted(&bmp, &bg, 35, 30));
        assert!(painted(&bmp, &bg, 35, 42));
        assert!(!painted(&bmp, &bg, 70, 30));
        assert!(!painted(&bmp, &bg, 70, 42));
        assert!(painted(&bmp, &bg, 105, 30));
        assert!(painted(&bmp, &bg, 105, 42));
    }

    #[test]
    fn sparkline_retains_outgoing_sample_at_left_while_sliding() {
        let mut with_out = logic::History::new(logic::HISTORY);
        for _ in 0..=logic::HISTORY {
            with_out.push(50.0);
        }
        let mut without_out = logic::History::new(logic::HISTORY);
        for _ in 0..logic::HISTORY {
            without_out.push(50.0);
        }
        let mut nan_out = logic::History::new(logic::HISTORY);
        nan_out.push(f32::NAN);
        for _ in 0..logic::HISTORY {
            nan_out.push(50.0);
        }

        let mut buf = [0.0_f64; logic::HISTORY + 1];
        assert_eq!(sparkline_values(&with_out, 0.0, &mut buf).len(), logic::HISTORY);
        let sliding = sparkline_values(&with_out, 0.5, &mut buf);
        assert_eq!(sliding.len(), logic::HISTORY + 1);
        assert_eq!(sliding[0], 50.0);
        let nan_sliding = sparkline_values(&nan_out, 0.5, &mut buf);
        assert_eq!(nan_sliding.len(), logic::HISTORY + 1);
        assert!(nan_sliding[0].is_nan());

        // 4 px per interval: at offset=0.9, age=119 sits at x=13.6 and age=120 at x=9.6.
        let r = Rect::new(10.0, 10.0, (logic::HISTORY - 1) as f32 * 4.0, 40.0);
        let (bmp_out, bg_out) = render_sparkline(500, 60, r, &with_out, (40.0, 60.0), 0.9);
        assert!(painted(&bmp_out, &bg_out, 11, 30));
        assert!(painted(&bmp_out, &bg_out, 11, 42));
        assert!(!painted(&bmp_out, &bg_out, 7, 30));
        assert!(!painted(&bmp_out, &bg_out, 7, 42));

        let (bmp_no_out, bg_no_out) = render_sparkline(500, 60, r, &without_out, (40.0, 60.0), 0.9);
        assert!(!painted(&bmp_no_out, &bg_no_out, 11, 30));
        assert!(!painted(&bmp_no_out, &bg_no_out, 11, 42));

        let (bmp_nan_out, bg_nan_out) = render_sparkline(500, 60, r, &nan_out, (40.0, 60.0), 0.9);
        assert!(!painted(&bmp_nan_out, &bg_nan_out, 11, 30));
        assert!(!painted(&bmp_nan_out, &bg_nan_out, 11, 42));
    }

    #[test]
    fn sparkline_endpoint_interpolates_only_when_segment_crosses_right_edge() {
        let r = Rect::new(10.0, 10.0, (logic::HISTORY - 1) as f32, 40.0);
        let plot_at = |offset: f64| Plot {
            area: r,
            intervals: logic::HISTORY - 1,
            offset,
            min: 40.0,
            max: 60.0,
        };
        let approx = |got: Option<(f32, f32)>, expected: (f32, f32)| {
            let (x, y) = got.expect("expected endpoint");
            assert!((x - expected.0).abs() < 1e-4, "x={x}, expected {}", expected.0);
            assert!((y - expected.1).abs() < 1e-4, "y={y}, expected {}", expected.1);
        };

        approx(sparkline_endpoint(plot_at(0.0), &[40.0, 60.0]), (129.0, 10.0));
        approx(sparkline_endpoint(plot_at(0.25), &[40.0, 60.0]), (129.0, 20.0));
        approx(sparkline_endpoint(plot_at(0.5), &[40.0, 60.0]), (129.0, 30.0));
        approx(sparkline_endpoint(plot_at(1.0), &[40.0, 60.0]), (129.0, 50.0));

        // Missing newest reading never draws a dot.
        for offset in [0.0, 0.5, 1.0] {
            assert_eq!(sparkline_endpoint(plot_at(offset), &[40.0, f64::NAN]), None);
        }
        // Recovering after a gap draws no dot while the new reading is still past the right edge.
        assert_eq!(sparkline_endpoint(plot_at(1.0), &[f64::NAN, 60.0]), None);
        assert_eq!(sparkline_endpoint(plot_at(0.5), &[f64::NAN, 60.0]), None);
        approx(sparkline_endpoint(plot_at(0.0), &[f64::NAN, 60.0]), (129.0, 10.0));

        // A lone reading sits at the right edge once settled, and not while off-plot.
        approx(sparkline_endpoint(plot_at(0.0), &[50.0]), (129.0, 30.0));
        assert_eq!(sparkline_endpoint(plot_at(0.5), &[50.0]), None);
        assert_eq!(sparkline_endpoint(plot_at(1.0), &[50.0]), None);
    }

    #[test]
    fn sparkline_ignores_invalid_inputs() {
        let mut history = logic::History::new(logic::HISTORY);
        let r = Rect::new(10.0, 10.0, 119.0, 40.0);
        let (bmp, bg) = render_sparkline(140, 60, r, &history, (40.0, 60.0), 0.0);
        assert_eq!(bmp.pixels, bg);

        history.push(50.0);
        history.push(52.0);
        for (rect, span, offset) in [
            (Rect::new(10.0, 10.0, 4.0, 40.0), (40.0, 60.0), 0.0),
            (r, (60.0, 60.0), 0.0),
            (r, (40.0, 60.0), -0.1),
            (r, (40.0, 60.0), f64::NAN),
        ] {
            let (bmp, bg) = render_sparkline(140, 60, rect, &history, span, offset);
            assert_eq!(bmp.pixels, bg);
        }
    }
}
