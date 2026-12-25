//! Configurations → Tune fans: runs the chosen loads one after another, maps under each how the
//! temperatures answer to each group of fans (`fanctl_core::cooling_map`), and offers the
//! configurations built from the maps (`fanctl_core::generator`) to save.
//!
//! The window only asks, as in Measure: it posts the holds the run wants, renews them on its
//! tick and feeds the engine's status to the run. The engine keeps every limit of a hold and
//! ends one by itself when the window goes away. A load ends the same way: its worker stops
//! when it is dropped, and by itself when the window no longer asks for its progress.
//!
//! Every way out of a run goes through [`Active::end`], which ends its holds and its load.

mod awake;
mod view;
mod workload;

use std::time::{Duration, Instant};

use fanctl_core::board::BoardDescription;
use fanctl_core::config::{CHANNEL_COUNT, Config};
use fanctl_core::configurations::{MAX_NAMED, parse_config};
use fanctl_core::cooling_map::{LoadMap, Maps, Next, Plan, Run};
use fanctl_core::generator::{self, Preset};
use fanctl_core::hold::{Exclusive, Renewal};

use super::{FanApp, Manager, Name, Page};
use crate::engine::Command;
use crate::shm::StatusSource;
use crate::window_settings::{STEP_LIMITS, Tuning};
use awake::Awake;
pub(super) use view::{draw, layout};
use workload::{Task, Tools, Worker};

/// The loads, in the order they run.
const LOADS: [&str; 4] = ["Rust build", "CPU render", "GPU render", "Combined"];

/// No status from the engine for this long ends a run.
const SILENT: Duration = Duration::from_secs(8);
/// How far − and + move the temperature limit, in °C.
const LIMIT_STEP: u16 = 5;

/// What a step of the map takes, about: the run waits at least 90 seconds and at most three
/// minutes for the temperatures to settle. The first step warms the PC up, and each later
/// group starts with a cool-down.
const STEP_SECONDS: u64 = 140;
const WARM_UP_SECONDS: u64 = 120;
const COOL_DOWN_SECONDS: u64 = 60;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum FansAction {
    Open,
    /// Choose a load, by its place in [`LOADS`].
    Load(usize),
    /// Lower or raise the temperature limit of a step.
    Less,
    More,
    /// To the Measure view of Start / Stop.
    Measure,
    Start,
    Stop,
    /// Show what the stored maps give, without a new run.
    Results,
    /// Save a preset, by its place in the results, as a new configuration.
    Save(usize),
}

/// The load of a run, as the run sees it.
trait Load {
    /// The work finished so far, or why there will be no more. The load ends by itself when
    /// this is not asked for a few seconds.
    fn check(&mut self) -> Result<u64, &'static str>;
}

impl Load for Worker {
    fn check(&mut self) -> Result<u64, &'static str> {
        Worker::check(self)
    }
}

/// The demo's load. Its temperatures are made up, so there is nothing to heat.
struct Pretend;

impl Load for Pretend {
    fn check(&mut self) -> Result<u64, &'static str> {
        Ok(1)
    }
}

/// The headers this run has asked the engine to hold.
#[derive(Default)]
struct Holds([Option<Renewal>; CHANNEL_COUNT]);

impl Holds {
    /// Posts what is due of `wanted`, and ends the hold of every other header held before.
    fn ask(&mut self, wanted: &[Option<u8>; CHANNEL_COUNT], now: Instant, source: &mut dyn StatusSource) -> Result<(), String> {
        for (index, (held, duty)) in self.0.iter_mut().zip(wanted).enumerate() {
            match duty {
                Some(duty) => {
                    if held.get_or_insert_default().due(*duty, now) {
                        source.command(Command::Hold(index as u8, Some(*duty)))?;
                    }
                }
                None if held.take().is_some() => source.command(Command::Hold(index as u8, None))?,
                None => {}
            }
        }
        Ok(())
    }

    /// Ends every hold. One the engine is not told about runs out with its lease.
    fn end(&mut self, source: &mut dyn StatusSource) {
        for (index, held) in self.0.iter_mut().enumerate() {
            if held.take().is_some() {
                let _ = source.command(Command::Hold(index as u8, None));
            }
        }
    }
}

enum State {
    Waiting,
    Running,
    Done,
    /// Not measured, and why.
    Failed(String),
}

/// One chosen load of a run.
struct Item {
    load: usize,
    task: Task,
    state: State,
}

/// The load that runs now and its map.
struct Current {
    load: Box<dyn Load>,
    run: Run,
    /// The load has finished its first piece of work. The run is fed from then on.
    working: bool,
    /// What the whole load takes, about.
    seconds: u64,
}

struct Active {
    /// What the maps are measured with. A run ends when one of these changes.
    board: &'static str,
    config: Config,
    revision: u32,
    pid: u32,
    items: Vec<Item>,
    /// The item that runs.
    at: usize,
    current: Option<Current>,
    holds: Holds,
    /// Since when the engine publishes no status.
    silent: Option<Instant>,
    /// Kept to the end of the run: no other program holds fans meanwhile.
    _turn: Option<Exclusive>,
    _awake: Option<Awake>,
}

impl Active {
    /// Ends the load that runs and every hold.
    fn end(&mut self, source: &mut dyn StatusSource) {
        self.holds.end(source);
        self.current = None;
    }

    fn progress(&self) -> f32 {
        self.current.as_ref().map_or(0.0, |current| current.run.progress())
    }

    fn waiting(&self) -> impl Iterator<Item = &Item> {
        self.items.iter().filter(|item| matches!(item.state, State::Waiting))
    }

    /// How far along all chosen loads are, 0 to 1.
    fn overall(&self) -> f32 {
        let over = self.items.iter().filter(|item| matches!(item.state, State::Done | State::Failed(_))).count();
        (over as f32 + self.progress()) / self.items.len().max(1) as f32
    }

    /// What is left of all chosen loads, about. They all step the same fans.
    fn seconds_left(&self) -> u64 {
        let Some(current) = &self.current else { return 0 };
        (current.seconds as f32 * (1.0 - self.progress())) as u64 + self.waiting().count() as u64 * current.seconds
    }
}

/// How a tick of a run went.
enum Step {
    Going,
    Mapped(LoadMap),
    /// This load failed. The next one may still run.
    Failed(String),
    /// Nothing more can be measured.
    Over(String),
}

/// What the stored maps give.
struct Results {
    /// The saved configuration they were made from.
    from: Config,
    presets: Result<Vec<Preset>, String>,
    /// The names the presets were saved under.
    saved: [Option<Name>; 3],
}

/// Tune fans: its screens, the run and the stored maps.
#[derive(Default)]
pub(super) struct TuneFans {
    pub(super) open: bool,
    /// What the last look on disk found.
    tools: Tools,
    maps: Maps,
    /// Maps the file could not take, with their board: kept until the next one that can be
    /// stored takes them along.
    unsaved: Vec<(&'static str, LoadMap)>,
    /// The board `maps` belongs to.
    board: Option<&'static str>,
    active: Option<Active>,
    results: Option<Results>,
    /// The latest news, and whether it is trouble.
    note: Option<(String, bool)>,
    /// How far the results are scrolled.
    scroll: f32,
    /// A run ended by itself since the window last asked.
    ended: bool,
}

impl TuneFans {
    /// Leaves the page. A run goes on without it.
    pub(super) fn close(&mut self) {
        if self.active.is_none() {
            self.open = false;
            self.results = None;
            self.note = None;
        }
    }

    fn tell(&mut self, text: impl Into<String>, trouble: bool) {
        self.note = Some((text.into(), trouble));
        self.scroll = 0.0;
    }
}

/// Puts the maps of `board` that were never stored beside `maps`, unless it has a newer one.
fn add_unsaved(maps: &mut Maps, unsaved: &[(&'static str, LoadMap)], board: &str) {
    for (_, map) in unsaved.iter().filter(|(name, _)| *name == board) {
        if maps.get(&map.load).is_none_or(|other| other.unix_s <= map.unix_s) {
            maps.set(map.clone());
        }
    }
}

/// What mapping one load with `plan` takes, about, in seconds.
fn load_seconds(plan: &Plan) -> u64 {
    let steps: usize = plan.groups.iter().map(|group| 1 + group.steps.len()).sum();
    steps as u64 * STEP_SECONDS + WARM_UP_SECONDS + (plan.groups.len() as u64).saturating_sub(1) * COOL_DOWN_SECONDS
}

/// When the load ends by itself, far beyond the longest map of `plan`. This is only the last
/// resort: the load is ended with its map, and within seconds of the window going away.
fn time_limit(plan: &Plan) -> Duration {
    Duration::from_secs(3 * load_seconds(plan) + 600)
}

/// `seconds` as a rough time: "about 1 h 35 min".
fn about(seconds: u64) -> String {
    let minutes = seconds.div_ceil(60).max(1).next_multiple_of(5);
    match (minutes / 60, minutes % 60) {
        (0, minutes) => format!("about {minutes} min"),
        (hours, 0) => format!("about {hours} h"),
        (hours, minutes) => format!("about {hours} h {minutes} min"),
    }
}

/// The limit after − or +; `None` at the end of its range.
fn limit_after(limit: u16, action: FansAction) -> Option<u16> {
    let (min, max) = STEP_LIMITS;
    let next = match action {
        FansAction::Less => (limit.saturating_sub(1) / LIMIT_STEP * LIMIT_STEP).max(min),
        FansAction::More => ((limit / LIMIT_STEP + 1) * LIMIT_STEP).min(max),
        _ => return None,
    };
    (next != limit).then_some(next)
}

/// `wanted`, or the first of "Silent 2", "Silent 3" … that no configuration has.
fn free_name(wanted: &str, names: &[Name]) -> Option<Name> {
    std::iter::once(wanted.to_owned())
        .chain((2..=MAX_NAMED + 1).map(|n| format!("{wanted} {n}")))
        .filter_map(|name| Name::parse(&name).ok())
        .find(|name| !names.contains(name))
}

impl Manager {
    /// Stores a preset as a new configuration. The active one stays as it is.
    fn save_preset(&mut self, i: usize) -> Result<Name, String> {
        let store = self.store.as_ref().ok_or("The configuration folder is unavailable.")?;
        let results = self.fans.results.as_mut().ok_or("Nothing to save.")?;
        let preset = results.presets.as_ref().ok().and_then(|presets| presets.get(i)).ok_or("Nothing to save.")?;
        let names = store.list().map_err(|error| format!("Could not list configurations: {error}"))?;
        if names.len() >= MAX_NAMED {
            return Err("The configuration list is full. Delete one first.".into());
        }
        let name = free_name(preset.style.name(), &names).ok_or("No free name was found.")?;
        store.create(&name, &preset.config).map_err(|error| format!("Could not save {name}: {error}"))?;
        results.saved[i] = Some(name.clone());
        Ok(name)
    }
}

impl FanApp {
    fn fans(&self) -> Option<&TuneFans> {
        self.configurations.as_ref().map(|manager| &manager.fans)
    }

    fn fans_mut(&mut self) -> Option<&mut TuneFans> {
        self.configurations.as_mut().map(|manager| &mut manager.fans)
    }

    /// Whether Tune fans runs a load now.
    pub(in crate::app) fn tuning_fans(&self) -> bool {
        self.fans().is_some_and(|fans| fans.active.is_some())
    }

    /// Whether a run ended by itself since the last call.
    pub(in crate::app) fn take_tune_fans_end(&mut self) -> bool {
        self.fans_mut().is_some_and(|fans| std::mem::take(&mut fans.ended))
    }

    // ---- what can run --------------------------------------------------------------------------

    fn find_loads(&self) -> Tools {
        if self.settings.demo {
            Tools { rustc: Some("demo".into()), blender: Some("demo".into()) }
        } else {
            workload::find_tools()
        }
    }

    /// Without a reading engine nothing is known about the GPU, so nothing is claimed.
    fn has_gpu(&self) -> bool {
        self.status.as_ref().filter(|_| self.view.reading()).is_none_or(|status| status.gpu_core.is_finite())
    }

    /// Why a load cannot run on this PC.
    fn load_unavailable(&self, i: usize) -> Option<&'static str> {
        let tools = &self.fans()?.tools;
        match i {
            0 if tools.rustc.is_none() => Some("Needs the stable Rust toolchain"),
            2 | 3 if tools.blender.is_none() => Some("Needs Blender 4.2 or newer"),
            2 | 3 if !self.has_gpu() => Some("Needs a GPU temperature reading"),
            _ => None,
        }
    }

    /// The loads that are chosen and can run.
    fn chosen_loads(&self) -> impl Iterator<Item = usize> + '_ {
        (0..LOADS.len()).filter(|&i| self.settings.prefs.tuning.loads()[i] && self.load_unavailable(i).is_none())
    }

    /// What one load would measure now.
    fn load_plan(&self, load: &str) -> Result<Plan, String> {
        let board = self.description().ok_or("A supported board is required.")?;
        let block = self.status.as_ref().filter(|_| self.view.controlling()).ok_or("Start or resume the engine first.")?;
        let limit = f32::from(self.settings.prefs.tuning.step_limit_c);
        Plan::for_config(load, board, &self.saved, self.calibrations(), block, limit)
    }

    /// Why Start is not available.
    fn tune_fans_ready(&self) -> Result<(), String> {
        let manager = self.configurations.as_ref().ok_or("No configuration is open.")?;
        if self.load_error.is_some() || manager.selector_error.is_some() || manager.external.is_some() {
            return Err("Resolve the problem with the active configuration first.".into());
        }
        if !self.pending.is_empty() {
            return Err("Apply or revert the pending edits first.".into());
        }
        let plan = self.load_plan("")?;
        if !self.settings.demo && !self.saved_accepted() {
            return Err("Waiting for the engine to confirm the active configuration.".into());
        }
        if self.measuring() {
            return Err("Another measurement is running.".into());
        }
        if self.identify_busy() {
            return Err("Identify is running.".into());
        }
        if self.status.as_ref().is_some_and(|block| block.channels.iter().any(|channel| channel.held() || channel.after_hold())) {
            return Err("A fan is held at a fixed speed. Wait until that is over.".into());
        }
        if self.chosen_loads().next().is_none() {
            return Err("Choose at least one load.".into());
        }
        // The same plan serves every load, so a refusal here saves a run that fails load by load.
        Run::new(plan).map(drop)
    }

    pub(in crate::app) fn tune_fans_enabled(&self, action: FansAction) -> bool {
        use FansAction::*;
        let Some(manager) = &self.configurations else { return false };
        let fans = &manager.fans;
        match action {
            Open => manager.open && manager.form.is_none() && !fans.open,
            _ if !manager.open || !fans.open => false,
            Stop => fans.active.is_some(),
            _ if fans.active.is_some() => false,
            Save(i) => {
                manager.store.is_some()
                    && self.load_error.is_none()
                    && fans.results.as_ref().is_some_and(|results| {
                        results.saved[i].is_none() && results.presets.as_ref().is_ok_and(|presets| i < presets.len())
                    })
            }
            _ if fans.results.is_some() => false,
            Load(i) => self.load_unavailable(i).is_none(),
            Less | More => limit_after(self.settings.prefs.tuning.step_limit_c, action).is_some(),
            Measure => true,
            Start => self.tune_fans_ready().is_ok(),
            Results => !fans.maps.loads().is_empty(),
        }
    }

    // ---- the stored maps and what they give ----------------------------------------------------

    /// Reads the stored maps of the board shown, beside its calibration.
    fn load_maps(&mut self) {
        let board = self.description();
        let root = self.measure.root.clone();
        let Some(fans) = self.fans_mut() else { return };
        let known = board.is_some_and(|board| fans.board == Some(board.name));
        fans.board = board.map(|board| board.name);
        let Some(board) = board else {
            fans.maps = Maps::default();
            return;
        };
        match root {
            Some(root) => match Maps::load(&root, board) {
                Ok(maps) => fans.maps = maps,
                Err(error) => {
                    fans.maps = Maps::new(board);
                    fans.tell(format!("The stored cooling maps could not be read: {error}"), true);
                }
            },
            None if known => {}
            None => fans.maps = Maps::new(board),
        }
        add_unsaved(&mut fans.maps, &fans.unsaved, board.name);
    }

    /// Keeps the map of a finished load, beside what another program may have stored
    /// meanwhile; why it could not be stored.
    fn store_map(&mut self, map: LoadMap) -> Option<String> {
        let place = self.measure.root.clone().zip(self.description());
        let fans = self.fans_mut()?;
        let Some((root, board)) = place else {
            fans.maps.set(map);
            return None;
        };
        fans.unsaved.retain(|(name, other)| *name != board.name || other.load != map.load);
        let stored = Maps::update(&root, board, |maps| {
            add_unsaved(maps, &fans.unsaved, board.name);
            maps.set(map.clone());
        });
        match stored {
            Ok(maps) => {
                fans.maps = maps;
                fans.unsaved.retain(|(name, _)| *name != board.name);
                None
            }
            Err(error) => {
                fans.maps.set(map.clone());
                fans.unsaved.push((board.name, map));
                Some(format!("The measurement could not be stored, so it lasts until mdfan closes: {error}"))
            }
        }
    }

    /// The active configuration as its file has it: the editor's copy also lists the headers
    /// the file leaves out.
    fn file_config(&self, board: &BoardDescription) -> Config {
        self.configurations
            .as_ref()
            .and_then(|manager| manager.bytes.as_deref())
            .and_then(|bytes| parse_config(bytes, Some(board)).ok())
            .unwrap_or_else(|| self.saved.clone())
    }

    fn show_results(&mut self) {
        let Some(board) = self.description() else { return };
        let config = self.file_config(board);
        let Some(fans) = self.fans() else { return };
        let presets = generator::generate(board, &config, self.calibrations(), &fans.maps);
        let from = self.saved.clone();
        if let Some(fans) = self.fans_mut() {
            fans.results = Some(Results { from, presets, saved: Default::default() });
            fans.scroll = 0.0;
        }
    }

    /// Keeps the open screen on the board and the configuration shown. Whether the results on
    /// it changed.
    fn follow_configuration(&mut self) -> bool {
        let board = self.description().map(|board| board.name);
        let Some(fans) = self.fans() else { return false };
        if fans.board != board {
            self.load_maps();
            if let Some(fans) = self.fans_mut() {
                fans.results = None;
                fans.tell("The board changed. Its own measurements are used.", false);
            }
            return true;
        }
        if fans.results.as_ref().is_none_or(|results| results.from == self.saved) {
            return false;
        }
        self.show_results();
        // Why a run ended is not lost to this.
        if let Some(fans) = self.fans_mut().filter(|fans| !matches!(fans.note, Some((_, true)))) {
            fans.tell("The active configuration changed, so these were made again from it.", false);
        }
        true
    }

    // ---- actions -------------------------------------------------------------------------------

    pub(super) fn tune_fans_action(&mut self, action: FansAction) {
        if !self.tune_fans_enabled(action) {
            return;
        }
        if let Some(fans) = self.fans_mut() {
            fans.note = None;
        }
        match action {
            FansAction::Open => {
                let tools = self.find_loads();
                if let Some(fans) = self.fans_mut() {
                    fans.open = true;
                    fans.tools = tools;
                }
                self.load_measured();
                self.load_maps();
            }
            FansAction::Load(i) => match self.settings.prefs.tuning.toggled(i) {
                Some(next) => self.set_loads(next),
                None => {
                    if let Some(fans) = self.fans_mut() {
                        fans.tell("Choose at least one load.", false);
                    }
                }
            },
            FansAction::Less | FansAction::More => {
                let tuning = self.settings.prefs.tuning;
                if let Some(step_limit_c) = limit_after(tuning.step_limit_c, action) {
                    self.set_loads(Tuning { step_limit_c, ..tuning });
                }
            }
            FansAction::Measure => {
                self.go_to_page(Page::Fans);
                if std::mem::take(&mut self.organizing) {
                    self.sync_channels();
                }
                self.start_stop = true;
                self.measure.open = true;
                self.load_measured();
            }
            FansAction::Start => {
                if let Err(why) = self.start_tune_fans()
                    && let Some(fans) = self.fans_mut()
                {
                    fans.tell(why, true);
                }
            }
            FansAction::Stop => self.stop_tune_fans(),
            FansAction::Results => self.show_results(),
            FansAction::Save(i) => self.save_preset(i),
        }
    }

    fn set_loads(&mut self, next: Tuning) {
        self.settings.prefs.tuning = next;
        self.save_window_settings(|prefs| prefs.tuning = next);
        if self.settings.save_error.is_some()
            && let Some(fans) = self.fans_mut()
        {
            fans.tell("Could not save these options. They last until mdfan closes.", true);
        }
    }

    fn save_preset(&mut self, i: usize) {
        // Another program may have changed the configuration the presets were made from.
        self.poll_configurations();
        if self.follow_configuration() {
            return;
        }
        let Some(manager) = &mut self.configurations else { return };
        match manager.save_preset(i) {
            Ok(name) => {
                manager.fans.note = Some((format!("Saved {name}. To use it, go back to Configurations and switch to it."), false));
                self.refresh_configuration_names(Some(&name));
            }
            Err(why) => manager.fans.tell(why, true),
        }
    }

    /// Back from Tune fans, or from its results. During a run this ends it.
    pub(in crate::app) fn leave_tune_fans(&mut self) {
        if self.tuning_fans() {
            self.stop_tune_fans();
        } else if let Some(fans) = self.fans_mut() {
            if fans.results.take().is_none() {
                fans.close();
            }
            fans.note = None;
        }
    }

    // ---- the run -------------------------------------------------------------------------------

    fn start_tune_fans(&mut self) -> Result<(), String> {
        // What the engine runs is what the maps are measured with, so look once more.
        self.poll_configurations();
        self.tune_fans_ready()?;
        if !self.settings.demo && !workload::unelevated() {
            return Err("Loads do not run with administrator rights. Start mdfan without them.".into());
        }
        let tools = self.find_loads();
        let tasks = tools.plan(self.has_gpu(), &self.settings.prefs.tuning);
        if let Some(fans) = self.fans_mut() {
            fans.tools = tools;
        }
        let items: Vec<Item> = tasks
            .into_iter()
            .enumerate()
            .filter_map(|(load, task)| Some(Item { load, task: task?, state: State::Waiting }))
            .collect();
        if items.is_empty() {
            return Err("None of the chosen loads can run on this PC.".into());
        }
        let board = self.description().ok_or("A supported board is required.")?;
        let block = self.status.as_ref().ok_or("The engine publishes no status.")?;
        let active = Active {
            board: board.name,
            config: self.saved.clone(),
            revision: block.config_revision,
            pid: block.pid,
            items,
            at: 0,
            current: None,
            holds: Holds::default(),
            silent: None,
            _turn: self.source.turn()?,
            _awake: Awake::hold(),
        };
        self.next_load(active);
        Ok(())
    }

    /// Starts a load and prepares its map.
    fn begin_load(&self, item: &Item) -> Result<Current, String> {
        let plan = self.load_plan(LOADS[item.load])?;
        let (seconds, limit) = (load_seconds(&plan), time_limit(&plan));
        let run = Run::new(plan)?;
        let load: Box<dyn Load> = if self.settings.demo {
            Box::new(Pretend)
        } else {
            Box::new(Worker::start(item.task.clone(), limit).map_err(|error| format!("The load could not be started: {error}"))?)
        };
        Ok(Current { load, run, working: false, seconds })
    }

    /// Starts the next load waiting, skipping those that do not start. Ends the run after the
    /// last one.
    fn next_load(&mut self, mut active: Active) {
        while let Some(at) = active.items.iter().position(|item| matches!(item.state, State::Waiting)) {
            match self.begin_load(&active.items[at]) {
                Ok(current) => {
                    active.items[at].state = State::Running;
                    active.at = at;
                    active.current = Some(current);
                    if let Some(fans) = self.fans_mut() {
                        fans.active = Some(active);
                    }
                    return;
                }
                Err(why) => active.items[at].state = State::Failed(why),
            }
        }
        self.finish_run(active, None);
    }

    /// The run is over by itself, `why` when before its last load. Shows the results when it
    /// measured anything.
    fn finish_run(&mut self, mut active: Active, why: Option<String>) {
        active.end(&mut *self.source);
        let measured = active.items.iter().any(|item| matches!(item.state, State::Done));
        let mut lines: Vec<String> = Vec::new();
        if let Some(why) = &why {
            lines.push(format!("Tune fans stopped: {why}"));
        }
        lines.extend(active.items.iter().filter_map(|item| match &item.state {
            State::Failed(reason) if why.as_ref() != Some(reason) => Some(format!("{} was not measured: {reason}", LOADS[item.load])),
            _ => None,
        }));
        if why.is_some() && measured {
            lines.push("The loads finished before are kept.".into());
        }
        drop(active);
        if measured {
            self.show_results();
        }
        if let Some(fans) = self.fans_mut() {
            fans.ended = true;
            if !lines.is_empty() {
                // A map that could not be stored is still news.
                let before = fans.note.take().map_or_else(String::new, |(note, _)| format!(" {note}"));
                fans.tell(format!("{}{before}", lines.join(" ")), true);
            }
        }
        self.drop_question(); // there is nothing left to stop
    }

    /// Ends a run at once: the load that runs is lost, the finished ones are kept.
    pub(in crate::app) fn stop_tune_fans(&mut self) {
        let Some(mut active) = self.fans_mut().and_then(|fans| fans.active.take()) else { return };
        active.end(&mut *self.source);
        let kept = active.items.iter().any(|item| matches!(item.state, State::Done));
        if let Some(fans) = self.fans_mut() {
            fans.tell(if kept { "Stopped. The loads finished before are kept: choose Show results." } else { "Stopped." }, false);
        }
    }

    /// Why a run no longer measures what it set out to.
    fn run_over(&self, active: &Active) -> Option<&'static str> {
        if self.description().map(|board| board.name) != Some(active.board) {
            return Some("The board changed.");
        }
        if self.status.as_ref().is_some_and(|block| block.pid != active.pid) {
            return Some("The engine restarted.");
        }
        if self.saved != active.config || self.status.as_ref().is_some_and(|block| block.config_revision != active.revision) {
            return Some("The active configuration changed.");
        }
        None
    }

    /// One tick of the load that runs.
    fn step_run(&mut self, active: &mut Active, now: Instant) -> Step {
        if let Some(why) = self.run_over(active) {
            return Step::Over(why.into());
        }
        let Some(current) = &mut active.current else { return Step::Failed("The load did not start.".into()) };
        // Asked on every tick, whatever the engine does: the load lives on being asked.
        match current.load.check() {
            Ok(work) => current.working |= work > 0,
            Err(why) => return Step::Failed(why.into()),
        }
        // A block that is no longer renewed is none: the run would wait on it for ever.
        let wanted = match self.status.as_ref().filter(|_| self.view.alive()) {
            None if now.duration_since(*active.silent.get_or_insert(now)) >= SILENT => {
                return Step::Over("The engine publishes no status. It may have stopped.".into());
            }
            None if current.working => current.run.holds(),
            None => return Step::Going,
            Some(block) => {
                active.silent = None;
                if !current.working {
                    return if self.view.controlling() {
                        Step::Going
                    } else {
                        Step::Over("The engine no longer controls the fans.".into())
                    };
                }
                match current.run.tick(block) {
                    Next::Hold(wanted) => wanted,
                    Next::Done(map) => return Step::Mapped(map),
                    // The engine ended a hold, refused one or lost a reading. The same would
                    // meet the next load.
                    Next::Failed(why) => return Step::Over(why),
                }
            }
        };
        match active.holds.ask(&wanted, now, &mut *self.source) {
            Ok(()) => Step::Going,
            Err(why) => Step::Over(why),
        }
    }

    /// One window tick. True when the page shown has to be drawn again.
    pub(in crate::app) fn tick_tune_fans(&mut self, now: Instant) -> bool {
        let shown = self.configurations.as_ref().is_some_and(|manager| manager.open && manager.fans.open);
        let Some(mut active) = self.fans_mut().and_then(|fans| fans.active.take()) else {
            // Start follows the engine's state, and the results follow the configuration.
            if shown {
                self.follow_configuration();
            }
            return shown;
        };
        let at = active.at;
        match self.step_run(&mut active, now) {
            Step::Going => {
                if let Some(fans) = self.fans_mut() {
                    fans.active = Some(active);
                }
                return shown;
            }
            Step::Mapped(map) => {
                active.end(&mut *self.source);
                active.items[at].state = State::Done;
                if let Some(trouble) = self.store_map(map)
                    && let Some(fans) = self.fans_mut()
                {
                    fans.tell(trouble, true);
                }
                self.next_load(active);
            }
            Step::Failed(why) => {
                active.end(&mut *self.source);
                active.items[at].state = State::Failed(why.clone());
                if self.view.controlling() {
                    self.next_load(active);
                } else {
                    self.finish_run(active, Some(why)); // no other load would do better
                }
            }
            Step::Over(why) => {
                active.items[at].state = State::Failed(why.clone());
                self.finish_run(active, Some(why));
            }
        }
        true
    }

    /// Scrolls the results by `delta` pixels: whether they moved, `None` when they are not shown.
    pub(in crate::app) fn scroll_tune_fans(&mut self, layout: &super::Layout, delta: f32) -> Option<bool> {
        let max = layout.configurations.scroll_max;
        if !self.configurations_open() || layout.configurations.scroll_view.w <= 0.0 {
            return None;
        }
        let fans = self.fans_mut()?;
        let from = fans.scroll.min(max);
        fans.scroll = (from + delta).clamp(0.0, max);
        Some((fans.scroll - from).abs() >= 0.5)
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::tune_fans_shots;
