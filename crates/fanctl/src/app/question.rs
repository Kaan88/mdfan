//! The question before something in this window ends a running AI tuning suite or Tune fans. It
//! keeps running while the question is shown, and every way out except the Stop button keeps it.

use fanctl_core::fancontrol_import::Import;
use mdshared_ui::controls::button::{self, Kind, Look};
use mdshared_ui::cursor::Cursor;
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::host::{Button, Cx, Event};
use mdshared_ui::keys::KeyName;
use mdshared_ui::overlay::{self, Sheet, SheetOutcome};
use mdshared_ui::press::{self, Armed};

use super::{FanApp, Message, T, configurations};
use crate::logic::Page;

/// What the user was about to do.
pub(super) enum Leave {
    Back,
    Page(Page),
    Close,
    Import(Box<Import>),
    /// Apply the pending edits. Only Tune fans asks: its run goes on under the other pages.
    Apply,
}

impl Leave {
    fn text(&self) -> &'static str {
        match self {
            Self::Back | Self::Page(_) => {
                "Leaving AI tuning stops the suite, and you would have to run it again. It keeps recording while you decide."
            }
            Self::Close => {
                "Closing the window stops the suite, and you would have to run it again. You can minimize the window instead."
            }
            Self::Import(_) => {
                "Using the import opens Curves and stops the suite, and you would have to run it again. It keeps recording while you decide."
            }
            Self::Apply => "Applying the edits stops the suite, and you would have to run it again.",
        }
    }

    /// The same for Tune fans.
    fn fans_text(&self) -> &'static str {
        match self {
            Self::Back | Self::Page(_) | Self::Import(_) => {
                "The load that runs now has to be measured again. Finished loads are kept. You can use other pages without stopping it."
            }
            Self::Close => {
                "Closing the window stops it. The load that runs now has to be measured again, and finished loads are kept. You can minimize the window instead."
            }
            Self::Apply => {
                "Applying the edits changes the configuration that is being measured, so it stops. Finished loads are kept. You can apply the edits when it is done."
            }
        }
    }
}

pub(super) struct Question {
    leave: Leave,
    /// It is about Tune fans, not the AI tuning suite.
    fans: bool,
    sheet: Sheet<T>,
    pressed: Armed<T>,
    hover: Option<T>,
    buttons: [Rect; 2],
}

impl Question {
    #[cfg(test)]
    pub(super) fn buttons(&self) -> [Rect; 2] {
        self.buttons
    }

    fn target(&self, x: f32, y: f32) -> Option<T> {
        [T::LeaveKeep, T::LeaveStop]
            .into_iter()
            .zip(self.buttons)
            .find(|(_, r)| r.w > 0.0 && r.contains(x, y))
            .map(|(target, _)| target)
    }

    pub(super) fn draw(&mut self, p: &mut Painter, app: &mut FanApp, area: Rect, window_focused: bool) {
        let pal = &app.pal;
        self.sheet.place(area, 460.0, 186.0);
        overlay::draw_scrim(p, pal, area, 0.0, 1.0);
        let card = self.sheet.card();
        overlay::draw_dialog_card(p, pal, card);
        let inner = card.inset(24.0);
        let (title, text, stop_label) = if self.fans {
            ("Stop Tune fans?", self.leave.fans_text(), "Stop")
        } else {
            ("Stop the running suite?", self.leave.text(), "Stop suite")
        };
        p.text(Face::Semibold, 19.0, inner.x, inner.y + 9.0, title, pal.text, inner.w);
        p.paragraph(Face::Ui, 13.0, inner.x, inner.y + 30.0, inner.w, text, pal.text);
        let y = inner.bottom() - 30.0;
        let keep_w = button::width(p, "Keep running", Kind::Primary);
        let stop_w = button::width(p, stop_label, Kind::Secondary);
        let keep = Rect::new(inner.right() - keep_w, y, keep_w, 30.0);
        self.buttons = [keep, Rect::new(keep.x - 8.0 - stop_w, y, stop_w, 30.0)];
        for (target, rect, label, kind) in [
            (T::LeaveStop, self.buttons[1], stop_label, Kind::Secondary),
            (T::LeaveKeep, self.buttons[0], "Keep running", Kind::Primary),
        ] {
            app.focus.add_in(self.sheet.scope(), target);
            let look = Look {
                hovered: self.hover == Some(target),
                pressed: self.pressed.shows_pressed(&target, self.hover.as_ref()),
                focused: app.focus.ring_visible(target) && window_focused,
                high_contrast: app.high_contrast,
                ..Look::default()
            };
            button::draw(p, pal, rect, label, kind, look);
        }
    }
}

impl FanApp {
    /// Asks before `leave` ends a running suite or Tune fans. False when nothing runs: go ahead.
    pub(super) fn ask_to_leave(&mut self, leave: Leave) -> bool {
        let fans = self.tuning_fans();
        if !self.tuning_recording() && !fans {
            return false;
        }
        // The rail may already show the page that was chosen.
        let shown = if self.configurations_open() { configurations::RAIL_ID } else { self.page.index() as u32 };
        self.rail.set_selected(shown);
        if let Some(question) = &mut self.question {
            question.leave = leave;
            return true;
        }
        self.let_go();
        self.question = Some(Question {
            leave,
            fans,
            sheet: Sheet::open(&mut self.focus, T::LeaveScope, Some(T::LeaveKeep)),
            pressed: Armed::default(),
            hover: None,
            buttons: [Rect::default(); 2],
        });
        true
    }

    /// Closes the question. `stop` does what the user was about to do, which ends the suite.
    /// True when that is closing the window.
    pub(super) fn answer_leave(&mut self, stop: bool) -> bool {
        let Some(mut question) = self.question.take() else {
            return false;
        };
        question.sheet.close(&mut self.focus);
        if stop {
            match question.leave {
                Leave::Back if question.fans => self.leave_tune_fans(),
                Leave::Back => self.leave_tuning(),
                Leave::Page(page) => self.go_to_page(page),
                Leave::Import(import) => self.accept_import(import.config),
                Leave::Apply => {
                    self.stop_tune_fans();
                    self.do_apply();
                }
                Leave::Close => return true,
            }
        }
        false
    }

    /// The suite ended by itself, so there is nothing left to ask about. An import the user
    /// already accepted returns to its review instead of being lost.
    pub(super) fn drop_question(&mut self) {
        let Some(mut question) = self.question.take() else {
            return;
        };
        question.sheet.close(&mut self.focus);
        if let Leave::Import(import) = question.leave {
            self.show_import(Ok(*import));
        }
    }

    /// Modal pointer and keyboard input end here. Window lifecycle events still reach the host.
    pub(super) fn question_event(&mut self, cx: &mut Cx<'_, Message>, event: &Event) -> bool {
        let Some(question) = &mut self.question else {
            return false;
        };
        if press::is_lost(event) {
            question.sheet.cancel();
            question.pressed.cancel();
            question.hover = None;
            cx.request_redraw_all();
        }
        let mut chosen = None;
        match event {
            Event::PointerMove { x, y } => {
                question.hover = question.target(*x, *y);
                let cursor = if question.hover.is_some() { Cursor::Hand } else { Cursor::Default };
                cx.set_cursor(cursor);
                self.last_cursor = cursor;
            }
            Event::PointerLeave => question.hover = None,
            Event::Press { x, y, button: Button::Left, .. } => {
                if question.sheet.press(*x, *y) == SheetOutcome::Inside
                    && let Some(target) = question.target(*x, *y)
                {
                    question.pressed.press(target);
                    self.focus.focus(target);
                    self.focus.pointer_used();
                }
            }
            Event::Release { x, y, button: Button::Left } => {
                let inside = question.sheet.release(*x, *y) == SheetOutcome::Inside;
                let over = question.target(*x, *y).filter(|_| inside);
                chosen = question.pressed.release(over.as_ref());
            }
            Event::Key(k) => match &k.name {
                Some(KeyName::Escape) if !k.repeat => chosen = Some(T::LeaveKeep),
                Some(KeyName::Tab) if !k.mods.ctrl && !k.mods.alt => {
                    self.focus.tab(k.mods.shift);
                }
                Some(key) if !k.repeat && button::key(key, k.mods) => {
                    chosen = self.focus.focused().filter(|t| matches!(t, T::LeaveKeep | T::LeaveStop));
                }
                _ => {}
            },
            Event::Press { .. }
            | Event::Release { .. }
            | Event::Wheel { .. }
            | Event::MenuKey { .. }
            | Event::Text(_)
            | Event::Preedit(_) => return true,
            _ => return false,
        }
        if let Some(target) = chosen {
            let close = self.answer_leave(target == T::LeaveStop);
            self.update_ime(cx);
            cx.set_cursor(Cursor::Default);
            self.last_cursor = Cursor::Default;
            if close {
                self.close_window(cx);
            }
        }
        cx.request_redraw_all();
        true
    }
}
