//! The Find my fans page and its entry points.

use std::time::Instant;

use mdshared_ui::controls::button::{self, Kind};
use mdshared_ui::controls::checkbox::{self, State};
use mdshared_ui::dropdown::{Dropdown, draw_dropdown};
use mdshared_ui::gfx::{Face, Painter, Rect};

use super::{FanApp, Layout, Page, T, ui};
use crate::engine::Command;
use crate::wizard::{Step, TITLE, Wizard};

#[derive(Clone, Debug, Default)]
pub(super) struct SetupLayout {
    pub body: Rect,
    pub primary: Rect,
    pub no: Rect,
    pub cancel: Rect,
    pub name: Rect,
    pub profile: Rect,
    pub tach: Rect,
    pub case_fan: Rect,
}

impl SetupLayout {
    pub fn new(layout: &Layout, app: &FanApp) -> Self {
        let wizard = app.wizard.as_ref().unwrap();
        let body = Rect::new(layout.left, layout.head.bottom(), layout.width,
            (layout.bottom - layout.head.bottom()).max(0.0));
        let x = body.x + 20.0;
        let y = body.y;
        let buttons_y = body.bottom() - 52.0;
        let mut setup = Self {
            body,
            cancel: Rect::new(x, buttons_y, 84.0, 32.0),
            ..Self::default()
        };
        if !matches!(wizard.step, Step::Testing { .. }) {
            setup.primary = Rect::new(body.right() - 190.0, buttons_y, 170.0, 32.0);
        }
        if matches!(wizard.step, Step::Answer { .. }) {
            setup.no = Rect::new(setup.primary.x - 160.0, buttons_y, 150.0, 32.0);
        }
        if matches!(wizard.step, Step::Assign { .. }) {
            let width = (body.w - 40.0).min(360.0);
            setup.name = Rect::new(x, y + 128.0, width, 30.0);
            setup.profile = Rect::new(x, y + 193.0, width, 30.0);
            setup.tach = Rect::new(x, y + 265.0, 208.0, 28.0);
            if wizard.dual_purpose() {
                setup.case_fan = Rect::new(x + 210.0, y + 265.0, 268.0, 28.0);
            }
        }
        setup
    }
}

impl FanApp {
    pub(super) fn show_setup_banner(&self) -> bool {
        self.overview.rows.iter().any(|row| !row.clickable)
    }

    pub(super) fn identify_busy(&self) -> bool {
        self.identify_sent.iter().any(Option::is_some)
            || self.status.as_ref().filter(|_| self.view.controlling())
                .is_some_and(|block| block.channels.iter().any(|reading| reading.identify_seconds() > 0))
    }

    fn setup_rpm(&self) -> Option<u16> {
        let index = self.wizard.as_ref()?.index;
        let block = self.status.as_ref().filter(|_| self.view.reading() && index < self.headers().len())?;
        let reading = block.channels[index];
        (reading.rpm_valid == 1).then_some(reading.rpm)
    }

    pub(super) fn setup_action(&mut self, target: T, now: Instant) {
        if target == T::FindFans {
            let headers = self.headers();
            if !headers.is_empty() {
                self.go_to_page(Page::Fans);
                self.commit_numbers(|_| true);
                self.wizard = Some(Wizard::new(headers, self.edit.clone()));
            }
            return;
        }
        let baseline = self.setup_rpm();
        let Some(wizard) = &mut self.wizard else { return };
        let name_slot = T::SetupName.text_slot().unwrap();
        let profile_slot = T::SetupProfile.dd_slot().unwrap();
        match target {
            T::SetupCancel => {
                self.wizard = None;
                self.dds[profile_slot].close();
            }
            T::SetupNo => wizard.no(),
            T::SetupTach => wizard.toggle_tach(),
            T::SetupCaseFan => {
                wizard.toggle_case_fan();
                let (options, _) = wizard.profiles();
                // A changed device needs an explicit new profile selection.
                self.dds[profile_slot] = Dropdown::new(options, 0);
            }
            T::SetupPrimary => match wizard.step {
                Step::Ready => {
                    let index = wizard.index as u8;
                    self.send(Command::Identify(index), now);
                    let wizard = self.wizard.as_mut().unwrap();
                    if let Some(error) = &self.engine_error {
                        wizard.interrupted(error);
                    } else {
                        wizard.begin(now, baseline);
                    }
                }
                Step::Answer { .. } => {
                    wizard.yes();
                    let field = self.texts[name_slot].field.field_mut();
                    field.set_text(crate::logic::channel_of(&wizard.draft, wizard.index).map_or(wizard.headers[wizard.index].name, |c| c.name.as_str()));
                    let (options, default) = wizard.profiles();
                    self.dds[profile_slot] = Dropdown::new(options, default);
                }
                Step::Assign { .. } => {
                    let name = self.texts[name_slot].field.text();
                    let choice = self.dds[profile_slot].selected_value().copied().unwrap_or(0);
                    wizard.assign(name, choice);
                }
                Step::Summary => {
                    self.edit = self.wizard.take().unwrap().draft;
                    self.sync_all();
                }
                Step::Testing { .. } => {}
            },
            _ => {}
        }
    }

    pub(super) fn update_setup(&mut self, now: Instant) {
        let Some(wizard) = &mut self.wizard else { return };
        if matches!(wizard.step, Step::Testing { .. }) {
            if self.view.controlling() {
                wizard.observe(now, self.status.as_ref().map(|block| block.channels[wizard.index]));
            } else {
                wizard.interrupted("Identify stopped. Resume the engine before trying again.");
            }
        }
    }
}

pub(super) fn draw_entry(app: &FanApp, p: &mut Painter, layout: &Layout, focused: bool) {
    button::draw(p, &app.pal, layout.find_fans, TITLE, Kind::Secondary,
        app.button_look(T::FindFans, layout, focused));
}

pub(super) fn draw(app: &mut FanApp, p: &mut Painter, l: &Layout, caret_on: bool, focused: bool) {
    let pal = app.pal;
    let wizard = app.wizard.as_ref().unwrap();
    let s = &l.setup;
    let x = s.body.x + 20.0;
    let y = s.body.y;
    let width = s.body.w - 40.0;
    let progress = match wizard.step {
        Step::Summary => "Review".to_string(),
        _ => format!("Header {} of {}", wizard.index + 1, wizard.headers.len()),
    };
    ui::heading(p, &pal, l.left, l.head.y + 28.0, TITLE, &progress, l.right);
    ui::card(p, &pal, s.body);
    if wizard.step == Step::Summary {
        p.text(Face::Semibold, 18.0, x, y + 29.0, "Proposed fan assignments", pal.text, width);
        let note = if wizard.created_case {
            "The new Case profile uses CPU package temperature. Review these edits before applying."
        } else {
            "Review the assignments, then load them as pending edits on the Fans page."
        };
        p.paragraph(Face::Ui, 13.0, x, y + 47.0, width, note, pal.muted);
        let profiles_x = x + width * 0.63;
        let fans_x = x + width * 0.25;
        ui::caption(p, x, y + 93.0, "HEADER", pal.muted);
        ui::caption(p, fans_x, y + 93.0, "FAN", pal.muted);
        ui::caption(p, profiles_x, y + 93.0, "PROFILE", pal.muted);
        for (i, (header, name, profile, tach, floor)) in wizard.summary().enumerate() {
            let cy = y + 115.0 + i as f32 * 18.0;
            p.text(Face::Ui, 12.5, x, cy, header, pal.muted, fans_x - x - 8.0);
            p.text(Face::Ui, 12.5, fans_x, cy, name, pal.text, profiles_x - fans_x - 8.0);
            let profile = if profile == "BIOS control" { profile.into() } else {
                format!("{profile} · {floor}% min{}", if tach { "" } else { " · no tach" })
            };
            p.text(Face::Ui, 12.5, profiles_x, cy, &profile, pal.text, s.body.right() - profiles_x - 20.0);
        }
    } else {
        p.text(Face::Semibold, 23.0, x, y + 31.0, wizard.headers[wizard.index].name, pal.text, width * 0.6);
        let rpm = app.setup_rpm().map_or("RPM unavailable".into(), |rpm| format!("{rpm} RPM"));
        p.text_right(Face::Semibold, 15.0, s.body.right() - 20.0, y + 31.0, &rpm, pal.text);
        ui::divider(p, &pal, x, y + 56.0, width);
        let (question, detail) = match wizard.step {
            Step::Ready => ("Identify this header".into(), if app.identify_enabled() {
                "Watch or listen for a fan speeding up during a five-second test."
            } else {
                "Start or resume the engine from Overview to test this header."
            }),
            Step::Testing { seconds, .. } => (
                seconds.map_or("Waiting for the engine".into(), |s| format!("Spinning at full speed · {s} s")),
                "Watch or listen for the fan connected to this header.",
            ),
            Step::Answer { .. } => ("Can you identify the connected fan?".into(), "A fan already at full speed can stay steady. Choose No to leave this header on BIOS control."),
            Step::Assign { .. } if wizard.dual_purpose() => (
                "Pump protection defaults to a 50% minimum".into(),
                "",
            ),
            Step::Assign { .. } => ("Set up the fan".into(), ""),
            Step::Summary => unreachable!(),
        };
        p.text(Face::Semibold, 17.0, x, y + 82.0, &question, pal.text, width);
        if !detail.is_empty() {
            p.paragraph(Face::Ui, 13.0, x, y + 105.0, width, detail, pal.muted);
        }
        if let Step::Assign { tach } = wizard.step {
            ui::caption(p, x, s.name.y - 11.0, "FAN NAME", pal.muted);
            ui::caption(p, x, s.profile.y - 11.0, "PROFILE", pal.muted);
            let dropdown = &app.dds[T::SetupProfile.dd_slot().unwrap()];
            draw_dropdown(p, &pal, s.profile, dropdown, app.dropdown_look(T::SetupProfile, s.profile, focused, false));
            if wizard.offers_case() {
                p.text(Face::Ui, 12.0, x, s.profile.bottom() + 18.0,
                    "Create Case profile adds the example case curve using CPU package temperature.", pal.muted, width);
            }
            checkbox::draw(p, &pal, s.tach, "Reports speed", if tach { State::Checked } else { State::Unchecked },
                app.checkbox_look(T::SetupTach, l, focused));
            if wizard.dual_purpose() {
                let fan = crate::logic::channel_of(&wizard.draft, wizard.index).is_some_and(|c| c.case_fan);
                checkbox::draw(p, &pal, s.case_fan, "Case fan only (allows fan stop)",
                    if fan { State::Checked } else { State::Unchecked }, app.checkbox_look(T::SetupCaseFan, l, focused));
            }
        }
        if let Some(error) = &wizard.error {
            p.paragraph(Face::Ui, 12.0, x, s.cancel.y - 38.0, width, error, pal.danger);
        }
    }

    let label = match wizard.step {
        Step::Ready => "Identify",
        Step::Answer { .. } => "Yes",
        Step::Assign { .. } if wizard.index + 1 == wizard.headers.len() => "Review assignments",
        Step::Assign { .. } => "Next header",
        Step::Summary => "Load pending edits",
        Step::Testing { .. } => "",
    };
    if s.name.w > 0.0 {
        app.draw_text(p, T::SetupName, s.name, caret_on, focused, false);
    }
    for (target, rect, label, kind) in [
        (T::SetupCancel, s.cancel, "Cancel", Kind::Secondary),
        (T::SetupNo, s.no, "No, leave on BIOS", Kind::Secondary),
        (T::SetupPrimary, s.primary, label, Kind::Primary),
    ] {
        if rect.w > 0.0 {
            button::draw(p, &pal, rect, label, kind, app.button_look(target, l, focused));
        }
    }
}
