//! In-memory measurements and a clipboard-only exchange with the user's assistant.
pub(super) mod awake;
mod hold;
mod measure;
mod options;
mod proposal;
#[cfg(test)]
mod tests;
mod view;
pub(super) mod workload;

use super::{FanApp, Manager, Name, T};
use crate::logic::EngineView;
use fanctl_core::board::BoardDescription;
use fanctl_core::config::named_revision;
pub(in crate::app) use hold::{DELAY, EVERY, HOLD_TIMER, SAVE_AFTER, SAVE_TIMER};
use mdshared_ui::platform;
pub(super) use measure::LOADS;
use measure::{NOISE, Recording, Report};
use proposal::Preview;
use std::collections::VecDeque;
pub(super) use view::{draw, layout};

const GOALS: [&str; 3] = ["Silent", "Balanced", "Cool"];

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum TuneAction {
    Open,
    Run,
    /// Rate a load with this entry of `NOISE`, or clear the rating it already has.
    Noise(usize, usize),
    Cancel,
    Compare,
    Copy,
    Paste,
    Save(usize),
    Options,
    Load(usize),
    Less(usize),
    More(usize),
    /// Turn the CPU (0) or GPU (1) stop limit on or off.
    Limit(usize),
    Preset(usize),
    Defaults,
    /// Use the workloads and times of the run this configuration came from.
    Match,
}

type Results = [Option<Report>; LOADS.len()];
type Key = (String, u32, &'static str);

#[derive(Clone)]
struct Parent {
    name: String,
    options: options::Options,
    results: Results,
    edits: Vec<[usize; 4]>,
}

#[derive(Default)]
struct Round {
    key: Key,
    parent: Option<Parent>,
    /// What the measurements ran with, not what the window shows now.
    options: options::Options,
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
                self.options.differs(&p.options).is_none()
                    && p.results.iter().zip(&self.results).all(|(before, now)| {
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
    /// The finished round a running suite will replace.
    before: Option<Round>,
    previous: bool,
    trial: Option<String>,
    preview: Option<[Option<Preview>; 3]>,
    saved: [Option<Name>; 3],
    notice: String,
    error: Option<&'static str>,
    /// What the last look on disk found.
    tools: Option<workload::Tools>,
    hold: hold::Hold,
    /// A suite finished or failed by itself since the window last asked.
    ended: bool,
}

impl Session {
    pub(super) fn close(&mut self) {
        self.open = false;
        self.options = false;
        self.abandon();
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

    /// Starts a suite. Nothing measured so far is lost before the new suite completes.
    fn begin(
        &mut self,
        status: &fanctl_core::status::StatusBlock,
        cfg: &fanctl_core::config::Config,
        tasks: [Option<workload::Task>; 5],
        options: options::Options,
    ) -> Result<(), &'static str> {
        if let Some(parent) = &self.round.parent {
            if options.differs(&parent.options).is_some() {
                return Err(
                    "These options differ from the previous run. Choose Use previous options, then run.",
                );
            }
            if let Some(message) = unavailable(parent, &tasks) {
                return Err(message);
            }
        }
        let fresh = Round {
            key: self.round.key.clone(),
            parent: self.round.parent.clone(),
            options,
            ..Round::default()
        };
        self.before = Some(std::mem::replace(&mut self.round, fresh));
        let mut run = Recording::new(status, cfg, tasks, options);
        run.awake = awake::Awake::hold();
        self.recording = Some(run);
        Ok(())
    }

    /// Ends a running suite and brings back the results it would have replaced. Whether there
    /// were any: the partial results of a first run stay visible.
    fn abandon(&mut self) -> bool {
        self.recording = None;
        let Some(before) = self
            .before
            .take()
            .filter(|r| r.results.iter().any(Option::is_some))
        else {
            return false;
        };
        self.round = before;
        true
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
        self.abandon();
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

/// A load the source measured that would now be skipped or run in another program.
fn unavailable(parent: &Parent, tasks: &[Option<workload::Task>; 5]) -> Option<&'static str> {
    (1..LOADS.len()).find_map(|i| {
        let before = parent.results[i].as_ref()?;
        let same = tasks[i]
            .as_ref()
            .is_some_and(|task| task.label() == before.workload);
        (!same).then_some(
            [
                "",
                "The previous run measured Rust build, but stable rustc is not available now.",
                "The previous run rendered on the CPU with another program. Check that Blender is installed as before.",
                "The previous run measured GPU render, but Blender or the GPU reading is not available now.",
                "The previous run measured Combined, but Blender or the GPU reading is not available now.",
            ][i],
        )
    })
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
            options: session.round.options,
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
    /// Whether a suite finished or failed by itself since the last call.
    pub(in crate::app) fn take_suite_end(&mut self) -> bool {
        self.configurations
            .as_mut()
            .is_some_and(|m| std::mem::take(&mut m.tuning.ended))
    }

    pub(in crate::app) fn tuning_recording(&self) -> bool {
        self.configurations
            .as_ref()
            .is_some_and(|m| m.tuning.recording.is_some())
    }

    /// The previous run's workloads and times, when the options now differ from them, and what
    /// differs.
    fn tune_match(&self) -> Option<(options::Options, &'static str)> {
        let round = &self.configurations.as_ref()?.tuning.round;
        let source = &round.parent.as_ref()?.options;
        let now = self.settings.prefs.tuning;
        Some((now.matching(source), now.differs(source)?))
    }

    /// Everything a run needs to start: a confirmed state and a complete set of readings.
    fn tune_ready(&self) -> Result<&'static BoardDescription, &'static str> {
        let board = self.tune_state()?;
        let s = self.status.as_ref().unwrap();
        let require_gpu = self.saved.nvidia_profile.is_some();
        measure::check_readings(s, &self.saved, board, require_gpu)?;
        Ok(board)
    }

    /// What ends a running suite at once. Missing readings are judged by the recording, which
    /// bridges brief gaps.
    fn tune_state(&self) -> Result<&'static BoardDescription, &'static str> {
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
        if !(s.message().is_empty() || measure::gap_warning(s, &self.saved))
            || s.channels.iter().any(|c| c.identify_seconds() != 0 || c.held() || c.stalled != 0)
        {
            // A held fan is off its curve: what it does says nothing about the configuration.
            return Err("Resolve engine warnings and finish Identify or a hold before recording.");
        }
        let mut controlled = false;
        for c in &self.saved.channels {
            let Some(_) = self.saved.profile_for(c) else {
                continue;
            };
            controlled = true;
            if usize::from(c.index) >= board.headers.len() {
                return Err("Configuration does not match the current board.");
            }
            let v = s.channels[usize::from(c.index)];
            if v.controlled != 1 || v.manual == 0 || !(0.0..=100.0).contains(&v.applied_duty) {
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
            Preset(_) => s.options,
            Load(_) | Less(_) | More(_) | Limit(_) | Defaults => {
                s.options && self.settings.prefs.tuning.after(action).is_some()
            }
            _ if s.options => false,
            Options => s.recording.is_none() && !s.previous,
            Match => s.recording.is_none() && !s.previous && self.tune_match().is_some(),
            Cancel => s.recording.is_some(),
            Noise(i, _) => s.recording.is_none() && s.round.results[i].is_some() && !s.previous,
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
        let state = self.tune_state();
        let board = self.description();
        let m = self.configurations.as_mut().unwrap();
        let key = m.tune_key(board);
        let session = &mut m.tuning;
        if session.round.key != key {
            let stopped = session.recording.is_some();
            session.select(key);
            session.ended |= stopped;
            session.notice = if stopped {
                "The configuration changed, so the suite stopped. Showing the new configuration's measurements."
            } else {
                "Configuration changed. Showing its own measurements."
            }
            .into();
        }
        if let Some(run) = &mut session.recording {
            let result = state.and_then(|b| {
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
                    session.ended = true;
                    session.round.complete = true;
                    // A repeat that measured too little never costs a usable suite.
                    if !session.round.ready() && session.before.as_ref().is_some_and(Round::ready) {
                        // Name a load the earlier suite did measure: it lacked the others too.
                        let had = session.before.iter().flat_map(|b| &b.results);
                        let why = had
                            .zip(session.round.skipped)
                            .filter_map(|(had, skip)| had.as_ref().and(skip))
                            .find(|&s| s != options::OFF);
                        session.notice = format!(
                            "The repeat is missing required loads{}. Showing the earlier results.",
                            why.map_or_else(String::new, |s| format!(" ({s})"))
                        );
                        session.abandon();
                        self.drop_question();
                        return true;
                    }
                    session.recording = None;
                    session.before = None;
                    session.trial = None;
                    session.notice = if session.round.ready() { "Suite complete. Rate noise if you like, then copy one prompt for all three goals." } else { "Missing required loads. Check Options and skipped workloads, then repeat the suite." }.into();
                }
                Ok(false) => {}
                Err(message) => {
                    session.ended = true;
                    session.error = Some(message);
                    session.abandon();
                }
            }
        }
        if session.recording.is_none() {
            self.drop_question();
        }
        true
    }

    pub(super) fn tune_action(&mut self, action: TuneAction) {
        use TuneAction::*;
        if !self.tune_enabled(action) {
            return;
        }
        let next = match action {
            Match => self.tune_match().map(|(next, _)| next),
            _ => self.settings.prefs.tuning.after(action),
        };
        if let Some(next) = next {
            self.set_tuning(next);
            self.save_tuning();
            if matches!(action, Load(_) | Defaults | Match) {
                self.configurations.as_mut().unwrap().tuning.tools = Some(workload::find_tools());
            }
            return;
        }
        if matches!(action, Preset(_)) {
            return; // already chosen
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
            session.tools = Some(workload::find_tools());
            return;
        }
        if key != session.round.key {
            session.select(key);
            return;
        }
        match action {
            Open | Load(_) | Less(_) | More(_) | Limit(_) | Preset(_) | Defaults | Match => {
                unreachable!()
            }
            Options => {
                session.options = true;
                session.tools = Some(workload::find_tools());
            }
            Cancel => {
                session.notice = if session.abandon() {
                    "Suite cancelled. Showing the results from before it."
                } else {
                    "Suite cancelled. Run again for a complete baseline."
                }
                .into();
            }
            Compare => session.previous = !session.previous,
            Noise(i, rating) => {
                let report = session.round.results[i].as_mut().unwrap();
                report.noise = if report.noise == NOISE[rating] {
                    NOISE[0]
                } else {
                    NOISE[rating]
                };
                session.trial = None;
            }
            Run => {
                let options = self.settings.prefs.tuning;
                let status = self.status.as_ref().unwrap();
                if let Err(e) = measure::check_limits(status, &options, 0) {
                    session.error = Some(e);
                    return;
                }
                if !workload::unelevated() {
                    session.error = Some("Run the mdfan window without administrator privileges.");
                    return;
                }
                let tools = workload::find_tools();
                let tasks = tools.plan(status.gpu_core.is_finite(), &options);
                session.tools = Some(tools);
                match session.begin(status, &self.saved, tasks, options) {
                    Ok(()) => _ = self.tick_tuning(),
                    Err(e) => session.error = Some(e),
                }
            }
            Copy => {
                let (trial, text) = proposal::prompt(&session.round, &self.saved, board.unwrap());
                if platform::set_clipboard_text(&text) {
                    session.trial = Some(trial);
                    session.notice =
                        "Copied. Ask your AI, copy its whole reply, then choose Preview reply."
                            .into();
                } else {
                    session.error = Some("Could not write to the clipboard.");
                }
            }
            Paste => {
                let result = platform::clipboard_text()
                    .ok_or("Copy the AI's reply first.")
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
