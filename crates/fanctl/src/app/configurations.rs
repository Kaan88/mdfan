//! Configuration picker and management page, opened from the top of the rail.

use std::io;

use fanctl_core::config::Config;
use fanctl_core::configurations::{Configurations, Name};
use mdshared_ui::controls::button::{self, Kind};
use mdshared_ui::dropdown::{Dropdown, draw_dropdown};
use mdshared_ui::gfx::{Face, Painter, Rect};

use super::question::Leave;
use super::{FanApp, Layout, Page, T, icon, ui};

mod tune_fans;
pub use tune_fans::FansAction;
mod tuning;
pub use tuning::TuneAction;
pub(super) use tuning::{DELAY, EVERY, HOLD_TIMER, SAVE_AFTER, SAVE_TIMER};

pub(super) const RAIL_ID: u32 = Page::ALL.len() as u32;

/// Whether Configurations offers AI tuning. Hidden for now: this button is its only way in.
const SHOW_AI_TUNING: bool = false;

#[derive(Clone)]
enum Form {
    New,
    Rename(Name),
    Delete(Name),
    Switch(Name),
}

impl Form {
    fn title(&self) -> String {
        match self {
            Self::New => "New configuration".into(),
            Self::Rename(name) => format!("Rename {name}"),
            Self::Delete(name) => format!("Delete {name}?"),
            Self::Switch(name) => format!("Switch to {name}?"),
        }
    }

    fn needs_name(&self) -> bool {
        matches!(self, Self::New | Self::Rename(_))
    }

    fn confirm(&self) -> &'static str {
        match self {
            Self::New => "Create copy",
            Self::Rename(_) => "Rename",
            Self::Delete(_) => "Delete",
            Self::Switch(_) => "Apply and switch",
        }
    }
}

pub(super) struct Manager {
    bytes: Option<Vec<u8>>,
    pub(super) revision: u32,
    store: Option<Configurations>,
    pub(super) current: Name,
    names: Vec<Name>,
    open: bool,
    form: Option<Form>,
    error: Option<String>,
    selector_error: Option<String>,
    external: Option<Name>,
    tuning: tuning::Session,
    fans: tune_fans::TuneFans,
}

#[derive(Clone, Debug, Default)]
pub(super) struct ConfigLayout {
    body: Rect,
    controls: Vec<(T, Rect)>,
    /// The part of Tune fans' results that scrolls, and how far. No width when it is not shown.
    pub(super) scroll_view: Rect,
    pub(super) scroll_max: f32,
}

impl ConfigLayout {
    pub fn new(p: &mut Painter, layout: &Layout, app: &FanApp) -> Self {
        let manager = app.configurations.as_ref().unwrap();
        let body = Rect::new(layout.left, layout.head.bottom(), layout.width, 336.0);
        let mut view = Self {
            body,
            ..Self::default()
        };
        let x = body.x + 20.0;
        let y = body.y;
        let row = y + 284.0;
        let w = (body.w - 40.0).min(420.0);
        if manager.tuning.open {
            tuning::layout(&mut view, app);
            return view;
        }
        if manager.fans.open {
            tune_fans::layout(&mut view, p, layout, app);
            return view;
        }
        if let Some(form) = &manager.form {
            if form.needs_name() {
                view.set(T::ConfigName, Rect::new(x, y + 127.0, w, 32.0));
            }
            view.set(T::ConfigCancel, Rect::new(x, row, 88.0, 32.0));
            if matches!(form, Form::Switch(_)) {
                view.set(T::ConfigDiscard, Rect::new(x + 100.0, row, 142.0, 32.0));
            }
            view.set(T::ConfigConfirm, Rect::new(body.right() - 166.0, row, 146.0, 32.0));
        } else {
            view.set(T::ConfigList, Rect::new(x, y + 84.0, w, 32.0));
            for (target, offset, width) in [
                (T::ConfigSwitch, 0.0, 88.0),
                (T::ConfigNew, 100.0, 76.0),
                (T::ConfigRename, 188.0, 88.0),
                (T::ConfigDelete, 288.0, 82.0),
            ] {
                view.set(target, Rect::new(x + offset, y + 130.0, width, 32.0));
            }
            view.set(T::ConfigCancel, Rect::new(x, row, 88.0, 32.0));
            if SHOW_AI_TUNING {
                view.set(T::Tune(TuneAction::Open), Rect::new(x + 100.0, row, 100.0, 32.0));
            }
            view.set(T::TuneFans(FansAction::Open), Rect::new(body.right() - 122.0, row, 102.0, 32.0));
        }
        view
    }

    fn set(&mut self, target: T, rect: Rect) {
        self.controls.push((target, rect));
    }

    pub fn targets(&self) -> impl Iterator<Item = T> + '_ {
        self.controls.iter().map(|&(target, _)| target)
    }

    pub fn rect_of(&self, target: T) -> Rect {
        self.controls.iter().find(|(t, _)| *t == target).map(|&(_, r)| r).unwrap_or_default()
    }
}

impl FanApp {
    #[cfg(test)]
    pub fn with_configurations(self, store: Option<Configurations>, current: Name) -> Self {
        let bytes = store.as_ref().and_then(|s| s.contents(&current).ok());
        self.with_snapshot(store, current, bytes)
    }

    pub fn with_snapshot(mut self, store: Option<Configurations>, current: Name, bytes: Option<Vec<u8>>) -> Self {
        let revision = bytes.as_deref().and_then(|b| fanctl_core::configurations::parse_config(b, self.description()).ok()).map_or(0, |c| c.revision());
        self.measure.root = store.as_ref().map(|store| store.root().to_path_buf());
        self.configurations = Some(Manager {
            revision, bytes,
            store,
            current,
            names: Vec::new(),
            open: false,
            form: None,
            error: None,
            selector_error: None,
            external: None,
            tuning: tuning::Session::default(),
            fans: tune_fans::TuneFans::default(),
        });
        self.sync_rail();
        self
    }

    pub(super) fn configurations_open(&self) -> bool {
        self.configurations.as_ref().is_some_and(|manager| manager.open)
    }

    pub(super) fn widget_on_page(&self, target: T) -> bool {
        if self.configurations_open() {
            matches!(target, T::ConfigList | T::ConfigName)
        } else {
            target.page() == Some(self.page)
        }
    }

    pub(super) fn choose_rail(&mut self, id: u32) {
        if id == RAIL_ID && self.configurations.is_some() {
            self.commit_numbers(|_| true);
            self.wizard = None;
            self.dds[T::SetupProfile.dd_slot().unwrap()].close();
            self.configurations.as_mut().unwrap().open = true;
            self.refresh_configuration_names(None);
            self.rail.set_selected(RAIL_ID);
        } else if let Some(&page) = Page::ALL.get(id as usize)
            && !self.ask_to_leave(Leave::Page(page))
        {
            self.go_to_page(page);
        }
    }

    pub(super) fn close_configurations(&mut self) {
        self.save_tuning();
        if let Some(manager) = self.configurations.as_mut().filter(|manager| manager.open) {
            manager.open = false;
            manager.tuning.close();
            manager.fans.close();
            manager.form = None;
            manager.error = None;
            self.dds[T::ConfigList.dd_slot().unwrap()].close();
            self.rail.set_selected(self.page.index() as u32);
        }
    }

    fn refresh_configuration_names(&mut self, prefer: Option<&Name>) {
        let manager = self.configurations.as_mut().unwrap();
        if let Some(store) = &manager.store {
            match store.list() {
                Ok(names) => manager.names = names,
                Err(error) => manager.error = Some(format!("Could not list configurations: {error}")),
            }
        }
        let prefer = prefer.or(manager.external.as_ref()).unwrap_or(&manager.current);
        let selected = manager.names.iter().position(|n| n == prefer).unwrap_or(0);
        let active = manager.external.as_ref().unwrap_or(&manager.current);
        let options = manager
            .names
            .iter()
            .enumerate()
            .map(|(index, name)| {
                let mark = if name == active { " · active" } else { "" };
                (index, format!("{name}{mark}"))
            })
            .collect::<Vec<_>>();
        self.dds[T::ConfigList.dd_slot().unwrap()] = Dropdown::new(options, selected);
    }

    fn picked_configuration(&self) -> Option<&Name> {
        let index = *self.dds[T::ConfigList.dd_slot().unwrap()].selected_value()?;
        self.configurations.as_ref()?.names.get(index)
    }

    pub(super) fn configuration_action_enabled(&self, target: T) -> bool {
        let Some(manager) = &self.configurations else {
            return false;
        };
        if manager.store.is_none() {
            return false;
        }
        let selected = self.picked_configuration();
        match target {
            T::ConfigSwitch => selected.is_some_and(|name| {
                *name != manager.current
                    || manager.external.is_some()
                    || manager.selector_error.is_some()
                    || self.load_error.is_some()
            }),
            T::ConfigDelete => {
                selected.is_some_and(|name| *name != manager.current && manager.external.as_ref() != Some(name))
            }
            T::ConfigRename => selected.is_some(),
            _ => true,
        }
    }

    /// Why Switch or Delete is disabled for the selected configuration.
    fn configuration_reason(&self) -> Option<String> {
        let manager = self.configurations.as_ref()?;
        if manager.store.is_none() {
            return Some("The configuration folder is unavailable, so nothing can be changed here.".into());
        }
        let Some(name) = self.picked_configuration() else {
            return Some("No saved configurations were found.".into());
        };
        let switch = self.configuration_action_enabled(T::ConfigSwitch);
        if self.configuration_action_enabled(T::ConfigDelete) {
            return None; // Switch is then available too
        }
        Some(if !switch {
            format!("{name} is already active. Select another configuration to switch or delete.")
        } else if manager.external.as_ref().is_some_and(|active| active != name) {
            format!("{name} is open in this window, so it cannot be deleted.")
        } else {
            format!("{name} is active, so it cannot be deleted.")
        })
    }

    /// Back from AI tuning, or from one of its views.
    pub(super) fn leave_tuning(&mut self) {
        self.save_tuning();
        if let Some(manager) = &mut self.configurations {
            manager.tuning.back();
        }
    }

    pub(super) fn configuration_action(&mut self, target: T) {
        let selected = self.picked_configuration().cloned();
        let Some(manager) = self.configurations.as_mut() else {
            return;
        };
        manager.error = None;
        if let T::Tune(action) = target {
            self.tune_action(action);
            return;
        }
        if let T::TuneFans(action) = target {
            self.tune_fans_action(action);
            return;
        }
        if target == T::ConfigCancel {
            if manager.fans.open {
                if !self.ask_to_leave(Leave::Back) {
                    self.leave_tune_fans();
                }
                return;
            }
            if manager.tuning.open {
                if !self.ask_to_leave(Leave::Back) {
                    self.leave_tuning();
                }
                return;
            }
            if manager.form.take().is_none() {
                self.close_configurations();
            } else {
                self.refresh_configuration_names(selected.as_ref()); // the active one may have changed
            }
            return;
        }
        let form = match (target, selected) {
            (T::ConfigNew, _) => Form::New,
            (T::ConfigRename, Some(name)) => Form::Rename(name),
            (T::ConfigDelete, Some(name)) => Form::Delete(name),
            (T::ConfigSwitch, Some(name)) if self.pending.is_empty() => {
                self.switch_configuration(name, false);
                return;
            }
            (T::ConfigSwitch, Some(name)) => Form::Switch(name),
            (T::ConfigConfirm | T::ConfigDiscard, _) => {
                if let Some(form) = manager.form.clone() {
                    self.confirm_configuration(form, target == T::ConfigDiscard);
                }
                return;
            }
            _ => return,
        };
        if form.needs_name() {
            let text = match &form {
                Form::Rename(name) => name.as_str(),
                _ => "",
            };
            self.texts[T::ConfigName.text_slot().unwrap()]
                .field
                .field_mut()
                .set_text(text);
        }
        manager.form = Some(form);
    }

    fn confirm_configuration(&mut self, form: Form, discard: bool) {
        if let Form::Switch(name) = form {
            self.switch_configuration(name, !discard);
            return;
        }
        let manager = self.configurations.as_mut().unwrap();
        let Some(store) = &manager.store else { return };
        let name = || Name::parse(self.texts[T::ConfigName.text_slot().unwrap()].field.text());
        let result = match form {
            Form::New => name().and_then(|name| store.create(&name, &self.saved).map(|()| Some(name))),
            Form::Rename(old) => name().and_then(|name| {
                store.rename(&old, &name)?;
                if manager.current == old {
                    manager.current = name.clone();
                }
                Ok(Some(name))
            }),
            Form::Delete(name) if manager.current != name => store.delete(&name).map(|()| None),
            Form::Delete(_) => Err(io::Error::other("The active configuration cannot be deleted.")),
            Form::Switch(_) => unreachable!(),
        };
        match result {
            Ok(prefer) => {
                manager.form = None;
                self.refresh_configuration_names(prefer.as_ref());
            }
            Err(error) => manager.error = Some(error.to_string()),
        }
    }

    fn switch_configuration(&mut self, name: Name, apply: bool) {
        let mut conflict = Vec::new();
        if apply && !self.pending.is_empty() {
            self.do_apply();
            if !self.pending.is_empty() {
                self.configurations.as_mut().unwrap().error = Some(self.errors.join(" "));
                return;
            }
            conflict = std::mem::take(&mut self.errors); // a notice from a successful Apply
        }
        let manager = self.configurations.as_ref().unwrap();
        let Some(store) = &manager.store else { return };
        match store.select_snapshot(&name, self.description()) {
            Ok((config, bytes)) => {
                self.install_configuration(name, config, bytes);
                self.errors = conflict;
            }
            Err(error) => {
                self.configurations.as_mut().unwrap().error = Some(format!("{name}.toml: {error}"));
                self.errors = conflict;
            }
        }
    }

    fn install_configuration(&mut self, name: Name, mut config: Config, bytes: Vec<u8>) {
        let manager = self.configurations.as_mut().unwrap();
        manager.current = name;
        manager.bytes = Some(bytes);
        manager.revision = config.revision();
        manager.form = None;
        manager.error = None;
        manager.external = None;
        manager.selector_error = None;
        config.channels = super::logic::expand_channels(config.channels, self.description());
        self.saved = config.clone();
        self.edit = config;
        self.fresh = false;
        self.load_error = None;
        self.errors.clear();
        self.wizard = None;
        self.cur_profile = 0;
        self.cur_sensor = None;
        self.sel_point = None;
        self.list_scroll = 0.0;
        self.fan_scroll = 0;
        self.overview_scroll = 0;
        self.response_memory = super::logic::ResponseMemory::default();
        self.sync_all();
        if self.configurations_open() {
            self.refresh_configuration_names(None);
        }
    }

    /// Returns a notice when another program changed the file during the save: its version
    /// is kept under a conflict name and the applied edits stay.
    pub(super) fn save_configuration(&mut self) -> io::Result<Option<String>> {
        let Some(manager) = &mut self.configurations else {
            return Ok(None);
        }; // demo edits stay in memory
        let store = manager
            .store
            .as_ref()
            .ok_or_else(|| io::Error::other("No %APPDATA% directory"))?;
        let saved = store.save_snapshot(&manager.current, &self.edit, self.load_error.is_some(), Some(manager.bytes.as_deref()))?;
        manager.bytes = Some(saved.bytes);
        manager.revision = self.edit.revision();
        Ok(saved.conflict.map(|file| {
            format!("Saved, but another program changed {}.toml meanwhile. Its version is kept as {file}.", manager.current)
        }))
    }

    pub(super) fn editing_configuration(&self) -> Option<&Name> {
        self.configurations.as_ref().map(|manager| &manager.current)
    }

    /// Refresh the editor's destination before turning an import review into pending edits.
    pub(super) fn prepare_import_configuration(&mut self) -> Result<(), String> {
        self.poll_configurations();
        if let Some(manager) = &self.configurations {
            let store = manager.store.as_ref().ok_or("Could not open the configuration folder.")?;
            let active = store.active().map_err(|error| format!("Could not read the active configuration. {error}"))?;
            if active != manager.current {
                if let Some(error) = &manager.selector_error {
                    return Err(format!("Could not load the active configuration. {error}"));
                }
                return Err(format!(
                    "The active configuration changed to {active}. Apply or discard the edits to {} before importing.",
                    manager.current
                ));
            }
        }
        Ok(())
    }

    /// The tray and external edits can change the selector while the window is open.
    /// Keep pending edits attached to their original file until the user resolves them.
    pub(super) fn poll_configurations(&mut self) -> bool {
        let Some(manager) = &self.configurations else {
            return false;
        };
        let Some(store) = manager.store.clone() else {
            return false;
        };
        let current = manager.current.clone();
        let selector = store.active();
        let mut external = None;
        let mut error = None;
        match selector {
            Ok(name) => {
                let bytes = store.contents(&name);
                if name == current && bytes.as_ref().ok() == manager.bytes.as_ref() && self.load_error.is_none() && manager.selector_error.is_none() { return false; }
                if self.wizard.is_none() {
                    self.commit_numbers(|_| true);
                }
                if self.pending.is_empty() && self.wizard.is_none() {
                    match bytes.and_then(|b| fanctl_core::configurations::parse_config(&b, self.description()).map(|c| (c,b))) {
                        Ok((config, bytes)) => {
                            self.install_configuration(name, config, bytes);
                            return true;
                        }
                        Err(e) => error = Some(format!("{name}.toml: {e}")),
                    }
                }
                if name != current {
                    external = Some(name);
                } else if !self.pending.is_empty() || self.wizard.is_some() {
                    error = Some(format!("{name}.toml changed on disk. Revert the draft to reload it."));
                }
            }
            Err(e) => error = Some(format!("active.txt: {e}")),
        }
        let manager = self.configurations.as_mut().unwrap();
        let changed = manager.external != external || manager.selector_error != error;
        manager.external = external;
        manager.selector_error = error;
        if changed && manager.open && manager.form.is_none() {
            self.refresh_configuration_names(None);
        }
        changed
    }

    pub(super) fn mark_pending_configuration(&self) {
        if self.configurations.is_none() {
            return;
        }
        let editing_number = self.focus.focused().and_then(T::num_slot).is_some_and(|slot| {
            let field = &self.nums[slot].nf;
            field
                .field()
                .text()
                .parse::<f64>()
                .is_ok_and(|typed| typed != field.value())
        });
        icon::set_config_pending(!self.pending.is_empty() || self.wizard.is_some() || editing_number);
    }
}

pub(super) fn draw(app: &mut FanApp, p: &mut Painter, layout: &Layout, caret: bool, focused: bool) {
    let pal = app.pal;
    let c = &layout.configurations;
    let manager = app.configurations.as_ref().unwrap();
    if manager.tuning.open {
        tuning::draw(app, p, layout, focused);
        return;
    }
    if manager.fans.open {
        tune_fans::draw(app, p, layout, focused);
        return;
    }
    let current = format!("Editing {}", manager.current);
    ui::heading(
        p,
        &pal,
        layout.left,
        layout.head.y + 28.0,
        "Configurations",
        &current,
        layout.right,
    );
    ui::card(p, &pal, c.body);
    let x = c.body.x + 20.0;
    let y = c.body.y;
    let width = c.body.w - 40.0;
    let note = if let Some(form) = &manager.form {
        p.text(Face::Semibold, 18.0, x, y + 32.0, &form.title(), pal.text, width);
        match form {
            Form::New => format!("Copy the saved settings from {}.", manager.current),
            Form::Rename(_) => "Use letters, numbers, spaces, hyphens or underscores.".into(),
            Form::Delete(_) => "This permanently deletes the saved configuration.".into(),
            Form::Switch(_) => format!(
                "Apply or discard the pending edits to {} before switching.",
                manager.current
            ),
        }
    } else if let Some(name) = &manager.external
        && manager.selector_error.is_none()
    {
        format!("The active selection changed to {name}. Apply or discard pending edits to follow it.")
    } else {
        "Choose a saved configuration to switch, rename or delete. New copies the current saved configuration.".into()
    };
    p.paragraph(
        Face::Ui,
        13.0,
        x,
        y + if manager.form.is_some() { 52.0 } else { 20.0 },
        width,
        &note,
        pal.muted,
    );
    let engine_error = match &app.view {
        super::EngineView::ConfigError(error) => Some(error.as_str()),
        _ => None,
    };
    if let Some(error) = manager
        .error
        .as_deref()
        .or(manager.selector_error.as_deref())
        .or(app.load_error.as_deref())
        .or(engine_error)
    {
        let clip = p.clip(Rect::new(x, y + 194.0, width, 80.0));
        p.paragraph(Face::Ui, 12.5, x, y + 197.0, width, error, pal.danger);
        p.restore(clip);
    }
    let confirm = manager.form.as_ref().map_or("", Form::confirm);
    let cancel = if manager.form.is_some() { "Cancel" } else { "Back" };
    if manager.form.is_none() {
        let list = c.rect_of(T::ConfigList);
        ui::caption(p, x, list.y - 10.0, "SAVED CONFIGURATIONS", pal.muted);
        if let Some(reason) = app.configuration_reason() {
            p.paragraph(Face::Ui, 12.5, x, y + 171.0, width, &reason, pal.muted);
        }
        let dd = &app.dds[T::ConfigList.dd_slot().unwrap()];
        draw_dropdown(
            p,
            &pal,
            list,
            dd,
            app.dropdown_look(T::ConfigList, list, focused, dd.options().is_empty()),
        );
    }
    let tune = c.rect_of(T::TuneFans(FansAction::Open));
    if tune.w > 0.0 && !SHOW_AI_TUNING {
        let text = "Measure the fans under load for new configurations:";
        let left = x + 100.0;
        let width = p.measure(Face::Ui, 12.5, text).min(tune.x - 12.0 - left);
        p.text(Face::Ui, 12.5, tune.x - 12.0 - width, tune.cy(), text, pal.muted, width);
    }
    let name = c.rect_of(T::ConfigName);
    if name.w > 0.0 {
        ui::caption(p, x, name.y - 10.0, "CONFIGURATION NAME", pal.muted);
        app.draw_text(p, T::ConfigName, name, caret, focused, false);
    }
    for (target, label, kind) in [
        (T::ConfigSwitch, "Switch", Kind::Primary),
        (T::ConfigNew, "New", Kind::Secondary),
        (T::ConfigRename, "Rename", Kind::Secondary),
        (T::ConfigDelete, "Delete", Kind::Secondary),
        (T::Tune(TuneAction::Open), "AI tuning", Kind::Secondary),
        (T::TuneFans(FansAction::Open), "Tune fans", Kind::Secondary),
        (T::ConfigCancel, cancel, Kind::Subtle),
        (T::ConfigDiscard, "Discard and switch", Kind::Secondary),
        (T::ConfigConfirm, confirm, Kind::Primary),
    ] {
        let rect = c.rect_of(target);
        if rect.w > 0.0 {
            button::draw(p, &pal, rect, label, kind, app.button_look(target, layout, focused));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo::DemoStatus;
    use fanctl_core::config::named_revision;
    use fanctl_core::status::StatusBlock;

    struct Fixture {
        root: std::path::PathBuf,
        store: Configurations,
        app: FanApp,
        night: Name,
    }

    impl Fixture {
        fn new(label: &str) -> Self {
            let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(format!(".config-test-{label}-{}", std::process::id()));
            std::fs::create_dir(&root).unwrap();
            let store = Configurations::new(root.clone());
            let name = Name::default();
            let night = Name::parse("Night").unwrap();
            let config = Config::generic();
            store.initialize(&config).unwrap();
            store.create(&night, &Config::example()).unwrap();
            let mut app = FanApp::new(config.clone(), false, None, Box::new(DemoStatus::new(config)), None)
                .with_configurations(Some(store.clone()), name);
            app.choose_rail(RAIL_ID);
            app.edit.channels[0].name = "CPU cooler".into();
            app.after_edit();
            Self {
                root,
                store,
                app,
                night,
            }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.root).unwrap();
        }
    }

    #[test]
    fn ai_tuning_is_offered_only_when_shown() {
        let f = Fixture::new("hidden-tuning");
        let mut bmp = mdshared_text::Bitmap::new(860, 600);
        let mut gfx = mdshared_ui::gfx::Gfx::new();
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        let layout = Layout::compute(&mut p, &f.app, 860.0, 600.0);
        let targets: Vec<T> = layout.configurations.targets().collect();
        assert!(targets.contains(&T::ConfigNew));
        assert_eq!(targets.iter().any(|t| matches!(t, T::Tune(_))), SHOW_AI_TUNING);
    }

    #[test]
    fn the_active_entry_is_marked_and_disabled_buttons_are_explained() {
        let mut f = Fixture::new("reason");
        let labels = |app: &FanApp| {
            app.dds[T::ConfigList.dd_slot().unwrap()]
                .options()
                .iter()
                .map(|o| o.1.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(labels(&f.app), ["Default · active", "Night"]);
        let pick = |app: &mut FanApp, i| app.dds[T::ConfigList.dd_slot().unwrap()].select(i);
        assert!(f.app.configuration_reason().unwrap().contains("Default is already active"));
        pick(&mut f.app, 1);
        assert_eq!(f.app.configuration_reason(), None);
        // Another program chose Night while edits to Default wait here.
        f.store.select(&f.night, None).unwrap();
        assert!(f.app.poll_configurations());
        f.app.refresh_configuration_names(None);
        assert_eq!(labels(&f.app), ["Default", "Night · active"]);
        for (i, text) in [(0, "open in this window"), (1, "is active, so it cannot be deleted")] {
            pick(&mut f.app, i);
            assert!(f.app.configuration_action_enabled(T::ConfigSwitch));
            assert!(!f.app.configuration_action_enabled(T::ConfigDelete));
            assert!(f.app.configuration_reason().unwrap().contains(text));
        }
    }

    #[test]
    fn external_same_name_edit_keeps_the_draft_and_prevents_overwrite() {
        let mut f = Fixture::new("same-name");
        let name = Name::default();
        let mut other = f.store.load(&name, None).unwrap();
        other.poll_interval_ms = 3500;
        f.store.save(&name, &other, false).unwrap();
        assert!(f.app.poll_configurations());
        assert_eq!(f.app.edit.channels[0].name, "CPU cooler");
        assert!(f.app.save_configuration().is_err());
        f.app.do_revert();
        f.app.poll_configurations();
        assert_eq!(f.app.edit.poll_interval_ms, 3500);
        let mut bytes = f.store.contents(&name).unwrap();
        bytes.extend_from_slice(b"\n# external comment\n");
        std::fs::write(f.store.path(&name), bytes).unwrap();
        assert!(f.app.save_configuration().is_err());
    }

    #[test]
    fn switching_waits_for_an_explicit_decision_and_applies_to_the_original_file() {
        let mut f = Fixture::new("apply");
        f.app.configuration_action_for_test(T::ConfigSwitch, 1);
        assert!(matches!(
            f.app.configurations.as_ref().unwrap().form,
            Some(Form::Switch(_))
        ));
        assert_eq!(f.store.active().unwrap(), Name::default());
        f.app.configuration_action(T::ConfigCancel);
        assert!(!f.app.pending.is_empty());
        f.app.configuration_action(T::ConfigSwitch);
        f.app.configuration_action(T::ConfigConfirm);
        assert_eq!(f.store.active().unwrap(), f.night);
        assert_eq!(f.app.edit, Config::example());
        assert!(f.app.pending.is_empty());
        assert_eq!(
            f.store.load(&Name::default(), None).unwrap().channels[0].name,
            "CPU cooler"
        );
    }

    #[test]
    fn a_switch_to_identical_settings_is_accepted_only_once_the_engine_publishes_the_name() {
        let mut f = Fixture::new("identical");
        f.app.do_revert();
        let twin = Name::parse("Twin").unwrap();
        f.store.create(&twin, &Config::generic()).unwrap();
        let revision = Config::generic().revision();
        let publish = |app: &mut FanApp, name: &str| {
            app.status = Some(StatusBlock { config_revision: named_revision(revision, name), ..StatusBlock::default() });
        };
        publish(&mut f.app, "Default");
        assert!(f.app.saved_accepted());
        f.app.switch_configuration(twin, false);
        assert_eq!(f.app.configurations.as_ref().unwrap().revision, revision);
        assert!(!f.app.saved_accepted(), "the engine still runs Default");
        publish(&mut f.app, "Twin");
        assert!(f.app.saved_accepted());
    }

    #[test]
    fn external_selection_keeps_pending_edits_until_the_user_discards_them() {
        let mut f = Fixture::new("discard");
        f.store.select(&f.night, None).unwrap();
        assert!(f.app.poll_configurations());
        assert_eq!(f.app.edit.channels[0].name, "CPU cooler");
        assert_eq!(f.app.configurations.as_ref().unwrap().external.as_ref(), Some(&f.night));
        f.app.configuration_action(T::ConfigSwitch);
        f.app.configuration_action(T::ConfigDiscard);
        assert_eq!(f.app.edit, Config::example());
        assert_eq!(f.store.load(&Name::default(), None).unwrap(), Config::generic());
    }

    #[test]
    fn an_import_stages_for_the_active_configuration_and_apply_writes_only_that_file() {
        let mut f = Fixture::new("import");
        f.app.go_to_page(Page::Settings);
        f.store.select(&f.night, None).unwrap();
        let board = f.app.description();
        let imported = || fanctl_core::fancontrol_import::from_json(
            br#"{"FanControl":{"FanCurves":[{"Name":"Flat","Percent":42}],"Controls":[]}}"#,
            board,
        );
        let pending = f.app.edit.clone();
        f.app.show_import(imported());
        f.app.finish_import(true);
        assert_eq!(f.app.page, Page::Settings);
        assert_eq!(f.app.edit, pending);
        f.app.finish_import(false);
        f.app.do_revert();

        f.app.show_import(imported());
        f.app.finish_import(true);
        assert_eq!(f.app.editing_configuration(), Some(&f.night));
        assert_eq!(f.app.page, Page::Curves);
        assert!(!f.app.pending.is_empty());
        assert_eq!(f.store.load(&f.night, None).unwrap(), Config::example());
        f.app.do_apply();
        assert!(f.app.pending.is_empty());
        assert_eq!(f.store.load(&f.night, None).unwrap().profiles[0].name, "Flat");
        assert_eq!(f.store.load(&Name::default(), None).unwrap(), Config::generic());
    }
}
