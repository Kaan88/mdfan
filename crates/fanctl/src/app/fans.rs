//! The Fans page: one row per fan header — editable name, profile drop-down ("BIOS control"
//! when unused), minimum speed with the pump's "never below 50 %" note, Identify (posting
//! `MSG_IDENTIFY` to the engine and showing its countdown), and the live speed and tach state.

use mdshared_ui::controls::button::{self, Kind};
use mdshared_ui::controls::checkbox::{self, State as CheckState};
use mdshared_ui::dropdown::draw_dropdown;
use mdshared_ui::gfx::{Face, Painter};

use super::{FanApp, Layout, T, ui};
use crate::logic;

/// The page.
pub(super) fn draw(app: &mut FanApp, p: &mut Painter, l: &Layout, caret_on: bool, window_focused: bool) {
    let pal = app.pal;
    let headers = app.headers();
    let count = headers.len();
    if count == 0 {
        ui::heading(p, &pal, l.left, l.head.y + 28.0, "Fans", &app.board_heading(), l.right);
        return;
    }
    let used_count = app.edit.channels.iter().filter(|c| usize::from(c.index) < count && c.profile.is_some()).count();
    let sub = if l.f_visible.len() < count {
        format!("Headers {}–{} of {count} · {used_count} driven by mdfan", l.f_visible.start + 1, l.f_visible.end)
    } else {
        format!("{count} headers · {used_count} driven by mdfan")
    };
    ui::heading(p, &pal, l.left, l.head.y + 28.0, "Fans", &sub, l.find_fans.x - 10.0);
    super::setup::draw_entry(app, p, l, window_focused);

    let cols = l.f_cols;
    ui::card(p, &pal, l.f_card);
    let head_cy = l.f_card.y + 22.0;
    ui::caption(p, cols.name_x, head_cy, "NAME", pal.muted);
    ui::caption(p, cols.prof_x, head_cy, "PROFILE", pal.muted);
    ui::caption(p, cols.min_x, head_cy, "MINIMUM", pal.muted);
    let tach_heading = "NO TACH";
    let heading_w = p.measure(Face::Semibold, 11.0, tach_heading);
    ui::caption(p, cols.tach_x + (cols.tach_w - heading_w) / 2.0, head_cy, tach_heading, pal.muted);
    p.text_right(Face::Semibold, 11.0, cols.rpm_r, head_cy, "NOW", pal.muted);

    let controlling = app.identify_enabled();
    let note_pump = logic::pump_note();
    for i in l.f_visible.clone() {
        let index = i as u8;
        let channel = logic::channel_of(&app.edit, i);
        let used = channel.is_some_and(|c| c.profile.is_some());
        let state = if headers[i].has_speed_signal(channel) {
            CheckState::Unchecked
        } else {
            CheckState::Checked
        };
        let live = app.status.as_ref().filter(|_| app.view.reading())
            .filter(|block| i < block.channel_count()).map(|block| &block.channels[i]);
        let rpm = live.filter(|status| status.rpm_valid == 1).map(|status| status.rpm);
        let drive = logic::drive_text(&app.edit, headers[i].name, live.map_or(0, |s| s.drive_mode));
        let speed = logic::fan_speed(&headers[i], channel, rpm);
        let row_cy = l.c_name[i].cy();
        if i > l.f_visible.start {
            let row_top = (l.c_name[i - 1].cy() + row_cy) / 2.0;
            ui::divider(p, &pal, l.f_card.x + 16.0, row_top, l.f_card.w - 32.0);
        }

        // Name, quiet when the header is left to the BIOS.
        app.draw_text(p, T::ChanName(index), l.c_name[i], caret_on, window_focused, !used);

        // Profile drop-down ("BIOS control" when unused).
        let dd_look = app.dropdown_look(T::ChanProfile(index), l.c_profile[i], window_focused, false);
        draw_dropdown(p, &pal, l.c_profile[i], &app.dds[6 + i], dd_look);

        // Minimum speed; the pump keeps its 50 % floor and says so where it fits.
        app.draw_number(p, T::ChanMin(index), l.c_min[i], caret_on, window_focused, !used);
        ui::unit(p, &pal, l.c_min[i], "%");
        if let Some(chip_r) = l.c_pump_chip[i] {
            ui::chip(p, &pal, chip_r.x, row_cy, &note_pump, ui::Tone::Warn);
        }

        // Identify: posts MSG_IDENTIFY to the engine and counts down while the status block
        // reports seconds left; disabled when the engine is not driving the fans.
        if let Some(ir) = l.c_identify[i] {
            let seconds = app
                .status
                .as_ref()
                .filter(|_| controlling)
                .map_or(0, |s| s.channels[i].identify);
            let pending = app.identify_sent[i].is_some();
            let active = seconds > 0 || pending;
            let label = logic::identify_label(seconds, pending);
            let kind = if active { Kind::Primary } else { Kind::Subtle };
            let mut look = app.button_look(T::Identify(index), l, window_focused);
            // Active shows the lit Primary countdown rather than a greyed disabled frame.
            if active {
                look.disabled = false;
                look.hovered = false;
                look.pressed = false;
            }
            button::draw(p, &pal, ir, &label, kind, look);
        }

        let look = app.checkbox_look(T::NoTach(index), l, window_focused);
        checkbox::draw(p, &pal, l.c_tach[i], "", state, look);

        let stalled = app.view.controlling()
            && app.status.as_ref().is_some_and(|block| block.channels[i].stalled == 1);
        let (text, ink) = match speed {
            _ if stalled => ("stalled".into(), pal.danger),
            logic::Speed::Rpm(rpm) => (format!("{rpm} rpm"), pal.text),
            logic::Speed::NoTach => ("no tach".into(), pal.faint),
            logic::Speed::None => ("—".into(), pal.faint),
        };
        p.text_right(Face::Ui, 12.5, cols.rpm_r, row_cy - 7.0, &text, ink);
        p.text_right(Face::Ui, 11.0, cols.rpm_r, row_cy + 7.0, drive, pal.muted);
    }

    // The notes the page needs, under the card.
    let note = logic::fans_note();
    p.paragraph(Face::Ui, 12.0, l.f_note.x, l.f_note.y, l.f_note.w, &note, pal.muted);
}
