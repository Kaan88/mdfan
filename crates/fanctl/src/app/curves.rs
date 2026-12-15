//! The Curves page: the profile picker with the fans the profile drives, the selected point's
//! exact numbers over the curve plot with its live marker, the input sensor, and the response
//! as two sentences, one per direction.

use mdshared_ui::controls::button::{self, Kind};
use mdshared_ui::controls::checkbox::{self, State as CheckState};
use mdshared_ui::dropdown::draw_dropdown;
use mdshared_ui::gfx::{Face, Painter, Path, Rect};
use mdshared_ui::glyph;
use mdshared_ui::segments;

use super::{FanApp, Layout, PROFILE_PICKER_SLOT, T, ui};
use crate::logic;

/// The page.
pub(super) fn draw(app: &mut FanApp, p: &mut Painter, l: &Layout, caret_on: bool, window_focused: bool) {
    let pal = app.pal;
    if l.nvidia.w > 0.0 {
        let on = app.profile().is_some_and(|profile| app.edit.nvidia_profile.as_ref() == Some(&profile.name));
        checkbox::draw(p, &pal, l.nvidia, "Control NVIDIA GPU 0 fans",
            if on { CheckState::Checked } else { CheckState::Unchecked },
            app.checkbox_look(T::NvidiaFans, l, window_focused));
    }
    let subtitle = if l.nvidia.w == 0.0 && l.width >= 680.0 { "how fast each profile runs its fans" } else { "" };
    ui::heading(p, &pal, l.left, l.head.y + 28.0, "Curves", subtitle, l.add_curve.x - 12.0);
    let add = app.dropdown_look(T::AddCurve, l.add_curve, window_focused, !app.enabled(T::AddCurve, l));
    draw_dropdown(p, &pal, l.add_curve, &app.dds[T::AddCurve.dd_slot().unwrap()], add);
    for (target, rect, icon, label) in [
        (T::DuplicateCurve, l.duplicate_curve, glyph::COPY, "Duplicate"),
        (T::DeleteCurve, l.delete_curve, glyph::DELETE, "Delete"),
    ] {
        button::draw_with_icon(p, &pal, rect, Some(icon), label, Kind::Secondary, app.button_look(target, l, window_focused));
    }
    if app.edit.profiles.is_empty() {
        p.text_center(Face::Ui, 14.0, Rect::new(l.left, l.head.bottom(), l.width, l.footer_top - l.head.bottom()),
            "No curves yet. Choose Add curve to get started.", pal.muted);
        return;
    }

    // The profile picker, and beside it every fan the selected profile drives: an edit here
    // changes all of them.
    let labels: Vec<String> = app.edit.profiles.iter().map(|profile| profile.name.clone()).collect();
    let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    let hover_seg = match app.hover {
        Some(T::Profile(i)) => Some(i),
        _ => None,
    };
    if !label_refs.is_empty() && l.selector.w > 0.0 {
        segments::draw_selector(p, &pal, l.selector, &label_refs, Some(app.cur_profile), hover_seg);
    }
    if l.profile_picker.w > 0.0 {
        let look = app.dropdown_look(T::ProfilePicker, l.profile_picker, window_focused, false);
        draw_dropdown(p, &pal, l.profile_picker, &app.dds[PROFILE_PICKER_SLOT], look);
    }
    if l.curve_name.w > 0.0 {
        p.text(Face::Ui, 12.0, l.drives.x, l.drives.cy(), "Name", pal.muted, 42.0);
        app.draw_text(p, T::CurveName, l.curve_name, caret_on, window_focused, false);
    } else if let Some(name) = labels.get(app.cur_profile)
        && l.drives.w > 60.0
    {
        let fans = logic::curve_users(&app.edit, name);
        let lead = match fans.len() {
            _ if fans.len() != logic::fans_of(&app.edit, name).len() => "Used by:".to_string(),
            0 => "Drives no fan".to_string(),
            1 => "Drives 1 fan:".to_string(),
            n => format!("Drives {n} fans:"),
        };
        let mut x = l.drives.x;
        let cy = l.drives.cy();
        x += p.text(Face::Ui, 12.0, x, cy, &lead, pal.muted, l.drives.w) + 8.0;
        let chips_w: f32 = fans.iter().map(|fan| ui::chip_w(p, fan) + 6.0).sum();
        let compact = x + chips_w - 6.0 > l.drives.right();
        for (i, fan) in fans.iter().enumerate() {
            if compact {
                let remaining = format!("+{}", fans.len() - i);
                let width = ui::chip_w(p, &remaining);
                if x + ui::chip_w(p, fan) + 6.0 + width > l.drives.right() {
                    if x + width <= l.drives.right() {
                        ui::chip(p, &pal, x, cy, &remaining, ui::Tone::Neutral);
                    }
                    break;
                }
            }
            x += ui::chip(p, &pal, x, cy, fan, ui::Tone::Neutral) + 6.0;
        }
    }

    if app.profile().is_some_and(|p| !p.curve.is_graph()) {
        super::curve_types::draw(app, p, l, caret_on, window_focused);
        return;
    }
    draw_plot_card(app, p, l, caret_on, window_focused);
    draw_settings_card(app, p, l, caret_on, window_focused);
}

/// The plot card: the selected point's editor on top, the curve and its live marker below.
fn draw_plot_card(app: &mut FanApp, p: &mut Painter, l: &Layout, caret_on: bool, window_focused: bool) {
    let pal = app.pal;
    ui::card(p, &pal, l.plot_card);
    let inner = l.plot_card.inset(14.0);
    let points = app.cur_points();
    let row_cy = inner.y + 14.0;

    // The selected point's exact numbers and Remove.
    if let Some(selected) = app.sel_point.filter(|&i| i < points.len()) {
        let label = format!("Point {} of {}", selected + 1, points.len());
        p.text(Face::Semibold, 12.0, l.point_label.x, row_cy, &label, pal.text, l.point_label.w + 4.0);
        app.draw_number(p, T::PointTemp, l.point_temp, caret_on, window_focused, false);
        ui::unit(p, &pal, l.point_temp, "\u{b0}C");
        app.draw_number(p, T::PointDuty, l.point_duty, caret_on, window_focused, false);
        ui::unit(p, &pal, l.point_duty, "%");
        button::draw_with_icon(
            p,
            &pal,
            l.remove_point,
            Some(glyph::DELETE),
            "Remove",
            Kind::Subtle,
            app.button_look(T::RemovePoint, l, window_focused),
        );
    }
    let hint = "Drag a point \u{b7} double-click the line to add one";
    let hint_w = p.measure(Face::Ui, 11.5, hint);
    let after = if l.remove_point.w > 0.0 { l.remove_point.right() } else { inner.x };
    if after + hint_w + 20.0 < inner.right() {
        p.text_right(Face::Ui, 11.5, inner.right(), row_cy, hint, pal.faint);
    }

    // The plot's grid and axis numbers.
    let plot = l.plot;
    if plot.w < 20.0 || plot.h < 20.0 {
        return;
    }
    let (lo, hi) = l.axis;
    let x_of = |temp: f32| logic::x_of_temp_in(temp, plot, lo, hi);
    let y_of = |duty: f32| plot.bottom() - duty / 100.0 * plot.h;

    let levels: &[f32] = if plot.h >= 140.0 { &[20.0, 40.0, 60.0, 80.0, 100.0] } else { &[50.0, 100.0] };
    for &duty in levels {
        let y = y_of(duty);
        p.fill(Rect::new(plot.x, y, plot.w, p.px()), pal.line);
        p.text_right(Face::Ui, 11.0, plot.x - 8.0, y, &format!("{duty:.0}"), pal.faint);
    }
    p.fill(Rect::new(plot.x, plot.bottom(), plot.w, p.px()), pal.line);
    let mut tick = lo;
    while tick <= hi + 0.5 {
        let x = x_of(tick);
        p.fill(Rect::new(x, plot.y, p.px(), plot.h), pal.line);
        p.text_center(
            Face::Ui,
            11.0,
            Rect::new(x - 22.0, plot.bottom() + 6.0, 44.0, 14.0),
            &format!("{tick:.0} \u{b0}C"),
            pal.faint,
        );
        tick += 20.0;
    }

    // The live marker's dashed guides first, so the curve draws over them.
    let (sensor_label, live_temp) = app.live_input();
    let live_duty = app.live_duty();
    let live_shown = live_temp.is_finite() && live_duty.is_finite();
    if live_shown {
        let lx = x_of(live_temp.clamp(lo, hi));
        let ly = y_of(live_duty.clamp(0.0, 100.0));
        let vline = Path::new().move_to(lx, plot.y).line_to(lx, plot.bottom());
        p.stroke_path_dashed(&vline, 1.0, 3.0, 3.0, pal.accent, 0.65);
        let hline = Path::new().move_to(lx, ly).line_to(plot.right(), ly);
        p.stroke_path_dashed(&hline, 1.0, 3.0, 3.0, pal.accent, 0.65);
    }

    // The curve: an area under the line, the line, and a ring at every break.
    if !points.is_empty() {
        let clip = p.clip(plot.inset(-6.0));
        let mut area = Path::new();
        let mut line = Path::new();
        let first = (x_of(points[0].0), y_of(f32::from(points[0].1)));
        area = area.move_to(first.0, plot.bottom()).line_to(first.0, first.1);
        line = line.move_to(first.0, first.1);
        for &(temp, duty) in points.iter().skip(1) {
            let (x, y) = (x_of(temp), y_of(f32::from(duty)));
            line = line.line_to(x, y);
            area = area.line_to(x, y);
        }
        let last_x = x_of(points[points.len() - 1].0);
        area = area.line_to(last_x, plot.bottom()).close();
        p.fill_path(&area, pal.accent, 0.07);
        p.stroke_path(&line, 2.0, pal.accent, 1.0);
        p.restore(clip);

        // The halo behind the selected point, then every point's ring.
        if let Some(sel) = app.sel_point.filter(|&i| i < points.len()) {
            let (sx, sy) = (x_of(points[sel].0), y_of(f32::from(points[sel].1)));
            p.ring(sx, sy, 9.0, 2.0, pal.accent, 0.22);
        }
        for (i, &(temp, duty)) in points.iter().enumerate() {
            let (x, y) = (x_of(temp), y_of(f32::from(duty)));
            let selected = app.sel_point == Some(i) || app.drag == Some(i);
            let hovered = app.hover_point == Some(i);
            let radius = if selected || hovered { 4.0 } else { 3.5 };
            p.ring(x, y, radius + 1.2, 2.8, pal.page, 1.0);
            let fill = if selected { pal.accent } else { pal.field };
            p.ring(x, y, radius, 2.4, fill, 1.0);
            p.ring(x, y, radius + 1.2, 1.3, pal.accent, 1.0);
        }
    }

    // The live marker's tag and applied duty, over the curve.
    if live_shown {
        let lx = x_of(live_temp.clamp(lo, hi));
        let ly = y_of(live_duty.clamp(0.0, 100.0));
        let tag = format!("{sensor_label}  {live_temp:.1} \u{b0}C");
        let tag_w = p.measure(Face::Ui, 11.5, &tag) + 30.0;
        let tag_x = if lx + 8.0 + tag_w < plot.right() {
            lx + 8.0
        } else {
            (lx - 8.0 - tag_w).max(plot.x)
        };
        let tag_r = Rect::new(tag_x, plot.y + 2.0, tag_w, 20.0);
        p.frame(tag_r, 10.0, pal.on, pal.accent);
        ui::dot(p, &pal, tag_r.x + 11.0, tag_r.cy(), 3.0, pal.accent);
        p.text(Face::Ui, 11.5, tag_r.x + 19.0, tag_r.cy(), &tag, pal.text, tag_w - 24.0);
        ui::dot(p, &pal, lx, ly, 3.5, pal.accent);
        let label_y = if ly - 12.0 > plot.y + 24.0 { ly - 10.0 } else { ly + 12.0 };
        p.text_right(
            Face::Semibold,
            11.5,
            plot.right() - 2.0,
            label_y,
            &format!("now {} %", live_duty.round() as u32),
            pal.accent,
        );
    }
}

/// The settings under the plot: the input sensor, and the response as two sentences.
pub(super) fn draw_settings_card(app: &mut FanApp, p: &mut Painter, l: &Layout, caret_on: bool, window_focused: bool) {
    let pal = app.pal;
    ui::card(p, &pal, l.settings);
    let inner = l.settings.inset(16.0);

    // Input.
    ui::caption(p, l.input_caption.x, l.input_caption.cy(), "INPUT", pal.muted);
    let look = app.dropdown_look(T::InputDd, l.input_dd, window_focused, false);
    draw_dropdown(p, &pal, l.input_dd, &app.dds[0], look);
    let (_, temp) = app.live_input();
    let now_text = if temp.is_finite() {
        let on_curve = logic::duty_at(&app.cur_points(), temp);
        format!("now {temp:.1} \u{b0}C \u{2192} {} % on the curve", on_curve.round() as u32)
    } else {
        "waiting for the engine".to_string()
    };
    p.text(Face::Ui, 11.5, l.input_now.x, l.input_now.cy(), &now_text, pal.muted, l.input_now.w);
    if !l.stacked {
        p.fill(Rect::new(l.input_dd.right() + 18.0, inner.y + 2.0, p.px(), inner.h - 4.0), pal.line);
    }

    // Response.
    ui::caption(p, l.resp_caption.x, l.resp_caption.cy(), "RESPONSE", pal.muted);
    let kind_look = app.dropdown_look(T::ResponseKind, l.kind_dd, window_focused, false);
    draw_dropdown(p, &pal, l.kind_dd, &app.dds[1], kind_look);

    let Some(response) = app.cur_response() else {
        p.paragraph(
            Face::Ui,
            12.0,
            l.resp_note.x,
            l.resp_note.y,
            l.resp_note.w,
            "Uses the current reading each poll. Existing TOML duty step limits still apply. Switch to Smoothed to edit them.",
            pal.muted,
        );
        return;
    };

    // The two sentences, drawn at the fields the layout placed.
    draw_sentence(
        app,
        p,
        l.resp_labels[0],
        glyph::UP,
        "Speed up",
        [T::DevUp, T::DelayUp, T::StepUp],
        &l.resp_fields[..3],
        ["once it is", "\u{b0}C warmer for", "s, by at most", "% per poll"],
        caret_on,
        window_focused,
    );
    draw_sentence(
        app,
        p,
        l.resp_labels[1],
        glyph::DOWN,
        "Slow down",
        [T::DevDown, T::DelayDown, T::StepDown],
        &l.resp_fields[3..6],
        ["once it is", "\u{b0}C cooler for", "s, by at most", "% per poll"],
        caret_on,
        window_focused,
    );

    // "Skip changes smaller than [1] %" (and a second field when down differs from up).
    let skip_up = l.resp_fields[6];
    let skip_cy = skip_up.cy();
    p.text_right(Face::Ui, 12.0, skip_up.x - 8.0, skip_cy, "Skip changes smaller than", pal.muted);
    app.draw_number(p, T::SkipUp, skip_up, caret_on, window_focused, false);
    if response.skip_down.is_some() {
        let skip_down = l.resp_fields[7];
        p.text(Face::Ui, 12.0, skip_up.right() + 6.0, skip_cy, "% up,", pal.muted, skip_down.x - skip_up.right());
        app.draw_number(p, T::SkipDown, skip_down, caret_on, window_focused, false);
        p.text(Face::Ui, 12.0, skip_down.right() + 6.0, skip_cy, "% down", pal.muted, 50.0);
    } else {
        p.text(Face::Ui, 12.0, skip_up.right() + 6.0, skip_cy, "%", pal.muted, 20.0);
    }

    // "Skip the temperature band at the curve's ends": at an end of the curve the band no longer holds,
    // the delay still does (Fan Control's "Ignore hysteresis at limits").
    let check = l.limit_check;
    if check.w > 0.0 {
        let state = if response.at_limits { CheckState::Checked } else { CheckState::Unchecked };
        let look = app.checkbox_look(T::LimitCheck, l, window_focused);
        checkbox::draw(p, &pal, check, "Skip the temperature band at the curve's ends", state, look);
    }
}

#[allow(clippy::too_many_arguments)] // a sentence: its place, its words and its three fields
fn draw_sentence(
    app: &mut FanApp,
    p: &mut Painter,
    label: Rect,
    icon: &str,
    name: &str,
    targets: [T; 3],
    fields: &[Rect],
    words: [&str; 4],
    caret_on: bool,
    window_focused: bool,
) {
    let pal = app.pal;
    let cy = label.cy();
    p.icon(icon, 14.0, label.x + 7.0, cy, pal.accent);
    p.text(Face::Semibold, 12.5, label.x + 20.0, cy, name, pal.text, 80.0);
    let mut x = label.x + 96.0;
    for k in 0..3 {
        p.text(Face::Ui, 12.5, x, cy, words[k], pal.text, (fields[k].x - x).max(0.0));
        app.draw_number(p, targets[k], fields[k], caret_on, window_focused, false);
        x = fields[k].right() + 8.0;
    }
    p.text(Face::Ui, 12.5, x, cy, words[3], pal.text, 120.0);
}
