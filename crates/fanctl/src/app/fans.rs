//! The Fans page: one row per fan header — editable name, profile drop-down ("BIOS control"
//! when unused), minimum speed with the pump's "never below 50 %" note, Identify (posting
//! `MSG_IDENTIFY` to the engine and showing its countdown), and the live speed and tach state.

use mdshared_ui::controls::button::{self, Kind};
use mdshared_ui::controls::checkbox::{self, State as CheckState};
use mdshared_ui::dropdown::draw_dropdown;
use mdshared_ui::gfx::{Face, Painter, Rect, mix};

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
    let used_count = app.edit.channels.iter().filter(|c| usize::from(c.index) < count && app.edit.profile_for(c).is_some()).count();
    let sub = if !app.organizing && !app.start_stop && l.width < 700.0 {
        if l.f_visible.len() < count {
            format!("Headers {}–{} of {count}", l.f_visible.start + 1, l.f_visible.end)
        } else {
            format!("{used_count} of {count} driven by mdfan")
        }
    } else if l.f_visible.len() < count {
        format!("Headers {}–{} of {count} · {used_count} driven by mdfan", l.f_visible.start + 1, l.f_visible.end)
    } else {
        format!("{count} headers · {used_count} driven by mdfan")
    };
    let measuring = app.start_stop && app.measure.open;
    let edge = [l.use_measured, l.measure, l.measure_all].into_iter().find(|r| r.w > 0.0)
        .map_or(if app.organizing { l.organize.x } else { l.start_stop.x }, |r| r.x);
    let title = if measuring { "Measure fans" } else if app.start_stop { "Start / Stop" } else { "Fans" };
    let sub = if measuring { app.measure_summary() } else { sub };
    ui::heading(p, &pal, l.left, l.head.y + 28.0, title, &sub, edge - 10.0);
    if !app.organizing {
        button::draw(p, &pal, l.start_stop, if measuring && app.measuring() { "Back" } else if app.start_stop { "Done" } else { "Start / Stop" },
            Kind::Secondary, app.button_look(T::StartStop, l, window_focused));
    }
    for (target, rect, label, kind) in [
        (T::UseMeasured, l.use_measured, "Use measured", Kind::Primary),
        (T::Measure, l.measure, if app.measuring() { "Running…" } else { "Measure" }, Kind::Secondary),
        (T::MeasureAll, l.measure_all, if app.measuring() { "Stop" } else { "Measure all" }, Kind::Secondary),
    ] {
        if rect.w > 0.0 {
            button::draw(p, &pal, rect, label, kind, app.button_look(target, l, window_focused));
        }
    }
    if !app.start_stop {
        button::draw(p, &pal, l.organize, if app.organizing { "Done" } else { "Organize" },
            Kind::Secondary, app.button_look(T::OrganizeFans, l, window_focused));
        if !app.organizing { super::setup::draw_entry(app, p, l, window_focused); }
    }
    let cols = l.f_cols;
    ui::card(p, &pal, l.f_card);
    let head_cy = l.f_card.y + 22.0;
    if measuring {
        super::measure::draw(app, p, l, window_focused);
        return;
    }
    if app.start_stop {
        super::start_stop::draw(app, p, l, caret_on, window_focused);
        return;
    }
    // A single band spans the visible members, including a partially scrolled group.
    for pos in l.f_visible.clone() {
        let i = l.order[pos];
        let Some(g) = app.edit.fan_group(i as u8) else { continue };
        if l.c_profile[i].w == 0.0 { continue; }
        let row_h = (l.f_card.h - 52.0) / l.f_visible.len() as f32;
        let top = l.f_card.y + 36.0 + (pos-l.f_visible.start) as f32 * row_h;
        let count = l.f_visible.clone().filter(|&j| g.members.contains(&(l.order[j] as u8))).count();
        let band = Rect::new(l.left+6.0,top+1.0,l.width-12.0,row_h*count as f32-2.0);
        let color = if app.high_contrast { pal.accent } else { app.edit.group_color(i as u8) };
        if !app.high_contrast {
            p.frame(band, 6.0, mix(pal.page,color,0.10),mix(pal.page,color,0.34));
        }
        p.rbox(Rect::new(band.x+1.0,band.y+3.0,3.0,band.h-6.0),1.5,color);
    }
    if app.organizing {
        let x = l.left + l.width * 0.29;
        let profile = l.left + l.width * 0.78;
        ui::caption(p,cols.name_x,head_cy,"FAN / HEADER",pal.muted);
        ui::caption(p,x,head_cy,"MEMBERSHIP",pal.muted);
        ui::caption(p,l.left+l.width*0.51,head_cy,"GROUP NAME",pal.muted);
        ui::caption(p,profile,head_cy,"PROFILE",pal.muted);
        for pos in l.f_visible.clone() {
            let i=l.order[pos];
            let r=l.c_reading[i];
            let group=app.edit.fan_group(i as u8);
            let moving=app.fan_drag.is_some_and(|id|id==i as u8 || group.is_some_and(|g|g.members.contains(&id)));
            let target=T::MoveFan(i as u8);
            let ink=if moving || app.hover==Some(target) || app.focus.is_focused(target) { pal.accent } else { pal.muted };
            if pos>l.f_visible.start && group.is_none() && app.edit.fan_group(l.order[pos-1] as u8).is_none() {
                ui::divider(p,&pal,r.x,r.y,r.w);
            }
            for dx in [0.0,5.0] {
                for dy in [-5.0,0.0,5.0] {
                    p.fill(Rect::new(r.x+dx,r.cy()+dy-1.5,3.0,3.0),ink);
                }
            }
            let name=logic::channel_of(&app.edit,i).map_or(headers[i].name,|c| c.name.as_str());
            let w=x-r.x-28.0;
            p.text(Face::Semibold,12.5,r.x+20.0,r.cy()-7.0,name,if moving {pal.accent} else {pal.text},w);
            p.text(Face::Ui,11.0,r.x+20.0,r.cy()+7.0,headers[i].name,pal.muted,w);
            if l.c_group[i].w>0.0 {
                let look=app.dropdown_look(T::FanGroup(i as u8),l.c_group[i],window_focused,false);
                draw_dropdown(p,&pal,l.c_group[i],&app.dds[super::GROUP_SLOT+i],look);
            } else { p.text(Face::Ui,12.0,x,r.cy(),"Independent",pal.muted,profile-x); }
            if l.swatch[i].w > 0.0 {
                let t = T::GroupColor(i as u8);
                let edge = if app.hover == Some(t) || app.focus.is_focused(t) {pal.accent} else {pal.popup_line};
                let swatch = l.swatch[i];
                p.frame(swatch,5.0,pal.field,edge);
                p.rbox(Rect::new(swatch.cx()-8.0,swatch.cy()-8.0,16.0,16.0),8.0,app.edit.group_color(i as u8));
                app.draw_text(p,T::ChanName(i as u8),l.c_name[i],caret_on,window_focused,false);
            }
            if l.c_profile[i].w>0.0 {
                let look=app.dropdown_look(T::ChanProfile(i as u8),l.c_profile[i],window_focused,false);
                draw_dropdown(p,&pal,l.c_profile[i],&app.dds[6+i],look);
            }
        }
        if let Some((x,y))=app.pointer && let Some((_,_,line))=app.drop_target(l,x,y) {
            p.fill(Rect::new(l.left+12.0,line-1.0,l.width-24.0,2.0),pal.accent);
        }
        app.draw_drag(p,l);
        p.paragraph(Face::Ui,12.0,l.f_note.x,l.f_note.y,l.f_note.w,
            "Drag a fan to move it or its group. Choose New group, edit its name or click the color dot. Select the group on other fans to share its profile.",pal.muted);
        return;
    }
    ui::caption(p, cols.name_x, head_cy, "NAME", pal.muted);
    ui::caption(p, cols.prof_x, head_cy, "PROFILE", pal.muted);
    ui::caption(p, cols.min_x, head_cy, "MINIMUM", pal.muted);
    let tach_heading = "NO TACH";
    let heading_w = p.measure(Face::Semibold, 11.0, tach_heading);
    ui::caption(p, cols.tach_x + (cols.tach_w - heading_w) / 2.0, head_cy, tach_heading, pal.muted);
    p.text_right(Face::Semibold, 11.0, cols.rpm_r, head_cy, "NOW", pal.muted);

    let controlling = app.identify_enabled();
    let note_pump = logic::pump_note();
    for pos in l.f_visible.clone() {
        let i = l.order[pos];
        let index = i as u8;
        let channel = logic::channel_of(&app.edit, i);
        let used = channel.is_some_and(|c| app.edit.profile_for(c).is_some());
        let state = if headers[i].has_speed_signal(channel) {
            CheckState::Unchecked
        } else {
            CheckState::Checked
        };
        let rpm = app.status.as_ref().filter(|_| controlling)
            .map(|block| &block.channels[i]).filter(|status| status.controlled == 1 && status.rpm_valid == 1)
            .map(|status| status.rpm);
        let speed = logic::fan_speed(&headers[i], channel, rpm);
        let row_cy = l.c_name[i].cy();
        if pos > l.f_visible.start && app.edit.fan_group(index).is_none() && app.edit.fan_group(l.order[pos-1] as u8).is_none() {
            let row_top = (l.c_name[l.order[pos-1]].cy() + row_cy) / 2.0;
            ui::divider(p, &pal, l.f_card.x + 16.0, row_top, l.f_card.w - 32.0);
        }

        // Name, quiet when the header is left to the BIOS.
        app.draw_text(p, T::ChanName(index), l.c_name[i], caret_on, window_focused, !used);

        // Profile drop-down ("BIOS control" when unused).
        if l.c_profile[i].w > 0.0 {
            if l.c_profile[i].cy() > row_cy + 1.0
                && let Some(group) = app.edit.fan_group(index) {
                let label = group.name.as_deref().unwrap_or_default();
                p.text(Face::Semibold, 12.0, cols.prof_x+3.0, l.c_profile[i].y-11.0, label, pal.text, cols.prof_w-6.0);
            }
            let dd_look = app.dropdown_look(T::ChanProfile(index), l.c_profile[i], window_focused, false);
            draw_dropdown(p, &pal, l.c_profile[i], &app.dds[6 + i], dd_look);
        }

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
                .map_or(0, |s| s.channels[i].identify_seconds());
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
        p.text_right(Face::Ui, 12.5, cols.rpm_r, row_cy, &text, ink);
    }

    // The notes the page needs, under the card.
    let note = logic::fans_note();
    p.paragraph(Face::Ui, 12.0, l.f_note.x, l.f_note.y, l.f_note.w, &note, pal.muted);
}
