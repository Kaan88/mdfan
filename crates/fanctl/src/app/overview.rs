//! The Overview page: the engine's chip and what may be wrong with it, the temperature tiles
//! with their sparklines, and one row per fan header. Nothing on the page is edited, so it has
//! no footer; a driven fan's row opens that fan's profile on Curves.
//!
//! Everything it says is in the Overview model (`logic::overview`): this module only draws it,
//! from the rectangles the layout made.

use mdshared_ui::controls::button::{self, Kind};
use mdshared_ui::controls::display::{StatusBadge, draw_status_badge};
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::glyph;
use mdshared_ui::infobar::{self, Hit as BarHit};
use mdshared_ui::pane::draw_row_fill;

use super::{FanApp, Layout, T, layout, ui};
use crate::logic::{self, Duty, FanRow, History, Loss, RowTone, Speed, Tile, TilePlan};

/// The page.
pub(super) fn draw(app: &mut FanApp, p: &mut Painter, l: &Layout, window_focused: bool) {
    let pal = app.pal;
    let pointer = app.pointer;
    let hover = app.hover;
    let ov = &app.overview;

    // The heading, with the engine's chip at the right.
    ui::heading(p, &pal, l.left, l.head.y + 28.0, "Overview", &app.board_heading(), l.head_sub_right);
    if l.badge.w > 0.0
        && let Some(badge) = &ov.badge
    {
        let shown = StatusBadge::new(&badge.label, badge.tone).glyph(layout::tone_glyph(badge.tone));
        draw_status_badge(p, &pal, l.badge, shown, app.high_contrast);
    }
    if l.poll.w > 0.0 {
        p.text_right(Face::Ui, 12.0, l.poll.right(), l.poll.cy(), &ov.poll, pal.muted);
    }
    if l.pause.w > 0.0 {
        let label = layout::pause_label(ov.pausing, l.width < 700.0 || !app.view.controlling());
        button::draw_with_icon(
            p,
            &pal,
            l.pause,
            Some(glyph::PAUSE),
            label,
            Kind::Secondary,
            app.button_look(T::Pause, l, window_focused),
        );
    }

    // The banner: a stopped engine (and the way to start it), a paused one, a refused config,
    // a lost sensor.
    if l.banner.w > 0.0
        && let Some(model) = &ov.banner
    {
        let mut bar = layout::infobar(model);
        let actionable = match model.action.as_ref().map(|action| &action.what) {
            Some(logic::BannerAction::StartEngine) => !app.starting,
            Some(logic::BannerAction::Resume) => !ov.resuming,
            _ => true,
        };
        if !actionable {
            bar.set_action_enabled(logic::BANNER_ACTION, false);
        }
        let over = l
            .banner_action
            .is_some_and(|r| pointer.is_some_and(|(x, y)| r.contains(x, y)));
        let on_action = over.then_some(BarHit::Action(logic::BANNER_ACTION));
        let look = infobar::Look {
            hover: on_action,
            pressed: if over && app.pressed.shows_pressed(&T::BannerAction, Some(&T::BannerAction)) {
                on_action
            } else {
                None
            },
            focused: (app.focus.ring_visible(T::BannerAction) && window_focused)
                .then_some(BarHit::Action(logic::BANNER_ACTION)),
            high_contrast: app.high_contrast,
        };
        infobar::draw_infobar_with(p, &pal, l.banner, &bar, look);
    }
    if l.setup_banner.w > 0.0 {
        ui::card(p, &pal, l.setup_banner);
        p.text(Face::Ui, 13.0, l.setup_banner.x + 14.0, l.setup_banner.cy(),
            "Find and set up fans on your motherboard headers.", pal.text, l.find_fans.x - l.setup_banner.x - 24.0);
        super::setup::draw_entry(app, p, l, window_focused);
    }

    // The tiles: the two hardware readings big, the derived sensors smaller.
    let plan = l.plan;
    let offset = app.history.spark_offset;
    for (i, tile) in ov.tiles.iter().enumerate() {
        let Some(&r) = l.tiles.get(i) else { break };
        let history = app.hist.get(tile.slot);
        if i < logic::BuiltIn::BOTH.len() {
            big_tile(p, &pal, tile, history, r, &plan, offset);
        } else {
            small_tile(p, &pal, tile, history, r, offset);
        }
    }

    // The fan headers, one row each, unused ones quiet.
    if l.fan_card.h > 0.0 && !ov.rows.is_empty() {
        ui::card(p, &pal, l.fan_card);
        let head = l.fan_head;
        let shown = (l.overview_visible.len() < ov.rows.len()).then(|| (l.overview_visible.start + 1, l.overview_visible.end));
        let label = logic::fan_card_caption(shown, ov.pending);
        ui::caption(p, head.x, head.cy(), &label, pal.muted);
        p.text_right(Face::Ui, 12.0, head.right(), head.cy(), &ov.summary, pal.muted);
        // A card too short for its rows loses the bottom of the last ones, not its frame.
        let body = Rect::new(l.fan_card.x, l.fan_head.bottom(), l.fan_card.w, l.fan_card.bottom() - l.fan_head.bottom());
        let clip = p.clip(body);
        for pos in l.overview_visible.clone() {
            let i = l.order[pos];
            let row = &ov.rows[i];
            let r = l.fan_rows[i];
            if let Some(group) = app.edit.fan_group(i as u8) {
                let color = if app.high_contrast { pal.accent } else { app.edit.group_color(i as u8) };
                let first = pos == l.overview_visible.start || group.members.first() == Some(&(i as u8));
                let last = pos+1 == l.overview_visible.end || group.members.last() == Some(&(i as u8));
                let top = if first { 3.0 } else { 0.0 };
                let h = r.h - top - if last { 3.0 } else { 0.0 };
                p.fill(Rect::new(r.x-11.0,r.y+top,3.0,h),color);
                if !app.high_contrast {
                    p.fill_a(Rect::new(r.x-8.0,r.y+top,r.w+16.0,h),color,0.07);
                }
            } else if pos > l.overview_visible.start && app.edit.fan_group(l.order[pos-1] as u8).is_none() {
                ui::divider(p, &pal, r.x, r.y, r.w);
            }
            let hovered = row.clickable && hover == Some(T::FanRow(i));
            fan_row(p, &pal, r, row, l.grid.two_line, hovered);
        }
        p.restore(clip);
    }
}

/// What a reading did lately, for the caption beside a big value: "\u{25bc} 0.3 in 1 min"
/// (or "\u{25bc} 0.3" in a compact tile). Needs a history of some length; a gap where the
/// compared reading should be gives nothing.
fn drift_text(p: &mut Painter, history: &History, compact: bool) -> Option<(String, f32)> {
    let back = history.len().saturating_sub(1).min(60);
    if back < 10 {
        return None;
    }
    let drift = history.drift(back)?;
    let arrow = if drift > 0.15 {
        "\u{25b2}"
    } else if drift < -0.15 {
        "\u{25bc}"
    } else {
        "\u{003d}"
    };
    let text = if compact {
        format!("{arrow} {:.1}", drift.abs())
    } else if back == 60 {
        format!("{arrow} {:.1} in 1 min", drift.abs())
    } else {
        format!("{arrow} {:.1} in {back} s", drift.abs())
    };
    let width = p.measure(Face::Ui, 11.5, &text);
    Some((text, width))
}

/// One of the two big hardware-temperature tiles. `value` of `None` with a loss is a reading
/// that stopped; without one, an engine that is not reporting (yet).
fn big_tile(p: &mut Painter, pal: &mdshared_ui::theme::Palette, tile: &Tile, history: Option<&History>, r: Rect, plan: &TilePlan, offset: f64) {
    if let Some(loss) = tile.lost {
        lost_tile(p, pal, r, &tile.label, loss);
        return;
    }
    ui::card(p, pal, r);
    let inner = r.inset(if plan.tight { 10.0 } else { 14.0 });
    p.icon(glyph::CHIP, 14.0, inner.x + 7.0, inner.y + 8.0, pal.muted);
    ui::caption(p, inner.x + 20.0, inner.y + 8.0, &tile.label.to_uppercase(), pal.muted);
    let value_y = inner.y + if plan.tight { 28.0 } else if plan.big_h < 90.0 { 40.0 } else { 48.0 };
    let size = if plan.tight { 22.0 } else if plan.big_h < 90.0 { 24.0 } else { 30.0 };
    let Some(value) = tile.value else {
        p.text(Face::Semibold, size, inner.x, value_y, "\u{2014}", pal.faint, 40.0);
        if !plan.tight && !tile.hint.is_empty() {
            p.text(Face::Ui, 11.5, inner.x, value_y + 20.0, &tile.hint, pal.faint, inner.w);
        }
        return;
    };
    let num_right = inner.x + if plan.big_h < 90.0 { 114.0 } else { 130.0 };
    ui::temp_at(p, pal, num_right, value_y, value, size);
    let strip_w = (inner.w * 0.32).clamp(70.0, 180.0);
    let strip_x = inner.right() - strip_w;
    // What the reading did lately, beside the value where it is read with it.
    if !plan.tight
        && let Some((text, width)) = history.and_then(|h| drift_text(p, h, plan.big_h < 90.0))
    {
        let x = num_right + 8.0;
        if x + width + 8.0 < strip_x {
            p.text(Face::Ui, 11.5, x, value_y + 3.0, &text, pal.muted, width + 2.0);
        }
    }
    // The history at the right.
    if let Some((history, span)) = history.and_then(|h| h.span().map(|span| (h, span))) {
        let strip = if plan.tight {
            Rect::new(strip_x, inner.y + 4.0, strip_w, inner.h - 8.0)
        } else {
            Rect::new(strip_x, inner.y + 12.0, strip_w, inner.h - 22.0)
        };
        ui::sparkline(p, pal, strip, history, span, pal.accent, offset);
    }
}

/// A hardware-temperature tile whose sensor stopped reporting: no number, a warning in its
/// place, so the gap is not read as a cool reading.
fn lost_tile(p: &mut Painter, pal: &mdshared_ui::theme::Palette, r: Rect, label: &str, loss: Loss) {
    let tight = r.h < 70.0;
    let compact = r.h < 90.0;
    p.frame(r, 6.0, pal.warn_bg, pal.warn);
    let inner = r.inset(if tight { 8.0 } else { 14.0 });
    let cap_y = inner.y + if tight { 6.0 } else { 8.0 };
    p.icon(glyph::WARN, if tight { 12.0 } else { 14.0 }, inner.x + 6.0, cap_y, pal.warn);
    ui::caption(p, inner.x + 18.0, cap_y, &label.to_uppercase(), pal.warn);
    let (value_y, size, note_y, note_size) = if tight {
        (inner.y + 22.0, 15.0, inner.y + 37.0, 10.5)
    } else if compact {
        (inner.y + 34.0, 20.0, inner.y + 52.0, 11.0)
    } else {
        (inner.y + 48.0, 24.0, inner.y + 68.0, 11.5)
    };
    p.text(Face::Semibold, size, inner.x, value_y, "Not reporting", pal.text, inner.w);
    let note = match loss.last {
        Some(last) => {
            let ago = loss.ago_ms.map(logic::ago_text).unwrap_or_else(|| "just now".into());
            if tight {
                format!("last {:.1} \u{b0}C, {ago} ago \u{b7} 100 \u{b0}C failsafe", last.value)
            } else {
                format!("last reading {:.1} \u{b0}C, {ago} ago \u{b7} counted as 100 \u{b0}C", last.value)
            }
        }
        None => "no reading yet \u{b7} counted as 100 \u{b0}C".to_string(),
    };
    p.text(Face::Ui, note_size, inner.x, note_y, &note, pal.muted, inner.w);
}

/// One derived-sensor tile: name, kind, live value and its history. One on the failsafe says
/// so and shows 100 °C, because the engine counts its missing input as 100 °C.
fn small_tile(p: &mut Painter, pal: &mdshared_ui::theme::Palette, tile: &Tile, history: Option<&History>, r: Rect, offset: f64) {
    let roomy = r.h >= 80.0;
    let narrow = r.w < 170.0;
    let inner = r.inset(if roomy { 12.0 } else { 10.0 });
    let (name_cy, kind_cy) = if roomy { (6.0, 25.0) } else { (7.0, 22.0) };
    let name_size = if narrow { 11.5 } else { 12.5 };
    let temp_size = if narrow { 13.5 } else { 15.0 };
    if let Some(lost) = tile.failsafe {
        p.frame(r, 6.0, pal.warn_bg, pal.warn);
        // What the engine reports now: a real average while its window still holds readings,
        // the 100 °C rule once it has run out (or nothing at all to report).
        let shown = tile.value.unwrap_or(100.0);
        let val_w = ui::temp_at(p, pal, inner.right(), inner.y + name_cy, shown, temp_size);
        let name_w = (inner.w - val_w - 6.0).max(20.0);
        p.text(Face::Semibold, name_size, inner.x, inner.y + name_cy, &tile.label, pal.text, name_w);
        p.text(Face::Ui, 11.0, inner.x, inner.y + kind_cy, &tile.kind, pal.muted, inner.w);
        let note_y = inner.bottom() - if roomy { 10.0 } else { 5.0 };
        p.icon(glyph::WARN, 12.0, inner.x + 6.0, note_y, pal.warn);
        let note = if narrow {
            format!("failsafe \u{b7} {}", lost.label())
        } else {
            format!("failsafe \u{b7} reads {}", lost.label())
        };
        p.text(Face::Ui, 10.5, inner.x + 16.0, note_y, &note, pal.warn, inner.w - 16.0);
        return;
    }
    ui::card(p, pal, r);
    let val_w = match tile.value {
        Some(value) => ui::temp_at(p, pal, inner.right(), inner.y + name_cy, value, temp_size),
        None => p.text_right(Face::Ui, 13.0, inner.right(), inner.y + name_cy + 1.0, "\u{2014}", pal.faint),
    };
    let name_w = (inner.w - val_w - 6.0).max(20.0);
    p.text(Face::Semibold, name_size, inner.x, inner.y + name_cy, &tile.label, pal.text, name_w);
    p.text(Face::Ui, 11.0, inner.x, inner.y + kind_cy, &tile.kind, pal.muted, inner.w);
    // The history: under the kind in a roomy tile; in a compact one the kind keeps the left and
    // the strip takes the right, or a thin strip along the bottom when the tile is too narrow.
    let strip = if roomy {
        Rect::new(inner.x, inner.bottom() - 24.0, inner.w, 24.0)
    } else if r.w >= 260.0 {
        Rect::new(inner.x + inner.w * 0.45, inner.bottom() - 16.0, inner.w * 0.55, 16.0)
    } else {
        Rect::new(inner.x, inner.bottom() - 12.0, inner.w, 12.0)
    };
    match history.and_then(|h| h.span().map(|span| (h, span))) {
        Some((history, span)) => ui::sparkline(p, pal, strip, history, span, pal.accent, offset),
        None => {
            if roomy {
                let text = if tile.value.is_some() { "waiting for readings" } else { "no data yet" };
                ui::sparkline_empty(p, pal, strip, text);
            }
        }
    }
}

/// One row of the fan-header card. A driven row shows the profile with the temperature that
/// drives it, the live duty and the tach; the others are BIOS control, drawn quiet — with an
/// engine that reads the hardware up, they still say the BIOS's own duty and the live tach, the
/// fans spin whatever has them. A driven row lights under the pointer (it opens that fan's
/// profile on Curves). `failsafe` marks a fan whose input is on the 100 °C failsafe.
fn fan_row(p: &mut Painter, pal: &mdshared_ui::theme::Palette, row: Rect, fan: &FanRow, two_line: bool, hovered: bool) {
    let cols = logic::fan_cols(row);
    if hovered {
        draw_row_fill(p, pal, Rect::new(row.x - 8.0, row.y + 1.0, row.w + 16.0, row.h - 2.0), true, false, false);
    }
    if fan.clickable {
        p.icon(
            glyph::RIGHT,
            12.0,
            row.right() - 5.0,
            row.cy(),
            if hovered { pal.text } else { pal.faint },
        );
    }
    // The fan, quiet while the header is not driven.
    let ink = if fan.clickable { pal.text } else { pal.muted };
    ui::draw_fan(p, row.x + 14.0, row.cy(), 16.0, ink);

    // The name, and the header's own name under it (skipped when the name is the header's).
    let named = fan.name != fan.header;
    if two_line {
        let name = p.elide(Face::Ui, 13.5, &fan.name, cols.name_w);
        let name_cy = if named { row.cy() - 8.0 } else { row.cy() };
        p.text(Face::Ui, 13.5, row.x + 30.0, name_cy, &name, ink, cols.name_w);
        if named {
            p.text(Face::Ui, 11.0, row.x + 30.0, row.cy() + 8.0, &fan.header, pal.faint, cols.name_w);
        }
    } else {
        // The name comes first and gets the whole column; the header's own name follows only
        // where it fits whole, since a cut "SYS_FA\u{2026}" tells nobody anything.
        let name = p.elide(Face::Ui, 13.0, &fan.name, cols.name_w);
        let name_w = p.text(Face::Ui, 13.0, row.x + 30.0, row.cy(), &name, ink, cols.name_w);
        if named && name_w + 4.0 + p.measure(Face::Ui, 11.0, &fan.header) <= cols.name_w {
            p.text(Face::Ui, 11.0, row.x + 34.0 + name_w, row.cy(), &fan.header, pal.faint, cols.name_w - name_w);
        }
    }

    // What drives it: the profile and the temperature now, the failsafe, or BIOS control.
    let tone = match fan.tone {
        RowTone::Neutral => ui::Tone::Neutral,
        RowTone::Warn => ui::Tone::Warn,
        RowTone::Outline => ui::Tone::Outline,
    };
    let label = p.elide(Face::Ui, 11.5, &fan.chip, cols.chip_w - 16.0);
    ui::chip(p, pal, cols.chip_x, row.cy(), &label, tone);

    // The duty bar and the numbers. An engine duty fills the bar in the accent; a BIOS duty
    // (the engine reads the hardware, but the BIOS has this header) keeps the bar unfilled and
    // its text muted; with neither, a dash.
    match fan.duty {
        Duty::Engine(duty) => {
            ui::duty_bar(p, pal, Rect::new(cols.bar_x, row.cy() - 2.5, cols.bar_w, 5.0), Some(duty));
            let text = format!("{} %", duty.round() as u32);
            p.text_right(Face::Semibold, 13.5, cols.pct_r, row.cy(), &text, pal.text);
        }
        Duty::Bios(duty) => {
            let text = format!("BIOS {} %", duty.round() as u32);
            let width = p.measure(Face::Ui, 12.5, &text);
            // The unfilled bar ends short of the text instead of running under it.
            let bar_w = (cols.pct_r - width - 10.0 - cols.bar_x).max(0.0);
            ui::duty_bar(p, pal, Rect::new(cols.bar_x, row.cy() - 2.5, bar_w, 5.0), None);
            p.text_right(Face::Ui, 12.5, cols.pct_r, row.cy(), &text, pal.muted);
        }
        Duty::None => {
            ui::duty_bar(p, pal, Rect::new(cols.bar_x, row.cy() - 2.5, cols.bar_w, 5.0), None);
            p.text_right(Face::Ui, 13.0, cols.pct_r, row.cy(), "\u{2014}", pal.faint);
        }
    }
    match fan.speed {
        Speed::Rpm(rpm) => {
            // The speed with its unit on one baseline; the tachless rows say "no tach".
            let unit = "rpm";
            let unit_w = p.measure(Face::Ui, 10.5, unit);
            p.text_right(Face::Semibold, 13.5, cols.rpm_r - unit_w - 4.0, row.cy(), &rpm.to_string(), pal.text);
            p.text(Face::Ui, 10.5, cols.rpm_r - unit_w, row.cy() + 1.5, unit, pal.faint, unit_w + 2.0);
        }
        Speed::NoTach => {
            p.text_right(Face::Ui, 12.5, cols.rpm_r, row.cy(), "no tach", pal.faint);
        }
        Speed::None => {
            p.text_right(Face::Ui, 13.0, cols.rpm_r, row.cy(), "\u{2014}", pal.faint);
        }
    }
}
