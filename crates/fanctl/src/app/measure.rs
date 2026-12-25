//! Fans → Start / Stop → Measure: finds what each fan does at each duty (its top speed, the
//! lowest duty it keeps turning at and the duty that starts it) through holds the engine keeps
//! (`MSG_HOLD`), and keeps the results for the board (`fanctl_core::calibration`).
//!
//! The window only asks: it posts a hold, renews it on its tick and feeds the engine's status
//! to the run. The engine applies every limit of a hold, and ends one by itself when the
//! window goes away.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use fanctl_core::calibration::{Calibrations, Fan, Next, Run};
use fanctl_core::config::{CHANNEL_COUNT, Channel};
use fanctl_core::hold::{Exclusive, Renewal, RunOrigin};
use mdshared_ui::controls::button::{self, Kind};
use mdshared_ui::gfx::{Face, Painter, Rect};

use super::{FanApp, Layout, T, fan_order, logic, ui};
use crate::engine::Command;

pub(super) const HELP: &str = "Measuring takes about two minutes a fan: full speed, then slower in steps until the fan stops, a restart, and up again until it starts. A pump is never run below 50%. Keep the PC idle: the fan's curve is off meanwhile, and the engine ends the measurement if a temperature reaches 100 °C. Results are kept for this board. On Start / Stop, Use measured fills in Start and Duration, and raises a Stop or Minimum at which the fan would stall.";
/// No status from the engine for this long fails a run.
const SILENT: Duration = Duration::from_secs(8);

/// The Measure view and the measurement it runs.
#[derive(Default)]
pub(super) struct Measure {
    /// The Measure view of Start / Stop is shown.
    pub open: bool,
    /// Where the results are kept. `None` keeps them for this window only (the demo).
    pub root: Option<PathBuf>,
    stored: Calibrations,
    /// Results the file could not take, with their board: kept until the next one that can be
    /// stored takes them along.
    unsaved: Vec<(&'static str, Fan)>,
    /// The board `stored` belongs to.
    board: Option<&'static str>,
    active: Option<Active>,
    /// Headers still to measure after the active one.
    queue: Vec<usize>,
    /// Why a header's last run failed, until it runs again.
    failed: [Option<String>; CHANNEL_COUNT],
    /// The latest trouble: a failed run, or the file.
    note: Option<String>,
    /// Kept from the first header to the last: no other program holds fans meanwhile.
    turn: Option<Exclusive>,
}

struct Active {
    index: usize,
    run: Run,
    origin: RunOrigin,
    renewal: Renewal,
    /// Since when the engine publishes no status.
    silent: Option<Instant>,
}

/// The longest Duration a header takes, in milliseconds, and its step.
const DURATION_MAX_MS: u32 = 10_000;
const DURATION_STEP_MS: u32 = 100;

/// The header's settings with what its fan's measurement says; `None` when that changes
/// nothing. Start is the duty that starts the fan from rest, for as long as it took to turn.
/// A Minimum above 0% is to keep the fan turning, so it is raised to where the fan does. With one
/// of 0% the fan may rest: Stop is raised to just above the highest duty that stopped it, so no
/// turning fan is switched off, and one that rests gets its Start. That is the lowest steady duty
/// too, unless the speed did not settle in between: a fan that stalls there is started again.
/// A fan that was never stopped (a pump, or one that turns at 0%) has nothing to start or stop.
pub(super) fn with_measured(fan: &Fan, channel: &Channel) -> Option<Channel> {
    let start_duty = fan.start_duty.filter(|_| fan.stops())?;
    let next = Channel {
        start_duty: start_duty.max(fan.min_duty),
        start_duration_ms: fan.start_ms.min(DURATION_MAX_MS).next_multiple_of(DURATION_STEP_MS),
        stop_duty: if channel.min_duty == 0 { channel.stop_duty.max(fan.stopped_at? + 1) } else { channel.stop_duty },
        min_duty: if channel.min_duty == 0 { 0 } else { channel.min_duty.max(fan.min_duty) },
        ..channel.clone()
    };
    (next != *channel).then_some(next)
}

/// What a row of the view shows.
#[derive(Debug, PartialEq)]
pub(super) enum Row<'a> {
    /// It runs now: what it does, the duty held and how far along it is.
    Running { stage: &'static str, duty: u8, progress: f32 },
    Waiting,
    Measured(&'a Fan),
    Failed,
    /// It cannot be measured, and why.
    Unavailable(&'static str),
    NotMeasured,
}

/// Puts the results of `board` that were never stored beside `stored`, unless it has a newer one.
fn add_unsaved(stored: &mut Calibrations, unsaved: &[(&'static str, Fan)], board: &str) {
    for (_, fan) in unsaved.iter().filter(|(name, _)| *name == board) {
        if stored.fan(usize::from(fan.index)).is_none_or(|other| other.unix_s <= fan.unix_s) {
            stored.set(fan.clone());
        }
    }
}

impl FanApp {
    pub(super) fn measuring(&self) -> bool {
        self.measure.active.is_some()
    }

    /// Reads the stored results for the board shown. A running measurement keeps its own.
    pub(super) fn load_measured(&mut self) {
        if self.measuring() {
            return;
        }
        let Some(board) = self.description() else {
            self.measure.stored = Calibrations::default();
            self.measure.board = None;
            return;
        };
        match &self.measure.root {
            Some(root) => {
                self.measure.stored = Calibrations::load(root, board).unwrap_or_else(|error| {
                    self.measure.note = Some(format!("The stored measurements could not be read: {error}"));
                    Calibrations::new(board)
                });
                add_unsaved(&mut self.measure.stored, &self.measure.unsaved, board.name);
            }
            None if self.measure.board == Some(board.name) => {}
            None => self.measure.stored = Calibrations::new(board),
        }
        self.measure.board = Some(board.name);
    }

    /// What is known about the fans of the board shown.
    pub(super) fn calibrations(&self) -> &Calibrations {
        &self.measure.stored
    }

    /// How many fans could be measured and are not yet.
    pub(super) fn unmeasured(&self) -> usize {
        self.measurable().into_iter().filter(|&i| self.measure.stored.fan(i).is_none()).count()
    }

    /// Keeps a result, beside what another program may have stored meanwhile. One that cannot
    /// be stored lasts until the window closes.
    fn store_measured(&mut self, fan: Fan) {
        let Some((root, board)) = self.measure.root.clone().zip(self.description()) else {
            self.measure.stored.set(fan);
            return;
        };
        let measure = &mut self.measure;
        measure.unsaved.retain(|(name, other)| (*name, other.index) != (board.name, fan.index));
        let stored = Calibrations::update(&root, board, |stored| {
            add_unsaved(stored, &measure.unsaved, board.name);
            stored.set(fan.clone());
        });
        match stored {
            Ok(stored) => {
                measure.stored = stored;
                measure.unsaved.retain(|(name, _)| *name != board.name);
            }
            Err(error) => {
                measure.stored.set(fan.clone());
                measure.unsaved.push((board.name, fan));
                measure.note = Some(format!("The measurement could not be stored, so it lasts until mdfan closes: {error}"));
            }
        }
    }

    /// Why header `i` cannot be measured at all; `None` when it can, once the engine controls
    /// the fans. The engine's own configuration counts, not the pending edits.
    fn unmeasurable(&self, i: usize) -> Option<&'static str> {
        let Some(header) = self.headers().get(i) else {
            return Some("This board has no such header");
        };
        let channel = logic::channel_of(&self.saved, i);
        if !header.has_tach {
            Some("This header reads no speed")
        } else if !header.has_speed_signal(channel) {
            Some("No tach: nothing to measure")
        } else if channel.is_none_or(|channel| self.saved.profile_for(channel).is_none()) {
            Some("BIOS control: assign a profile and apply")
        } else if self.view.controlling() && self.status.as_ref().is_some_and(|block| block.channels[i].controlled != 1) {
            Some("The engine does not drive this header yet")
        } else {
            None
        }
    }

    /// Whether header `i` gets a Measure button.
    pub(super) fn can_measure(&self, i: usize) -> bool {
        self.unmeasurable(i).is_none()
    }

    /// The headers a Measure all would run, in the page's order.
    fn measurable(&self) -> Vec<usize> {
        fan_order::order(&self.edit, self.headers().len()).into_iter().filter(|&i| self.unmeasurable(i).is_none()).collect()
    }

    /// Whether a new measurement may start now.
    fn may_measure(&self) -> bool {
        // The run goes by the header settings the engine has, so it must have taken them.
        let known = self.configurations.is_none() || self.settings.demo || self.saved_accepted();
        known && !self.measuring() && !self.tuning_fans() && self.view.controlling() && !self.identify_busy()
    }

    /// Whether the last run of header `i` failed. An earlier result stays.
    fn measure_failed(&self, i: usize) -> bool {
        self.measure.failed[i].is_some()
    }

    pub(super) fn measure_enabled(&self, t: T) -> bool {
        match t {
            T::Measure | T::UseMeasured => true,
            T::MeasureAll => self.measuring() || (self.may_measure() && !self.measurable().is_empty()),
            T::MeasureFan(i) => match &self.measure.active {
                Some(active) => active.index == usize::from(i),
                None => self.may_measure() && self.unmeasurable(usize::from(i)).is_none(),
            },
            _ => false,
        }
    }

    pub(super) fn measure_row(&self, i: usize) -> Row<'_> {
        if let Some(active) = self.measure.active.as_ref().filter(|active| active.index == i) {
            return Row::Running { stage: active.run.stage(), duty: active.run.duty(), progress: active.run.progress() };
        }
        if self.measure.queue.contains(&i) {
            return Row::Waiting;
        }
        match (self.measure.stored.fan(i), self.unmeasurable(i)) {
            (Some(fan), _) => Row::Measured(fan),
            (None, _) if self.measure.failed[i].is_some() => Row::Failed,
            (None, Some(why)) => Row::Unavailable(why),
            (None, None) => Row::NotMeasured,
        }
    }

    /// The heading's second line.
    pub(super) fn measure_summary(&self) -> String {
        if let Some(active) = &self.measure.active {
            let name = logic::channel_of(&self.saved, active.index)
                .map_or(self.headers().get(active.index).map_or("", |header| header.name), |channel| channel.name.as_str());
            let waiting = match self.measure.queue.len() {
                0 => String::new(),
                n => format!(" · {n} waiting"),
            };
            return format!("Measuring {name} · {:.0}%{waiting}", active.run.progress() * 100.0);
        }
        if self.tuning_fans() {
            return "Tune fans is running".into();
        }
        if !self.view.controlling() {
            return "Start or resume the engine to measure".into();
        }
        let able = self.measurable();
        let measured = able.iter().filter(|&&i| self.measure.stored.fan(i).is_some()).count();
        format!("{measured} of {} measured", able.len())
    }

    /// The note under the card, and whether it reports trouble.
    pub(super) fn measure_note(&self) -> (String, bool) {
        match &self.measure.note {
            Some(note) => (note.clone(), true),
            None => (HELP.to_owned(), false),
        }
    }

    /// The headers with a profile that the stored measurements would change, as they would be.
    /// A header that was made a pump's or lost its speed signal since is none of them.
    pub(super) fn measured_changes(&self) -> Vec<Channel> {
        self.measure.stored.fans().iter().filter_map(|fan| {
            let index = usize::from(fan.index);
            let channel = logic::channel_of(&self.edit, index)?;
            self.edit.profile_for(channel)?;
            let header = self.headers().get(index)?;
            if !header.has_speed_signal(Some(channel)) || header.configured(Some(channel)).min_duty() > 0 {
                return None;
            }
            with_measured(fan, channel)
        }).collect()
    }

    fn use_measured(&mut self) {
        for next in self.measured_changes() {
            let index = usize::from(next.index);
            if let Some(channel) = self.edit.channels.iter_mut().find(|channel| channel.index == next.index) {
                *channel = next;
            }
            self.sync_start_stop(index);
        }
        self.sync_channels();
        self.after_edit();
    }

    /// Starts on the headers waiting, once no other program holds fans.
    fn begin_measuring(&mut self, headers: Vec<usize>, now: Instant) {
        let Some(origin) = self.status.as_ref().map(RunOrigin::from) else {
            self.measure.note = Some("The engine publishes no status.".into());
            return;
        };
        match self.source.turn() {
            Ok(turn) => {
                self.measure.turn = turn;
                self.measure.note = None;
                self.measure.queue = headers;
                self.next_measure(origin, now);
            }
            Err(why) => self.measure.note = Some(why),
        }
    }

    pub(super) fn measure_action(&mut self, t: T, now: Instant) {
        match t {
            T::Measure => {
                self.measure.open = true;
                self.load_measured();
            }
            T::UseMeasured => self.use_measured(),
            T::MeasureAll if self.measuring() => self.stop_measuring(),
            T::MeasureAll => self.begin_measuring(self.measurable(), now),
            T::MeasureFan(_) if self.measuring() => self.stop_measuring(),
            T::MeasureFan(i) => self.begin_measuring(vec![usize::from(i)], now),
            _ => {}
        }
    }

    /// Ends the running measurement and forgets the ones waiting. The fan goes back to its
    /// curve; the engine restarts it first if it rests.
    pub(super) fn stop_measuring(&mut self) {
        self.measure.queue.clear();
        if let Some(active) = self.measure.active.take() {
            let _ = self.source.command(Command::Hold(active.index as u8, None));
        }
        self.measure.turn = None;
    }

    /// Starts the next header waiting, skipping those that cannot run. Gives the turn back
    /// after the last one.
    fn next_measure(&mut self, origin: RunOrigin, now: Instant) {
        while !self.measure.queue.is_empty() {
            let index = self.measure.queue.remove(0);
            let Some(&header) = self.headers().get(index) else { continue };
            let started = Run::new(index, header, logic::channel_of(&self.saved, index), origin).and_then(|run| {
                let mut renewal = Renewal::default();
                renewal.due(run.duty(), now);
                self.source.command(Command::Hold(index as u8, Some(run.duty())))?;
                Ok(Active { index, run, origin, renewal, silent: None })
            });
            match started {
                Ok(active) => {
                    self.measure.failed[index] = None;
                    self.measure.active = Some(active);
                    return;
                }
                Err(why) => self.fail_measure(index, why),
            }
        }
        self.measure.turn = None;
    }

    fn fail_measure(&mut self, index: usize, why: String) {
        self.measure.note = Some(why.clone());
        self.measure.failed[index] = Some(why);
    }

    /// One window tick of a running measurement. True when there was one.
    pub(super) fn tick_measure(&mut self, now: Instant) -> bool {
        let Some(mut active) = self.measure.active.take() else { return false };
        let index = active.index;
        // A block that is no longer renewed is none: the run would wait on it for ever.
        let next = match self.status.as_ref().filter(|_| self.view.alive()) {
            Some(block) => {
                active.silent = None;
                active.run.tick(block)
            }
            None if now.duration_since(*active.silent.get_or_insert(now)) >= SILENT => {
                Next::Stopped("The engine publishes no status. It may have stopped.".into())
            }
            None => Next::Hold(active.run.duty()),
        };
        let outcome = match next {
            Next::Hold(duty) => {
                let posted = if active.renewal.due(duty, now) { self.source.command(Command::Hold(index as u8, Some(duty))) } else { Ok(()) };
                match posted {
                    Ok(()) => {
                        self.measure.active = Some(active);
                        return true;
                    }
                    Err(why) => {
                        self.measure.queue.clear();
                        Err(why)
                    }
                }
            }
            Next::Done(fan) => Ok(fan),
            Next::Failed(why) => Err(why),
            Next::Stopped(why) => {
                self.measure.queue.clear(); // whatever ended this hold ends the next one too
                Err(why)
            }
        };
        let _ = self.source.command(Command::Hold(index as u8, None));
        match outcome {
            Ok(fan) => self.store_measured(fan),
            Err(why) => self.fail_measure(index, why),
        }
        self.next_measure(active.origin, now);
        true
    }
}

#[cfg(test)]
impl FanApp {
    /// The Measure view as a picture shows it: `measured` stored, `running` part-way through
    /// its run and `waiting` behind it.
    pub fn measure_view_for_test(&mut self, measured: Vec<Fan>, running: usize, waiting: Vec<usize>) {
        use fanctl_core::status::{EngineState, HELD, StatusBlock};
        self.go_to_page(super::Page::Fans);
        self.start_stop = true;
        self.measure.open = true;
        self.load_measured();
        for fan in measured {
            self.measure.stored.set(fan);
        }
        let mut block = StatusBlock { state: EngineState::Running as u32, ..StatusBlock::default() };
        let origin = RunOrigin::from(&block);
        let mut run = Run::new(running, self.headers()[running], logic::channel_of(&self.saved, running), origin).unwrap();
        for tick in 1..=34 {
            (block.tick, block.unix_ms) = (tick, tick * 1000);
            let reading = &mut block.channels[running];
            (reading.identify, reading.controlled, reading.rpm_valid) = (HELD, 1, 1);
            (reading.applied_duty, reading.rpm) = (f32::from(run.duty()), 650 + 11 * u16::from(run.duty()));
            run.tick(&block);
        }
        self.measure.active = Some(Active { index: running, run, origin, renewal: Renewal::default(), silent: None });
        self.measure.queue = waiting;
    }
}

/// Where a row's cells start, as shares of the page's width.
fn columns(l: &Layout) -> [f32; 3] {
    [0.30, 0.44, 0.64].map(|share| l.left + share * l.width)
}

/// A row's Measure button.
pub(super) fn button_rect(l: &Layout, row: Rect) -> Rect {
    Rect::new(l.right - 16.0 - 88.0, row.cy() - 14.0, 88.0, 28.0)
}

pub(super) fn draw(app: &mut FanApp, p: &mut Painter, l: &Layout, focused: bool) {
    let pal = app.pal;
    let cy = l.f_card.y + 22.0;
    let x = l.left + 16.0;
    let [starts_x, runs_x, top_x] = columns(l);
    ui::caption(p, x, cy, "FAN / HEADER", pal.muted);
    ui::caption(p, starts_x, cy, "STARTS AT", pal.muted);
    ui::caption(p, runs_x, cy, "RUNS FROM", pal.muted);
    ui::caption(p, top_x, cy, "TOP SPEED", pal.muted);
    let headers = app.headers();
    for pos in l.f_visible.clone() {
        let i = l.order[pos];
        let header = headers[i];
        let channel = logic::channel_of(&app.edit, i);
        let row = l.c_reading[i];
        let button = l.m_fan[i];
        let cells_right = if button.w > 0.0 { button.x - 12.0 } else { l.right - 16.0 };
        if pos != l.f_visible.start {
            ui::divider(p, &pal, x, row.y, row.w);
        }
        let state = app.measure_row(i);
        let quiet = matches!(state, Row::Unavailable(_));
        let name = channel.map_or(header.name, |c| c.name.as_str());
        let name_w = starts_x - x - 10.0;
        p.text(Face::Semibold, 12.5, x, row.cy() - 7.0, name, if quiet { pal.muted } else { pal.text }, name_w);
        let failed = matches!(state, Row::Measured(_)) && app.measure_failed(i);
        let (under, color) = if failed { ("Last run failed", pal.danger) } else { (header.name, pal.muted) };
        p.text(Face::Ui, 11.0, x, row.cy() + 7.0, under, color, name_w);
        match state {
            Row::Running { stage, duty, progress } => {
                let rpm = app.status.as_ref().map(|block| block.channels[i]).filter(|reading| reading.rpm_valid == 1)
                    .map_or_else(String::new, |reading| format!(" · {} rpm", reading.rpm));
                let mut text = format!("{stage} · {duty}%{rpm}");
                if let Some(first) = text.get_mut(..1) {
                    first.make_ascii_uppercase();
                }
                p.text(Face::Ui, 12.5, starts_x, row.cy() - 7.0, &text, pal.text, cells_right - starts_x);
                ui::duty_bar(p, &pal, Rect::new(starts_x, row.cy() + 5.0, (cells_right - starts_x).max(0.0), 4.0), Some(progress * 100.0));
            }
            Row::Waiting => {
                p.text(Face::Ui, 12.5, starts_x, row.cy(), "Waiting", pal.muted, cells_right - starts_x);
            }
            Row::Measured(fan) => {
                let starts = fan.start_duty.map_or("—".into(), |duty| format!("{duty}%"));
                p.text(Face::Ui, 12.5, starts_x, row.cy(), &starts, pal.text, runs_x - starts_x - 8.0);
                let runs = format!("{}% · {} rpm", fan.min_duty, fan.min_rpm);
                p.text(Face::Ui, 12.5, runs_x, row.cy(), &runs, pal.text, top_x - runs_x - 8.0);
                p.text(Face::Ui, 12.5, top_x, row.cy(), &format!("{} rpm", fan.max_rpm), pal.text, cells_right - top_x);
            }
            Row::Failed => {
                p.text(Face::Ui, 12.5, starts_x, row.cy(), "Not measured: the last run failed", pal.danger, cells_right - starts_x);
            }
            Row::Unavailable(why) => {
                p.text(Face::Ui, 12.5, starts_x, row.cy(), why, pal.faint, cells_right - starts_x);
            }
            Row::NotMeasured => {
                p.text(Face::Ui, 12.5, starts_x, row.cy(), "Not measured", pal.faint, cells_right - starts_x);
            }
        }
        if button.w > 0.0 {
            let running = matches!(app.measure_row(i), Row::Running { .. });
            let label = if running { "Stop" } else { "Measure" };
            button::draw(p, &pal, button, label, if running { Kind::Primary } else { Kind::Subtle },
                app.button_look(T::MeasureFan(i as u8), l, focused));
        }
    }
    let (note, trouble) = app.measure_note();
    p.paragraph(Face::Ui, 12.0, l.f_note.x, l.f_note.y, l.f_note.w, &note, if trouble { pal.danger } else { pal.muted });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo::DemoStatus;
    use crate::logic::{MIN_H, MIN_W, Page};
    use crate::shm::StatusSource;
    use fanctl_core::board::{BoardIdentity, MSI_MPG_Z790_CARBON_WIFI as BOARD};
    use fanctl_core::config::Config;
    use fanctl_core::history::History;
    use fanctl_core::status::StatusBlock;
    use mdshared_text::Bitmap;
    use mdshared_ui::gfx::Gfx;

    /// The demo's engine on a clock of its own: a second a poll, however fast the test runs.
    struct Stepped {
        demo: DemoStatus,
        ms: u64,
        /// Another program holds fans.
        busy: bool,
    }

    impl StatusSource for Stepped {
        fn board_identity(&self) -> BoardIdentity {
            self.demo.board_identity()
        }

        fn poll(&mut self) -> Option<StatusBlock> {
            let mut block = self.demo.poll()?;
            self.ms += 1000;
            block.unix_ms = self.ms;
            Some(block)
        }

        fn poll_history(&mut self, _pid: Option<u32>, _history: &mut History) -> bool {
            false
        }

        fn command(&mut self, command: Command) -> Result<(), String> {
            self.demo.command(command)
        }

        fn turn(&self) -> Result<Option<Exclusive>, String> {
            if self.busy { Err("Another mdfan program is measuring or holding fans.".into()) } else { Ok(None) }
        }

        fn hand_back(&mut self) -> Result<u32, String> {
            Ok(0)
        }
    }

    struct Bench {
        app: FanApp,
        start: Instant,
        ticks: u64,
    }

    impl Bench {
        fn new() -> Self {
            Self::with(false)
        }

        fn with(busy: bool) -> Self {
            let config = Config::example();
            let source = Stepped { demo: DemoStatus::new(config.clone()), ms: 1_700_000_000_000, busy };
            let mut app = FanApp::new(config, false, None, Box::new(source), None);
            app.go_to_page(Page::Fans);
            app.start_stop = true;
            let mut bench = Self { app, start: Instant::now(), ticks: 0 };
            bench.tick();
            bench.app.measure_action(T::Measure, bench.now());
            bench
        }

        fn now(&self) -> Instant {
            self.start + Duration::from_secs(self.ticks)
        }

        /// One window tick: a poll, then the measurement's turn.
        fn tick(&mut self) -> bool {
            self.ticks += 1;
            let block = self.app.source.poll();
            let ms = block.as_ref().map_or(0, |block| block.unix_ms);
            self.app.step_for_test(block, ms);
            self.app.tick_measure(self.now())
        }

        fn run_to_end(&mut self) {
            for _ in 0..1500 {
                if !self.tick() {
                    return;
                }
            }
            panic!("the measurement never ended");
        }

        fn layout(&mut self) -> Layout {
            let mut bmp = Bitmap::new(MIN_W as u32, MIN_H as u32);
            let mut gfx = Gfx::new();
            let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
            let layout = Layout::compute(&mut p, &self.app, MIN_W, MIN_H);
            self.app.draw_all(&mut p, (MIN_W, MIN_H), false, true, |_, _| {});
            layout
        }
    }

    /// Header, Start and Stop of what the measurements would change.
    fn changes(app: &FanApp) -> Vec<(u8, u8, u8)> {
        app.measured_changes().iter().map(|channel| (channel.index, channel.start_duty, channel.stop_duty)).collect()
    }

    fn measured(min_duty: u8, start_duty: u8, start_ms: u32) -> Fan {
        Fan { index: 2, header: "SYS_FAN1".into(), max_rpm: 1500, min_duty, min_rpm: 500, stopped_at: Some(min_duty - 1), start_duty: Some(start_duty), start_ms,
            table: vec![(100, 1500), (min_duty, 500)], unix_s: 0 }
    }

    /// What the engine gives SYS_FAN1 each second at these temperatures, from rest, with the
    /// measurement applied to a channel of this Minimum and Stop.
    fn engine_output(fan: &Fan, (min_duty, stop_duty): (u8, u8), temps: &[f32]) -> Vec<u8> {
        use fanctl_core::config::{Curve, Function};
        let mut config = Config::example();
        let channel = &config.channels[2];
        let profile = config.profile_for(channel).unwrap().to_owned();
        let next = with_measured(fan, &Channel { min_duty, stop_duty, ..channel.clone() }).unwrap();
        config.channels[2] = next;
        let profile = config.profiles.iter_mut().find(|p| p.name == profile).unwrap();
        (profile.curve, profile.sensor) = (Curve::Graph, "cpu_package".into());
        profile.speed_profile = vec![(20.0, 0), (100.0, 100)];
        profile.function = Function::default();
        config.validate_for_board(Some(BOARD)).unwrap();
        let mut engine = fanctl_engine::Engine::with_headers(&config, Some(BOARD.headers));
        temps.iter().enumerate().map(|(second, temp)| {
            let inputs = fanctl_engine::Inputs { cpu_package: Some(*temp), gpu_core: Some(40.0) };
            engine.tick(second as f64, &inputs).channels[2].applied_duty.unwrap()
        }).collect()
    }

    #[test]
    fn a_fan_that_starts_slowly_gets_its_start_for_as_long_as_it_needs() {
        // It takes 4.2 seconds at 40% to turn, and 30% keeps it turning but never starts it.
        let out = engine_output(&measured(30, 40, 4_200), (0, 10), &[&[30.0; 3][..], &[48.0; 12]].concat());
        assert_eq!(&out[..3], [0, 0, 0], "{out:?}");
        assert!(out[3..8].iter().all(|duty| *duty >= 40), "{out:?}");
        assert!((30..40).contains(out.last().unwrap()), "then its curve: {out:?}");
        // A header takes ten seconds at most.
        assert_eq!(with_measured(&measured(30, 40, 14_950), &Config::example().channels[2]).unwrap().start_duration_ms, 10_000);
    }

    #[test]
    fn use_measured_leaves_no_fan_at_a_duty_that_stalls_it() {
        // Turns from 25%, stalls at 20%. Its curve asks for 23%.
        let fan = measured(25, 35, 2_000);
        // Meant to keep turning, it now runs where it does instead of at a Minimum it stalls at.
        assert!(engine_output(&fan, (20, 0), &[38.4; 6]).iter().all(|duty| *duty >= 25));
        assert!(engine_output(&fan, (40, 0), &[38.4; 6]).iter().all(|duty| *duty >= 40), "a higher Minimum stays");
        // Allowed to rest, it is switched off wherever it stands still, also at 23%. So it gets
        // its pulse once the curve asks for 30%, which keeps it turning but never starts it.
        for (stop, temp) in [(0, 32.0), (10, 32.0), (0, 38.4), (21, 38.4)] {
            let out = engine_output(&fan, (0, stop), &[44.0, 44.0, 44.0, 44.0, temp, temp, temp, temp, 44.0, 44.0]);
            assert!(out[6..8] == [0, 0] && out[8] >= 35, "Stop {stop} at {temp}: {out:?}");
        }
    }

    #[test]
    fn use_measured_starts_the_fan_after_every_duty_it_stands_still_at() {
        // Turns from 25% and starts at 35%. Whatever way the curve takes, no duty is between 0%
        // and 25%, and the first one after 0% starts the fan.
        let fan = measured(25, 35, 2_000);
        for step in [0.4_f32, 0.8, 2.0, 7.0, 23.0] {
            let up: Vec<f32> = (0..).map(|n| 24.0 + step * n as f32).take_while(|temp| *temp < 70.0).collect();
            let temps: Vec<f32> = up.iter().chain(up.iter().rev()).chain(&up).copied().collect();
            let out = engine_output(&fan, (0, 0), &temps);
            for pair in out.windows(2) {
                assert!(pair[1] == 0 || pair[1] >= if pair[0] == 0 { 35 } else { 25 }, "{step}: {out:?}");
            }
        }
    }

    #[test]
    fn use_measured_stops_no_fan_at_a_duty_that_keeps_it_turning() {
        // 24% stopped it and 25% did not.
        let fan = measured(25, 35, 2_000);
        let channel = Channel { min_duty: 0, stop_duty: 0, ..Config::example().channels[2].clone() };
        let next = with_measured(&fan, &channel).unwrap();
        assert_eq!((next.start_duty, next.start_duration_ms, next.stop_duty, next.min_duty), (35, 2_000, 25, 0));
        assert_eq!(with_measured(&fan, &next), None, "nothing left to use");
        let out = engine_output(&fan, (0, 0), &[40.0; 6]);
        assert!(out.iter().all(|duty| *duty >= 25), "{out:?}");
        // One the user has set is raised as far, and a higher one stays.
        for (set, stop) in [(10, 25), (25, 25), (30, 30)] {
            assert_eq!(with_measured(&fan, &Channel { stop_duty: set, ..channel.clone() }).unwrap().stop_duty, stop);
        }
        // With a Minimum the fan never rests, so Stop stays as it is.
        assert_eq!(with_measured(&fan, &Channel { min_duty: 20, ..channel.clone() }).unwrap().stop_duty, 0);
        // One that hunts from 18% to 23% turns there: it is not switched off, and a Minimum keeps
        // it above that.
        let hunts = Fan { stopped_at: Some(17), ..measured(24, 35, 2_000) };
        assert_eq!(with_measured(&hunts, &channel).unwrap().stop_duty, 18);
        assert_eq!(with_measured(&hunts, &Channel { min_duty: 18, ..channel }).unwrap().min_duty, 24);
    }

    #[test]
    fn a_measurement_that_cannot_be_stored_outlives_the_page() {
        let dir = std::env::temp_dir().join(format!("mdfan-unsaved-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(fanctl_core::calibration::FILE);
        std::fs::write(&file, "not json").unwrap();
        let mut bench = Bench::new();
        bench.app.measure.root = Some(dir.clone());
        bench.app.measure_action(T::MeasureFan(2), bench.now());
        bench.run_to_end();
        assert!(bench.app.measure_note().0.starts_with("The measurement could not be stored"));
        bench.app.load_measured();
        assert!(matches!(bench.app.measure_row(2), Row::Measured(_)), "opening the page again keeps it");
        // The next result that can be stored takes it along.
        std::fs::remove_file(&file).unwrap();
        bench.app.measure_action(T::MeasureFan(0), bench.now());
        bench.run_to_end();
        let stored = Calibrations::load(&dir, BOARD).unwrap();
        assert!(stored.fan(0).is_some() && stored.fan(2).is_some(), "{stored:?}");
        // Stored now, it gives way to what another program puts in the file.
        std::fs::remove_file(&file).unwrap();
        bench.app.load_measured();
        assert_eq!(bench.app.measure_row(2), Row::NotMeasured);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_measurement_that_was_never_stored_does_not_replace_a_newer_one() {
        let dir = std::env::temp_dir().join(format!("mdfan-newer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(fanctl_core::calibration::FILE);
        std::fs::write(&file, "not json").unwrap();
        let mut bench = Bench::new();
        bench.app.measure.root = Some(dir.clone());
        bench.app.measure_action(T::MeasureFan(2), bench.now());
        bench.run_to_end();
        let unsaved = bench.app.calibrations().fan(2).unwrap().clone();
        // The view stays open while a terminal measures the same fan again.
        std::fs::remove_file(&file).unwrap();
        let newer = Fan { unix_s: unsaved.unix_s + 1, ..unsaved };
        Calibrations::store(&dir, BOARD, newer.clone()).unwrap();
        bench.app.measure_action(T::MeasureFan(0), bench.now());
        bench.run_to_end();
        let stored = Calibrations::load(&dir, BOARD).unwrap();
        assert!(stored.fan(0).is_some());
        assert_eq!(stored.fan(2), Some(&newer));
        assert_eq!(bench.app.calibrations(), &stored, "the view shows what the file has");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn bios_header() -> usize {
        Config::example().channels.iter().find(|c| c.profile.is_none()).map(|c| usize::from(c.index)).unwrap()
    }

    #[test]
    fn a_measured_fan_fills_start_and_the_stop_of_a_fan_that_may_rest() {
        let mut bench = Bench::new();
        assert_eq!(bench.app.measure_row(2), Row::NotMeasured);
        assert!(matches!(bench.app.measure_row(bios_header()), Row::Unavailable(_)));
        assert!(bench.app.measure_enabled(T::MeasureFan(2)) && bench.app.measure_enabled(T::MeasureAll));
        assert!(!bench.app.measure_enabled(T::MeasureFan(bios_header() as u8)));
        assert_eq!(bench.app.measure_summary(), format!("0 of {} measured", bench.app.measurable().len()));

        bench.app.measure_action(T::MeasureFan(2), bench.now());
        assert!(bench.app.measuring());
        assert!(bench.tick());
        bench.tick();
        // While it runs: the row says so, the Overview shows the hold, and nothing else starts.
        assert!(matches!(bench.app.measure_row(2), Row::Running { duty: 100, .. }));
        assert!(bench.app.measure_summary().starts_with("Measuring Rear"), "{}", bench.app.measure_summary());
        assert!(bench.app.overview.rows[2].chip.ends_with("· held"), "{}", bench.app.overview.rows[2].chip);
        assert!(!bench.app.overview.rows[0].chip.contains("held"));
        assert!(!bench.app.measure_enabled(T::MeasureFan(0)));
        assert!(bench.app.measure_enabled(T::MeasureFan(2)) && bench.app.measure_enabled(T::MeasureAll), "they read Stop");
        let layout = bench.layout();
        assert!(!bench.app.enabled(T::Identify(0), &layout));

        bench.run_to_end();
        // The demo's SYS_FAN1 stops below 22% and starts from rest at 32%.
        let Row::Measured(fan) = bench.app.measure_row(2) else { panic!("{:?}", bench.app.measure_row(2)) };
        assert_eq!((fan.min_duty, fan.stops(), fan.start_duty), (22, true, Some(32)));
        assert!(fan.max_rpm > 1700 && fan.min_rpm > 700, "{fan:?}");
        assert_eq!(bench.app.measure_note(), (HELP.to_owned(), false));
        bench.tick();
        assert!(!bench.app.status.unwrap().channels[2].held(), "the hold is over");
        assert!(bench.app.status.unwrap().channels[2].rpm > 0);

        // Start / Stop offers the values; using them is an edit like any other. The header has
        // a Minimum, so it gets no Stop.
        assert_eq!(changes(&bench.app), [(2, 32, 0)]);
        bench.app.measure.open = false;
        let layout = bench.layout();
        assert!(layout.use_measured.w > 0.0 && layout.use_measured.right() < layout.measure.x);
        assert!(layout.measure.right() < layout.start_stop.x);
        bench.app.measure_action(T::UseMeasured, bench.now());
        let channel = &bench.app.edit.channels[2];
        assert_eq!((channel.start_duty, channel.stop_duty), (32, 0));
        assert!((1_000..=4_000).contains(&channel.start_duration_ms) && channel.start_duration_ms.is_multiple_of(100), "{channel:?}");
        assert_eq!(bench.app.nums[T::StartDuration(2).num_slot().unwrap()].nf.value(), f64::from(channel.start_duration_ms));
        assert_eq!(bench.app.nums[T::StartDuty(2).num_slot().unwrap()].nf.value(), 32.0);
        assert!(!bench.app.pending.is_empty());
        assert_eq!(bench.app.measured_changes(), []);
        assert_eq!(bench.layout().use_measured.w, 0.0, "nothing left to use");
        bench.app.do_revert();
        assert_eq!(changes(&bench.app), [(2, 32, 0)]);
        bench.app.edit.channels[2].min_duty = 0;
        bench.app.measure_action(T::UseMeasured, bench.now());
        assert_eq!(bench.app.nums[T::StopDuty(2).num_slot().unwrap()].nf.value(), 22.0);
        assert_eq!(bench.app.measured_changes(), [], "nothing left to use");
        bench.app.do_revert();
        // Made a header without a speed signal since, it keeps what it has.
        bench.app.edit.channels[2].tach = false;
        assert_eq!(changes(&bench.app), []);
    }

    #[test]
    fn a_pump_is_measured_above_its_floor_and_changes_no_start_or_stop() {
        let mut bench = Bench::new();
        bench.app.measure_action(T::MeasureFan(1), bench.now());
        let mut lowest = 100.0_f32;
        for _ in 0..1500 {
            if !bench.tick() {
                break;
            }
            let reading = bench.app.status.unwrap().channels[1];
            if reading.held() {
                lowest = lowest.min(reading.applied_duty);
            }
        }
        assert_eq!(lowest, 50.0);
        let Row::Measured(fan) = bench.app.measure_row(1) else { panic!("{:?}", bench.app.measure_row(1)) };
        assert_eq!((fan.min_duty, fan.stops(), fan.start_duty), (50, false, None));
        assert_eq!(with_measured(fan, &bench.app.edit.channels[1]), None);
        assert_eq!(bench.app.measured_changes(), []);
    }

    #[test]
    fn measure_all_runs_every_fan_in_turn_and_stop_ends_it() {
        let mut bench = Bench::new();
        let able = bench.app.measurable();
        assert!(able.len() >= 3 && !able.contains(&bios_header()), "{able:?}");
        assert!(able.iter().all(|&i| i < bench.app.headers().len()), "only headers the board has: {able:?}");
        assert_eq!(bench.app.unmeasured(), able.len());
        bench.app.measure_action(T::MeasureAll, bench.now());
        assert!(matches!(bench.app.measure_row(able[0]), Row::Running { .. }));
        assert_eq!(bench.app.measure_row(able[1]), Row::Waiting);
        let layout = bench.layout();
        assert_eq!(layout.m_fan[able[1]].w, 0.0, "a waiting fan has no button");
        assert!(layout.m_fan[able[0]].w > 0.0);
        assert!(bench.app.measure_summary().ends_with(&format!("· {} waiting", able.len() - 1)), "{}", bench.app.measure_summary());
        // The first one done, the second runs.
        for _ in 0..1500 {
            bench.tick();
            if matches!(bench.app.measure_row(able[0]), Row::Measured(_)) {
                break;
            }
        }
        assert!(matches!(bench.app.measure_row(able[1]), Row::Running { .. }));
        bench.tick();
        bench.tick();
        assert!(bench.app.status.unwrap().channels[able[1]].held());
        // Stop: the hold ends, the rest is forgotten, what was measured stays.
        bench.app.measure_action(T::MeasureAll, bench.now());
        assert!(!bench.app.measuring());
        assert!(!bench.tick());
        assert!(!bench.app.status.unwrap().channels[able[1]].held());
        assert_eq!(bench.app.measure_row(able[1]), Row::NotMeasured);
        assert_eq!(bench.app.measure_row(able[2]), Row::NotMeasured);
        assert!(matches!(bench.app.measure_row(able[0]), Row::Measured(_)));
        assert_eq!(bench.app.measure_summary(), format!("1 of {} measured", able.len()));
    }

    #[test]
    fn a_run_the_engine_ends_fails_with_its_reason_and_drops_the_rest() {
        let mut bench = Bench::new();
        bench.app.measure_action(T::MeasureAll, bench.now());
        let first = bench.app.measurable()[0];
        for _ in 0..6 {
            bench.tick();
        }
        bench.app.source.command(Command::Pause).unwrap();
        for _ in 0..30 {
            if !bench.tick() {
                break;
            }
        }
        assert!(!bench.app.measuring(), "nothing else runs on a paused engine");
        assert_eq!(bench.app.measure_row(first), Row::Failed);
        let (note, trouble) = bench.app.measure_note();
        assert!(trouble && note.contains("stopped: the engine ended the hold"), "{note}");
        assert_eq!(bench.app.measure_summary(), "Start or resume the engine to measure");
        assert!(!bench.app.measure_enabled(T::MeasureAll) && !bench.app.measure_enabled(T::MeasureFan(first as u8)));
        bench.layout();
        // Resumed, the fan can be measured again and the note clears.
        bench.app.source.command(Command::Resume).unwrap();
        bench.tick();
        assert!(bench.app.measure_enabled(T::MeasureFan(first as u8)));
        bench.app.measure_action(T::MeasureFan(first as u8), bench.now());
        assert!(!bench.app.measure_note().1);
        assert!(matches!(bench.app.measure_row(first), Row::Running { .. }));
    }

    /// A tick with the engine's status changed on the way.
    fn tick_with(bench: &mut Bench, change: impl FnOnce(&mut StatusBlock)) -> bool {
        bench.ticks += 1;
        let mut block = bench.app.source.poll().unwrap();
        change(&mut block);
        let ms = block.unix_ms;
        bench.app.step_for_test(Some(block), ms);
        bench.app.tick_measure(bench.now())
    }

    #[test]
    fn measure_all_keeps_the_planning_status_for_every_fan() {
        for later_fan in [false, true] {
            for restart in [false, true] {
                let mut bench = Bench::new();
                let headers = bench.app.measurable();
                bench.app.measure_action(T::MeasureAll, bench.now());
                if later_fan {
                    for _ in 0..300 {
                        if bench.app.measure.active.as_ref().is_some_and(|active| active.index == headers[1]) {
                            break;
                        }
                        assert!(bench.tick());
                    }
                    assert_eq!(bench.app.measure.active.as_ref().unwrap().index, headers[1]);
                    assert!(matches!(bench.app.measure_row(headers[0]), Row::Measured(_)));
                }
                tick_with(&mut bench, |block| {
                    if restart { block.pid += 1; } else { block.config_revision ^= 1; }
                });
                assert!(!bench.app.measuring() && bench.app.measure.queue.is_empty(), "later fan: {later_fan}, restart: {restart}");
                let why = if restart { "the engine was restarted" } else { "the engine took a changed configuration" };
                assert!(bench.app.measure_note().0.contains(why), "{:?}", bench.app.measure_note());
                bench.tick();
                assert!(!bench.app.status.unwrap().channels.iter().any(|channel| channel.held()));
            }
        }
    }

    #[test]
    fn a_damaged_start_duration_is_capped_before_rounding() {
        let config = Config::example();
        let fan = measured(25, 35, u32::MAX);
        assert_eq!(with_measured(&fan, &config.channels[2]).unwrap().start_duration_ms, 10_000);
    }

    #[test]
    fn what_ends_one_hold_ends_the_whole_batch() {
        type Change = fn(&mut StatusBlock);
        let changes: [(&str, Change); 3] = [
            ("a temperature reached 100 °C", |block| {
                for channel in &mut block.channels {
                    channel.identify = if channel.held() { fanctl_core::status::AFTER_HOLD } else { 0 };
                }
                block.set_message("Holds ended: a temperature reached 100 °C.");
            }),
            ("the engine took a changed configuration", |block| block.config_revision ^= 1),
            ("the engine was restarted", |block| block.pid += 1),
        ];
        for (why, change) in changes {
            let mut bench = Bench::new();
            bench.app.measure_action(T::MeasureAll, bench.now());
            for _ in 0..6 {
                bench.tick();
            }
            tick_with(&mut bench, change);
            assert!(!bench.app.measuring(), "{why}: no other fan is slowed after it");
            assert!(bench.app.measure.queue.is_empty());
            let (note, trouble) = bench.app.measure_note();
            assert!(trouble && note.contains(why), "{note}");
        }
    }

    #[test]
    fn an_engine_that_hangs_ends_the_run() {
        let mut bench = Bench::new();
        bench.app.measure_action(T::MeasureAll, bench.now());
        for _ in 0..6 {
            bench.tick();
        }
        // The section still gives its last block, which is no longer renewed.
        let block = bench.app.status;
        for seconds in 1..=60 {
            bench.ticks += 1;
            bench.app.step_for_test(block, block.unwrap().unix_ms + seconds * 1000);
            if !bench.app.tick_measure(bench.now()) {
                break;
            }
        }
        assert!(!bench.app.measuring());
        assert!(bench.app.measure_note().0.contains("publishes no status"), "{:?}", bench.app.measure_note());
    }

    #[test]
    fn a_measurement_waits_for_its_turn() {
        let mut bench = Bench::with(true);
        bench.app.measure_action(T::MeasureAll, bench.now());
        assert!(!bench.app.measuring() && bench.app.measure.queue.is_empty());
        assert_eq!(bench.app.measure_note(), ("Another mdfan program is measuring or holding fans.".into(), true));
        assert!(!bench.app.status.unwrap().channels.iter().any(|channel| channel.held()));
    }

    #[test]
    fn a_failed_run_keeps_the_earlier_result_and_says_so() {
        let mut bench = Bench::new();
        bench.app.measure_action(T::MeasureFan(2), bench.now());
        bench.run_to_end();
        assert!(!bench.app.measure_failed(2));
        bench.app.measure_action(T::MeasureFan(2), bench.now());
        bench.tick();
        bench.tick();
        tick_with(&mut bench, |block| block.pid += 1);
        assert!(matches!(bench.app.measure_row(2), Row::Measured(_)) && bench.app.measure_failed(2));
        bench.layout();
        bench.tick();
        bench.app.measure_action(T::MeasureFan(2), bench.now());
        assert!(!bench.app.measure_failed(2), "until it runs again");
    }

    #[test]
    fn measurements_are_kept_for_the_board_and_read_again() {
        let dir = std::env::temp_dir().join(format!("mdfan-measure-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut bench = Bench::new();
        bench.app.measure.root = Some(dir.clone());
        bench.app.load_measured();
        bench.app.measure_action(T::MeasureFan(2), bench.now());
        bench.run_to_end();
        assert!(!bench.app.measure_note().1, "{:?}", bench.app.measure_note());
        let stored = Calibrations::load(&dir, BOARD).unwrap();
        assert_eq!(stored.fan(2).map(|fan| (fan.min_duty, fan.start_duty)), Some((22, Some(32))));
        // Another window, or the same one later, starts from the file.
        let mut later = Bench::new();
        assert_eq!(later.app.measure_row(2), Row::NotMeasured);
        later.app.measure.root = Some(dir.clone());
        later.app.load_measured();
        assert!(matches!(later.app.measure_row(2), Row::Measured(_)));
        assert_eq!(changes(&later.app), [(2, 32, 0)]);
        // A file that cannot be read says so and measures from nothing.
        std::fs::write(dir.join(fanctl_core::calibration::FILE), "not json").unwrap();
        later.app.load_measured();
        assert_eq!(later.app.measure_row(2), Row::NotMeasured);
        assert!(later.app.measure_note().0.starts_with("The stored measurements could not be read"));
        // And a new result does not replace it.
        later.app.measure_action(T::MeasureFan(2), later.now());
        later.run_to_end();
        assert!(matches!(later.app.measure_row(2), Row::Measured(_)));
        assert!(later.app.measure_note().0.starts_with("The measurement could not be stored"));
        assert_eq!(std::fs::read_to_string(dir.join(fanctl_core::calibration::FILE)).unwrap(), "not json");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_measure_view_fits_the_smallest_window() {
        let mut bench = Bench::new();
        let layout = bench.layout();
        assert!(layout.measure_all.w > 0.0 && layout.measure_all.right() < layout.start_stop.x);
        assert_eq!((layout.measure.w, layout.use_measured.w), (0.0, 0.0));
        let [starts, runs, top] = columns(&layout);
        for pos in layout.f_visible.clone() {
            let i = layout.order[pos];
            let button = layout.m_fan[i];
            assert_eq!(button.w > 0.0, bench.app.can_measure(i), "{i}");
            assert_eq!(layout.thresholds[i][0].w, 0.0, "no Start / Stop field under the view");
            if button.w > 0.0 {
                assert!(button.right() <= layout.right - 16.0 && button.bottom() < layout.f_note.y);
                assert!(starts + 70.0 < runs && runs + 110.0 < top && top + 80.0 < button.x, "{starts} {runs} {top} {}", button.x);
                assert_eq!(bench.app.plain_target(&layout, button.cx(), button.cy()), Some(T::MeasureFan(i as u8)));
            }
        }
        assert_eq!(bench.app.plain_target(&layout, layout.measure_all.cx(), layout.measure_all.cy()), Some(T::MeasureAll));
        // Done goes back to Start / Stop, and leaving the page closes both.
        assert!(bench.app.measure.open && bench.app.start_stop);
        bench.app.go_to_page(Page::Overview);
        assert!(!bench.app.measure.open && !bench.app.start_stop);
    }
}
