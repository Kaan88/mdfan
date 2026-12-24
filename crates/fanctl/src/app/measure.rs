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
use fanctl_core::config::CHANNEL_COUNT;
use fanctl_core::hold::Renewal;
use mdshared_ui::controls::button::{self, Kind};
use mdshared_ui::gfx::{Face, Painter, Rect};

use super::{FanApp, Layout, T, fan_order, logic, ui};
use crate::engine::Command;

pub(super) const HELP: &str = "Measuring takes about two minutes a fan: full speed, then slower in steps until the fan stops, a restart, and up again until it starts. A pump is never run below 50%. Keep the PC idle: the fan's curve is off meanwhile, and the engine ends the measurement if a temperature reaches 100 °C. Results are kept for this board. On Start / Stop, Use measured fills Start and Stop from them.";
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
    /// The board `stored` belongs to.
    board: Option<&'static str>,
    active: Option<Active>,
    /// Headers still to measure after the active one.
    queue: Vec<usize>,
    /// Why a header's last run failed, until it runs again.
    failed: [Option<String>; CHANNEL_COUNT],
    /// The latest trouble: a failed run, or the file.
    note: Option<String>,
}

struct Active {
    index: usize,
    run: Run,
    renewal: Renewal,
    /// Since when the engine publishes no status.
    silent: Option<Instant>,
}

/// The Start and Stop a measurement gives a header: the duty that starts the fan from rest
/// and the lowest duty it keeps turning at. `None` for a fan that was never stopped (a pump,
/// or a fan that turns at 0%): there is nothing to start and nothing to stop.
pub(super) fn start_stop(fan: &Fan) -> Option<(u8, u8)> {
    fan.stops.then(|| (fan.start_duty.unwrap_or(fan.min_duty).max(fan.min_duty), fan.min_duty))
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

    fn store_measured(&mut self) {
        if let Some(root) = &self.measure.root
            && let Err(error) = self.measure.stored.save(root)
        {
            self.measure.note = Some(format!("The measurement could not be stored: {error}"));
        }
    }

    /// Why header `i` cannot be measured at all; `None` when it can, once the engine controls
    /// the fans. The engine's own configuration counts, not the pending edits.
    fn unmeasurable(&self, i: usize) -> Option<&'static str> {
        let header = self.headers().get(i)?;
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
        !self.measuring() && !self.tuning_fans() && self.view.controlling() && !self.identify_busy()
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

    /// The Start and Stop the stored measurements would change, per header with a profile.
    pub(super) fn measured_changes(&self) -> Vec<(usize, u8, u8)> {
        self.measure.stored.fans().iter().filter_map(|fan| {
            let index = usize::from(fan.index);
            let channel = logic::channel_of(&self.edit, index)?;
            self.edit.profile_for(channel)?;
            let (start, stop) = start_stop(fan)?;
            ((channel.start_duty, channel.stop_duty) != (start, stop)).then_some((index, start, stop))
        }).collect()
    }

    fn use_measured(&mut self) {
        for (index, start, stop) in self.measured_changes() {
            if let Some(channel) = self.edit.channels.iter_mut().find(|channel| usize::from(channel.index) == index) {
                (channel.start_duty, channel.stop_duty) = (start, stop);
            }
            self.sync_start_stop(index);
        }
        self.after_edit();
    }

    pub(super) fn measure_action(&mut self, t: T, now: Instant) {
        match t {
            T::Measure => {
                self.measure.open = true;
                self.load_measured();
            }
            T::UseMeasured => self.use_measured(),
            T::MeasureAll if self.measuring() => self.stop_measuring(),
            T::MeasureAll => {
                self.measure.queue = self.measurable();
                self.next_measure(now);
            }
            T::MeasureFan(_) if self.measuring() => self.stop_measuring(),
            T::MeasureFan(i) => {
                self.measure.queue = vec![usize::from(i)];
                self.next_measure(now);
            }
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
    }

    /// Starts the next header waiting, skipping those that cannot run.
    fn next_measure(&mut self, now: Instant) {
        while !self.measure.queue.is_empty() {
            let index = self.measure.queue.remove(0);
            let Some(&header) = self.headers().get(index) else { continue };
            self.measure.note = None;
            let started = Run::new(index, header, logic::channel_of(&self.saved, index)).and_then(|run| {
                let mut renewal = Renewal::default();
                renewal.due(run.duty(), now);
                self.source.command(Command::Hold(index as u8, Some(run.duty())))?;
                Ok(Active { index, run, renewal, silent: None })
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
    }

    fn fail_measure(&mut self, index: usize, why: String) {
        // An engine that is not controlling the fans measures no other header either.
        if !self.view.controlling() {
            self.measure.queue.clear();
        }
        self.measure.note = Some(why.clone());
        self.measure.failed[index] = Some(why);
    }

    /// One window tick of a running measurement. True when there was one.
    pub(super) fn tick_measure(&mut self, now: Instant) -> bool {
        let Some(mut active) = self.measure.active.take() else { return false };
        let index = active.index;
        let next = match &self.status {
            Some(block) => {
                active.silent = None;
                active.run.tick(block)
            }
            None if now.duration_since(*active.silent.get_or_insert(now)) >= SILENT => {
                Next::Failed("The engine publishes no status. It may have stopped.".into())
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
                    Err(why) => Err(why),
                }
            }
            Next::Done(fan) => Ok(fan),
            Next::Failed(why) => Err(why),
        };
        let _ = self.source.command(Command::Hold(index as u8, None));
        match outcome {
            Ok(fan) => {
                self.measure.stored.set(fan);
                self.store_measured();
            }
            Err(why) => self.fail_measure(index, why),
        }
        self.next_measure(now);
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
        let mut run = Run::new(running, self.headers()[running], logic::channel_of(&self.saved, running)).unwrap();
        let mut block = StatusBlock { state: EngineState::Running as u32, ..StatusBlock::default() };
        for tick in 1..=34 {
            (block.tick, block.unix_ms) = (tick, tick * 1000);
            let reading = &mut block.channels[running];
            (reading.identify, reading.controlled, reading.rpm_valid) = (HELD, 1, 1);
            (reading.applied_duty, reading.rpm) = (f32::from(run.duty()), 650 + 11 * u16::from(run.duty()));
            run.tick(&block);
        }
        self.measure.active = Some(Active { index: running, run, renewal: Renewal::default(), silent: None });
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
        p.text(Face::Ui, 11.0, x, row.cy() + 7.0, header.name, pal.muted, name_w);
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
            let config = Config::example();
            let source = Stepped { demo: DemoStatus::new(config.clone()), ms: 1_700_000_000_000 };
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

    fn bios_header() -> usize {
        Config::example().channels.iter().find(|c| c.profile.is_none()).map(|c| usize::from(c.index)).unwrap()
    }

    #[test]
    fn a_measured_fan_fills_start_and_stop() {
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
        assert_eq!((fan.min_duty, fan.stops, fan.start_duty), (25, true, Some(35)));
        assert!(fan.max_rpm > 1700 && fan.min_rpm > 900, "{fan:?}");
        assert_eq!(bench.app.measure_note(), (HELP.to_owned(), false));
        bench.tick();
        assert!(!bench.app.status.unwrap().channels[2].held(), "the hold is over");
        assert!(bench.app.status.unwrap().channels[2].rpm > 0);

        // Start / Stop offers the values; using them is an edit like any other.
        assert_eq!(bench.app.measured_changes(), [(2, 35, 25)]);
        bench.app.measure.open = false;
        let layout = bench.layout();
        assert!(layout.use_measured.w > 0.0 && layout.use_measured.right() < layout.measure.x);
        assert!(layout.measure.right() < layout.start_stop.x);
        bench.app.measure_action(T::UseMeasured, bench.now());
        let channel = &bench.app.edit.channels[2];
        assert_eq!((channel.start_duty, channel.stop_duty), (35, 25));
        assert_eq!(bench.app.nums[T::StopDuty(2).num_slot().unwrap()].nf.value(), 25.0);
        assert!(!bench.app.pending.is_empty());
        assert_eq!(bench.app.measured_changes(), []);
        assert_eq!(bench.layout().use_measured.w, 0.0, "nothing left to use");
        bench.app.do_revert();
        assert_eq!(bench.app.measured_changes(), [(2, 35, 25)]);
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
        assert_eq!((fan.min_duty, fan.stops, fan.start_duty), (50, false, None));
        assert_eq!(start_stop(fan), None);
        assert_eq!(bench.app.measured_changes(), []);
    }

    #[test]
    fn measure_all_runs_every_fan_in_turn_and_stop_ends_it() {
        let mut bench = Bench::new();
        let able = bench.app.measurable();
        assert!(able.len() >= 3 && !able.contains(&bios_header()), "{able:?}");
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
        assert_eq!(stored.fan(2).map(|fan| (fan.min_duty, fan.start_duty)), Some((25, Some(35))));
        // Another window, or the same one later, starts from the file.
        let mut later = Bench::new();
        assert_eq!(later.app.measure_row(2), Row::NotMeasured);
        later.app.measure.root = Some(dir.clone());
        later.app.load_measured();
        assert!(matches!(later.app.measure_row(2), Row::Measured(_)));
        assert_eq!(later.app.measured_changes(), [(2, 35, 25)]);
        // A file that cannot be read says so and measures from nothing.
        std::fs::write(dir.join(fanctl_core::calibration::FILE), "not json").unwrap();
        later.app.load_measured();
        assert_eq!(later.app.measure_row(2), Row::NotMeasured);
        assert!(later.app.measure_note().0.starts_with("The stored measurements could not be read"));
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