//! Appearance, update controls and application links.

use std::path::PathBuf;

use mdshared_app::{backdrop::Backdrop, updater};
use mdshared_ui::controls::button::{self, Kind, Look};
use mdshared_ui::gfx::{Face, Painter, Rect, Wrap};
use mdshared_ui::host::Cx;
use mdshared_ui::{glyph, platform, toggle, tokens};

use super::{FanApp, Layout, Message, T, ui};
use crate::{update, window_settings};

const APPEARANCE_OPTIONS: [Backdrop; 3] = [Backdrop::Acrylic, Backdrop::Mica, Backdrop::Off];
pub(super) const TARGETS: [T; 9] = [
    T::Backdrop(Backdrop::Acrylic),
    T::Backdrop(Backdrop::Mica),
    T::Backdrop(Backdrop::Off),
    T::AutoUpdates,
    T::CheckUpdates,
    T::InstallUpdate,
    T::Repository,
    T::LogsFolder,
    T::ConfigFolder,
];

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
    pub about: Rect,
    choices: [Rect; 3],
    automatic: Rect,
    check: Rect,
    install: Rect,
    links: [Rect; 3],
}

impl Areas {
    pub(super) fn new(p: &mut Painter, l: &Layout, state: &State) -> Self {
        let width = l.width.min(760.0);
        let appearance = Rect::new(l.left, l.head.bottom() + 8.0, width, 106.0);
        let update_height = if !state.can_update() {
            92.0
        } else if state.offer.is_some() {
            190.0
        } else if state.status.is_empty() && state.save_error.is_none() {
            126.0
        } else {
            164.0
        };
        let updates = Rect::new(l.left, appearance.bottom() + 14.0, width, update_height);
        let about = Rect::new(l.left, updates.bottom() + 14.0, width, 130.0);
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
            about,
            choices,
            ..Self::default()
        };
        if state.can_update() {
            out.automatic = Rect::new(
                right - toggle::TOGGLE_W,
                updates.y + 47.0,
                toggle::TOGGLE_W,
                toggle::TOGGLE_H,
            );
            let check_w = button::width(p, "Check now", Kind::Secondary);
            out.check = Rect::new(right - check_w, updates.y + 80.0, check_w, button::HEIGHT);
            if let Some(offer) = &state.offer {
                let width = button::width(p, &update_label(offer), Kind::Primary);
                out.install = Rect::new(out.check.x - width - 8.0, out.check.y, width, button::HEIGHT);
            }
        }
        let mut x = about.x + 16.0;
        for (r, (label, _)) in out.links.iter_mut().zip(LINKS) {
            let width = button::width_with_icon(p, label, Kind::Secondary);
            *r = Rect::new(x, about.y + 69.0, width, button::HEIGHT);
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
            T::Repository => self.links[0],
            T::LogsFolder => self.links[1],
            T::ConfigFolder => self.links[2],
            _ => return None,
        })
    }
}

const LINKS: [(&str, &str); 3] = [
    ("GitHub repository", glyph::LINK),
    ("Logs folder", glyph::FOLDER),
    ("Config folder", glyph::FOLDER),
];

fn update_label(offer: &update::Offer) -> String {
    format!("Update to {}", offer.version)
}

pub(super) fn draw(app: &FanApp, p: &mut Painter, l: &Layout, focused: bool) {
    let pal = &app.pal;
    let a = &l.window_settings;
    let state = &app.settings;
    ui::heading(p, pal, l.left, l.head.y + 28.0, "Settings", "", l.right);
    for (r, title) in [(a.appearance, "Appearance"), (a.updates, "Updates"), (a.about, "About")] {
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
        p.text(
            Face::Ui,
            13.0,
            x,
            a.automatic.cy(),
            "Check for updates automatically",
            pal.text,
            width - 48.0,
        );
        p.text(
            Face::Ui,
            12.0,
            x,
            a.automatic.cy() + 21.0,
            "At startup, at most once every 24 hours.",
            pal.muted,
            width - 48.0,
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
    let (status, error) = if state.managed {
        ("Updates are managed by Hub", false)
    } else if state.demo {
        ("Updates are unavailable in demo mode.", false)
    } else if let Some(err) = &state.save_error {
        (err.as_str(), true)
    } else {
        (state.status.as_str(), state.error)
    };
    let status_y = a.updates.y + if state.can_update() { 119.0 } else { 57.0 };
    let status_clip = p.clip(Rect::new(x, status_y, width, 36.0));
    p.paragraph_wrapped(
        Face::Ui,
        13.0,
        x,
        status_y,
        width,
        status,
        if error { pal.danger } else { pal.text },
        Wrap::Words,
    );
    p.restore(status_clip);
    if let Some(notes) = state.offer.as_ref().and_then(|offer| offer.notes.as_deref()) {
        let area = Rect::new(
            x,
            a.updates.y + if error { 157.0 } else { 141.0 },
            width,
            if error { 24.0 } else { 40.0 },
        );
        let clip = p.clip(area);
        p.paragraph_wrapped(Face::Ui, 12.0, area.x, area.y, area.w, notes, pal.muted, Wrap::Words);
        p.restore(clip);
    }

    p.text(
        Face::Ui,
        13.0,
        x,
        a.about.y + 55.0,
        concat!("mdfan ", env!("CARGO_PKG_VERSION")),
        pal.text,
        width,
    );
    for ((label, icon), (t, r)) in LINKS.into_iter().zip(TARGETS[6..].iter().copied().zip(a.links)) {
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
        p.text(Face::Ui, 12.0, x, a.about.y + 115.0, err, pal.danger, width);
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
            T::CheckUpdates | T::InstallUpdate => self.settings.can_update() && !self.settings.busy,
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
                if let Some(offer) = self.settings.offer.clone() {
                    self.begin_update_work(cx, "Downloading and verifying setup…", move || {
                        update::install(&offer)
                    });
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
                    window_settings::path().and_then(|path| path.parent().map(ToOwned::to_owned)),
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
