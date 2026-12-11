//! The six screens: Overview (running and stopped), Curves, Sensors (average and mix), Fans /
//! Channels and the tray flyout. Every screen is one draw into a whole-window `Painter`; all
//! rectangles come from the window size, so the same functions draw the default and the
//! minimum window.

use mdshared_ui::controls::ChoiceLook;
use mdshared_ui::controls::button::{self, Kind};
use mdshared_ui::controls::chip::{self, Chip};
use mdshared_ui::controls::display::{StatusBadge, StatusTone, draw_status_badge, status_badge_width};
use mdshared_ui::controls::field::{self, FramedField};
use mdshared_ui::controls::number::{self, NumberField};
use mdshared_ui::dropdown::{self, Dropdown, draw_dropdown, DROPDOWN_H};
use mdshared_ui::gfx::{Face, Painter, Path, Rect};
use mdshared_ui::glyph;
use mdshared_ui::infobar::{ActionKind, InfoBar, Severity, draw_infobar};
use mdshared_ui::pane::draw_row_fill;
use mdshared_ui::picture::Picture;
use mdshared_ui::segments::{self, draw_selector};
use mdshared_ui::theme::Palette;

use crate::data::{self, CPU_PACKAGE, FANS, GPU_CORE, PROFILES, PUMP_NOTE, SENSORS, span_of};
use crate::ui::{
    BUTTON_H, FOOTER, GAUGE, CURVE, Tone, caption, card, chip, chip_w, divider, dot, duty_bar,
    frame, heading, ok_ink, sparkline, sparkline_empty, temp_at, unit,
};

/// The pages, in the rail's order: (icon, label).
pub const PAGES: [(&str, &str); 4] =
    [(GAUGE, "Overview"), (CURVE, "Curves"), (glyph::CHIP, "Sensors"), (glyph::MIXER, "Fans")];

const PAD: f32 = 24.0;

// ----------------------------------------------------------------------------------------------
// Overview.

/// What the Overview shows: the engine running, the engine stopped, or the engine running with
/// a sensor gone (GPU core, here), which puts the fans that depend on it on the failsafe.
#[derive(Clone, Copy, PartialEq)]
pub enum State {
    Running,
    Stopped,
    SensorMissing,
}

/// The dashboard: the engine state, the temperatures with their histories, and one row per
/// fan header. Nothing on it is edited, so it has no Apply/Revert footer; a fan row opens that
/// fan's settings.
pub fn overview(p: &mut Painter, pal: &Palette, w: f32, h: f32, state: State, logo: Option<&mut Picture>) {
    let running = state != State::Stopped;
    let missing = state == State::SensorMissing;
    let content = frame(p, pal, w, h, 0, &PAGES, logo, None);
    let left = content.x + PAD;
    let right = content.right() - PAD;
    let width = right - left;
    let footer_top = h - FOOTER;

    // Heading, with the engine badge at the right while the engine runs.
    let head_cy = content.y + 28.0;
    heading(p, pal, left, head_cy, "Overview", "MSI MPG Z790 Carbon WiFi · NCT6687D");
    if running {
        let badge = if missing {
            StatusBadge::new("Running on failsafe", StatusTone::Warning).glyph(glyph::WARN)
        } else {
            StatusBadge::new("Engine running", StatusTone::Success).glyph(glyph::CHECK)
        };
        let bw = status_badge_width(p, badge);
        draw_status_badge(p, pal, Rect::new(right - bw, head_cy - 10.0, bw, 20.0), badge, false);
        p.text_right(Face::Ui, 12.0, right - bw - 14.0, head_cy, "polling every 1 s", pal.muted);
    }

    // A stopped engine, or a sensor gone, takes one InfoBar that says what it means for the
    // fans and what to do.
    let mut y = content.y + 50.0;
    let bar = match state {
        State::Stopped => Some(
            InfoBar::new(
                Severity::Warning,
                "The engine is not running",
                "Fans are on the motherboard's automatic control.",
            )
            .action_with(0, "Start the engine", ActionKind::Accent),
        ),
        State::SensorMissing => Some(
            InfoBar::new(
                Severity::Warning,
                "GPU core stopped reporting 42 s ago",
                "Sensors that read it count it as 100 °C, so the Case fans run at full speed until it is back.",
            )
            .action_with(0, "Show the Case profile", ActionKind::Secondary),
        ),
        State::Running => None,
    };
    if let Some(bar) = bar {
        let bar = bar.inline_actions(true).closable(false);
        let bh = bar.height(p, width);
        draw_infobar(p, pal, Rect::new(left, y, width, bh), &bar, None);
        y += bh + 10.0;
    }

    // The temperature tiles: the two hardware readings big, the derived sensors smaller.
    let compact = width < 640.0;
    let gap = if compact { 8.0 } else { 10.0 };
    let big_h = if compact { 76.0 } else { 100.0 };
    let big_w = (width - gap) / 2.0;
    let small_h = if compact { 64.0 } else { 88.0 };
    let cols: usize = if width >= 700.0 { 4 } else { 2 };
    let small_w = (width - gap * (cols - 1) as f32) / cols as f32;

    let cpu_series = data::series(11, CPU_PACKAGE, 5.0, 40);
    let (lo, hi) = span_of(&cpu_series);
    temp_tile(p, pal, Rect::new(left, y, big_w, big_h), "CPU package", running.then_some(CPU_PACKAGE), &cpu_series, lo, hi, compact);
    let gpu_series = data::series(23, GPU_CORE, 6.0, 40);
    let (glo, ghi) = span_of(&gpu_series);
    let gpu_tile = Rect::new(left + big_w + gap, y, big_w, big_h);
    if missing {
        missing_tile(p, pal, gpu_tile, "GPU core", compact);
    } else {
        temp_tile(p, pal, gpu_tile, "GPU core", running.then_some(GPU_CORE), &gpu_series, glo, ghi, compact);
    }
    y += big_h + gap;

    for (i, s) in SENSORS.iter().enumerate() {
        let col = i % cols;
        let row = i / cols;
        let r = Rect::new(
            left + col as f32 * (small_w + gap),
            y + row as f32 * (small_h + gap),
            small_w,
            small_h,
        );
        let series = data::series(101 + i as u64, s.value, 2.2, 36);
        let (slo, shi) = span_of(&series);
        let failsafe = missing && data::GPU_DEPENDENT.contains(&s.name);
        if failsafe {
            failsafe_tile(p, pal, r, s.name, s.kind, compact);
        } else {
            sensor_tile(p, pal, r, s.name, s.kind, running.then_some(s.value), running.then_some(&series), slo, shi, compact);
        }
    }
    y += (small_h + gap) * (SENSORS.len().div_ceil(cols)) as f32;

    // The fan headers: one row each, unused headers de-emphasised. No footer on this page, so
    // the card runs to the bottom margin.
    let card_y = y;
    let card_h = (h - PAD) - card_y;
    let _ = footer_top;
    card(p, pal, Rect::new(left, card_y, width, card_h));
    let in_x = left + 16.0;
    let in_w = width - 32.0;
    let head_h = if compact { 24.0 } else { 34.0 };
    caption(p, pal, in_x, card_y + head_h / 2.0, "FAN HEADERS", pal.muted);
    p.text_right(
        Face::Ui,
        12.0,
        in_x + in_w,
        card_y + head_h / 2.0,
        if running { "6 of 8 on mdfan control" } else { "all 8 on BIOS control" },
        pal.muted,
    );

    let rows_y = card_y + head_h;
    let row_h = ((card_h - head_h - 6.0) / FANS.len() as f32).clamp(22.0, 42.0);
    let two_line = row_h >= 38.0;
    for (i, f) in FANS.iter().enumerate() {
        let row = Rect::new(in_x, rows_y + row_h * i as f32, in_w, row_h);
        if i > 0 {
            divider(p, pal, in_x, row.y, in_w);
        }
        let controlled = running && f.profile.is_some();
        // The pointer rests on Back's row in the running picture: a row is a link to its fan.
        let hovered = state == State::Running && f.name == "Back";
        let failsafe = missing && f.profile == Some("Case");
        fan_row(p, pal, row, f, two_line, controlled, running, hovered, failsafe);
    }
}

/// A hardware-temperature tile whose sensor stopped reporting: no number, a warning in its
/// place, so the gap is not read as a cool reading.
fn missing_tile(p: &mut Painter, pal: &Palette, r: Rect, label: &str, compact: bool) {
    p.frame(r, 6.0, pal.warn_bg, pal.warn);
    let inner = r.inset(14.0);
    p.icon(glyph::WARN, 14.0, inner.x + 7.0, inner.y + 8.0, pal.warn);
    caption(p, pal, inner.x + 20.0, inner.y + 8.0, &label.to_uppercase(), pal.warn);
    let value_y = inner.y + if compact { 40.0 } else { 48.0 };
    let size = if compact { 20.0 } else { 24.0 };
    p.text(Face::Semibold, size, inner.x, value_y, "Not reporting", pal.text, inner.w);
    p.text(Face::Ui, 11.5, inner.x, value_y + 20.0, "last reading 70.3 °C, 42 s ago · counted as 100 °C", pal.muted, inner.w);
}

/// A derived-sensor tile on the failsafe: its input is missing, so it reports 100 °C.
fn failsafe_tile(p: &mut Painter, pal: &Palette, r: Rect, name: &str, kind: &str, compact: bool) {
    p.frame(r, 6.0, pal.warn_bg, pal.warn);
    let inner = r.inset(12.0);
    p.text(Face::Semibold, 12.5, inner.x, inner.y + 6.0, name, pal.text, inner.w - 80.0);
    temp_at(p, pal, inner.right(), inner.y + 6.0, 100.0, 15.0);
    p.text(Face::Ui, 11.0, inner.x, inner.y + if compact { 22.0 } else { 25.0 }, kind, pal.muted, inner.w);
    let note_y = inner.bottom() - if compact { 8.0 } else { 10.0 };
    p.icon(glyph::WARN, 12.0, inner.x + 6.0, note_y, pal.warn);
    p.text(Face::Ui, 11.0, inner.x + 16.0, note_y, "failsafe · reads GPU core", pal.warn, inner.w - 16.0);
}

/// One of the two big hardware-temperature tiles. `value` of `None` is the stopped engine.
#[allow(clippy::too_many_arguments)] // a tile: its place, its names, its value and its history
fn temp_tile(
    p: &mut Painter,
    pal: &Palette,
    r: Rect,
    label: &str,
    value: Option<f32>,
    series: &[f32],
    lo: f32,
    hi: f32,
    compact: bool,
) {
    card(p, pal, r);
    let inner = r.inset(14.0);
    p.icon(glyph::CHIP, 14.0, inner.x + 7.0, inner.y + 8.0, pal.muted);
    caption(p, pal, inner.x + 20.0, inner.y + 8.0, &label.to_uppercase(), pal.muted);

    let value_y = inner.y + if compact { 40.0 } else { 48.0 };
    let size = if compact { 24.0 } else { 30.0 };
    match value {
        Some(v) => {
            let tw = temp_at(p, pal, inner.x + 130.0, value_y, v, size);
            // What the reading was 40 s ago, for a sense of direction.
            let drift = v - series[series.len() - 6];
            let dir = if drift > 0.15 { "▲" } else if drift < -0.15 { "▼" } else { "＝" };
            // Beside the value, where it is read with it; shortened in a small window.
            let drift_text = if compact { format!("{dir} {drift:.1}") } else { format!("{dir} {drift:.1} in 1 min") };
            p.text(Face::Ui, 11.5, inner.x + 138.0, value_y + 3.0, &drift_text, pal.muted, 100.0);
            let sw = (inner.w * 0.32).clamp(90.0, 180.0);
            sparkline(p, pal, Rect::new(inner.right() - sw, inner.y + 12.0, sw, inner.h - 22.0), series, lo, hi, pal.accent);
            let _ = tw;
        }
        None => {
            p.text(Face::Semibold, size, inner.x, value_y, "—", pal.faint, 40.0);
            p.text(Face::Ui, 11.5, inner.x, value_y + 18.0, "waiting for the engine", pal.faint, inner.w);
        }
    }
}

/// One derived-sensor tile: name, kind, live value and its history. `value` of `None` is the
/// stopped engine: the tile keeps its place, with nothing to draw in it.
#[allow(clippy::too_many_arguments)] // a tile: its place, its names, its value and its history
fn sensor_tile(
    p: &mut Painter,
    pal: &Palette,
    r: Rect,
    name: &str,
    kind: &str,
    value: Option<f32>,
    series: Option<&[f32]>,
    lo: f32,
    hi: f32,
    compact: bool,
) {
    card(p, pal, r);
    let inner = r.inset(12.0);
    p.text(Face::Semibold, 12.5, inner.x, inner.y + 6.0, name, pal.text, inner.w - 80.0);
    match value {
        Some(v) => {
            temp_at(p, pal, inner.right(), inner.y + 6.0, v, 15.0);
        }
        None => {
            p.text_right(Face::Ui, 13.0, inner.right(), inner.y + 7.0, "—", pal.faint);
        }
    }
    p.text(Face::Ui, 11.0, inner.x, inner.y + if compact { 22.0 } else { 25.0 }, kind, pal.muted, inner.w);
    // In a small tile the history takes the right half, clear of the kind line.
    let strip_h = if compact { 16.0 } else { 24.0 };
    let strip = if compact {
        Rect::new(inner.x + inner.w * 0.45, inner.bottom() - strip_h, inner.w * 0.55, strip_h)
    } else {
        Rect::new(inner.x, inner.bottom() - strip_h, inner.w, strip_h)
    };
    match series {
        Some(s) => sparkline(p, pal, strip, s, lo, hi, pal.accent),
        None => sparkline_empty(p, pal, strip),
    }
}

/// One row of the fan-header card. `controlled` rows show the profile with the temperature
/// that drives it, the live duty and the tach; the others are BIOS control, drawn quiet. A
/// controlled row opens that fan's profile on Curves: it lights under the pointer (`hovered`)
/// and ends in a chevron. `failsafe` marks a fan whose input is on the 100 °C failsafe.
#[allow(clippy::too_many_arguments)] // a row: its place, its fan, and the states it can be in
fn fan_row(
    p: &mut Painter,
    pal: &Palette,
    row: Rect,
    f: &data::Fan,
    two_line: bool,
    controlled: bool,
    running: bool,
    hovered: bool,
    failsafe: bool,
) {
    let compact = row.w < 640.0;
    if hovered {
        draw_row_fill(p, pal, Rect::new(row.x - 8.0, row.y + 1.0, row.w + 16.0, row.h - 2.0), true, false, false);
    }
    let name_w = if compact { 120.0 } else { 168.0 };
    let chip_x = row.x + 30.0 + name_w;
    let chip_w_max = if compact { 128.0 } else { 168.0 };
    let chevron_w = 18.0;
    let pct_r = row.right() - chevron_w - if compact { 80.0 } else { 104.0 };
    let rpm_r = row.right() - chevron_w;
    let bar_x = chip_x + chip_w_max + 12.0;
    let bar_w = (pct_r - if compact { 48.0 } else { 58.0 }) - bar_x;
    if controlled {
        p.icon(glyph::RIGHT, 12.0, row.right() - 5.0, row.cy(), if hovered { pal.text } else { pal.faint });
    }

    // Icon: the brand's fan, quiet while the header is not driven.
    let ink = if controlled { pal.text } else { pal.muted };
    crate::ui::draw_fan(p, row.x + 14.0, row.cy(), 16.0, ink);

    // Name and the header's own name (skipped when the name is the header's).
    let named = f.name != f.header;
    if two_line {
        // A header still under its own name has no second line, so its name is centred.
        let name = p.elide(Face::Ui, 13.5, f.name, name_w);
        let name_cy = if named { row.cy() - 8.0 } else { row.cy() };
        p.text(Face::Ui, 13.5, row.x + 30.0, name_cy, &name, if controlled { pal.text } else { pal.muted }, name_w);
        if named {
            p.text(Face::Ui, 11.0, row.x + 30.0, row.cy() + 8.0, f.header, pal.faint, name_w);
        }
    } else {
        // The name comes first and gets the whole column; the header's own name follows only
        // where it fits whole, since a cut "SYS_FA…" tells nobody anything.
        let name = p.elide(Face::Ui, 13.0, f.name, name_w);
        let w = p.text(Face::Ui, 13.0, row.x + 30.0, row.cy(), &name, if controlled { pal.text } else { pal.muted }, name_w);
        if named && w + 4.0 + p.measure(Face::Ui, 11.0, f.header) <= name_w {
            p.text(Face::Ui, 11.0, row.x + 34.0 + w, row.cy(), f.header, pal.faint, name_w - w);
        }
    }

    // Profile chip with what drives it now ("Case · 68.7 °C"), or BIOS control.
    let label = match (f.profile, running, failsafe) {
        (Some(p_), true, true) => format!("{p_} · failsafe"),
        (Some(p_), true, false) => format!("{p_} · {:.1} °C", data::sensor_value(data::profile_sensor(p_))),
        (Some(p_), false, _) => format!("{p_} · off"),
        (None, _, _) => "BIOS control".to_string(),
    };
    let tone = match (f.profile, running, failsafe) {
        (Some(_), true, true) => Tone::Warn,
        (Some(_), true, false) => Tone::Neutral,
        _ => Tone::Outline,
    };
    let label = p.elide(Face::Ui, 11.5, &label, chip_w_max - 16.0);
    chip(p, pal, chip_x, row.cy(), &label, tone);

    // Duty bar and numbers.
    let pct = match (controlled, failsafe) {
        (true, true) => Some(100.0),
        (true, false) => f.pct,
        _ => None,
    };
    duty_bar(p, pal, Rect::new(bar_x, row.cy() - 2.5, bar_w, 5.0), pct);
    match pct {
        Some(v) => {
            let t = format!("{} %", v.round() as u32);
            p.text_right(Face::Semibold, 13.5, pct_r, row.cy(), &t, pal.text);
        }
        None => {
            p.text_right(Face::Ui, 13.0, pct_r, row.cy(), "—", pal.faint);
        }
    }
    // On the failsafe the one fan with a tach shows it at full speed.
    let rpm_now = if failsafe { f.rpm.map(|_| 1680) } else { f.rpm };
    match (controlled, rpm_now) {
        (true, Some(rpm)) if rpm > 0 => {
            // The speed with its unit on one baseline; the tachless rows say "no tach".
            let t = format!("{rpm}");
            let unit = "rpm";
            let uw = p.measure(Face::Ui, 10.5, unit);
            p.text_right(Face::Semibold, 13.5, rpm_r - uw - 4.0, row.cy(), &t, pal.text);
            p.text(Face::Ui, 10.5, rpm_r - uw, row.cy() + 1.5, unit, pal.faint, uw + 2.0);
        }
        (true, None) => {
            p.text_right(Face::Ui, 12.5, rpm_r, row.cy(), "no tach", pal.faint);
        }
        _ => {
            p.text_right(Face::Ui, 13.0, rpm_r, row.cy(), "—", pal.faint);
        }
    }
}

/// The footer of an editing page. With nothing to apply it is one quiet line saying the
/// engine has everything; with edits (`unsaved`) it says what is pending, and only then are
/// Revert and Apply there, so a lit Apply always means something is waiting.
fn footer(p: &mut Painter, pal: &Palette, left: f32, right: f32, top: f32, h: f32, unsaved: Option<&str>) {
    divider(p, pal, left, top, right - left);
    let cy = (top + h) / 2.0;
    let Some(pending) = unsaved else {
        p.icon(glyph::CHECK, 13.0, left + 6.0, cy, ok_ink(pal));
        p.text(Face::Ui, 12.0, left + 20.0, cy, "All changes applied · the engine is using this config", pal.muted, 500.0);
        return;
    };
    dot(p, pal, left + 5.0, cy, 3.5, pal.accent);
    p.text(Face::Semibold, 12.5, left + 18.0, cy, pending, pal.text, 520.0);
    let apply_w = 92.0;
    let revert_w = 88.0;
    let apply = Rect::new(right - apply_w, cy - BUTTON_H / 2.0, apply_w, BUTTON_H);
    button::draw(p, pal, apply, "Apply", Kind::Primary, button::Look::default());
    let revert = Rect::new(apply.x - 10.0 - revert_w, cy - BUTTON_H / 2.0, revert_w, BUTTON_H);
    button::draw(p, pal, revert, "Revert", Kind::Secondary, button::Look::default());
}

// ----------------------------------------------------------------------------------------------
// Curves.

/// The curve editor, shown on the Case profile because it drives four fans: the profile picker
/// with what it drives, the plot with the selected point's exact values, and the response
/// settings as two sentences, one per direction. Two edits are pending, so the footer and the
/// rail say so.
pub fn curves(p: &mut Painter, pal: &Palette, w: f32, h: f32, logo: Option<&mut Picture>) {
    const SHOWN: usize = 2; // Case
    let content = frame(p, pal, w, h, 1, &PAGES, logo, Some((1, 2)));
    let left = content.x + PAD;
    let right = content.right() - PAD;
    let width = right - left;
    let footer_top = h - FOOTER;
    let compact = width < 700.0 || h < 660.0;
    let pr = &PROFILES[SHOWN];

    let head_cy = content.y + 28.0;
    heading(p, pal, left, head_cy, "Curves", "how fast each profile runs its fans");

    // The profile picker, and beside it what the selected profile drives: an edit here
    // changes every one of these fans.
    let sel_y = content.y + 50.0;
    let labels: Vec<&str> = PROFILES.iter().map(|pr| pr.name).collect();
    let sw = segments::bar_width(p, &labels);
    draw_selector(p, pal, Rect::new(left, sel_y, sw, 30.0), &labels, Some(SHOWN), None);
    let fans = data::used_by(pr.name);
    let mut x = left + sw + 18.0;
    x += p.text(Face::Ui, 12.0, x, sel_y + 15.0, &format!("Drives {} fans:", fans.len()), pal.muted, 120.0) + 8.0;
    for name in &fans {
        if x + chip_w(p, name) > right {
            break;
        }
        x += chip(p, pal, x, sel_y + 15.0, name, Tone::Neutral) + 6.0;
    }

    // The plot card, then the settings card with whatever height is left.
    let plot_y = sel_y + 42.0;
    let settings_h = if compact { 178.0 } else { 150.0 };
    let plot_h = ((footer_top - 14.0 - settings_h - 12.0) - plot_y).max(150.0);
    let plot_r = Rect::new(left, plot_y, width, plot_h);
    card(p, pal, plot_r);
    plot(p, pal, plot_r, SHOWN);

    let s_y = plot_y + plot_h + 12.0;
    let s_h = footer_top - 14.0 - s_y;
    settings_block(p, pal, Rect::new(left, s_y, width, s_h), compact, SHOWN);

    footer(p, pal, left, right, footer_top, h, Some("2 unsaved changes to Case · Apply changes all 4 of its fans"));
}

/// The curve plot inside its card: on top, the selected point's exact numbers (dragging is
/// quick, typing is exact and works from the keyboard) and how to add or remove points; under
/// it the grid, the curve, and the live marker at the input's temperature and applied duty.
fn plot(p: &mut Painter, pal: &Palette, r: Rect, profile: usize) {
    let pr = &PROFILES[profile];
    let inner = r.inset(14.0);

    // The selected point's editor.
    let sel = 4usize;
    let (sel_t, sel_d) = pr.points[sel];
    let row_cy = inner.y + 14.0;
    let mut x = inner.x;
    x += p.text(Face::Semibold, 12.0, x, row_cy, &format!("Point {} of {}", sel + 1, pr.points.len()), pal.text, 120.0) + 14.0;
    for (value, unit_text) in [(sel_t, "°C"), (sel_d, "%")] {
        let mut nf = NumberField::new(0.0, 100.0, 1.0, f64::from(value));
        let fr = Rect::new(x, row_cy - 14.0, 70.0, 28.0);
        number::draw(p, pal, fr, &mut nf, number::Look::default(), false);
        unit(p, pal, fr, unit_text);
        x = fr.right() + 34.0;
    }
    let rm_w = p.measure(Face::Ui, 12.5, "Remove") + 40.0;
    button::draw_with_icon(p, pal, Rect::new(x - 8.0, row_cy - 14.0, rm_w, 28.0), Some(glyph::DELETE), "Remove", Kind::Subtle, button::Look::default());
    let hint = "Drag a point · double-click the line to add one";
    if x + rm_w + p.measure(Face::Ui, 11.5, hint) + 20.0 < inner.right() {
        p.text_right(Face::Ui, 11.5, inner.right(), row_cy, hint, pal.faint);
    }

    let plot = Rect::new(inner.x + 30.0, inner.y + 52.0, inner.w - 40.0, inner.h - 52.0 - 22.0);
    let (t_lo, t_hi) = (20.0, 100.0);
    let x_of = |t: f32| plot.x + (t - t_lo) / (t_hi - t_lo) * plot.w;
    let y_of = |d: f32| plot.bottom() - d / 100.0 * plot.h;

    // The live position first, so the curve draws over it.
    let live_t = data::sensor_value(pr.sensor);
    let live_d = data::duty_at(pr.points, live_t);
    let (lx, ly) = (x_of(live_t), y_of(live_d));
    let vline = Path::new().move_to(lx, plot.y).line_to(lx, plot.bottom());
    p.stroke_path_dashed(&vline, 1.0, 3.0, 3.0, pal.accent, 0.65);
    let hline = Path::new().move_to(lx, ly).line_to(plot.right(), ly);
    p.stroke_path_dashed(&hline, 1.0, 3.0, 3.0, pal.accent, 0.65);

    // The grid and the axis numbers: every 20 % when the plot is tall enough, else 50 and 100.
    let levels: &[f32] = if plot.h >= 140.0 { &[20.0, 40.0, 60.0, 80.0, 100.0] } else { &[50.0, 100.0] };
    for &d in levels {
        p.fill(Rect::new(plot.x, y_of(d), plot.w, p.px()), pal.line);
        p.text_right(Face::Ui, 11.0, plot.x - 8.0, y_of(d), &format!("{d}"), pal.faint);
    }
    p.fill(Rect::new(plot.x, plot.bottom(), plot.w, p.px()), pal.line);
    for t in [20.0, 40.0, 60.0, 80.0, 100.0] {
        p.fill(Rect::new(x_of(t), plot.y, p.px(), plot.h), pal.line);
        p.text_center(Face::Ui, 11.0, Rect::new(x_of(t) - 20.0, plot.bottom() + 6.0, 40.0, 14.0), &format!("{t} °C"), pal.faint);
    }

    // The curve: an area under the line, the line, and a point at every break.
    let mut area = Path::new();
    let mut line = Path::new();
    let first = (x_of(pr.points[0].0), y_of(pr.points[0].1));
    area = area.move_to(first.0, plot.bottom());
    line = line.move_to(first.0, first.1);
    area = area.line_to(first.0, first.1);
    for &(t, d) in pr.points.iter().skip(1) {
        let (x, y) = (x_of(t), y_of(d));
        line = line.line_to(x, y);
        area = area.line_to(x, y);
    }
    area = area.line_to(x_of(pr.points[pr.points.len() - 1].0), plot.bottom()).close();
    p.fill_path(&area, pal.accent, 0.07);
    p.stroke_path(&line, 2.0, pal.accent, 1.0);

    // Every point as a ring; the selected one filled, with a halo.
    let (sx, sy) = (x_of(sel_t), y_of(sel_d));
    p.ring(sx, sy, 9.0, 2.0, pal.accent, 0.22);
    for (i, &(t, d)) in pr.points.iter().enumerate() {
        let (x, y) = (x_of(t), y_of(d));
        let r_ = 3.5;
        p.ring(x, y, r_ + 1.2, 2.8, pal.page, 1.0);
        let fill = if i == sel { pal.accent } else { pal.field };
        p.ring(x, y, r_, 2.4, fill, 1.0);
        p.ring(x, y, r_ + 1.2, 1.3, pal.accent, 1.0);
    }

    // The live tag beside the vertical: which sensor and where it reads now.
    let tag = format!("{}  {:.1} °C", pr.sensor, live_t);
    let tag_w = p.measure(Face::Ui, 11.5, &tag) + 30.0;
    let tag_x = if lx + 8.0 + tag_w < plot.right() { lx + 8.0 } else { lx - 8.0 - tag_w };
    let tag_r = Rect::new(tag_x, plot.y + 2.0, tag_w, 20.0);
    p.frame(tag_r, 10.0, pal.on, pal.accent);
    dot(p, pal, tag_r.x + 11.0, tag_r.cy(), 3.0, pal.accent);
    p.text(Face::Ui, 11.5, tag_r.x + 19.0, tag_r.cy(), &tag, pal.text, tag_w - 24.0);
    dot(p, pal, lx, ly, 3.5, pal.accent);

    // The applied duty, at the right end of its line.
    p.text_right(Face::Semibold, 11.5, plot.right() - 2.0, ly - 10.0, &format!("now {} %", live_d.round() as u32), pal.accent);
}

/// The settings under the plot. The input on the left; on the right the response, one
/// sentence per direction, because the band, the wait and the step limit only mean something
/// together: "Speed up once it is 2 °C warmer for 3 s, by at most 4 % a second". In a small
/// window the input goes above the sentences.
fn settings_block(p: &mut Painter, pal: &Palette, r: Rect, compact: bool, profile: usize) {
    let pr = &PROFILES[profile];
    card(p, pal, r);
    let inner = r.inset(16.0);

    // The input sensor, with its value now and what that gives on the curve.
    let input_w = if compact { inner.w } else { 196.0 };
    caption(p, pal, inner.x, inner.y + 8.0, "INPUT", pal.muted);
    let options = vec![
        (0usize, "CPU package"),
        (1, "GPU core"),
        (2, "CPU Avg"),
        (3, "GPU Avg"),
        (4, "CPU+GPU Avg"),
        (5, "Case Temp"),
    ];
    let selected = options.iter().position(|(_, n)| *n == pr.sensor).unwrap_or(0);
    let input = Dropdown::new(options, selected);
    let dd_w = if compact { 200.0 } else { input_w };
    let dd = Rect::new(inner.x, inner.y + 22.0, dd_w, DROPDOWN_H);
    draw_dropdown(p, pal, dd, &input, dropdown::Look::default());
    let now_t = data::sensor_value(pr.sensor);
    let now = format!("now {now_t:.1} °C → {} % on the curve", data::duty_at(pr.points, now_t).round() as u32);
    if compact {
        p.text(Face::Ui, 11.5, dd.right() + 14.0, dd.cy(), &now, pal.muted, inner.right() - dd.right() - 14.0);
    } else {
        p.text(Face::Ui, 11.5, inner.x, dd.bottom() + 14.0, &now, pal.muted, input_w);
        p.fill(Rect::new(inner.x + input_w + 18.0, inner.y + 2.0, p.px(), inner.h - 4.0), pal.line);
    }

    // The response: two sentences and the smallest change.
    let (rx, ry) = if compact {
        (inner.x, dd.bottom() + 14.0)
    } else {
        (inner.x + input_w + 36.0, inner.y)
    };
    caption(p, pal, rx, ry + 8.0, "RESPONSE", pal.muted);
    let mut cy = ry + 22.0 + 14.0;
    let up = [
        Part::Text("once it is"),
        Part::Num(pr.raise_by, 1, 0.0, 20.0),
        Part::Text("°C warmer for"),
        Part::Num(pr.rise_after as f32, 0, 0.0, 60.0),
        Part::Text("s, by at most"),
        Part::Num(pr.rise_step as f32, 0, 1.0, 100.0),
        Part::Text("% a second"),
    ];
    let down = [
        Part::Text("once it is"),
        Part::Num(pr.fall_by, 1, 0.0, 20.0),
        Part::Text("°C cooler for"),
        Part::Num(pr.fall_after as f32, 0, 0.0, 60.0),
        Part::Text("s, by at most"),
        Part::Num(pr.fall_step as f32, 0, 1.0, 100.0),
        Part::Text("% a second"),
    ];
    sentence(p, pal, rx, cy, glyph::UP, "Speed up", &up);
    cy += 36.0;
    sentence(p, pal, rx, cy, glyph::DOWN, "Slow down", &down);
    if !compact {
        cy += 36.0;
        let small = [Part::Text("Skip changes smaller than"), Part::Num(pr.least_step as f32, 0, 1.0, 100.0), Part::Text("%")];
        sentence_plain(p, pal, rx + 96.0, cy, &small, pal.muted);
    }
}

/// A piece of a settings sentence: words, or a number field (value, decimals, min, max).
enum Part {
    Text(&'static str),
    Num(f32, u8, f32, f32),
}

/// One response sentence: the direction's arrow and name, then words and fields in a line.
fn sentence(p: &mut Painter, pal: &Palette, x: f32, cy: f32, icon: &str, name: &str, parts: &[Part]) {
    p.icon(icon, 14.0, x + 7.0, cy, pal.accent);
    p.text(Face::Semibold, 12.5, x + 20.0, cy, name, pal.text, 80.0);
    sentence_plain(p, pal, x + 96.0, cy, parts, pal.text);
}

fn sentence_plain(p: &mut Painter, pal: &Palette, x: f32, cy: f32, parts: &[Part], ink: mdshared_ui::gfx::Rgb) {
    let mut x = x;
    for part in parts {
        match *part {
            Part::Text(t) => x += p.text(Face::Ui, 12.5, x, cy, t, ink, 200.0) + 8.0,
            Part::Num(v, decimals, lo, hi) => {
                let mut nf = NumberField::new(f64::from(lo), f64::from(hi), if decimals > 0 { 0.5 } else { 1.0 }, f64::from(v));
                if decimals > 0 {
                    nf = nf.decimals(decimals);
                }
                let fr = Rect::new(x, cy - 14.0, 54.0, 28.0);
                number::draw(p, pal, fr, &mut nf, number::Look::default(), false);
                x = fr.right() + 8.0;
            }
        }
    }
}

// ----------------------------------------------------------------------------------------------
// Sensors.

/// The derived sensors: the list on the left, the selected sensor's editor on the right.
/// `mix` selects the mix sensor, so both editor shapes are drawn.
pub fn sensors(p: &mut Painter, pal: &Palette, w: f32, h: f32, mix: bool, logo: Option<&mut Picture>) {
    let content = frame(p, pal, w, h, 2, &PAGES, logo, Some((1, 2)));
    let left = content.x + PAD;
    let right = content.right() - PAD;
    let width = right - left;
    let footer_top = h - FOOTER;

    let head_cy = content.y + 28.0;
    heading(p, pal, left, head_cy, "Sensors", "4 derived · from CPU package and GPU core");

    let y = content.y + 52.0;
    let card_h = footer_top - 12.0 - y;
    let list_w = 288.0_f32.min(width * 0.36);
    let list = Rect::new(left, y, list_w, card_h);
    sensor_list(p, pal, list, if mix { 3 } else { 0 });

    let ex = left + list_w + 14.0;
    let editor = Rect::new(ex, y, right - ex, card_h);
    sensor_editor(p, pal, editor, if mix { 3 } else { 0 });

    footer(p, pal, left, right, footer_top, h, Some("2 unsaved changes to Case, on Curves · Apply changes all 4 of its fans"));
}

/// The sensor list: every derived sensor with its kind and its live value.
fn sensor_list(p: &mut Painter, pal: &Palette, r: Rect, selected: usize) {
    card(p, pal, r);
    let inner = r.inset(10.0);
    caption(p, pal, inner.x + 6.0, inner.y + 12.0, "DERIVED SENSORS", pal.muted);
    let mut y = inner.y + 26.0;
    let row_h = 46.0;
    for (i, s) in SENSORS.iter().enumerate() {
        let row = Rect::new(inner.x, y, inner.w, row_h);
        if i == selected {
            draw_row_fill(p, pal, row.inset(2.0), false, false, true);
        }
        p.text(Face::Semibold, 13.0, inner.x + 12.0, row.y + 13.0, s.name, pal.text, inner.w - 90.0);
        p.text(Face::Ui, 11.0, inner.x + 12.0, row.y + 31.0, s.kind, pal.muted, inner.w - 90.0);
        temp_at(p, pal, inner.right() - 12.0, row.y + 13.0, s.value, 13.5);
        y += row_h;
        if i + 1 < SENSORS.len() {
            divider(p, pal, inner.x + 8.0, y, inner.w - 16.0);
        }
    }
    // The affordance to add one more.
    let by = r.bottom() - 44.0;
    divider(p, pal, inner.x, by - 36.0, inner.w);
    let bw = p.measure(Face::Ui, 13.0, "Add sensor") + 46.0;
    button::draw_with_icon(
        p,
        pal,
        Rect::new(inner.x + 4.0, by, bw, 30.0),
        Some(glyph::PLUS),
        "Add sensor",
        Kind::Subtle,
        button::Look::default(),
    );
}

/// The editor of one sensor: its name, its kind and the fields the kind asks for, its live
/// history, and a note on what the sensor is for.
fn sensor_editor(p: &mut Painter, pal: &Palette, r: Rect, index: usize) {
    let s = &SENSORS[index];
    card(p, pal, r);
    let inner = r.inset(18.0);

    // Header: the name and the live value, with the recent history beside them.
    p.text(Face::Semibold, 17.0, inner.x, inner.y + 12.0, s.name, pal.text, inner.w - 240.0);
    let series = data::series(101 + index as u64, s.value, 2.2, 36);
    let (lo, hi) = span_of(&series);
    let sw = (inner.w * 0.24).clamp(110.0, 190.0);
    sparkline(p, pal, Rect::new(inner.right() - sw, inner.y + 2.0, sw, 30.0), &series, lo, hi, pal.accent);
    temp_at(p, pal, inner.right() - sw - 14.0, inner.y + 14.0, s.value, 22.0);

    let mut y = inner.y + 44.0;
    divider(p, pal, inner.x, y, inner.w);
    y += 18.0;

    let is_mix = s.mix_fn.is_some();
    let field_x = inner.x + 150.0_f32.min(inner.w * 0.3);
    let field_w = (inner.right() - field_x).min(260.0);

    // Name.
    p.text(Face::Ui, 13.0, inner.x, y + 15.0, "Name", pal.muted, 120.0);
    let mut name = FramedField::new();
    name.field_mut().set_text(s.name);
    field::draw(p, pal, Rect::new(field_x, y, field_w, 30.0), &mut name, field::Look::default(), false);
    y += 44.0;

    // Kind.
    p.text(Face::Ui, 13.0, inner.x, y + 15.0, "Kind", pal.muted, 120.0);
    let kind = Dropdown::new(vec![(0u8, "Time average"), (1, "Mix of sensors")], usize::from(is_mix));
    draw_dropdown(p, pal, Rect::new(field_x, y, field_w, DROPDOWN_H), &kind, dropdown::Look::default());
    p.text(Face::Ui, 11.5, field_x, y + DROPDOWN_H + 12.0, "How this sensor reads its inputs", pal.faint, field_w);
    y += 58.0;

    if is_mix {
        // Function and sources, as chips with an add field.
        p.text(Face::Ui, 13.0, inner.x, y + 15.0, "Function", pal.muted, 120.0);
        let fns = Dropdown::new(
            vec![(0u8, "Average"), (1, "Maximum"), (2, "Minimum"), (3, "Delta")],
            usize::from(s.mix_fn == Some("Maximum")),
        );
        draw_dropdown(p, pal, Rect::new(field_x, y, field_w, DROPDOWN_H), &fns, dropdown::Look::default());
        p.text(Face::Ui, 11.5, field_x, y + DROPDOWN_H + 12.0, "How the inputs combine", pal.faint, field_w);
        y += 58.0;

        p.text(Face::Ui, 13.0, inner.x, y + 15.0, "Sources", pal.muted, 120.0);
        let mut cx = field_x;
        let cy = y + chip::HEIGHT / 2.0;
        for src in s.mix_sources {
            let c = Chip::new(*src).removable();
            let chip_r = Rect::new(cx, cy - chip::HEIGHT / 2.0, c.width(p), chip::HEIGHT);
            chip::draw(p, pal, chip_r, &c, ChoiceLook::default());
            cx += chip_r.w + 8.0;
        }
        let add = Dropdown::new(vec![(0usize, "Add source…"), (1, "CPU package"), (2, "GPU core")], 0);
        let add_r = Rect::new(cx + 4.0, cy - DROPDOWN_H / 2.0, (inner.right() - cx - 4.0).min(150.0), DROPDOWN_H);
        draw_dropdown(p, pal, add_r, &add, dropdown::Look::default());
        p.text(Face::Ui, 11.5, field_x, y + chip::HEIGHT + 12.0, "The sensors mixed into this one", pal.faint, field_w);
        y += chip::HEIGHT + 30.0;
    } else {
        // Input and window.
        p.text(Face::Ui, 13.0, inner.x, y + 15.0, "Input", pal.muted, 120.0);
        let input = Dropdown::new(
            vec![(0usize, "CPU package"), (1, "GPU core"), (2, "CPU Avg"), (3, "GPU Avg"), (4, "CPU+GPU Avg"), (5, "Case Temp")],
            match s.source {
                Some("CPU package") => 0,
                Some("GPU core") => 1,
                _ => 0,
            },
        );
        draw_dropdown(p, pal, Rect::new(field_x, y, field_w, DROPDOWN_H), &input, dropdown::Look::default());
        p.text(Face::Ui, 11.5, field_x, y + DROPDOWN_H + 12.0, "The temperature this sensor follows", pal.faint, field_w);
        y += 58.0;

        p.text(Face::Ui, 13.0, inner.x, y + 15.0, "Window", pal.muted, 120.0);
        let secs = s.window.unwrap_or(20);
        let mut window = NumberField::new(1.0, 300.0, 1.0, f64::from(secs));
        let wr = Rect::new(field_x, y, 104.0, 30.0);
        number::draw(p, pal, wr, &mut window, number::Look::default(), false);
        unit(p, pal, wr, "s");
        p.text(
            Face::Ui,
            11.5,
            wr.right() + 34.0,
            y + 15.0,
            "Readings newer than this are averaged",
            pal.faint,
            inner.right() - wr.right() - 40.0,
        );
        y += 30.0 + 26.0;
    }

    // What the sensor is for.
    let use_note = if is_mix {
        "Case Temp drives the Case profile: whichever room-side average is hotter."
    } else {
        "CPU Avg drives the Radiator and Pump profiles; it lags the package reading, so the fans stay quiet through spikes."
    };
    let nh = p.paragraph_height_wrapped(Face::Ui, 11.5, inner.w, use_note, mdshared_ui::gfx::Wrap::Words);
    p.paragraph(Face::Ui, 11.5, inner.x, y, inner.w, use_note, pal.muted);
    y += nh + 16.0;

    // The recent history, in the space that is left.
    if y + 60.0 < inner.bottom() {
        caption(p, pal, inner.x, y + 10.0, "LIVE · LAST 2 MINUTES", pal.muted);
        sparkline(
            p,
            pal,
            Rect::new(inner.x, y + 20.0, inner.w, inner.bottom() - y - 24.0),
            &series,
            lo,
            hi,
            pal.accent,
        );
    }
}

// ----------------------------------------------------------------------------------------------
// Fans / channels.

/// One row per header: its name, the profile that drives it, its minimum speed, and the live
/// reading with the tach's state.
pub fn channels(p: &mut Painter, pal: &Palette, w: f32, h: f32, logo: Option<&mut Picture>) {
    let content = frame(p, pal, w, h, 3, &PAGES, logo, None);
    let left = content.x + PAD;
    let right = content.right() - PAD;
    let width = right - left;
    let footer_top = h - FOOTER;

    let head_cy = content.y + 28.0;
    heading(p, pal, left, head_cy, "Fans", "8 headers · 6 driven by mdfan");

    let y = content.y + 52.0;
    let max_h = footer_top - 12.0 - y;
    let compact = width < 700.0;
    let name_x = left + 22.0;
    let name_w = if compact { 116.0 } else { 170.0 };
    let prof_x = name_x + name_w + 14.0;
    let prof_w = if compact { 120.0 } else { 190.0 };
    let min_x = prof_x + prof_w + 14.0;
    let min_w = 84.0;
    let rpm_r = right - 30.0;

    // The note under the card is measured first, so the rows take only what it leaves: in a
    // small window they get shorter rather than run under it.
    let note = "Identify runs one header at full speed for 5 seconds, so you can see which fan it is. A header without a profile stays on BIOS control. The pump never runs below 50 %. Bottom, Side Middle and Side report no speed on this board; they still follow their profile.";
    let note_h = p.paragraph_height(Face::Ui, 12.0, width, note) + 18.0;
    let row_h = (((max_h - 52.0 - note_h) / FANS.len() as f32).floor()).clamp(34.0, 52.0);
    let card_h = 44.0 + row_h * FANS.len() as f32 + 8.0;
    card(p, pal, Rect::new(left, y, width, card_h));
    let in_x = left + 16.0;

    caption(p, pal, name_x, y + 22.0, "NAME", pal.muted);
    caption(p, pal, prof_x, y + 22.0, "PROFILE", pal.muted);
    caption(p, pal, min_x, y + 22.0, "MINIMUM", pal.muted);
    p.text_right(Face::Semibold, 11.0, rpm_r, y + 22.0, "NOW", pal.muted);

    let rows_y = y + 36.0;
    let mut name_fields: Vec<FramedField> = FANS.iter().map(|_| FramedField::new()).collect();
    for (field, f) in name_fields.iter_mut().zip(FANS.iter()) {
        field.field_mut().set_text(f.name);
    }
    for (i, f) in FANS.iter().enumerate() {
        let row_y = rows_y + row_h * i as f32;
        let row_cy = row_y + row_h / 2.0;
        if i > 0 {
            divider(p, pal, in_x, row_y, width - 32.0);
        }
        let used = f.profile.is_some();

        // Name: an editable field, quiet when the header is unused.
        let nlook = field::Look {
            disabled: !used,
            ..field::Look::default()
        };
        field::draw(p, pal, Rect::new(name_x, row_cy - 15.0, name_w, 30.0), &mut name_fields[i], nlook, false);

        // Profile: the dropdown, "BIOS control" when unused.
        let mut options = vec![(0u8, "BIOS control")];
        for (k, pr) in PROFILES.iter().enumerate() {
            options.push(((k + 1) as u8, pr.name));
        }
        let mut dd = Dropdown::new(options, 0);
        let sel = f
            .profile
            .and_then(|name| PROFILES.iter().position(|pr| pr.name == name))
            .map_or(0, |k| k + 1);
        dd.select(sel);
        draw_dropdown(p, pal, Rect::new(prof_x, row_cy - DROPDOWN_H / 2.0, prof_w, DROPDOWN_H), &dd, dropdown::Look::default());

        // Minimum speed; the pump is floored at half speed and says so.
        let min_look = number::Look {
            disabled: !used,
            ..number::Look::default()
        };
        let mut nf = NumberField::new(0.0, 100.0, 1.0, f64::from(f.min_pct.unwrap_or(0.0)));
        let min_r = Rect::new(min_x, row_cy - 15.0, min_w, 30.0);
        number::draw(p, pal, min_r, &mut nf, min_look, false);
        unit(p, pal, min_r, "%");
        if f.name == "Pump" {
            let note_x = min_r.right() + 34.0;
            // The note only where it fits; the paragraph under the card says it anyway.
            if note_x + chip_w(p, PUMP_NOTE) < rpm_r - 90.0 {
                chip(p, pal, note_x, row_cy, PUMP_NOTE, Tone::Warn);
            }
        }

        // Identify: runs this header at full speed for 5 s, to see which fan it is. Back's is
        // running, counting down.
        if used {
            let label = if f.name == "Back" { "Identifying · 4 s" } else { "Identify" };
            let iw = p.measure(Face::Ui, 12.5, label) + 22.0;
            // In a small window the reading column is narrower ("no tach"), which leaves room.
            let reading_w = if compact { 64.0 } else { 108.0 };
            let ir = Rect::new(rpm_r - reading_w - iw, row_cy - 14.0, iw, 28.0);
            if ir.x > min_r.right() + if compact { 16.0 } else { 40.0 } {
                let kind = if f.name == "Back" { Kind::Primary } else { Kind::Subtle };
                button::draw(p, pal, ir, label, kind, button::Look::default());
            }
        }

        // The live reading: speed and the tach's state.
        match (f.rpm, used) {
            (Some(rpm), true) if rpm > 0 => {
                let unit = "rpm";
                let uw = p.measure(Face::Ui, 10.5, unit);
                p.text_right(Face::Semibold, 14.0, rpm_r - uw - 4.0, row_cy - 8.0, &format!("{rpm}"), pal.text);
                p.text(Face::Ui, 10.5, rpm_r - uw, row_cy - 6.0, unit, pal.faint, uw + 2.0);
                p.text_right(Face::Ui, 10.5, rpm_r, row_cy + 9.0, "tach ok", ok_ink(pal));
            }
            (None, true) => {
                p.text_right(Face::Ui, 12.5, rpm_r, row_cy - 8.0, "—", pal.faint);
                let what = if compact { "no tach" } else { "no tach on this header" };
                p.text_right(Face::Ui, 10.5, rpm_r, row_cy + 9.0, what, pal.faint);
            }
            _ => {
                p.text_right(Face::Ui, 12.5, rpm_r, row_cy, "—", pal.faint);
            }
        }
    }

    // The notes the page needs, under the card.
    let note_y = y + card_h + 18.0;
    p.paragraph(Face::Ui, 12.0, left, note_y, width, note, pal.muted);

    footer(p, pal, left, right, footer_top, h, None);
}

// ----------------------------------------------------------------------------------------------
// The tray flyout.

/// The compact popup from the tray icon: the two temperatures, every driven fan's duty and
/// speed, and the two actions. Drawn on a quiet ground so it reads as a popup.
pub fn tray(p: &mut Painter, pal: &Palette, w: f32, h: f32, logo: Option<&mut Picture>) {
    p.fill(Rect::new(0.0, 0.0, w, h), pal.pane);
    let r = Rect::new(8.0, 8.0, w - 16.0, h - 16.0);
    p.shadow(r, 8.0, pal.dark);
    p.frame(r, 8.0, pal.popup, pal.popup_line);

    let x = r.x;
    let wr = r.right();
    let mut y = r.y;

    // Header: the brand, the engine state.
    crate::ui::brand(p, logo, Rect::new(x + 12.0, y + 10.0, 20.0, 20.0));
    p.text(Face::Semibold, 13.0, x + 40.0, y + 20.0, "mdfan", pal.text, 100.0);
    dot(p, pal, wr - 66.0, y + 20.0, 3.0, ok_ink(pal));
    p.text_right(Face::Ui, 11.5, wr - 12.0, y + 20.0, "Running", pal.muted);
    y += 40.0;
    divider(p, pal, x, y, r.w);
    y += 4.0;

    // The temperatures.
    let cpu = data::series(11, CPU_PACKAGE, 5.0, 24);
    let (lo, hi) = span_of(&cpu);
    temp_line(p, pal, x + 12.0, wr - 12.0, &mut y, "CPU package", CPU_PACKAGE, &cpu, lo, hi);
    let gpu = data::series(23, GPU_CORE, 6.0, 24);
    let (glo, ghi) = span_of(&gpu);
    temp_line(p, pal, x + 12.0, wr - 12.0, &mut y, "GPU core", GPU_CORE, &gpu, glo, ghi);
    y += 4.0;
    divider(p, pal, x, y, r.w);
    y += 4.0;

    // The fans: duty and speed, the tachless one marked.
    for f in FANS.iter().filter(|f| f.profile.is_some()) {
        let row_h = 24.0;
        p.text(Face::Ui, 12.5, x + 12.0, y + row_h / 2.0, f.name, pal.text, 120.0);
        let pct_t = format!("{} %", f.pct.unwrap_or(0.0).round() as u32);
        p.text_right(Face::Semibold, 12.5, wr - 76.0, y + row_h / 2.0, &pct_t, pal.text);
        let rpm_t = match f.rpm {
            Some(rpm) if rpm > 0 => format!("{rpm} rpm"),
            _ => "no tach".to_string(),
        };
        p.text_right(Face::Ui, 11.5, wr - 12.0, y + row_h / 2.0, &rpm_t, pal.muted);
        y += row_h;
    }
    y += 4.0;
    divider(p, pal, x, y, r.w);
    y += 4.0;

    // The actions: the first under the pointer, as a flyout about to be used.
    action_row(p, pal, x, wr, &mut y, glyph::WINDOW, "Open mdfan", true);
    action_row(p, pal, x, wr, &mut y, glyph::PAUSE, "Pause control (return to BIOS)", false);
}

/// One temperature line of the flyout: the name, the value and a small history.
#[allow(clippy::too_many_arguments)] // a line: its place, its names, its value and its history
fn temp_line(
    p: &mut Painter,
    pal: &Palette,
    x: f32,
    right: f32,
    y: &mut f32,
    label: &str,
    value: f32,
    series: &[f32],
    lo: f32,
    hi: f32,
) {
    let row_h = 26.0;
    p.text(Face::Ui, 12.5, x, *y + row_h / 2.0, label, pal.muted, 110.0);
    sparkline(p, pal, Rect::new(right - 130.0, *y + 4.0, 52.0, row_h - 8.0), series, lo, hi, pal.accent);
    temp_at(p, pal, right, *y + row_h / 2.0, value, 13.5);
    *y += row_h;
}

/// One action row of the flyout: icon and label, `hover` lit as the row under the pointer.
#[allow(clippy::too_many_arguments)] // a place, an icon and a label, and the hover state
fn action_row(p: &mut Painter, pal: &Palette, x: f32, right: f32, y: &mut f32, icon: &str, label: &str, hover: bool) {
    let row = Rect::new(x + 4.0, *y, right - x - 8.0, 32.0);
    if hover {
        p.rbox(row, 5.0, pal.hover);
    }
    p.icon(icon, 15.0, row.x + 18.0, row.cy(), pal.text);
    p.text(Face::Ui, 12.5, row.x + 34.0, row.cy(), label, pal.text, row.w - 40.0);
    *y += 32.0 + 2.0;
}
