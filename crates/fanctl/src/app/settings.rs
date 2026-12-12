//! Appearance, updates, configuration import and application links.

use std::path::PathBuf;

use mdshared_app::{backdrop::Backdrop, updater};
use mdshared_ui::controls::button::{self, Kind, Look};
use mdshared_ui::gfx::{Face, Painter, Rect, Wrap};
use mdshared_ui::host::Cx;
use mdshared_ui::{glyph, platform, toggle, tokens};

use super::{FanApp, Layout, Message, T, ui};
use crate::{update, window_settings};

const APPEARANCE_OPTIONS: [Backdrop; 3] = [Backdrop::Acrylic, Backdrop::Mica, Backdrop::Off];
pub(super) const TARGETS: [T; 10] = [
    T::Backdrop(Backdrop::Acrylic),
    T::Backdrop(Backdrop::Mica),
    T::Backdrop(Backdrop::Off),
    T::AutoUpdates,
    T::InstallUpdate,
    T::CheckUpdates,
    T::Import,
    T::Repository,
    T::LogsFolder,
    T::ConfigFolder,
];

/// The Updates card's status line: its size, its top inside the card (below the toggle, or
/// below the title when updates are managed or unavailable) and the room kept under it.
const STATUS_SIZE: f32 = 13.0;
const STATUS_TOP: f32 = 85.0;
const STATUS_TOP_FIXED: f32 = 53.0;
const STATUS_BOTTOM: f32 = 14.0;

/// What the Updates card's status line says, and whether it is an error.
fn status_text(state: &State) -> (&str, bool) {
    if state.managed {
        ("Updates are managed by Hub", false)
    } else if state.demo {
        ("Updates are unavailable in demo mode.", false)
    } else if let Some(err) = &state.save_error {
        (err.as_str(), true)
    } else {
        (state.status.as_str(), state.error)
    }
}

#[derive(Default)]
pub(super) struct State {
    pub path: Option<PathBuf>,
    pub prefs: window_settings::Preferences,
    pub demo: bool,
    managed: bool,
    busy: bool,
    offer: Option<update::Offer>,
    status: String,
    error: bool,
    pub save_error: Option<String>,
    link_error: Option<String>,
    launch_guard: Option<mdshared_app::single_mutex::Guard>,
}

impl State {
    fn can_update(&self) -> bool {
        !self.managed && !self.demo
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct Areas {
    pub appearance: Rect,
    pub updates: Rect,
    pub configuration: Rect,
    pub about: Rect,
    choices: [Rect; 3],
    automatic: Rect,
    check: Rect,
    install: Rect,
    import: Rect,
    links: [Rect; 3],
}

impl Areas {
    pub(super) fn new(p: &mut Painter, l: &Layout, state: &State) -> Self {
        let width = l.width.min(760.0);
        let appearance = Rect::new(l.left, l.head.bottom() + 8.0, width, 100.0);
        // The status line wraps: the card grows with the lines it really takes.
        let (status, _) = status_text(state);
        let status_h = if status.is_empty() { 0.0 } else { p.paragraph_height(Face::Ui, STATUS_SIZE, width - 32.0, status) };
        let update_height = if !state.can_update() {
            (STATUS_TOP_FIXED + status_h + 10.0).max(82.0)
        } else if state.offer.is_some() {
            142.0
        } else if status.is_empty() {
            96.0
        } else {
            (STATUS_TOP + status_h + STATUS_BOTTOM).max(124.0)
        };
        let updates = Rect::new(l.left, appearance.bottom() + 12.0, width, update_height);
        let configuration = Rect::new(l.left, updates.bottom() + 12.0, width, 90.0);
        let about = Rect::new(l.left, configuration.bottom() + 12.0, width, 110.0);
        let right = appearance.right() - 16.0;
        let choices = std::array::from_fn(|i| {
            Rect::new(
                right - 242.0 + i as f32 * 82.0,
                appearance.y + 53.0,
                78.0,
                button::HEIGHT,
            )
        });
        let mut out = Self {
            appearance,
            updates,
            configuration,
            about,
            choices,
            import: button::button_rect(
                p,
                configuration.x + 16.0,
                configuration.y + 48.0,
                super::import::LABEL,
                Kind::Secondary,
            ),
            ..Self::default()
        };
        if state.can_update() {
            let center_y = updates.y + 62.0;
            let check_w = button::width(p, "Check now", Kind::Secondary);
            out.check = Rect::new(
                right - check_w,
                center_y - button::HEIGHT / 2.0,
                check_w,
                button::HEIGHT,
            );
            let first_button = if let Some(offer) = &state.offer {
                let width = button::width(p, &update_label(offer), Kind::Primary).min(178.0);
                out.install = Rect::new(out.check.x - width - 8.0, out.check.y, width, button::HEIGHT);
                out.install
            } else {
                out.check
            };
            out.automatic = Rect::new(
                first_button.x - 16.0 - toggle::TOGGLE_W,
                center_y - toggle::TOGGLE_H / 2.0,
                toggle::TOGGLE_W,
                toggle::TOGGLE_H,
            );
        }
        let mut x = about.x + 16.0;
        for (r, (_, label, _)) in out.links.iter_mut().zip(LINKS) {
            let width = button::width_with_icon(p, label, Kind::Secondary);
            *r = Rect::new(x, about.y + 50.0, width, button::HEIGHT);
            x += width + 8.0;
        }
        out
    }

    pub(super) fn rect(&self, t: T) -> Option<Rect> {
        Some(match t {
            T::Backdrop(choice) => self.choices[2 - choice.index()],
            T::AutoUpdates => self.automatic,
            T::CheckUpdates => self.check,
            T::InstallUpdate => self.install,
            T::Import => self.import,
            T::Repository => self.links[0],
            T::LogsFolder => self.links[1],
            T::ConfigFolder => self.links[2],
            _ => return None,
        })
    }
}

const LINKS: [(T, &str, &str); 3] = [
    (T::Repository, "GitHub repository", glyph::LINK),
    (T::LogsFolder, "Logs folder", glyph::FOLDER),
    (T::ConfigFolder, "Config folder", glyph::FOLDER),
];

fn update_label(offer: &update::Offer) -> String {
    format!("Update to {}", offer.version)
}

pub(super) fn draw(app: &FanApp, p: &mut Painter, l: &Layout, focused: bool) {
    let pal = &app.pal;
    let a = &l.window_settings;
    let state = &app.settings;
    ui::heading(p, pal, l.left, l.head.y + 28.0, "Settings", "", l.right);
    for (r, title) in [
        (a.appearance, "Appearance"),
        (a.updates, "Updates"),
        (a.configuration, "Configuration"),
        (a.about, "About"),
    ] {
        ui::card(p, pal, r);
        p.text(
            Face::Semibold,
            15.0,
            r.x + 16.0,
            r.y + 23.0,
            title,
            pal.text,
            r.w - 32.0,
        );
        ui::divider(p, pal, r.x + 16.0, r.y + 40.0, r.w - 32.0);
    }

    let x = a.appearance.x + 16.0;
    let width = a.appearance.w - 32.0;
    p.text(
        Face::Ui,
        13.0,
        x,
        a.appearance.y + 60.0,
        Backdrop::TITLE,
        pal.text,
        width,
    );
    let backdrop_help = if app.high_contrast {
        "High contrast uses a solid background."
    } else {
        "Windows 11 material for the title bar and navigation."
    };
    p.text(
        Face::Ui,
        12.0,
        x,
        a.appearance.y + 81.0,
        backdrop_help,
        pal.muted,
        width - 252.0,
    );
    for (choice, r) in APPEARANCE_OPTIONS.into_iter().zip(a.choices) {
        let kind = if choice == state.prefs.backdrop {
            Kind::Primary
        } else {
            Kind::Secondary
        };
        button::draw(
            p,
            pal,
            r,
            Backdrop::LABELS[choice.index()],
            kind,
            app.button_look(T::Backdrop(choice), l, focused),
        );
    }

    if state.can_update() {
        let label_width = a.automatic.x - x - 12.0;
        p.text(
            Face::Ui,
            13.0,
            x,
            a.automatic.cy() - 7.0,
            "Check for updates automatically",
            pal.text,
            label_width,
        );
        p.text(
            Face::Ui,
            12.0,
            x,
            a.automatic.cy() + 12.0,
            "At startup, at most once every 24 hours.",
            pal.muted,
            label_width,
        );
        let Look {
            hovered,
            pressed,
            focused,
            disabled,
            ..
        } = app.button_look(T::AutoUpdates, l, focused);
        toggle::draw_toggle(
            p,
            pal,
            a.automatic,
            &toggle::Toggle::new(state.prefs.automatic_updates),
            toggle::Look {
                hovered,
                pressed,
                focused,
                disabled,
            },
        );
        button::draw(
            p,
            pal,
            a.check,
            "Check now",
            Kind::Secondary,
            app.button_look(T::CheckUpdates, l, focused),
        );
        if let Some(offer) = &state.offer {
            button::draw(
                p,
                pal,
                a.install,
                &update_label(offer),
                Kind::Primary,
                app.button_look(T::InstallUpdate, l, focused),
            );
        }
    }
    let (status, error) = status_text(state);
    let status_y = a.updates.y + if state.can_update() { STATUS_TOP } else { STATUS_TOP_FIXED };
    let status_clip = p.clip(Rect::new(x, status_y, width, (a.updates.bottom() - status_y - 4.0).max(0.0)));
    p.paragraph_wrapped(
        Face::Ui,
        STATUS_SIZE,
        x,
        status_y,
        width,
        status,
        if error { pal.danger } else { pal.text },
        Wrap::Words,
    );
    p.restore(status_clip);
    if let Some(notes) = state.offer.as_ref().and_then(|offer| offer.notes.as_deref()) {
        p.text(Face::Ui, 12.0, x, a.updates.y + 126.0, notes, pal.muted, width);
    }

    button::draw(
        p,
        pal,
        a.import,
        super::import::LABEL,
        Kind::Secondary,
        app.button_look(T::Import, l, focused),
    );

    p.text_right(
        Face::Ui,
        13.0,
        a.about.right() - 16.0,
        a.about.y + 23.0,
        concat!("mdfan ", env!("CARGO_PKG_VERSION")),
        pal.muted,
    );
    for ((t, label, icon), r) in LINKS.into_iter().zip(a.links) {
        button::draw_with_icon(
            p,
            pal,
            r,
            Some(icon),
            label,
            Kind::Secondary,
            app.button_look(t, l, focused),
        );
    }
    if let Some(err) = &state.link_error {
        p.text(Face::Ui, 12.0, x, a.about.y + 96.0, err, pal.danger, width);
    }
}

impl FanApp {
    pub(super) fn apply_backdrop(&self, cx: &mut Cx<'_, Message>) {
        cx.set_backdrop(
            tokens::allowed_backdrop(self.settings.prefs.backdrop, self.high_contrast),
            &self.pal,
        );
    }

    pub(super) fn settings_enabled(&self, t: T) -> bool {
        match t {
            T::InstallUpdate => self.pending.is_empty() && self.wizard.is_none() && self.settings.can_update() && !self.settings.busy,
            T::CheckUpdates => self.settings.can_update() && !self.settings.busy,
            T::AutoUpdates => self.settings.can_update(),
            _ => true,
        }
    }

    pub(super) fn refresh_hub(&mut self) -> bool {
        let was = self.settings.managed;
        self.settings.managed = update::managed_by_hub();
        if self.settings.managed && !was {
            self.settings.offer = None;
            self.settings.status.clear();
            self.settings.error = false;
        }
        was != self.settings.managed
    }

    pub(super) fn check_updates_at_start(&mut self, cx: &mut Cx<'_, Message>) {
        self.refresh_hub();
        if !self.settings.demo
            && let Some((fingerprint, failed)) = update::failed_update()
            && self.claim_update_failure(&fingerprint)
        {
            // Reported by the elevated waiter after the window closed for the update: open on
            // Settings once so the result is the first thing shown. Later starts check for
            // updates as usual.
            self.show_update_failure(failed);
            return;
        }
        if !self.settings.can_update() {
            return;
        }
        let Some(path) = &self.settings.path else { return };
        let now = updater::unix_now();
        match window_settings::edit(path, |prefs| prefs.claim_automatic_check(now)) {
            Ok(true) => self.begin_update_work(cx, "Checking for updates…", update::check),
            Ok(false) => {}
            Err(err) => self.settings.save_error = Some(format!("Could not save window settings. {err}")),
        }
    }

    /// Shows a failed standalone update on Settings, switching pages the normal way so the
    /// navigation, focus and per-page state follow.
    fn show_update_failure(&mut self, message: String) {
        self.settings.status = message;
        self.settings.error = true;
        self.go_to_page(super::Page::Settings);
    }

    /// Whether this failed-update record has not been shown yet; it is marked as shown. If the
    /// preferences cannot record that, it is shown (and the save error reported).
    fn claim_update_failure(&mut self, fingerprint: &str) -> bool {
        let Some(path) = &self.settings.path else { return true };
        match window_settings::edit(path, |prefs| prefs.claim_update_failure(fingerprint)) {
            Ok(new) => new,
            Err(err) => {
                self.settings.save_error = Some(format!("Could not save window settings. {err}"));
                true
            }
        }
    }

    pub(super) fn activate_setting(&mut self, cx: &mut Cx<'_, Message>, target: T) {
        self.refresh_hub();
        if !self.settings_enabled(target) {
            cx.request_redraw_all();
            return;
        }
        match target {
            T::Backdrop(choice) => {
                self.settings.prefs.backdrop = choice;
                self.save_window_settings(|prefs| prefs.backdrop = choice);
                self.apply_backdrop(cx);
            }
            T::AutoUpdates => {
                let next = !self.settings.prefs.automatic_updates;
                self.settings.prefs.automatic_updates = next;
                self.save_window_settings(|prefs| prefs.automatic_updates = next);
            }
            T::CheckUpdates => {
                self.settings.offer = None;
                self.begin_update_work(cx, "Checking for updates…", update::check);
            }
            T::InstallUpdate => {
                self.commit_numbers(|_| true);
                if self.pending.is_empty() && self.wizard.is_none()
                    && let Some(offer) = self.settings.offer.clone() {
                    // Complete the UAC handoff on this event before accepting any more edits.
                    self.update_finished(cx, update::install(&offer));
                }
            }
            T::Repository => {
                self.settings.link_error =
                    (!platform::open_url(update::REPO)).then(|| "Could not open the GitHub repository.".to_owned());
            }
            T::LogsFolder => {
                self.settings.link_error = update::open_folder(mdshared_app::settings::data_dir("mdfan")).err()
            }
            T::ConfigFolder => {
                self.settings.link_error = update::open_folder(
                    fanctl_core::configurations::Configurations::for_user()
                        .ok().map(|store| store.root().to_owned()),
                )
                .err()
            }
            _ => {}
        }
        cx.request_redraw_all();
    }

    fn begin_update_work(
        &mut self,
        cx: &mut Cx<'_, Message>,
        status: &str,
        work: impl FnOnce() -> update::Event + Send + 'static,
    ) {
        self.settings.busy = true;
        self.settings.status = status.to_owned();
        self.settings.error = false;
        let proxy = cx.proxy();
        if let Err(err) = std::thread::Builder::new().name("mdfan-update".into()).spawn(move || {
            proxy.send(Message::Update(work()));
        }) {
            self.settings.busy = false;
            self.settings.error = true;
            self.settings.status = format!("Could not start the update task. {err}");
        }
        cx.request_redraw_all();
    }

    pub(super) fn update_finished(&mut self, cx: &mut Cx<'_, Message>, event: update::Event) {
        self.settings.busy = false;
        if let update::Event::Installed(Ok(guard)) = event {
            self.settings.launch_guard = Some(guard);
            self.close_window(cx);
            return;
        }
        self.refresh_hub();
        match event {
            update::Event::Managed => {
                self.settings.offer = None;
                self.settings.status.clear();
            }
            update::Event::Checked(Ok(offer)) => {
                self.settings.status = if offer.is_some() {
                    "An update is available."
                } else {
                    "mdfan is up to date."
                }
                .into();
                if !self.settings.managed {
                    self.settings.offer = offer;
                }
            }
            update::Event::Checked(Err(err)) | update::Event::Installed(Err(err)) => {
                self.settings.status = err;
                self.settings.error = true;
            }
            update::Event::Installed(Ok(_)) => unreachable!(),
        }
        cx.request_redraw_all();
    }

    pub(super) fn save_window_settings(&mut self, change: impl FnOnce(&mut window_settings::Preferences)) {
        self.settings.save_error = match &self.settings.path {
            Some(path) => window_settings::edit(path, change)
                .err()
                .map(|err| format!("Could not save window settings. {err}")),
            None => Some("The window settings folder is unavailable.".to_owned()),
        };
    }
}

#[cfg(test)]
impl FanApp {
    /// What `check_updates_at_start` shows when `update-result.txt` holds `record`.
    pub fn show_update_record_for_test(&mut self, record: &str) {
        self.show_update_failure(update::failed_update_for_test(record).expect("a failed-update record"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo::DemoStatus;
    use fanctl_core::config::Config;

    #[test]
    fn a_failed_update_opens_settings_through_the_navigation() {
        let config = Config::example();
        let mut app = FanApp::new(config.clone(), false, None, Box::new(DemoStatus::new(config)), None);
        app.show_update_record_for_test("version=9.9.9\r\nexit=1\r\n");
        assert_eq!(app.page, super::super::Page::Settings);
        assert_eq!(app.rail.selected(), Some(super::super::Page::Settings.index() as u32));
        assert!(app.settings.error && app.settings.status.contains("Setup exited with code 1"));
    }

    #[test]
    fn a_long_update_status_fits_inside_the_updates_card() {
        use crate::logic::{H, MIN_H, MIN_W, W};
        use mdshared_text::Bitmap;
        let config = Config::example();
        let mut app = FanApp::new(config.clone(), false, None, Box::new(DemoStatus::new(config)), None);
        app.show_update_record_for_test("version=9.9.9\r\nexit=1\r\n");
        for (w, h) in [(MIN_W, MIN_H), (W, H)] {
            let mut bmp = Bitmap::new(w as u32, h as u32);
            let mut gfx = mdshared_ui::gfx::Gfx::new();
            let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
            let l = Layout::compute(&mut p, &app, w, h);
            let a = &l.window_settings;
            let text_w = a.updates.w - 32.0;
            let lines = p.paragraph_height(Face::Ui, STATUS_SIZE, text_w, &app.settings.status);
            assert!(lines > STATUS_SIZE * 2.0, "{w}x{h}: the test text should wrap");
            assert!(a.updates.y + STATUS_TOP + lines <= a.updates.bottom() - 4.0, "{w}x{h}: status cut off");
            assert!(a.updates.bottom() <= a.configuration.y, "{w}x{h}: Updates card overlaps Configuration");
        }
    }

    #[test]
    fn a_pending_draft_disables_update_handoff_until_reverted() {
        let config = Config::example();
        let mut app = FanApp::new(config.clone(), false, None, Box::new(DemoStatus::new(config)), None);
        app.settings.demo = false;
        app.settings.managed = false;
        assert!(app.settings_enabled(T::InstallUpdate));
        app.edit.poll_interval_ms = 3500;
        app.after_edit();
        assert!(!app.settings_enabled(T::InstallUpdate));
        app.do_revert();
        assert!(app.settings_enabled(T::InstallUpdate));
    }
}
