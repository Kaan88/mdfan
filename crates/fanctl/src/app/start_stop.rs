//! Starting boost and stopping threshold belong to a physical header, even in a group.
use super::{FanApp, Layout, NumberField, START_BASE, T, logic, ui};
use mdshared_ui::gfx::{Face, Painter, Rect};

pub(super) const HELP: &str = "Start sets the initial duty floor when output rises from 0%. Duration lasts up to 10,000 ms, rounded up to a poll. Set 0 ms for one poll. Below Stop, mdfan requests 0%. Minimum duty still applies. Assign a profile to edit BIOS rows.";

impl FanApp {
    pub(super) fn sync_start_stop(&mut self, i: usize) {
        let (start, duration, stop) = logic::channel_of(&self.edit, i).map_or((0, 0, 0), |c| {
            (c.start_duty, c.start_duration_ms, c.stop_duty)
        });
        let base = START_BASE + 3 * i;
        self.nums[base].nf = NumberField::new(0., 100., 1., f64::from(start));
        self.nums[base + 1].nf = NumberField::new(0., 10_000., 100., f64::from(duration));
        self.nums[base + 2].nf = NumberField::new(0., 100., 1., f64::from(stop));
    }
}

pub(super) fn fields(l: &Layout, cy: f32) -> [Rect; 3] {
    let field = |offset: f32, w: f32| Rect::new(l.left + offset * l.width, cy - 15., w, 30.);
    [field(0.28, 76.), field(0.47, 98.), field(0.69, 76.)]
}

pub(super) fn draw(app: &mut FanApp, p: &mut Painter, l: &Layout, caret: bool, focused: bool) {
    let pal = app.pal;
    let cy = l.f_card.y + 22.;
    let x = l.left + 16.;
    ui::caption(p, x, cy, "FAN / HEADER", pal.muted);
    for (field, label) in fields(l, cy).into_iter().zip(["START", "DURATION", "STOP"]) {
        ui::caption(p, field.x, cy, label, pal.muted);
    }
    p.text_right(Face::Semibold, 11., l.right - 16., cy, "MINIMUM", pal.muted);
    let headers = app.headers();
    for pos in l.f_visible.clone() {
        let i = l.order[pos];
        let id = i as u8;
        let header = headers[i];
        let channel = logic::channel_of(&app.edit, i);
        let enabled = channel.is_some_and(|c| app.edit.profile_for(c).is_some());
        let min = channel
            .map_or(0, |c| c.min_duty)
            .max(header.configured(channel).min_duty());
        let row = l.c_reading[i];
        if pos != l.f_visible.start {
            ui::divider(p, &pal, x, row.y, row.w);
        }
        if app.edit.fan_group(id).is_some() {
            let color = if app.high_contrast {
                pal.accent
            } else {
                app.edit.group_color(id)
            };
            p.rbox(Rect::new(x - 10., row.y + 3., 3., row.h - 6.), 1.5, color);
        }
        let name = channel.map_or(header.name, |c| c.name.as_str());
        let w = l.thresholds[i][0].x - x - 10.;
        p.text(
            Face::Semibold,
            12.5,
            x,
            row.cy() - 7.,
            name,
            if enabled { pal.text } else { pal.muted },
            w,
        );
        p.text(Face::Ui, 11., x, row.cy() + 7., header.name, pal.muted, w);
        for ((target, unit), r) in [
            (T::StartDuty(id), "%"),
            (T::StartDuration(id), "ms"),
            (T::StopDuty(id), "%"),
        ]
        .into_iter()
        .zip(l.thresholds[i])
        {
            app.draw_number(p, target, r, caret, focused, !enabled);
            ui::unit(p, &pal, r, unit);
        }
        let (text, ink) = if !enabled {
            ("BIOS".to_owned(), pal.muted)
        } else if min == 0 {
            ("0%".to_owned(), pal.accent)
        } else {
            (format!("{min}%"), pal.text)
        };
        p.text_right(Face::Semibold, 12., l.right - 16., row.cy(), &text, ink);
    }
    p.paragraph(
        Face::Ui,
        12.,
        l.f_note.x,
        l.f_note.y,
        l.f_note.w,
        HELP,
        pal.muted,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo::DemoStatus;
    use crate::logic::{MIN_H, MIN_W, Page};
    use fanctl_core::config::{Config, FanGroup};
    use mdshared_text::Bitmap;
    use mdshared_ui::gfx::Gfx;

    fn example() -> FanApp {
        let mut cfg = Config::example();
        cfg.fan_layout.push(FanGroup {
            name: Some("Chassis".into()),
            members: vec![2, 3],
            profile: Some("Case".into()),
            color: Some("#22B8B0".into()),
        });
        for ch in &mut cfg.channels[2..=3] {
            ch.profile = None;
            ch.min_duty = 0;
        }
        cfg.channels[2].start_duty = 38;
        cfg.channels[2].start_duration_ms = 1300;
        cfg.channels[2].stop_duty = 18;
        let mut app = FanApp::new(
            cfg.clone(),
            false,
            None,
            Box::new(DemoStatus::new(cfg)),
            None,
        );
        app.go_to_page(Page::Fans);
        app.start_stop = true;
        app
    }

    fn type_number(app: &mut FanApp, t: T, text: &str) {
        let slot = t.num_slot().unwrap();
        assert_eq!(super::super::NUMBERS[slot], t);
        app.nums[slot].nf.field_mut().set_text(text);
        app.apply_number_target(t);
    }

    #[test]
    fn start_stop_edits_are_per_header_and_revert_with_other_fan_settings() {
        let mut app = example();
        let peer = app.edit.channels[2].clone();
        type_number(&mut app, T::StartDuty(3), "51");
        type_number(&mut app, T::StartDuration(3), "1257");
        type_number(&mut app, T::StopDuty(3), "17");
        let ch = &app.edit.channels[3];
        assert_eq!(
            (ch.start_duty, ch.start_duration_ms, ch.stop_duty),
            (51, 1257, 17)
        );
        assert_eq!(app.edit.channels[2], peer);
        assert_eq!(app.pending.edits.len(), 1);
        assert_eq!(app.pending.edits[0].page, Page::Fans);
        assert_eq!(app.pending.edits[0].changes, 3);
        type_number(&mut app, T::StartDuration(3), "14000");
        assert_eq!(app.edit.channels[3].start_duration_ms, 10_000);
        type_number(&mut app, T::StopDuty(1), "92");
        assert_eq!(app.edit.channels[1].min_duty, 60);
        app.do_revert();
        assert_eq!(app.edit, app.saved);
        assert!(app.pending.is_empty());
        assert_eq!(
            app.nums[T::StartDuration(3).num_slot().unwrap()].nf.value(),
            0.
        );
    }

    #[test]
    fn start_stop_minimum_window_respects_order_bios_and_footer() {
        let mut app = example();
        let mut bmp = Bitmap::new(MIN_W as u32, MIN_H as u32);
        let mut gfx = Gfx::new();
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.);
        let l = Layout::compute(&mut p, &app, MIN_W, MIN_H);
        assert_eq!(l.order[0], 2);
        assert!(app.enabled(T::StartDuty(2), &l));
        assert!(!app.enabled(T::StopDuty(5), &l));
        assert!(!app.enabled(T::ChanMin(2), &l));
        assert_eq!(
            app.plain_target(&l, l.start_stop.cx(), l.start_stop.cy()),
            Some(T::StartStop)
        );
        for pos in l.f_visible.clone() {
            let [start, duration, stop] = l.thresholds[l.order[pos]];
            assert!(start.right() + 24. <= duration.x && duration.right() + 28. <= stop.x);
            assert!(stop.right() + 24. <= l.right - 52.);
            assert!(stop.bottom() < l.f_note.y);
        }
        app.draw_all(&mut p, (MIN_W, MIN_H), false, true, |_, _| {});
        let slot = T::StartDuration(2).num_slot().unwrap();
        app.nums[slot].nf.field_mut().set_text("825");
        app.go_to_page(Page::Overview);
        assert!(!app.start_stop);
        assert_eq!(app.edit.channels[2].start_duration_ms, 825);
        app.go_to_page(Page::Fans);
        let l = Layout::compute(&mut p, &app, MIN_W, MIN_H);
        assert!(l.start_stop.right() < l.organize.x);
        assert!(l.organize.right() < l.find_fans.x);
        assert!(!app.enabled(T::StartDuration(2), &l));
    }

}
