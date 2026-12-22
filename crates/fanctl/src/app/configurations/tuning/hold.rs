//! Repeating − and + while they are held, and saving the options once afterwards.
use super::{FanApp, Session, T, TuneAction};
use std::time::{Duration, Instant};

pub(in crate::app) const HOLD_TIMER: &str = "tune-hold";
pub(in crate::app) const SAVE_TIMER: &str = "tune-save";
pub(in crate::app) const DELAY: Duration = Duration::from_millis(400);
pub(in crate::app) const EVERY: Duration = Duration::from_millis(90);
/// The host reports no key release. This is longer than the slowest first repeat of Windows.
pub(in crate::app) const SAVE_AFTER: Duration = Duration::from_millis(1200);

#[derive(Default)]
pub(super) struct Hold {
    /// The button a mouse press holds, and whether it has repeated.
    pointer: Option<TuneAction>,
    repeated: bool,
    /// The button the held key went down on. Its repeats never act on another one.
    key: Option<TuneAction>,
    stepped: Option<Instant>,
    /// The options changed and are not saved yet.
    unsaved: bool,
}

fn repeats(t: T) -> Option<TuneAction> {
    match t {
        T::Tune(action @ (TuneAction::Less(_) | TuneAction::More(_))) => Some(action),
        _ => None,
    }
}

impl FanApp {
    fn session(&mut self) -> Option<&mut Session> {
        self.configurations.as_mut().map(|m| &mut m.tuning)
    }

    pub(in crate::app) fn hold_repeats(&self, t: T) -> bool {
        repeats(t).is_some()
    }

    /// One step in memory. False when it changes nothing.
    fn tune_step(&mut self, action: TuneAction) -> bool {
        let next = self.settings.prefs.tuning.after(action);
        let Some(next) = next.filter(|_| self.tune_enabled(action)) else {
            return false;
        };
        self.set_tuning(next);
        true
    }

    pub(super) fn set_tuning(&mut self, next: super::options::Options) {
        self.settings.prefs.tuning = next;
        if let Some(s) = self.session() {
            s.hold.unsaved = true;
        }
    }

    pub(in crate::app) fn save_tuning(&mut self) {
        if !self
            .session()
            .is_some_and(|s| std::mem::take(&mut s.hold.unsaved))
        {
            return;
        }
        let next = self.settings.prefs.tuning;
        self.save_window_settings(|prefs| prefs.tuning = next);
        let failed = self.settings.save_error.is_some();
        if let Some(s) = self.session() {
            s.error =
                failed.then_some("Could not save these options. They last until mdfan closes.");
        }
    }

    /// The mouse went down on `t`. True when holding it repeats.
    pub(in crate::app) fn hold_press(&mut self, t: T) -> bool {
        let action = repeats(t);
        if action.is_some() {
            self.hover = Some(t);
        }
        if let Some(s) = self.session() {
            s.hold.pointer = action;
            s.hold.repeated = false;
        }
        action.is_some()
    }

    /// The hold timer came. True when it should come again.
    pub(in crate::app) fn hold_tick(&mut self) -> bool {
        let Some(action) = self.session().and_then(|s| s.hold.pointer) else {
            return false;
        };
        let t = T::Tune(action);
        if self.hover != Some(t) || !self.pressed.is(&t) || !self.tune_step(action) {
            self.hold_end();
            return false;
        }
        if let Some(s) = self.session() {
            s.hold.repeated = true;
        }
        if self.tune_enabled(action) {
            return true;
        }
        self.save_tuning();
        false
    }

    /// The pointer moved: a held button it left stops, and a later release does not click it.
    pub(in crate::app) fn hold_moved(&mut self) {
        let held = self.session().and_then(|s| s.hold.pointer);
        if held.is_some_and(|action| self.hover != Some(T::Tune(action))) && self.hold_end() {
            self.pressed.cancel();
        }
    }

    /// Ends a hold and saves its last value. True when it had repeated, so the release that
    /// ends it is no click.
    pub(in crate::app) fn hold_end(&mut self) -> bool {
        let repeated = self.session().is_some_and(|s| {
            s.hold.pointer = None;
            s.hold.key = None;
            std::mem::take(&mut s.hold.repeated)
        });
        self.save_tuning();
        repeated
    }

    /// Enter or Space on − or +. True when it stepped and a save is due.
    pub(in crate::app) fn hold_key(&mut self, t: T, repeat: bool, now: Instant) -> bool {
        let Some(action) = repeats(t) else {
            return false;
        };
        let Some(s) = self.session() else {
            return false;
        };
        if !repeat {
            s.hold.key = Some(action);
        } else if s.hold.key != Some(action)
            || s.hold
                .stepped
                .is_some_and(|at| now.duration_since(at) < EVERY)
        {
            return false;
        }
        s.hold.stepped = Some(now);
        self.tune_step(action)
    }
}
