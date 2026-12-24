//! Appearance, updates, configuration import and application links.

use std::path::PathBuf;
use fanctl_core::signin::{self, SignIn};

use mdshared_app::{backdrop::Backdrop, updater};
use mdshared_ui::controls::button::{self, Kind, Look};
use mdshared_ui::gfx::{Face, Painter, Rect, Wrap};
use mdshared_ui::host::Cx;
use mdshared_ui::{glyph, platform, toggle, tokens};

use super::{FanApp, Layout, Message, T, ui};
use crate::pawnio::{self, Decision, Installed};
use crate::{update, window_settings};

const PRESETS: [(SignIn, &str); 5] = [
    (SignIn::Off, "Off"),
    (SignIn::After(0), "Immediately"),
    (SignIn::After(10), "10 s"),
    (SignIn::After(30), "30 s"),
    (SignIn::After(60), "60 s"),
];

fn write_signin(mode: SignIn) -> Result<(), String> {
    let _guard = update::update_guard("mdfan-update")?;
    update::ensure_setup_idle()?;
    let installed = update::protected_window()?;
    if std::env::current_exe().ok().as_ref() != Some(&installed) {
        return Err("Use the installed window to change sign-in.".into());
    }
    let engine = installed.with_file_name("mdfan-engine.exe");
    // The installed maintenance command handles UAC and waits for the result.
    let result = fanctl_core::child_env::system_command(&engine)
        .and_then(|mut cmd| cmd.args(["signin", &mode.argument(), "--quiet"]).status())
        .map_err(|e| e.to_string())?;
    if !result.success() {
        return Err("Sign-in change cancelled or failed.".into());
    }
    Ok(())
}

fn signin_status(state: &State) -> String {
    if state.demo { return "Unavailable in demo mode".into(); }
    if state.signin_busy { return "Checking Task Scheduler…".into(); }
    let current = match state.signin {
        Some(SignIn::After(0)) => "Immediately".into(),
        Some(SignIn::After(s)) => format!("After {s} s"),
        Some(SignIn::Off) => "Off".into(),
        None => "Unavailable".into(),
    };
    if state.signin_failed { format!("Change failed or cancelled · {current}") } else { current }
}

const APPEARANCE_OPTIONS: [Backdrop; 3] = [Backdrop::Acrylic, Backdrop::Mica, Backdrop::Off];
pub(super) const TARGETS: [T; 19] = [
    T::Backdrop(Backdrop::Acrylic),
    T::Backdrop(Backdrop::Mica),
    T::Backdrop(Backdrop::Off),
    T::StartEngineOnOpen,
    T::SignIn(0), T::SignIn(1), T::SignIn(2), T::SignIn(3), T::SignIn(4),
    T::SignInSeconds, T::SetSignIn,
    T::AutoUpdates,
    T::InstallUpdate,
    T::CheckUpdates,
    T::InstallPawnIo,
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
/// The Engine card: its height and its toggle row's centre inside it.
const ENGINE_H: f32 = 181.0;
const ENGINE_ROW: f32 = 62.0;
const ENGINE_TITLE: &str = "Start the engine when this window opens";
const ENGINE_HELP: &str = "If it is not running. An Exit from the tray stays in effect while the window is open.";

/// The PawnIO row under the update controls: its title's baseline and its detail's top.
const PAWNIO_TITLE: f32 = 24.0;
const PAWNIO_DETAIL: f32 = 32.0;
const PAWNIO_DETAIL_SIZE: f32 = 12.0;

/// While the window is open, how often it looks whether the next 24-hour check is due. The
/// due time itself is wall-clock time in the window settings, so sleep does not delay it.
pub(super) const CHECK_TIMER: &str = "update-check";
pub(super) const CHECK_POLL: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// What the Updates card's PawnIO row says.
#[derive(Debug, PartialEq)]
pub(super) struct PawnIoLines {
    title: String,
    detail: String,
    error: bool,
    button: Option<String>,
}

/// The PawnIO row, or `None` when there is nothing to show (demo mode, or before any check).
fn pawnio_lines(state: &State) -> Option<PawnIoLines> {
    if state.demo {
        return None;
    }
    let check = state.pawnio.as_ref();
    let title = match check.map(|check| &check.installed) {
        Some(Installed::Version(version)) => format!("PawnIO driver {version}"),
        Some(Installed::Missing) => "PawnIO driver is not installed".to_owned(),
        Some(Installed::Unreadable) => "PawnIO driver, version unreadable".to_owned(),
        None => "PawnIO driver".to_owned(),
    };
    let offer = check.and_then(pawnio::Check::offer);
    let (detail, error) = if let Some(version) = state.pawnio_installing {
        (format!("Installing PawnIO {version}… The BIOS runs the fans until the engine starts again."), false)
    } else if let Some((note, error)) = &state.pawnio_note {
        (note.clone(), *error)
    } else {
        match check {
            None if state.pawnio_busy => ("Checking for PawnIO updates…".to_owned(), false),
            None => return None,
            Some(check) => match (&check.release, check.decision()) {
                (Err(error), _) => (error.clone(), true),
                (Ok(release), Some(Decision::Offer { missing: true })) => {
                    (format!("mdfan needs it to reach the fans. PawnIO {} is available.", release.version), true)
                }
                (Ok(release), Some(Decision::Offer { missing: false })) => (format!("PawnIO {} is available.", release.version), false),
                (Ok(_), Some(Decision::Current)) => ("Up to date.".to_owned(), false),
                (Ok(release), Some(Decision::TooOld)) => {
                    (format!("Too old to update here. Install PawnIO {} from pawnio.eu.", release.version), false)
                }
                (Ok(_), _) => ("Its version could not be read, so no update is offered.".to_owned(), false),
            },
        }
    };
    let button = offer.filter(|_| state.pawnio_installing.is_none()).map(|version| format!("Install PawnIO {version}"));
    Some(PawnIoLines { title, detail, error, button })
}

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
    pub(super) signin_refresh: bool,
    pub(super) seconds: u16,
    signin: Option<SignIn>,
    signin_busy: bool,
    signin_failed: bool,
    managed: bool,
    busy: bool,
    offer: Option<update::Offer>,
    /// This window checked already, so the version the tray found causes no further one.
    looked: bool,
    status: String,
    error: bool,
    pub save_error: Option<String>,
    link_error: Option<String>,
    launch_guard: Option<mdshared_app::single_mutex::Guard>,
    /// The last PawnIO check, and whether a check or an install is running.
    pawnio: Option<pawnio::Check>,
    pawnio_busy: bool,
    pawnio_installing: Option<pawnio::Version>,
    /// The last install's result, or why it could not start: text and whether it is an error.
    pawnio_note: Option<(String, bool)>,
    /// This start shows the result of an update or a PawnIO install that no window showed yet.
    pub(super) result_at_start: bool,
    /// How far the page is scrolled, in pixels from its top.
    pub scroll: f32,
}

impl State {
    fn can_update(&self) -> bool {
        !self.managed && !self.demo
    }

    /// Update or PawnIO work this window knows of: an install it runs, or a result it opened
    /// with. Either leaves starting the engine to the person reading it.
    pub(super) fn update_work_at_start(&self) -> bool {
        self.result_at_start || self.pawnio_installing.is_some()
    }
}

/// The result records a window start may show: the waiter's failed update, a failed reopen
/// after an update, and the PawnIO helper's report, each with its fingerprint.
pub(super) struct StartRecords {
    pub update: Option<(String, String)>,
    pub relaunch: Option<(String, String)>,
    pub pawnio: Option<(String, pawnio::Report)>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Areas {
    pub appearance: Rect,
    pub engine: Rect,
    pub updates: Rect,
    pub configuration: Rect,
    pub about: Rect,
    choices: [Rect; 3],
    start_engine: Rect,
    signin: [Rect; 5],
    seconds: Rect,
    set_signin: Rect,
    automatic: Rect,
    check: Rect,
    install: Rect,
    pawnio_row: Rect,
    pawnio_install: Rect,
    pawnio_detail_w: f32,
    import: Rect,
    links: [Rect; 3],
    /// The part of the page the cards scroll in (under the heading) and how far they can.
    pub view: Rect,
    pub max_scroll: f32,
}

impl Areas {
    pub(super) fn new(p: &mut Painter, l: &Layout, state: &State) -> Self {
        let width = l.width.min(760.0);
        let appearance = Rect::new(l.left, l.head.bottom() + 8.0, width, 100.0);
        let engine = Rect::new(l.left, appearance.bottom() + 12.0, width, ENGINE_H);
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
        // The PawnIO row sits under the rest of the card; its detail wraps beside its button.
        let pawnio = pawnio_lines(state);
        let pawnio_button_w = pawnio.as_ref().and_then(|lines| lines.button.as_deref())
            .map_or(0.0, |label| button::width(p, label, Kind::Primary).min(220.0));
        let pawnio_detail_w = width - 32.0 - if pawnio_button_w > 0.0 { pawnio_button_w + 12.0 } else { 0.0 };
        let pawnio_h = pawnio.as_ref().map_or(0.0, |lines| {
            (PAWNIO_DETAIL + p.paragraph_height(Face::Ui, PAWNIO_DETAIL_SIZE, pawnio_detail_w, &lines.detail) + 14.0).max(58.0)
        });
        let updates = Rect::new(l.left, engine.bottom() + 12.0, width, update_height + pawnio_h);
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
        let view = Rect::new(l.content.x, l.head.bottom(), l.content.w, (l.content.bottom() - l.head.bottom()).max(0.0));
        let mut out = Self {
            appearance,
            engine,
            signin: std::array::from_fn(|i| {
                let dx = [0., 54., 165., 223., 281.][i];
                Rect::new(engine.x + 16. + dx, engine.y + 118., [48., 105., 52., 52., 52.][i], button::HEIGHT)
            }),
            seconds: Rect::new(right - 165., engine.y + 118., 92., button::HEIGHT),
            set_signin: Rect::new(right - 67., engine.y + 118., 67., button::HEIGHT),
            start_engine: Rect::new(
                right - toggle::TOGGLE_W,
                engine.y + ENGINE_ROW - toggle::TOGGLE_H / 2.0,
                toggle::TOGGLE_W,
                toggle::TOGGLE_H,
            ),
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
            pawnio_row: Rect::new(l.left, updates.bottom() - pawnio_h, width, pawnio_h),
            pawnio_detail_w,
            view,
            max_scroll: (about.bottom() + 16.0 - view.bottom()).max(0.0),
            ..Self::default()
        };
        if pawnio_button_w > 0.0 {
            let row = out.pawnio_row;
            out.pawnio_install = Rect::new(right - pawnio_button_w, row.y + (row.h - button::HEIGHT) / 2.0, pawnio_button_w, button::HEIGHT);
        }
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
        let dy = -state.scroll.clamp(0.0, out.max_scroll);
        out.shifted(dy)
    }

    /// Every card and control moved down by `dy` (up when negative): the page's scroll.
    fn shifted(mut self, dy: f32) -> Self {
        let rects = [
            &mut self.appearance, &mut self.engine, &mut self.updates, &mut self.configuration, &mut self.about,
            &mut self.seconds, &mut self.set_signin, &mut self.start_engine, &mut self.automatic, &mut self.check, &mut self.install, &mut self.pawnio_row,
            &mut self.pawnio_install, &mut self.import,
        ];
        for r in rects.into_iter().chain(self.choices.iter_mut()).chain(self.links.iter_mut()).chain(self.signin.iter_mut()) {
            r.y += dy;
        }
        self
    }

    /// Whether `r` lies wholly in the scrolled part of the page, so it can be used.
    pub(super) fn shows(&self, r: Rect) -> bool {
        r.y >= self.view.y && r.bottom() <= self.view.bottom()
    }

    pub(super) fn rect(&self, t: T) -> Option<Rect> {
        Some(match t {
            T::Backdrop(choice) => self.choices[2 - choice.index()],
            T::StartEngineOnOpen => self.start_engine,
            T::SignIn(i) => self.signin[i],
            T::SignInSeconds => self.seconds,
            T::SetSignIn => self.set_signin,
            T::AutoUpdates => self.automatic,
            T::CheckUpdates => self.check,
            T::InstallUpdate => self.install,
            T::InstallPawnIo => self.pawnio_install,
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

pub(super) fn draw(app: &mut FanApp, p: &mut Painter, l: &Layout, focused: bool, caret_on: bool) {
    let pal = &app.pal;
    let a = &l.window_settings;
    let state = &app.settings;
    ui::heading(p, pal, l.left, l.head.y + 28.0, "Settings", "", l.right);
    // The cards scroll under the heading when the window is too short for all of them.
    let page_clip = p.clip(a.view);
    for (r, title) in [
        (a.appearance, "Appearance"),
        (a.engine, "Engine"),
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

    let engine_text_w = a.start_engine.x - x - 12.0;
    p.text(Face::Ui, 13.0, x, a.start_engine.cy() - 7.0, ENGINE_TITLE, pal.text, engine_text_w);
    p.text(Face::Ui, 12.0, x, a.start_engine.cy() + 12.0, ENGINE_HELP, pal.muted, engine_text_w);
    let Look { hovered, pressed, focused: toggle_focused, disabled, .. } = app.button_look(T::StartEngineOnOpen, l, focused);
    toggle::draw_toggle(
        p,
        pal,
        a.start_engine,
        &toggle::Toggle::new(state.prefs.start_engine_on_open),
        toggle::Look { hovered, pressed, focused: toggle_focused, disabled },
    );

    let label_y = a.engine.y + 108.0;
    p.text(Face::Ui, 13.0, x, label_y, "Start at sign-in", pal.text, 125.0);
    let status = signin_status(state);
    let color = if state.signin_failed { pal.danger } else { pal.muted };
    p.text(Face::Ui, 12.0, x + 130.0, label_y, &status, color, width - 130.0);
    for (i, (mode, label)) in PRESETS.iter().enumerate() {
        let kind = if state.signin == Some(*mode) { Kind::Primary } else { Kind::Secondary };
        button::draw(p, pal, a.signin[i], label, kind, app.button_look(T::SignIn(i), l, focused));
    }
    let custom = state.signin.is_some_and(|mode| !PRESETS.iter().any(|p| p.0 == mode));
    p.text(Face::Ui, 12.0, a.seconds.x - 54.0, a.seconds.cy() + 4.0, "Custom", pal.text, 60.0);
    button::draw(p, pal, a.set_signin, "Set (s)", if custom { Kind::Primary } else { Kind::Secondary },
        app.button_look(T::SetSignIn, l, focused));
    let hint = if state.signin.is_none() && !state.signin_busy && !state.demo {
        "Cannot read the installed task. Reopen Settings to retry."
    } else {
        "Custom delay: 1–3600 seconds. Changes require administrator approval."
    };
    p.text(Face::Ui, 12.0, x, a.engine.bottom() - 12.0, hint, pal.muted, width);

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
            "mdfan and PawnIO every 24 hours. The tray checks for mdfan too.",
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
    let status_bottom = if a.pawnio_row.h > 0.0 { a.pawnio_row.y } else { a.updates.bottom() };
    let status_clip = p.clip(Rect::new(x, status_y, width, (status_bottom - status_y - 4.0).max(0.0)));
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
    if let Some(lines) = pawnio_lines(state) {
        let row = a.pawnio_row;
        ui::divider(p, pal, x, row.y, width);
        p.text(Face::Ui, 13.0, x, row.y + PAWNIO_TITLE, &lines.title, pal.text, a.pawnio_detail_w);
        p.paragraph_wrapped(
            Face::Ui,
            PAWNIO_DETAIL_SIZE,
            x,
            row.y + PAWNIO_DETAIL,
            a.pawnio_detail_w,
            &lines.detail,
            if lines.error { pal.danger } else { pal.muted },
            Wrap::Words,
        );
        if let Some(label) = &lines.button {
            button::draw(p, pal, a.pawnio_install, label, Kind::Primary, app.button_look(T::InstallPawnIo, l, focused));
        }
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
    app.draw_number(p, T::SignInSeconds, a.seconds, caret_on, focused, !app.enabled(T::SignInSeconds, l));
    p.restore(page_clip);
}

impl FanApp {
    pub(super) fn query_signin(&mut self, cx: &mut Cx<'_, Message>, change: Option<SignIn>) {
        self.settings.signin_refresh = false;
        if self.settings.demo || self.settings.signin_busy
            || (change.is_some() && change == self.settings.signin) { return; }
        self.settings.signin_busy = true;
        let proxy = cx.proxy();
        if std::thread::Builder::new().name("mdfan-signin".into()).spawn(move || {
            let failed = change.is_some_and(|mode| write_signin(mode).is_err());
            let actual = signin::read().ok().flatten();
            proxy.send(Message::SignIn(actual, failed || (change.is_some() && actual != change)));
        }).is_err() {
            self.signin_finished(None, change.is_some());
        }
        cx.request_redraw_all();
    }

    pub(super) fn signin_finished(&mut self, actual: Option<SignIn>, failed: bool) {
        self.settings.signin_refresh = false;
        self.settings.signin_busy = false;
        self.settings.signin = actual;
        self.settings.signin_failed = failed;
        if let Some(SignIn::After(s @ 1..)) = actual {
            self.store_number(T::SignInSeconds, s.into());
            self.nums[T::SignInSeconds.num_slot().unwrap()].nf.set_value(s.into());
        }
    }

    pub(super) fn apply_backdrop(&self, cx: &mut Cx<'_, Message>) {
        cx.set_backdrop(
            tokens::allowed_backdrop(self.settings.prefs.backdrop, self.high_contrast),
            &self.pal,
        );
    }

    pub(super) fn settings_enabled(&self, t: T) -> bool {
        match t {
            T::InstallUpdate => self.pending.is_empty() && self.wizard.is_none() && self.settings.can_update()
                && !self.settings.busy && !self.settings.pawnio_busy && !self.settings.signin_busy,
            T::CheckUpdates => self.settings.can_update() && !self.settings.busy && !self.settings.pawnio_busy,
            T::InstallPawnIo => self.pending.is_empty() && self.wizard.is_none() && !self.settings.demo
                && !self.settings.busy && !self.settings.pawnio_busy && !self.settings.signin_busy
                && self.settings.pawnio.as_ref().and_then(pawnio::Check::offer).is_some(),
            T::AutoUpdates => self.settings.can_update(),
            T::SignIn(_) | T::SignInSeconds | T::SetSignIn => !self.settings.demo
                && !self.settings.busy && !self.settings.signin_busy && self.settings.signin.is_some()
                && self.settings.pawnio_installing.is_none(),
            T::StartEngineOnOpen => !self.settings.demo,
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

    /// Returns whether this start may check for updates, so not when it shows an update result.
    pub(super) fn check_updates_at_start(&mut self, cx: &mut Cx<'_, Message>) -> bool {
        self.refresh_hub();
        if self.settings.demo {
            return false;
        }
        cx.timer_at(CHECK_TIMER, cx.now() + CHECK_POLL);
        let records = StartRecords {
            update: update::failed_update(),
            relaunch: update::failed_relaunch(),
            pawnio: pawnio::last_report(),
        };
        let may_check = self.show_record_at_start(records);
        if may_check {
            self.automatic_check(cx);
        }
        may_check
    }

    /// Shows the first result record no window showed yet, each one once. Returns whether the
    /// automatic check may run now (not when this start shows an update result).
    pub(super) fn show_record_at_start(&mut self, records: StartRecords) -> bool {
        if let Some((fingerprint, failed)) = records.update
            && self.claim_record(&fingerprint, window_settings::Preferences::claim_update_failure)
        {
            // Reported by the elevated waiter after the window closed for the update: open on
            // Settings once so the result is the first thing shown. Later starts check for
            // updates as usual.
            self.settings.result_at_start = true;
            self.show_update_failure(failed);
            return false;
        }
        if let Some((fingerprint, message)) = records.relaunch
            && self.claim_record(&fingerprint, window_settings::Preferences::claim_relaunch_failure)
        {
            // The update worked, but Setup could not reopen the window: said once, as a note.
            // The engine was started by Setup, so this does not hold back starting it.
            self.settings.status = message;
            self.settings.error = false;
            self.go_to_page(super::Page::Settings);
            return false;
        }
        if let Some((fingerprint, report)) = records.pawnio
            && report.worth_showing_at_start()
            && self.claim_record(&fingerprint, window_settings::Preferences::claim_pawnio_report)
        {
            // A failed PawnIO install, or one that needs a restart, that no window showed yet.
            self.settings.result_at_start = true;
            self.settings.pawnio_note = Some((report.message, !report.ok));
            self.go_to_page(super::Page::Settings);
        }
        true
    }

    /// Checks mdfan (unless Hub manages it) and PawnIO when the automatic check is on and 24
    /// hours have passed since the last one: at startup, then from the hourly timer.
    pub(super) fn automatic_check(&mut self, cx: &mut Cx<'_, Message>) {
        if self.settings.demo || self.settings.busy || self.settings.pawnio_busy {
            return;
        }
        self.refresh_hub();
        let Some(path) = &self.settings.path else { return };
        let now = updater::unix_now();
        // Also when the tray's check found a version this window does not offer yet.
        let look = self.settings.can_update() && self.settings.offer.is_none() && !self.settings.looked;
        let current = mdshared_app::update::Version::parse(env!("CARGO_PKG_VERSION")).ok();
        let due = |prefs: &mut window_settings::Preferences| {
            prefs.claim_automatic_check(now) || look && current.is_some_and(|current| prefs.update_waiting(&current))
        };
        match window_settings::edit(path, due) {
            Ok(true) => {
                self.settings.looked = true;
                self.begin_checks(cx);
            }
            Ok(false) => {}
            Err(err) => self.settings.save_error = Some(format!("Could not save window settings. {err}")),
        }
    }

    /// The tray's update notice or menu item: Settings, with the offer looked up if this window
    /// does not have it yet.
    pub(super) fn show_update(&mut self, cx: &mut Cx<'_, Message>) {
        self.go_to_page(super::Page::Settings);
        // Past Appearance and Engine, so Updates is in view; the layout limits it.
        self.settings.scroll = 124.0 + ENGINE_H;
        self.refresh_hub();
        if self.settings.can_update() && self.settings.offer.is_none() && !self.settings.busy && !self.settings.pawnio_busy {
            self.begin_checks(cx);
        }
        cx.request_redraw_all();
    }

    /// Shows a failed standalone update on Settings, switching pages the normal way so the
    /// navigation, focus and per-page state follow.
    fn show_update_failure(&mut self, message: String) {
        self.settings.status = message;
        self.settings.error = true;
        self.go_to_page(super::Page::Settings);
    }

    /// Whether this result record has not been shown yet; it is marked as shown. If the
    /// preferences cannot record that, it is shown (and the save error reported).
    fn claim_record(&mut self, fingerprint: &str, claim: fn(&mut window_settings::Preferences, &str) -> bool) -> bool {
        let Some(path) = &self.settings.path else { return true };
        match window_settings::edit(path, |prefs| claim(prefs, fingerprint)) {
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
            T::SignIn(i) => {
                if self.settings.signin != Some(PRESETS[i].0) {
                    self.query_signin(cx, Some(PRESETS[i].0));
                }
            }
            T::SetSignIn => {
                self.apply_number_target(T::SignInSeconds);
                self.query_signin(cx, Some(SignIn::After(self.settings.seconds.max(1))));
            }
            T::StartEngineOnOpen => {
                let next = !self.settings.prefs.start_engine_on_open;
                self.settings.prefs.start_engine_on_open = next;
                self.save_window_settings(|prefs| prefs.start_engine_on_open = next);
            }
            T::AutoUpdates => {
                let next = !self.settings.prefs.automatic_updates;
                self.settings.prefs.automatic_updates = next;
                self.save_window_settings(|prefs| prefs.automatic_updates = next);
            }
            T::CheckUpdates => {
                self.settings.offer = None;
                self.settings.pawnio_note = None;
                self.begin_checks(cx);
            }
            T::InstallPawnIo => {
                self.commit_numbers(|_| true);
                if self.pending.is_empty() && self.wizard.is_none()
                    && let Some(version) = self.settings.pawnio.as_ref().and_then(pawnio::Check::offer)
                {
                    self.begin_pawnio_install(cx, version);
                }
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

    /// Checks for an mdfan release (unless Hub manages mdfan's updates) and a PawnIO release,
    /// in that order, on a thread of their own.
    fn begin_checks(&mut self, cx: &mut Cx<'_, Message>) {
        let mdfan = self.settings.can_update();
        if mdfan {
            self.settings.busy = true;
            self.settings.status = "Checking for updates…".to_owned();
            self.settings.error = false;
        }
        self.settings.pawnio_busy = true;
        let proxy = cx.proxy();
        if let Err(err) = std::thread::Builder::new().name("mdfan-update".into()).spawn(move || {
            if mdfan {
                proxy.send(Message::Update(update::check()));
            }
            proxy.send(Message::PawnIo(pawnio::check()));
        }) {
            self.settings.busy = false;
            self.settings.pawnio_busy = false;
            self.settings.error = true;
            self.settings.status = format!("Could not start the update task. {err}");
        }
        cx.request_redraw_all();
    }

    /// Hands "install PawnIO" to the elevated helper and waits for it on another thread. The
    /// helper decides the release and does every check itself.
    fn begin_pawnio_install(&mut self, cx: &mut Cx<'_, Message>, version: pawnio::Version) {
        match pawnio::launch() {
            Ok(launched) => {
                self.settings.pawnio_busy = true;
                self.settings.pawnio_installing = Some(version);
                self.settings.pawnio_note = None;
                let proxy = cx.proxy();
                let waiter = std::thread::Builder::new().name("mdfan-pawnio".into())
                    .spawn(move || proxy.send(Message::PawnIo(pawnio::wait(launched))));
                if let Err(err) = waiter {
                    self.settings.pawnio_busy = false;
                    self.settings.pawnio_installing = None;
                    self.settings.pawnio_note = Some((format!("The PawnIO install started, but mdfan cannot wait for it. {err}"), true));
                }
            }
            Err(err) => self.settings.pawnio_note = Some((err, true)),
        }
        cx.request_redraw_all();
    }

    pub(super) fn pawnio_finished(&mut self, cx: &mut Cx<'_, Message>, event: pawnio::Event) {
        self.settings.pawnio_busy = false;
        match event {
            pawnio::Event::Checked(check) => self.settings.pawnio = Some(check),
            pawnio::Event::Installed(result) => {
                self.settings.pawnio_installing = None;
                self.settings.pawnio_note = Some(match result {
                    Ok(report) => {
                        // Shown here: the next start need not show it again.
                        if let Some((fingerprint, _)) = pawnio::last_report() {
                            self.claim_record(&fingerprint, window_settings::Preferences::claim_pawnio_report);
                        }
                        (report.message, !report.ok)
                    }
                    Err(err) => (err, true),
                });
                if let Some(check) = &mut self.settings.pawnio {
                    check.installed = pawnio::installed();
                }
            }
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
    pub fn show_signin_for_test(&mut self) {
        self.signin_finished(Some(SignIn::After(0)), false);
    }

    /// What `check_updates_at_start` shows when `update-result.txt` holds `record`.
    pub fn show_update_record_for_test(&mut self, record: &str) {
        self.show_update_failure(update::failed_update_for_test(record).expect("a failed-update record"));
    }

    /// Settings after a PawnIO check found `installed` (`None`: missing) and `release`.
    pub fn show_pawnio_for_test(&mut self, installed: Option<&str>, release: &str) {
        let installed = installed.map_or(Installed::Missing, |v| Installed::Version(pawnio::Version::parse(v).unwrap()));
        self.settings.pawnio = Some(pawnio::Check { installed, release: Ok(pawnio::Release::for_test(release)) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo::DemoStatus;
    use fanctl_core::config::Config;

    #[test]
    fn signin_readback_is_independent_of_window_open_and_configuration_edits() {
        let mut app = live_app();
        let open = app.settings.prefs.start_engine_on_open;
        assert!(!app.settings_enabled(T::SetSignIn));
        app.signin_finished(Some(SignIn::After(73)), false);
        assert_eq!(app.settings.seconds, 73);
        assert!(app.settings_enabled(T::SetSignIn));
        app.store_number(T::SignInSeconds, 81.);
        assert_eq!(signin_status(&app.settings), "After 73 s");
        assert!(app.pending.is_empty());
        app.settings.busy = true;
        assert!(!app.settings_enabled(T::SetSignIn));
        app.settings.busy = false;
        app.settings.signin_refresh = true;
        app.signin_finished(Some(SignIn::Off), true);
        assert!(!app.settings.signin_refresh);
        assert!(signin_status(&app.settings).ends_with("Off"));
        assert_eq!(app.settings.prefs.start_engine_on_open, open);
        app.settings.demo = true;
        assert!(!app.settings_enabled(T::SignIn(1)));
        assert!(!app.settings_enabled(T::SetSignIn));
    }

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

    fn live_app() -> FanApp {
        let config = Config::example();
        let mut app = FanApp::new(config.clone(), false, None, Box::new(DemoStatus::new(config)), None);
        app.settings.demo = false;
        app.settings.managed = false;
        app
    }

    #[test]
    fn a_failed_update_and_a_failed_reopen_are_each_shown_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("window.toml");
        let update = "The update to mdfan 9.9.9 failed: Setup exited with code 1.";
        let reopen = "mdfan 9.9.9 was installed, but the window could not be reopened after the update.";
        // Consecutive window starts with both records still beside the programs.
        let shown: Vec<_> = (0..4)
            .map(|_| {
                let mut app = live_app();
                app.settings.path = Some(path.clone());
                let check = app.show_record_at_start(StartRecords {
                    update: Some(("a1".into(), update.into())),
                    relaunch: Some(("b2".into(), reopen.into())),
                    pawnio: None,
                });
                (app.settings.status.clone(), check)
            })
            .collect();
        assert_eq!(
            shown,
            [(update.to_owned(), false), (reopen.to_owned(), false), (String::new(), true), (String::new(), true)]
        );
    }

    #[test]
    fn the_pawnio_row_offers_only_a_newer_release() {
        let mut app = live_app();
        assert_eq!(pawnio_lines(&app.settings), None, "nothing before the first check");
        app.show_pawnio_for_test(Some("2.2.0.0"), "2.3.0");
        let lines = pawnio_lines(&app.settings).unwrap();
        assert_eq!(lines.title, "PawnIO driver 2.2.0");
        assert_eq!(lines.detail, "PawnIO 2.3.0 is available.");
        assert_eq!(lines.button.as_deref(), Some("Install PawnIO 2.3.0"));
        assert!(app.settings_enabled(T::InstallPawnIo));
        app.show_pawnio_for_test(Some("2.3.0"), "2.3.0");
        let lines = pawnio_lines(&app.settings).unwrap();
        assert_eq!((lines.detail.as_str(), lines.button), ("Up to date.", None));
        assert!(!app.settings_enabled(T::InstallPawnIo));
        app.show_pawnio_for_test(None, "2.3.0");
        let lines = pawnio_lines(&app.settings).unwrap();
        assert_eq!(lines.title, "PawnIO driver is not installed");
        assert!(lines.error && lines.button.is_some(), "{lines:?}");
        app.show_pawnio_for_test(Some("2.0.0"), "2.3.0");
        assert!(pawnio_lines(&app.settings).unwrap().button.is_none(), "too old to upgrade in place");
        app.settings.pawnio = Some(pawnio::Check { installed: Installed::Unreadable, release: Ok(pawnio::Release::for_test("2.3.0")) });
        assert!(pawnio_lines(&app.settings).unwrap().button.is_none(), "unreadable installed version");
        app.settings.pawnio = Some(pawnio::Check { installed: Installed::Missing, release: Err("offline".into()) });
        let lines = pawnio_lines(&app.settings).unwrap();
        assert!(lines.error && lines.detail == "offline" && lines.button.is_none(), "{lines:?}");
    }

    #[test]
    fn hub_leaves_the_pawnio_offer_and_demo_hides_it() {
        let mut app = live_app();
        app.show_pawnio_for_test(Some("2.2.0"), "2.3.0");
        app.settings.managed = true;
        assert!(!app.settings_enabled(T::CheckUpdates) && !app.settings_enabled(T::InstallUpdate));
        assert!(app.settings_enabled(T::InstallPawnIo));
        assert!(pawnio_lines(&app.settings).unwrap().button.is_some());
        app.settings.demo = true;
        assert_eq!(pawnio_lines(&app.settings), None);
        assert!(!app.settings_enabled(T::InstallPawnIo));
    }

    #[test]
    fn a_pawnio_install_is_refused_with_pending_edits_or_other_update_work() {
        let mut app = live_app();
        app.show_pawnio_for_test(Some("2.2.0"), "2.3.0");
        app.edit.poll_interval_ms = 3500;
        app.after_edit();
        assert!(!app.settings_enabled(T::InstallPawnIo));
        app.do_revert();
        assert!(app.settings_enabled(T::InstallPawnIo));
        app.settings.busy = true;
        assert!(!app.settings_enabled(T::InstallPawnIo));
        app.settings.busy = false;
        app.settings.pawnio_busy = true;
        app.settings.pawnio_installing = Some(pawnio::Version::parse("2.3.0").unwrap());
        assert!(!app.settings_enabled(T::InstallPawnIo) && !app.settings_enabled(T::InstallUpdate) && !app.settings_enabled(T::CheckUpdates));
        let lines = pawnio_lines(&app.settings).unwrap();
        assert!(lines.detail.starts_with("Installing PawnIO 2.3.0") && lines.button.is_none(), "{lines:?}");
    }

    #[test]
    fn the_pawnio_row_fits_inside_the_updates_card() {
        use crate::logic::{H, MIN_H, MIN_W, W};
        use mdshared_text::Bitmap;
        let mut app = live_app();
        app.show_pawnio_for_test(Some("2.2.0"), "2.3.0");
        app.go_to_page(super::super::Page::Settings);
        app.settings.pawnio_note = Some(("The PawnIO installer failed with code 1603. PawnIO 2.2.0 is still installed. The engine did not start again: start it from Overview, and see the engine log.".into(), true));
        for (w, h) in [(MIN_W, MIN_H), (W, H)] {
            let mut bmp = Bitmap::new(w as u32, h as u32);
            let mut gfx = mdshared_ui::gfx::Gfx::new();
            let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
            let l = Layout::compute(&mut p, &app, w, h);
            let a = &l.window_settings;
            assert!(a.pawnio_row.y >= a.updates.y + STATUS_TOP && a.pawnio_row.bottom() <= a.updates.bottom() + 0.5, "{w}x{h}");
            let detail = p.paragraph_height(Face::Ui, PAWNIO_DETAIL_SIZE, a.pawnio_detail_w, &app.settings.pawnio_note.as_ref().unwrap().0);
            assert!(a.pawnio_row.y + PAWNIO_DETAIL + detail <= a.updates.bottom() - 4.0, "{w}x{h}: detail cut off");
            assert!(a.pawnio_install.right() <= a.updates.right() - 15.0 && a.pawnio_install.y > a.pawnio_row.y, "{w}x{h}");
            assert!(a.pawnio_install.x > a.updates.x + 16.0 + a.pawnio_detail_w, "{w}x{h}: button overlaps the text");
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
