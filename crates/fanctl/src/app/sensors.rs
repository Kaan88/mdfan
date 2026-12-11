//! The Sensors page: the list of derived sensors on the left (scrolling when there are more
//! than fit), and the selected sensor's editor on the right — name, kind, input/window or mix
//! function/sources, what the sensor is for, and its recent history.

use mdshared_ui::controls::button::{self, Kind};
use mdshared_ui::controls::chip;
use mdshared_ui::controls::ChoiceLook;
use mdshared_ui::dropdown::draw_dropdown;
use mdshared_ui::gfx::{Face, Painter, Rect, Wrap};
use mdshared_ui::glyph;
use mdshared_ui::pane::draw_row_fill;
use mdshared_ui::rows::Rows;
use mdshared_ui::scroll;

use super::{FanApp, Layout, T, layout, ui};
use crate::logic;

/// The page.
pub(super) fn draw(app: &mut FanApp, p: &mut Painter, l: &Layout, caret_on: bool, window_focused: bool) {
    let pal = app.pal;
    let count = app.edit.sensors.len();
    let sub = format!("{count} derived \u{b7} from CPU package and GPU core");
    ui::heading(p, &pal, l.left, l.head.y + 28.0, "Sensors", &sub, l.right);

    draw_list(app, p, l, window_focused);
    draw_editor(app, p, l, caret_on, window_focused);
}

/// The sensor list on the left: every derived sensor with its kind and live value, plus Add and
/// Remove.
fn draw_list(app: &mut FanApp, p: &mut Painter, l: &Layout, window_focused: bool) {
    let pal = app.pal;
    ui::card(p, &pal, l.list);
    let inner = l.list.inset(10.0);
    ui::caption(p, inner.x + 6.0, inner.y + 12.0, "DERIVED SENSORS", pal.muted);
    if app.cur_sensor.is_some() && l.remove_sensor.w > 0.0 {
        button::draw(
            p,
            &pal,
            l.remove_sensor,
            "Remove",
            Kind::Subtle,
            app.button_look(T::RemoveSensor, l, window_focused),
        );
    }

    let mut rows = Rows::new(layout::SENSOR_ROW_H, l.list_view, app.edit.sensors.len());
    rows.scroll = rows.clamp_scroll(app.list_scroll);
    let clip = p.clip(l.list_rows);
    for i in rows.visible() {
        let Some(sensor) = app.edit.sensors.get(i) else { continue };
        let row = rows.rect(l.list_rows, i);
        let selected = app.cur_sensor == Some(i);
        let hovered = app.hover == Some(T::SensorRow(i));
        let pressed = app.pressed.shows_pressed(&T::SensorRow(i), app.hover.as_ref());
        if selected || hovered {
            draw_row_fill(p, &pal, row.inset(2.0), hovered, pressed, selected);
        }
        let kind = logic::sensor_kind_text(&sensor.kind);
        p.text(Face::Semibold, 13.0, row.x + 12.0, row.y + 13.0, &sensor.name, pal.text, row.w - 90.0);
        p.text(Face::Ui, 11.0, row.x + 12.0, row.y + 31.0, &kind, pal.muted, row.w - 90.0);
        let live = app
            .status
            .as_ref()
            .filter(|_| app.view.alive())
            .map(|block| logic::sensor_value(block, &sensor.name))
            .filter(|v| v.is_finite());
        match live {
            Some(value) => {
                ui::temp_at(p, &pal, row.right() - 12.0, row.y + 13.0, value, 13.5);
            }
            None => {
                p.text_right(Face::Ui, 13.0, row.right() - 12.0, row.y + 13.0, "\u{2014}", pal.faint);
            }
        }
        if i + 1 < app.edit.sensors.len() {
            ui::divider(p, &pal, row.x + 8.0, row.bottom(), row.w - 16.0);
        }
    }
    if let Some((track, thumb)) = l.list_scrollbar {
        let active = app.pointer.is_some_and(|(x, y)| track.contains(x, y));
        scroll::draw_scrollbar(p, &pal, track, thumb, active);
    }
    p.restore(clip);

    ui::divider(p, &pal, inner.x, l.add_sensor.y - 12.0, inner.w);
    button::draw_with_icon(
        p,
        &pal,
        l.add_sensor,
        Some(glyph::PLUS),
        "Add sensor",
        Kind::Subtle,
        app.button_look(T::AddSensor, l, window_focused),
    );
}

/// The editor of the selected sensor on the right.
fn draw_editor(app: &mut FanApp, p: &mut Painter, l: &Layout, caret_on: bool, window_focused: bool) {
    let pal = app.pal;
    ui::card(p, &pal, l.editor);
    let inner = l.editor.inset(18.0);
    let Some(sensor) = app.cur_sensor.and_then(|i| app.edit.sensors.get(i)).cloned() else {
        p.text_center(Face::Ui, 13.0, inner, "No derived sensors yet \u{b7} use Add sensor to make one", pal.muted);
        return;
    };

    // Header: the name and live value, with a small sparkline beside them.
    let live = app
        .status
        .as_ref()
        .filter(|_| app.view.alive())
        .map(|block| logic::sensor_value(block, &sensor.name))
        .filter(|v| v.is_finite());
    let slot = app.hist.slot(&sensor.name);
    let strip_w = (inner.w * 0.24).clamp(100.0, 190.0);
    p.text(Face::Semibold, 17.0, inner.x, inner.y + 12.0, &sensor.name, pal.text, (inner.w - strip_w - 110.0).max(40.0));
    let head_strip = Rect::new(inner.right() - strip_w, inner.y + 2.0, strip_w, 30.0);
    if let Some(history) = app.hist.get(slot)
        && let Some((lo, hi)) = history.span()
    {
        ui::sparkline(p, &pal, head_strip, history, lo, hi, pal.accent);
    }
    match live {
        Some(value) => {
            ui::temp_at(p, &pal, head_strip.x - 14.0, inner.y + 14.0, value, 22.0);
        }
        None => {
            p.text_right(Face::Semibold, 20.0, head_strip.x - 14.0, inner.y + 14.0, "\u{2014}", pal.faint);
        }
    }
    ui::divider(p, &pal, inner.x, inner.y + 44.0, inner.w);

    // Name.
    p.text(Face::Ui, 13.0, inner.x, l.s_name.cy(), "Name", pal.muted, 120.0);
    app.draw_text(p, T::SensorName, l.s_name, caret_on, window_focused, false);

    // Kind.
    p.text(Face::Ui, 13.0, inner.x, l.s_kind.cy(), "Kind", pal.muted, 120.0);
    let look = app.dropdown_look(T::SensorKind, l.s_kind, window_focused, false);
    draw_dropdown(p, &pal, l.s_kind, &app.dds[2], look);
    p.text(Face::Ui, 11.5, l.s_kind.x, l.s_kind.bottom() + 12.0, "How this sensor reads its inputs", pal.faint, l.s_kind.w);

    if app.sensor_is_mix() {
        // Function.
        p.text(Face::Ui, 13.0, inner.x, l.s_mixfn.cy(), "Function", pal.muted, 120.0);
        let look = app.dropdown_look(T::MixFn, l.s_mixfn, window_focused, false);
        draw_dropdown(p, &pal, l.s_mixfn, &app.dds[4], look);
        p.text(Face::Ui, 11.5, l.s_mixfn.x, l.s_mixfn.bottom() + 12.0, "How the inputs combine", pal.faint, l.s_mixfn.w);

        // Sources as removable chips, and the drop-down to add another.
        let row_cy = l.s_chips.first().copied().map_or(l.s_add_source.cy(), Rect::cy);
        p.text(Face::Ui, 13.0, inner.x, row_cy, "Sources", pal.muted, 120.0);
        for (i, &r) in l.s_chips.iter().enumerate() {
            let Some(c) = app.chips.get(i) else { continue };
            let over_remove = app
                .pointer
                .is_some_and(|(x, y)| c.remove_rect(r).is_some_and(|rm| rm.contains(x, y)));
            chip::draw(
                p,
                &pal,
                r,
                c,
                ChoiceLook {
                    hovered: over_remove,
                    focused: app.focus.ring_visible(T::ChipSource(i)) && window_focused,
                    high_contrast: app.high_contrast,
                    ..ChoiceLook::default()
                },
            );
        }
        if l.s_add_source.w > 0.0 {
            let disabled = app.dds[5].options().is_empty();
            let look = app.dropdown_look(T::AddSource, l.s_add_source, window_focused, disabled);
            draw_dropdown(p, &pal, l.s_add_source, &app.dds[5], look);
        }
        let hint_x = l.s_chips.first().map_or(l.s_add_source.x, |r| r.x);
        p.text(
            Face::Ui,
            11.5,
            hint_x,
            l.s_sources_bottom + 12.0,
            "The sensors mixed into this one",
            pal.faint,
            inner.right() - hint_x,
        );
    } else {
        // Input.
        p.text(Face::Ui, 13.0, inner.x, l.s_source.cy(), "Input", pal.muted, 120.0);
        let look = app.dropdown_look(T::SensorSource, l.s_source, window_focused, false);
        draw_dropdown(p, &pal, l.s_source, &app.dds[3], look);
        p.text(
            Face::Ui,
            11.5,
            l.s_source.x,
            l.s_source.bottom() + 12.0,
            "The temperature this sensor follows",
            pal.faint,
            l.s_source.w,
        );

        // Window.
        p.text(Face::Ui, 13.0, inner.x, l.s_window.cy(), "Window", pal.muted, 120.0);
        app.draw_number(p, T::SensorWindow, l.s_window, caret_on, window_focused, false);
        ui::unit(p, &pal, l.s_window, "s");
        if l.s_window_hint.w > 0.0 {
            p.text(
                Face::Ui,
                11.5,
                l.s_window_hint.x,
                l.s_window.cy(),
                "Readings newer than this are averaged",
                pal.faint,
                l.s_window_hint.w,
            );
        }
    }

    // What the sensor is for.
    let note = app.sensor_note();
    p.paragraph_wrapped(Face::Ui, 11.5, l.s_note.x, l.s_note.y, l.s_note.w, &note, pal.muted, Wrap::Words);

    // Recent history, in the space that is left.
    if l.se_live.w > 0.0 && l.se_live.h > 20.0 {
        ui::caption(p, l.se_live.x, l.se_live.y - 10.0, "LIVE \u{b7} LAST 2 MINUTES", pal.muted);
        match app.hist.get(slot).and_then(|h| h.span().map(|span| (h, span))) {
            Some((history, (lo, hi))) => ui::sparkline(p, &pal, l.se_live, history, lo, hi, pal.accent),
            None => ui::sparkline_empty(p, &pal, l.se_live, "no data yet"),
        }
    }
}
