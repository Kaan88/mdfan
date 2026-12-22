//! In-memory measurements and a clipboard-only exchange with the user's assistant.
mod measure;
mod options;
mod proposal;
#[cfg(test)]
mod tests;
mod view;
mod workload;

use super::{FanApp, Manager, Name, T};
use crate::logic::EngineView;
use fanctl_core::board::BoardDescription;
use fanctl_core::config::named_revision;
use mdshared_ui::platform;
use measure::{LOADS, NOISE, Recording, Report};
use proposal::Preview;
use std::collections::VecDeque;
pub(super) use view::{draw, layout};

const GOALS: [&str; 3] = ["Silent", "Balanced", "Cool"];

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum TuneAction {
    Open,
    Run,
    Noise(usize),
    Cancel,
    Compare,
    Copy,
    Paste,
    Save(usize),
    Options,
    Load(usize),
    Less(usize),
    More(usize),
    Defaults,
}

type Results = [Option<Report>; LOADS.len()];
type Key = (String, u32, &'static str);

struct Parent {
    name: String,
    results: Results,
    edits: Vec<[usize; 4]>,
}

#[derive(Default)]
struct Round {
    key: Key,
    parent: Option<Parent>,
    skipped: [Option<&'static str>; 5],
    complete: bool,
    results: Results,
}

impl Round {
    fn ready(&self) -> bool {
        self.complete
            && self.results[0].is_some()
            && self.results[1..].iter().any(Option::is_some)
            && self.parent.as_ref().is_none_or(|p| {
                p.results.iter().zip(&self.results).all(|(before, now)| {
                    before
                        .as_ref()
                        .is_none_or(|b| now.as_ref().is_some_and(|v| v.workload == b.workload))
                })
            })
    }
}

#[derive(Default)]
pub(super) struct Session {
    pub(super) open: bool,
    options: bool,
    round: Round,
    history: VecDeque<Round>,
    recording: Option<Recording>,
    previous: bool,
    trial: Option<String>,
    preview: Option<[Option<Preview>; 3]>,
    saved: [Option<Name>; 3],
    notice: String,
    error: Option<&'static str>,
}

impl Session {
    pub(super) fn close(&mut self) {
        self.open = false;
        self.options = false;
        self.recording = None;
        self.previous = false;
        self.preview = None;
        self.error = None;
        self.notice.clear();
    }

    pub(super) fn back(&mut self) {
        if self.options {
            self.options = false;
        } else if self.preview.take().is_none() {
            self.close();
        }
        self.error = None;
        self.notice.clear();
    }

    fn remember(&mut self, round: Round) {
        self.history.retain(|r| r.key != round.key);
        self.history.push_back(round);
        if self.history.len() > 12 {
            self.history.pop_front();
        }
    }

    fn select(&mut self, key: Key) {
        if self.round.key == key {
            return;
        }
        let next = self
            .history
            .iter()
            .position(|r| r.key == key)
            .and_then(|i| self.history.remove(i))
            .unwrap_or_else(|| Round {
                key,
                ..Round::default()
            });
        let last = std::mem::replace(&mut self.round, next);
        self.remember(last);
        self.close();
        self.trial = None;
        self.open = true;
    }

    fn review(
        &mut self,
        text: &str,
        cfg: &fanctl_core::config::Config,
        board: &BoardDescription,
    ) -> Result<(), &'static str> {
        let trial = self.trial.as_deref().ok_or("Copy a new prompt first.")?;
        self.preview = Some(proposal::preview(text, trial, cfg, board)?);
        self.saved = Default::default();
        Ok(())
    }
}

impl Manager {
    fn tune_key(&self, board: Option<&BoardDescription>) -> Key {
        (
            self.current.to_string(),
            self.revision,
            board.map_or("", |b| b.name),
        )
    }

    fn save_proposal(&mut self, i: usize, board: &BoardDescription) -> Result<(), &'static str> {
        let store = self
            .store
            .as_ref()
            .ok_or("Configuration storage is unavailable.")?;
        let session = &mut self.tuning;
        let preview = session
            .preview
            .as_ref()
            .and_then(|all| all[i].as_ref())
            .ok_or("Nothing to save.")?;
        let names = store
            .list()
            .map_err(|_| "Could not read configuration names.")?;
        if names.len() >= 512 {
            return Err("The configuration list is full.");
        }
        let name = (1..=513)
            .filter_map(|n| Name::parse(&format!("AI {} {n}", GOALS[i])).ok())
            .find(|name| !names.contains(name))
            .ok_or("No available name.")?;
        // The editor expands missing headers and sorts them. Retain the file's
        // exact channel list and order when saving a proposal.
        let mut copy = fanctl_core::configurations::parse_config(
            self.bytes.as_deref().ok_or("No saved configuration.")?,
            Some(board),
        )
        .map_err(|_| "Could not verify the saved configuration.")?;
        copy.profiles.clone_from(&preview.config.profiles);
        copy.validate_for_board(Some(board))
            .map_err(|_| "The saved configuration is no longer valid.")?;
        let key = (name.to_string(), copy.revision(), board.name);
        let parent = Parent {
            name: self.current.to_string(),
            results: session.round.results.clone(),
            edits: preview.edits.clone(),
        };
        store
            .create(&name, &copy)
            .map_err(|_| "Could not create a new configuration.")?;
        session.remember(Round {
            key,
            parent: Some(parent),
            ..Round::default()
        });
        session.notice = format!("Saved {name}. Back to Configurations, then Switch to test it.");
        session.saved[i] = Some(name);
        Ok(())
    }
}

impl FanApp {
    pub(in crate::app) fn tuning_recording(&self) -> bool {
        self.configurations
            .as_ref()
            .is_some_and(|m| m.tuning.recording.is_some())
    }

    fn tune_ready(&self) -> Result<&'static BoardDescription, &'static str> {
        let m = self.configurations.as_ref().unwrap();
        if !self.pending.is_empty()
            || self.load_error.is_some()
            || m.external.is_some()
            || m.selector_error.is_some()
        {
            return Err("Resolve pending edits or configuration errors first.");
        }
        let board = self.description().ok_or("A supported board is required.")?;
        let s = self
            .status
            .as_ref()
            .filter(|_| self.view == EngineView::Running)
            .ok_or("Start or resume the engine before recording.")?;
        if m.revision == 0
            || s.config_revision != named_revision(m.revision, m.current.as_str())
            || s.channel_count() != board.headers.len()
        {
            return Err("Waiting for the engine to confirm the active configuration.");
        }
        if !s.message().is_empty() || s.channels.iter().any(|c| c.identify != 0 || c.stalled != 0) {
            return Err("Resolve engine warnings and finish Identify before recording.");
        }
        measure::check_readings(s, self.saved.nvidia_profile.is_some())?;
        if !measure::inputs_valid(&self.saved, s) {
            return Err("A fan's temperature input is unavailable. Check Sensors.");
        }
        let mut controlled = false;
        for c in &self.saved.channels {
            let Some(_) = self.saved.profile_for(c) else {
                continue;
            };
            controlled = true;
            let Some(header) = board.headers.get(usize::from(c.index)) else {
                return Err("Configuration does not match the current board.");
            };
            let v = s.channels[usize::from(c.index)];
            if header.has_speed_signal(Some(c)) && v.rpm_valid != 1 {
                return Err("Missing RPM. Check the fan or its No tach setting.");
            }
            if v.controlled != 1 || v.manual != 1 || !(0.0..=100.0).contains(&v.applied_duty) {
                return Err("Waiting for valid readings on every assigned header.");
            }
        }
        if !controlled {
            return Err("Assign a curve to a fan first.");
        }
        Ok(board)
    }

    pub(in crate::app) fn tune_enabled(&self, action: TuneAction) -> bool {
        use TuneAction::*;
        let Some(m) = &self.configurations else {
            return false;
        };
        let s = &m.tuning;
        match action {
            Open => m.store.is_some() && m.open && m.form.is_none() && !s.open,
            _ if !m.open || !s.open => false,
            _ if s.preview.is_some() && !matches!(action, Save(_)) => false,
            Load(_) | Less(_) | More(_) | Defaults => {
                s.options && self.settings.prefs.tuning.after(action).is_some()
            }
            _ if s.options => false,
            Options => s.recording.is_none() && !s.previous,
            Cancel => s.recording.is_some(),
            Noise(i) => s.recording.is_none() && s.round.results[i].is_some() && !s.previous,
            Compare => s.round.parent.is_some() && s.recording.is_none(),
            _ if self.tune_ready().is_err() => false,
            Run => !s.previous && s.recording.is_none(),
            Copy => !s.previous && s.round.ready() && s.recording.is_none(),
            Paste => !s.previous && s.trial.is_some() && s.recording.is_none(),
            Save(i) => s.saved[i].is_none() && s.preview.as_ref().is_some_and(|v| v[i].is_some()),
        }
    }

    pub(in crate::app) fn tick_tuning(&mut self) -> bool {
        if !self.configurations.as_ref().is_some_and(|m| m.tuning.open) {
            return false;
        }
        let ready = self.tune_ready();
        let board = self.description();
        let m = self.configurations.as_mut().unwrap();
        let key = m.tune_key(board);
        let session = &mut m.tuning;
        if session.round.key != key {
            session.select(key);
            session.notice = "Configuration changed. Showing its own measurements.".into();
        }
        if let Some(run) = &mut session.recording {
            let result = ready.and_then(|b| {
                run.push(
                    self.status.as_ref().unwrap(),
                    &self.saved,
                    b,
                    &mut session.round.results,
                )
            });
            session.round.skipped = run.skipped;
            match result {
                Ok(true) => {
                    session.recording = None;
                    session.round.complete = true;
                    session.notice = if session.round.ready() { "Suite complete. Rate noise if you like, then copy one prompt for all three goals." } else { "Missing required loads. Check Options and skipped workloads, then repeat the suite." }.into();
                }
                Ok(false) => {}
                Err(message) => {
                    session.error = Some(message);
                    session.recording = None;
                }
            }
        }
        true
    }

    pub(super) fn tune_action(&mut self, action: TuneAction) {
        use TuneAction::*;
        if !self.tune_enabled(action) {
            return;
        }
        if let Some(next) = self.settings.prefs.tuning.after(action) {
            self.settings.prefs.tuning = next;
            self.save_window_settings(|prefs| prefs.tuning = next);
            let failed = self.settings.save_error.is_some();
            self.configurations.as_mut().unwrap().tuning.error =
                failed.then_some("Could not save these options. They last until mdfan closes.");
            return;
        }
        if matches!(action, Save(_) | Copy | Paste | Run) && self.poll_configurations() {
            self.tick_tuning();
            return;
        }
        let board = self.description();
        let m = self.configurations.as_mut().unwrap();
        let key = m.tune_key(board);
        let session = &mut m.tuning;
        session.error = None;
        session.notice.clear();
        if action == Open {
            session.select(key);
            session.open = true;
            return;
        }
        if key != session.round.key {
            session.select(key);
            return;
        }
        match action {
            Open | Load(_) | Less(_) | More(_) | Defaults => unreachable!(),
            Options => session.options = true,
            Cancel => {
                session.recording = None;
                session.notice = "Suite cancelled. Run again for a complete baseline.".into();
            }
            Compare => session.previous = !session.previous,
            Noise(i) => {
                let report = session.round.results[i].as_mut().unwrap();
                let n = NOISE
                    .iter()
                    .position(|&label| label == report.noise)
                    .unwrap();
                report.noise = NOISE[(n + 1) % NOISE.len()];
                session.trial = None;
            }
            Run => {
                let options = self.settings.prefs.tuning;
                let status = self.status.as_ref().unwrap();
                if let Err(e) = measure::check_limits(status, &options) {
                    session.error = Some(e);
                    return;
                }
                if !workload::unelevated() {
                    session.error = Some("Run the mdfan window without administrator privileges.");
                    return;
                }
                session.round.complete = false;
                session.round.results = Default::default();
                session.trial = None;
                session.recording = Some(Recording::new(
                    status,
                    &self.saved,
                    workload::plan(status.gpu_core.is_finite(), &options),
                    options,
                ));
                self.tick_tuning();
            }
            Copy => {
                let (trial, text) = proposal::prompt(&session.round, &self.saved, board.unwrap());
                if platform::set_clipboard_text(&text) {
                    session.trial = Some(trial);
                    session.notice =
                        "Copied. Ask your AI, then copy its JSON block and choose Preview reply."
                            .into();
                } else {
                    session.error = Some("Could not write to the clipboard.");
                }
            }
            Paste => {
                let result = platform::clipboard_text()
                    .ok_or("Copy the AI's JSON reply first.")
                    .and_then(|text| session.review(&text, &self.saved, board.unwrap()));
                session.error = result.err();
            }
            Save(i) => {
                if let Err(e) = m.save_proposal(i, board.unwrap()) {
                    m.tuning.error = Some(e);
                } else {
                    let name = m.tuning.saved[i].clone();
                    self.refresh_configuration_names(name.as_ref());
                }
            }
        }
    }
}
