//! Fan Control picker and review sheet. Accepting stages a config through the window's edit model.

use fanctl_core::config::Config;
use fanctl_core::fancontrol_import::{self, Import, Note};
use mdshared_ui::controls::button::{self, Kind, Look};
use mdshared_ui::gfx::{Face, Painter, Rect, Wrap};
use mdshared_ui::host::{Button, Cx, Event};
use mdshared_ui::keys::KeyName;
use mdshared_ui::overlay::{self, Sheet, SheetOutcome};
use mdshared_ui::press::{self, Armed};
use mdshared_ui::theme::Palette;
use mdshared_ui::{platform, scroll};

use super::question::Leave;
use super::{FanApp, Message, T};
use crate::logic::{self, Page};

pub(super) const LABEL: &str = "Import from Fan Control…";

impl FanApp {
    pub(super) fn begin_import(&self, cx: &mut Cx<'_, Message>) {
        let proxy = cx.proxy();
        let board = self.description();
        platform::pick_files_async(None, "Fan Control JSON", &["json"], move |paths| {
            let result = match paths.as_slice() {
                [] => return,
                [path] if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("json")) => {
                    std::fs::read(path)
                        .map_err(|e| format!("Could not read the selected JSON file. {e}"))
                        .and_then(|bytes| fancontrol_import::from_json(&bytes, board))
                }
                _ => Err("Select one Fan Control .json file.".into()),
            };
            let _ = proxy.send(Message::ImportReady(result));
        });
    }

    pub(crate) fn show_import(&mut self, result: Result<Import, String>) {
        self.let_go();
        self.import_dialog = Some(ImportDialog {
            result,
            sheet: Sheet::open(&mut self.focus, T::ImportScope, Some(T::ImportCancel)),
            pressed: Armed::default(),
            hover: None,
            buttons: [Rect::default(); 2],
            body: Rect::default(),
            scroll: 0.0,
            max_scroll: 0.0,
            scroll_grab: None,
        });
    }

    pub(super) fn finish_import(&mut self, accept: bool) {
        if let Some(mut dialog) = self.import_dialog.take() {
            dialog.sheet.close(&mut self.focus);
            if accept && let Ok(import) = dialog.result {
                if self.tuning_recording() {
                    self.ask_to_leave(Leave::Import(Box::new(import)));
                } else {
                    self.accept_import(import.config);
                }
            }
        }
    }

    pub(super) fn accept_import(&mut self, config: Config) {
        match self.prepare_import_configuration() {
            Ok(()) => {
                self.go_to_page(Page::Curves);
                self.stage_import(config);
            }
            Err(error) => self.show_import(Err(error)),
        }
    }

    fn stage_import(&mut self, config: Config) {
        self.edit = Config {
            channels: logic::expand_channels(config.channels, self.description()),
            ..config
        };
        // RPM wiring belongs to the physical header. A paired Fan Control sensor
        // does not establish that the header actually carries a tach signal.
        for channel in &mut self.edit.channels {
            if let Some(saved) = logic::channel_of(&self.saved, usize::from(channel.index)) {
                channel.tach = saved.tach;
            }
        }
        self.cur_profile = 0;
        self.cur_sensor = None;
        self.list_scroll = 0.0;
        self.errors.clear();
        self.response_memory = logic::ResponseMemory::default();
        self.sync_all();
    }

    /// Modal pointer and keyboard input end here. Window lifecycle events still reach the host.
    pub(super) fn import_event(&mut self, cx: &mut Cx<'_, Message>, event: &Event) -> bool {
        let Some(dialog) = &mut self.import_dialog else {
            return false;
        };
        if press::is_lost(event) {
            dialog.sheet.cancel();
            dialog.pressed.cancel();
            dialog.hover = None;
            dialog.scroll_grab = None;
            cx.request_redraw_all();
        }
        let mut chosen = None;
        match event {
            Event::PointerMove { x, y } => {
                if let Some(grab) = dialog.scroll_grab {
                    dialog.drag_scroll(*y, grab);
                }
                dialog.hover = dialog.target(*x, *y);
                cx.set_cursor(if dialog.hover.is_some() {
                    mdshared_ui::cursor::Cursor::Hand
                } else {
                    mdshared_ui::cursor::Cursor::Default
                });
            }
            Event::PointerLeave => dialog.hover = None,
            Event::Press {
                x,
                y,
                button: Button::Left,
                ..
            } => {
                if dialog.sheet.press(*x, *y) == SheetOutcome::Inside {
                    if let Some((track, thumb)) = dialog.scrollbar()
                        && track.contains(*x, *y)
                    {
                        let grab = if thumb.contains(*x, *y) {
                            *y - thumb.y
                        } else {
                            thumb.h / 2.0
                        };
                        dialog.scroll_grab = Some(grab);
                        dialog.drag_scroll(*y, grab);
                    } else if let Some(target) = dialog.target(*x, *y) {
                        dialog.pressed.press(target);
                        self.focus.focus(target);
                    }
                }
            }
            Event::Release {
                x,
                y,
                button: Button::Left,
            } => {
                dialog.scroll_grab = None;
                if dialog.sheet.release(*x, *y) == SheetOutcome::Inside {
                    chosen = dialog.pressed.release(dialog.target(*x, *y).as_ref());
                }
            }
            Event::Wheel { dy, .. } => dialog.scroll_by(-dy),
            Event::Key(k) => {
                let Some(key) = &k.name else { return true };
                match key {
                    KeyName::Escape if !k.repeat => chosen = Some(T::ImportCancel),
                    KeyName::Tab if !k.mods.ctrl && !k.mods.alt => {
                        self.focus.tab(k.mods.shift);
                    }
                    KeyName::Up => dialog.scroll_by(-32.0),
                    KeyName::Down => dialog.scroll_by(32.0),
                    KeyName::PageUp => dialog.scroll_by(-dialog.body.h * 0.9),
                    KeyName::PageDown => dialog.scroll_by(dialog.body.h * 0.9),
                    KeyName::Home => dialog.scroll = 0.0,
                    KeyName::End => dialog.scroll = dialog.max_scroll,
                    _ if !k.repeat && button::key(key, k.mods) => {
                        chosen = self
                            .focus
                            .focused()
                            .filter(|t| matches!(t, T::ImportUse | T::ImportCancel));
                    }
                    _ => {}
                }
            }
            Event::Press { .. }
            | Event::Release { .. }
            | Event::MenuKey { .. }
            | Event::Text(_)
            | Event::Preedit(_) => return true,
            _ => return false,
        }
        if let Some(target) = chosen {
            self.finish_import(target == T::ImportUse);
            self.update_ime(cx);
            cx.set_cursor(mdshared_ui::cursor::Cursor::Default);
        }
        cx.request_redraw_all();
        true
    }
}

pub(super) struct ImportDialog {
    result: Result<Import, String>,
    sheet: Sheet<T>,
    pressed: Armed<T>,
    hover: Option<T>,
    buttons: [Rect; 2],
    body: Rect,
    scroll: f32,
    max_scroll: f32,
    scroll_grab: Option<f32>,
}

impl ImportDialog {
    fn target(&self, x: f32, y: f32) -> Option<T> {
        [T::ImportCancel, T::ImportUse]
            .into_iter()
            .zip(self.buttons)
            .find(|(_, r)| r.w > 0.0 && r.contains(x, y))
            .map(|(target, _)| target)
    }

    fn scroll_by(&mut self, delta: f32) {
        self.scroll = (self.scroll + delta).clamp(0.0, self.max_scroll);
    }

    fn scrollbar(&self) -> Option<(Rect, Rect)> {
        scroll::scrollbar(self.body, self.body.h + self.max_scroll, self.body.h, self.scroll)
    }

    fn drag_scroll(&mut self, y: f32, grab: f32) {
        if let Some((track, thumb)) = self.scrollbar() {
            self.scroll =
                scroll::offset_for_thumb(track, thumb.h, y - grab, self.body.h + self.max_scroll, self.body.h);
        }
    }

    pub(super) fn draw(&mut self, p: &mut Painter, app: &mut FanApp, area: Rect, window_focused: bool) {
        let pal = &app.pal;
        let height = if self.result.is_ok() { 484.0 } else { 240.0 };
        self.sheet.place(area, 772.0, height);
        overlay::draw_scrim(p, pal, area, 0.0, 1.0);
        let card = self.sheet.card();
        overlay::draw_dialog_card(p, pal, card);
        let inner = card.inset(24.0);
        let title = if self.result.is_ok() {
            "Import from Fan Control"
        } else {
            "Could not import Fan Control settings"
        };
        p.text(Face::Semibold, 21.0, inner.x, inner.y + 10.0, title, pal.text, inner.w);
        let footer_y = inner.bottom() - 30.0;
        let scope = self.sheet.scope();
        app.focus.add_in(scope, T::ImportCancel);

        let (cancel, use_button) = match &self.result {
            Ok(import) => {
                let hint = match (app.pending.is_empty(), app.editing_configuration()) {
                    (true, Some(name)) => format!("Review these edits before clicking Apply to save to {name}."),
                    (false, Some(name)) => format!("Use this replaces the pending edits to {name}. Review before applying."),
                    (true, None) => "Review the imported settings in mdfan before clicking Apply.".into(),
                    (false, None) => "Use this replaces your pending edits. Review before clicking Apply.".into(),
                };
                p.paragraph(Face::Ui, 13.0, inner.x, inner.y + 28.0, inner.w, &hint, pal.muted);
                self.body = Rect::new(inner.x, inner.y + 88.0, inner.w, (footer_y - inner.y - 103.0).max(1.0));
                let width = (self.body.w - 40.0) / 2.0;
                let left = Rect::new(self.body.x, self.body.y, width, self.body.h);
                let right = Rect::new(left.right() + 24.0, self.body.y, width, self.body.h);
                let carried = &import.notes.carried_over;
                let omitted = &import.notes.not_carried;
                let total = list_height(p, carried, width).max(list_height(p, omitted, width));
                self.max_scroll = (total - self.body.h).max(0.0);
                self.scroll = self.scroll.min(self.max_scroll);
                draw_list(p, pal, left, carried, self.scroll);
                draw_list(p, pal, right, omitted, self.scroll);
                for (caption, notes, column) in [("Carried over", carried, left), ("Not carried", omitted, right)]
                {
                    let title = format!("{caption} ({})", notes.len());
                    p.text(
                        Face::Semibold,
                        14.0,
                        column.x,
                        column.y - 13.0,
                        &title,
                        pal.text,
                        column.w,
                    );
                }
                app.focus.add_in(scope, T::ImportUse);
                let width = button::width(p, "Use this", Kind::Primary);
                let use_button = Rect::new(inner.right() - width, footer_y, width, 30.0);
                ("Cancel", use_button)
            }
            Err(error) => {
                self.body = Rect::new(inner.x, inner.y + 40.0, inner.w, (footer_y - inner.y - 54.0).max(1.0));
                let h = p.paragraph_height_wrapped(Face::Ui, 14.0, inner.w - 12.0, error, Wrap::Anywhere);
                self.max_scroll = (h - self.body.h).max(0.0);
                self.scroll = self.scroll.min(self.max_scroll);
                let clip = p.clip(self.body);
                p.paragraph_wrapped(
                    Face::Ui,
                    14.0,
                    self.body.x,
                    self.body.y - self.scroll,
                    inner.w - 12.0,
                    error,
                    pal.text,
                    Wrap::Anywhere,
                );
                p.restore(clip);
                ("Close", Rect::default())
            }
        };
        if let Some((track, thumb)) = self.scrollbar() {
            scroll::draw_scrollbar(p, pal, track, thumb, self.scroll_grab.is_some());
        }
        let cancel_right = if use_button.w > 0.0 {
            use_button.x - 8.0
        } else {
            inner.right()
        };
        let width = button::width(p, cancel, Kind::Secondary);
        self.buttons = [Rect::new(cancel_right - width, footer_y, width, 30.0), use_button];
        for (target, rect, label, kind) in [
            (T::ImportCancel, self.buttons[0], cancel, Kind::Secondary),
            (T::ImportUse, self.buttons[1], "Use this", Kind::Primary),
        ]
        .into_iter()
        .filter(|(_, rect, _, _)| rect.w > 0.0)
        {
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

fn list_height(p: &mut Painter, notes: &[Note], width: f32) -> f32 {
    notes
        .iter()
        .map(|note| row_heights(p, note, width).into_iter().sum::<f32>() + 9.0)
        .sum()
}

fn row_heights(p: &mut Painter, note: &Note, width: f32) -> [f32; 2] {
    [
        p.paragraph_height_wrapped(Face::Semibold, 12.0, width, &note.name, Wrap::Anywhere),
        p.paragraph_height_wrapped(Face::Ui, 12.0, width, &note.detail, Wrap::Anywhere),
    ]
}

fn draw_list(p: &mut Painter, pal: &Palette, column: Rect, notes: &[Note], scroll: f32) {
    let clip = p.clip(column);
    if notes.is_empty() {
        p.paragraph(Face::Ui, 12.0, column.x, column.y, column.w, "None", pal.muted);
    }
    let mut y = column.y - scroll;
    for note in notes {
        let [name_h, detail_h] = row_heights(p, note, column.w);
        if y > column.bottom() {
            break;
        }
        if y + name_h + detail_h > column.y {
            p.paragraph_wrapped(
                Face::Semibold,
                12.0,
                column.x,
                y,
                column.w,
                &note.name,
                pal.text,
                Wrap::Anywhere,
            );
            p.paragraph_wrapped(
                Face::Ui,
                12.0,
                column.x,
                y + name_h,
                column.w,
                &note.detail,
                pal.muted,
                Wrap::Anywhere,
            );
        }
        y += name_h + detail_h + 9.0;
    }
    p.restore(clip);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo::DemoStatus;
    use fanctl_core::board::MSI_MPG_Z790_CARBON_WIFI as TEST_BOARD;

    #[test]
    fn cancel_preserves_the_edit_and_use_stages_it_for_apply_or_revert() {
        let original = Config::example();
        let mut app = FanApp::new(
            original.clone(),
            false,
            None,
            Box::new(DemoStatus::new(original.clone())),
            None,
        );
        app.edit.channels[0].min_duty += 1;
        app.sync_all();
        app.go_to_page(Page::Settings);
        let pending = app.edit.clone();
        let input = br#"{"FanControl":{"FanCurves":[{"Name":"Flat","Percent":42}],"Controls":[]}}"#;
        app.show_import(fancontrol_import::from_json(input, Some(TEST_BOARD)));
        app.finish_import(false);
        assert_eq!(app.edit, pending);
        assert_eq!(app.page, Page::Settings);
        app.show_import(fancontrol_import::from_json(input, Some(TEST_BOARD)));
        app.finish_import(true);
        assert_eq!(app.page, Page::Curves);
        assert_eq!(app.saved, original);
        assert_eq!(app.edit.profiles[0].name, "Flat");
        assert_eq!(app.edit.channels.len(), TEST_BOARD.headers.len());
        assert!(logic::apply_enabled(&app.pending));
        app.do_revert();
        assert_eq!(app.edit, original);
        assert!(!logic::apply_enabled(&app.pending));
    }

    #[test]
    fn importing_uses_saved_tach_wiring_by_header_even_when_assignments_change() {
        let mut saved = Config::example();
        saved.channels[2].tach = false;
        saved.channels.swap(0,2);
        let mut app = FanApp::new(saved.clone(),false,None,Box::new(DemoStatus::new(saved)),None);
        let mut incoming = Config::example();
        incoming.channels[2].profile = Some("CPU".into());
        incoming.channels[3].tach = true;
        app.stage_import(incoming);
        assert!(!logic::channel_of(&app.edit,2).unwrap().tach);
        assert!(logic::channel_of(&app.edit,0).unwrap().tach);
        assert_eq!(logic::channel_of(&app.edit,2).unwrap().profile.as_deref(),Some("CPU"));
    }
}
