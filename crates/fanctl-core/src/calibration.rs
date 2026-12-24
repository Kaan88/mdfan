//! Fan calibration: what one fan does at each duty, found by holding its header (`MSG_HOLD`
//! in [`control`](crate::control)) and watching its speed.
//!
//! Pure. A [`Run`] is fed one status block per engine tick and answers with the duty to hold
//! next. Whoever drives it posts the hold and keeps it renewed ([`hold`](crate::hold)); the
//! window and `fanctl-poc calibrate` drive it the same way. The engine keeps every limit of
//! the hold. A run only asks, and fails when the engine ends the hold.
//!
//! The run: full duty, then down in steps of [`STEP`] to the header's minimum (0%, or 50% for
//! a pump, which is never stopped), noting the settled speed at each. If a duty stops the
//! fan, it is restarted at full duty and the half step above is tried from a turning fan.
//! Then, from rest, the duty is raised in half steps until the fan starts.

use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::board::{BoardDescription, Header};
use crate::config::Channel;
use crate::hold;
use crate::status::StatusBlock;

/// The step of the sweep down from full duty, in percent. Stop and start are found to half
/// of it.
pub const STEP: u8 = 10;
const HALF: u8 = STEP / 2;
/// The engine takes a hold on its next tick, at most five seconds away.
const APPLY_MS: u64 = 12_000;
/// The shortest time at a duty before its speed counts.
const SETTLE_MS: u64 = 4_000;
/// How long a speed may take to steady before the last readings are taken as they are.
const SETTLE_MAX_MS: u64 = 20_000;
/// Zero readings count as a stop after this long at a duty.
const STOP_MS: u64 = 4_000;
/// How long a duty gets to start a fan from rest.
const START_MS: u64 = 6_000;
/// No speed reading for this long fails the run.
const MISSING_MS: u64 = 8_000;
const RUN_MAX_MS: u64 = 600_000;
/// Readings that must agree for a speed to count as steady, and the least time between
/// two of them: a fast poll would otherwise judge a fan by one second of its run.
const SAMPLES: usize = 3;
const SAMPLE_MS: u64 = 900;
pub const FILE: &str = "calibration.json";
const MAX_BYTES: u64 = 64 * 1024;
const MAX_TABLE: usize = 32;

/// What calibration found for the fan on one header.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fan {
    /// Board header index and name.
    pub index: u8,
    pub header: String,
    /// Speed at full duty.
    pub max_rpm: u16,
    /// The lowest tested duty at which the fan kept turning, and its speed there.
    pub min_duty: u8,
    pub min_rpm: u16,
    /// A lower duty stopped it. False for a pump, which is never tested below its minimum,
    /// and for a fan that still turns at 0%.
    pub stops: bool,
    /// The lowest tested duty that started it from rest; `None` when it never stopped.
    pub start_duty: Option<u8>,
    /// Settled speed per duty, from full duty down.
    pub table: Vec<(u8, u16)>,
    /// When it was measured, in seconds since the Unix epoch.
    pub unix_s: u64,
}

impl Fan {
    /// The speed expected at `duty`, between the measured points; `None` below the lowest
    /// steady duty of a fan that stops.
    pub fn rpm_at(&self, duty: u8) -> Option<u16> {
        if duty < self.min_duty {
            return (!self.stops).then_some(self.min_rpm);
        }
        let above = self.table.iter().rev().find(|(d, _)| *d >= duty)?;
        let below = self.table.iter().find(|(d, _)| *d <= duty)?;
        if above.0 == below.0 {
            return Some(above.1);
        }
        let share = f32::from(duty - below.0) / f32::from(above.0 - below.0);
        Some((f32::from(below.1) + (f32::from(above.1) - f32::from(below.1)) * share).round() as u16)
    }

    fn valid(&self, board: &BoardDescription) -> bool {
        board.headers.get(usize::from(self.index)).is_some_and(|header| header.name == self.header)
            && self.max_rpm > 0
            && self.min_duty <= 100
            && self.start_duty.is_none_or(|duty| duty <= 100)
            && !self.table.is_empty()
            && self.table.len() <= MAX_TABLE
            && self.table[0].0 == 100
            && self.table.windows(2).all(|pair| pair[0].0 > pair[1].0)
            && self.table.iter().any(|(duty, _)| *duty == self.min_duty)
    }
}

/// What a tick of a [`Run`] asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next {
    /// Keep the header held at this duty.
    Hold(u8),
    /// End the hold: the fan is measured.
    Done(Fan),
    /// End the hold: the run cannot go on, for this reason.
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Down from full duty in steps, noting each settled speed.
    Down,
    /// A duty stopped the fan: full duty until it turns again.
    Kick,
    /// The half step above the duty that stopped it, from a turning fan.
    Half,
    /// 0% until it rests.
    Rest,
    /// Up in half steps until it starts.
    Start,
}

enum Seen {
    Waiting,
    Steady(u16),
    Stopped,
}

/// One fan's calibration in progress.
#[derive(Debug, Clone)]
pub struct Run {
    index: usize,
    name: &'static str,
    /// The lowest duty asked for: the pump minimum, or 0.
    floor: u8,
    phase: Phase,
    duty: u8,
    /// The engine tick last seen, and the first one's time.
    tick: Option<u64>,
    started_ms: Option<u64>,
    /// When this duty was first waited for, and when the status first showed it applied.
    asked_ms: Option<u64>,
    applied_ms: Option<u64>,
    /// The latest speeds at this duty, oldest first, and how many were read.
    recent: [u16; SAMPLES],
    count: usize,
    sampled_ms: Option<u64>,
    missing_ms: Option<u64>,
    seen_held: bool,
    table: Vec<(u8, u16)>,
    max_rpm: u16,
    min: Option<(u8, u16)>,
    stop: Option<u8>,
}

impl Run {
    /// A run for the header at `index`. `channel` is its entry in the active configuration.
    /// Refused for a header without a speed signal.
    pub fn new(index: usize, header: Header, channel: Option<&Channel>) -> Result<Self, String> {
        if !header.has_speed_signal(channel) {
            return Err(format!("{} has no speed signal, so there is nothing to measure.", header.name));
        }
        Ok(Self {
            index,
            name: header.name,
            floor: header.configured(channel).min_duty(),
            phase: Phase::Down,
            duty: 100,
            tick: None,
            started_ms: None,
            asked_ms: None,
            applied_ms: None,
            recent: [0; SAMPLES],
            count: 0,
            sampled_ms: None,
            missing_ms: None,
            seen_held: false,
            table: Vec::new(),
            max_rpm: 0,
            min: None,
            stop: None,
        })
    }

    /// The duty to hold now.
    pub fn duty(&self) -> u8 {
        self.duty
    }

    /// What the run is doing, for a progress line.
    pub fn stage(&self) -> &'static str {
        match self.phase {
            Phase::Down => "measuring speeds",
            Phase::Kick | Phase::Half => "finding the lowest steady speed",
            Phase::Rest | Phase::Start => "finding the duty that starts it",
        }
    }

    /// How far along the run is, 0 to 1, for a progress bar. It never goes back.
    pub fn progress(&self) -> f32 {
        let down = f32::from(100 - self.duty.max(self.floor)) / f32::from(100 - self.floor).max(1.0);
        match self.phase {
            Phase::Down => 0.6 * down,
            Phase::Kick => 0.62,
            Phase::Half => 0.68,
            Phase::Rest => 0.75,
            Phase::Start => 0.8 + 0.2 * f32::from(self.duty) / 100.0,
        }
    }

    fn go(&mut self, phase: Phase, duty: u8) -> Next {
        self.phase = phase;
        self.duty = duty.clamp(self.floor, 100);
        self.asked_ms = None;
        self.applied_ms = None;
        self.count = 0;
        self.sampled_ms = None;
        self.missing_ms = None;
        Next::Hold(self.duty)
    }

    fn tail(&self, n: usize) -> Option<&[u16]> {
        (self.count >= n).then(|| &self.recent[SAMPLES - n..])
    }

    /// What the readings at this duty say so far.
    fn seen(&self, elapsed: u64) -> Seen {
        if elapsed >= STOP_MS && self.tail(2).is_some_and(|tail| tail.iter().all(|rpm| *rpm == 0)) {
            return Seen::Stopped;
        }
        let Some(tail) = self.tail(SAMPLES) else { return Seen::Waiting };
        let mean = tail.iter().map(|rpm| u32::from(*rpm)).sum::<u32>() / SAMPLES as u32;
        let spread = u32::from(*tail.iter().max().unwrap() - *tail.iter().min().unwrap());
        let turning = tail.iter().all(|rpm| *rpm > 0);
        // Close together, and not still on the way: a speed that only rises or only falls
        // has to have nearly stopped changing.
        let drift = u32::from(tail[0].abs_diff(tail[SAMPLES - 1]));
        let one_way = tail.windows(2).all(|pair| pair[0] <= pair[1]) || tail.windows(2).all(|pair| pair[0] >= pair[1]);
        let steady = spread <= (mean / 50).max(20) && (!one_way || drift <= (mean / 100).max(10));
        if elapsed >= SETTLE_MS && turning && steady {
            Seen::Steady(mean as u16)
        } else if elapsed >= SETTLE_MAX_MS {
            // A speed that comes and goes is not one the fan keeps.
            if turning { Seen::Steady(mean as u16) } else { Seen::Stopped }
        } else {
            Seen::Waiting
        }
    }

    fn done(&self, start_duty: Option<u8>, now_ms: u64) -> Next {
        let Some((min_duty, min_rpm)) = self.min else {
            return Next::Failed(format!("{} gave no steady speed.", self.name));
        };
        Next::Done(Fan {
            index: self.index as u8,
            header: self.name.to_string(),
            max_rpm: self.max_rpm,
            min_duty,
            min_rpm,
            stops: self.stop.is_some(),
            start_duty,
            table: self.table.clone(),
            unix_s: now_ms / 1000,
        })
    }

    /// One engine tick. A block of a tick already seen changes nothing.
    pub fn tick(&mut self, block: &StatusBlock) -> Next {
        if self.tick == Some(block.tick) {
            return Next::Hold(self.duty);
        }
        self.tick = Some(block.tick);
        let now = block.unix_ms;
        let started = *self.started_ms.get_or_insert(now);
        if now.saturating_sub(started) >= RUN_MAX_MS {
            return Next::Failed(format!("Calibrating {} took too long.", self.name));
        }
        let channel = &block.channels[self.index];
        if !hold::applied(block, self.index, self.duty) {
            if self.seen_held && !channel.held() {
                return Next::Failed(format!("Calibrating {} stopped: {}", self.name, hold::ended(block)));
            }
            let asked = *self.asked_ms.get_or_insert(now);
            // A duty the engine showed once is waited for again: Identify may run over it.
            self.applied_ms = None;
            self.count = 0;
            self.sampled_ms = None;
            if now.saturating_sub(asked) >= APPLY_MS {
                return Next::Failed(format!("Calibrating {} stopped: {}", self.name, hold::refusal(block, self.index, self.name)));
            }
            self.seen_held |= channel.held();
            return Next::Hold(self.duty);
        }
        self.seen_held = true;
        let applied = *self.applied_ms.get_or_insert(now);
        if channel.rpm_valid != 1 {
            let since = *self.missing_ms.get_or_insert(now);
            if now.saturating_sub(since) >= MISSING_MS {
                return Next::Failed(format!("{} gives no speed reading.", self.name));
            }
            return Next::Hold(self.duty);
        }
        self.missing_ms = None;
        if self.sampled_ms.is_some_and(|at| now.saturating_sub(at) < SAMPLE_MS) {
            return Next::Hold(self.duty);
        }
        self.sampled_ms = Some(now);
        self.recent.rotate_left(1);
        self.recent[SAMPLES - 1] = channel.rpm;
        self.count += 1;
        let elapsed = now.saturating_sub(applied);
        match (self.phase, self.seen(elapsed)) {
            (Phase::Start, _) => {
                if self.tail(2).is_some_and(|tail| tail.iter().all(|rpm| *rpm > 0)) {
                    self.done(Some(self.duty), now)
                } else if elapsed >= START_MS && self.count >= 2 {
                    if self.duty >= 100 {
                        return Next::Failed(format!("{} did not start again, even at full duty.", self.name));
                    }
                    self.go(Phase::Start, self.duty.saturating_add(HALF).min(100))
                } else {
                    Next::Hold(self.duty)
                }
            }
            (_, Seen::Waiting) => Next::Hold(self.duty),
            (Phase::Down, Seen::Steady(rpm)) => {
                if self.duty == 100 {
                    self.max_rpm = rpm;
                }
                self.table.push((self.duty, rpm));
                self.min = Some((self.duty, rpm));
                if self.duty <= self.floor {
                    self.done(None, now)
                } else {
                    self.go(Phase::Down, self.duty.saturating_sub(STEP))
                }
            }
            (Phase::Down, Seen::Stopped) => {
                if self.duty == 100 {
                    Next::Failed(format!("{} reads no speed at full duty: no fan is connected, or it has no speed signal.", self.name))
                } else if self.floor > 0 {
                    Next::Failed(format!("{} is a pump header and reads no speed at {}%. Check the pump.", self.name, self.duty))
                } else {
                    self.stop = Some(self.duty);
                    self.go(Phase::Kick, 100)
                }
            }
            (Phase::Kick, Seen::Steady(_)) => {
                let stop = self.stop.unwrap_or(0);
                self.go(Phase::Half, stop + HALF)
            }
            (Phase::Kick, Seen::Stopped) => Next::Failed(format!("{} did not start again at full duty.", self.name)),
            (Phase::Half, Seen::Steady(rpm)) => {
                self.table.push((self.duty, rpm));
                self.min = Some((self.duty, rpm));
                self.go(Phase::Rest, 0)
            }
            (Phase::Half, Seen::Stopped) => {
                // It rests already: start from the lowest steady duty.
                self.stop = Some(self.duty);
                let from = self.min.map_or(100, |(duty, _)| duty);
                self.go(Phase::Start, from)
            }
            (Phase::Rest, Seen::Stopped) => {
                let from = self.min.map_or(100, |(duty, _)| duty);
                self.go(Phase::Start, from)
            }
            (Phase::Rest, Seen::Steady(_)) => Next::Failed(format!(
                "{} stopped at {}% but turns at 0%: its speed reading is not reliable enough to calibrate.",
                self.name, self.stop.unwrap_or(0)
            )),
        }
    }
}

/// The calibrations of one board's fans, kept in [`FILE`] beside the configurations.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Calibrations {
    board: String,
    fans: Vec<Fan>,
}

impl Calibrations {
    /// No calibration yet, for `board`.
    pub fn new(board: &BoardDescription) -> Self {
        Self { board: board.name.to_string(), fans: Vec::new() }
    }

    /// The stored calibrations for `board`. None stored, or another board's, is an empty set.
    /// Entries that do not fit the board are left out.
    pub fn load(root: &Path, board: &BoardDescription) -> io::Result<Self> {
        let empty = Self::new(board);
        let file = match std::fs::File::open(root.join(FILE)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(empty),
            Err(error) => return Err(error),
        };
        let bytes = crate::configurations::read_bounded(file, MAX_BYTES)?;
        let mut stored: Self = serde_json::from_slice(&bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        if stored.board != board.name {
            return Ok(empty);
        }
        stored.fans.retain(|fan| fan.valid(board));
        stored.fans.sort_by_key(|fan| fan.index);
        stored.fans.dedup_by_key(|fan| fan.index);
        Ok(stored)
    }

    pub fn fans(&self) -> &[Fan] {
        &self.fans
    }

    pub fn fan(&self, index: usize) -> Option<&Fan> {
        self.fans.iter().find(|fan| usize::from(fan.index) == index)
    }

    /// Puts `fan` in place of an earlier calibration of its header.
    pub fn set(&mut self, fan: Fan) {
        self.fans.retain(|other| other.index != fan.index);
        self.fans.push(fan);
        self.fans.sort_by_key(|fan| fan.index);
    }

    pub fn save(&self, root: &Path) -> io::Result<()> {
        std::fs::create_dir_all(root)?;
        let bytes = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        crate::configurations::write_atomic(&root.join(FILE), &bytes)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::board::MSI_MPG_Z790_CARBON_WIFI as BOARD;
    use crate::status::{EngineState, HELD};

    /// A fan as the status block shows it, with the engine applying each asked duty on its
    /// next tick.
    pub(crate) struct Sim {
        pub index: usize,
        /// A turning fan stops below this duty; a resting one starts from `starts_at`.
        pub stops_below: u8,
        pub starts_at: u8,
        pub max_rpm: f32,
        pub floor: u8,
        pub poll_ms: u64,
        pub turning: bool,
        pub rpm: f32,
        pub ms: u64,
        pub tick: u64,
        pub asked: Vec<u8>,
    }

    impl Sim {
        pub fn new(stops_below: u8, starts_at: u8) -> Self {
            Self { index: 2, stops_below, starts_at, max_rpm: 1500.0, floor: 0, poll_ms: 1000, turning: true, rpm: 600.0, ms: 1_700_000_000_000, tick: 0, asked: Vec::new() }
        }

        pub fn step(&mut self, ask: u8) -> StatusBlock {
            self.ms += self.poll_ms;
            self.tick += 1;
            let duty = ask.max(self.floor);
            if self.asked.last() != Some(&duty) {
                self.asked.push(duty);
            }
            if self.turning && duty < self.stops_below {
                self.turning = false;
            } else if !self.turning && duty >= self.starts_at {
                self.turning = true;
            }
            let target = if self.turning { self.max_rpm * (0.2 + 0.8 * f32::from(duty) / 100.0) } else { 0.0 };
            // About two thirds of the way per second, as a case fan answers.
            let share = (self.poll_ms as f32 / 1000.0 * 0.65).min(1.0);
            self.rpm += (target - self.rpm) * share;
            if !self.turning && self.rpm < 60.0 {
                self.rpm = 0.0;
            }
            let mut block = StatusBlock { state: EngineState::Running as u32, tick: self.tick, unix_ms: self.ms, ..StatusBlock::default() };
            let channel = &mut block.channels[self.index];
            (channel.rpm, channel.rpm_valid, channel.controlled, channel.manual) = (self.rpm.round() as u16, 1, 1, 1);
            (channel.identify, channel.applied_duty) = (HELD, f32::from(duty));
            block
        }
    }

    pub(crate) fn run(sim: &mut Sim, mut run: Run) -> Result<Fan, String> {
        for _ in 0..2000 {
            let block = sim.step(run.duty());
            match run.tick(&block) {
                Next::Hold(duty) => assert_eq!(duty, run.duty()),
                Next::Done(fan) => return Ok(fan),
                Next::Failed(why) => return Err(why),
            }
        }
        panic!("the run never ended");
    }

    fn header(index: usize) -> Header {
        BOARD.headers[index]
    }

    #[test]
    fn a_fan_that_stops_gets_its_lowest_steady_duty_and_its_start_duty() {
        // Stops below 28%, starts from rest at 37%.
        let mut sim = Sim::new(28, 37);
        let fan = run(&mut sim, Run::new(2, header(2), None).unwrap()).unwrap();
        assert_eq!(fan.header, "SYS_FAN1");
        assert!((1485..=1500).contains(&fan.max_rpm), "{}", fan.max_rpm);
        assert!(fan.stops);
        assert_eq!(fan.min_duty, 30, "25% stopped it again");
        assert_eq!(fan.start_duty, Some(40));
        assert_eq!(fan.table.iter().map(|(duty, _)| *duty).collect::<Vec<_>>(), [100, 90, 80, 70, 60, 50, 40, 30]);
        assert_eq!(fan.min_rpm, fan.table.last().unwrap().1);
        assert!(fan.table.windows(2).all(|pair| pair[0].1 > pair[1].1), "{:?}", fan.table);
        assert_eq!(fan.unix_s, sim.ms / 1000);
        // Down to the stop, a restart at full duty, the half step, then up from the lowest steady duty.
        assert_eq!(sim.asked, [100, 90, 80, 70, 60, 50, 40, 30, 20, 100, 25, 30, 35, 40]);
        assert!(sim.turning, "left turning");
        assert!(fan.valid(BOARD));
    }

    #[test]
    fn the_half_step_can_be_the_lowest_steady_duty() {
        // Stops below 23%: 20% stops it, 25% holds. It starts where it runs.
        let mut sim = Sim::new(23, 23);
        let fan = run(&mut sim, Run::new(2, header(2), None).unwrap()).unwrap();
        assert_eq!((fan.min_duty, fan.stops, fan.start_duty), (25, true, Some(25)));
        assert_eq!(fan.table.last().unwrap().0, 25);
        assert_eq!(sim.asked, [100, 90, 80, 70, 60, 50, 40, 30, 20, 100, 25, 0, 25]);
        assert!(fan.valid(BOARD));
    }

    #[test]
    fn a_fan_that_turns_at_zero_percent_has_no_stop_and_no_start() {
        let mut sim = Sim::new(0, 0);
        let fan = run(&mut sim, Run::new(2, header(2), None).unwrap()).unwrap();
        assert_eq!((fan.min_duty, fan.stops, fan.start_duty), (0, false, None));
        assert_eq!(fan.table.len(), 11);
        assert_eq!(sim.asked.last(), Some(&0));
        assert_eq!(fan.rpm_at(0), Some(fan.min_rpm));
        assert!(fan.valid(BOARD));
    }

    #[test]
    fn a_pump_is_never_asked_below_its_minimum() {
        let mut sim = Sim { index: 1, floor: 50, ..Sim::new(0, 0) };
        let fan = run(&mut sim, Run::new(1, header(1), None).unwrap()).unwrap();
        assert_eq!(fan.header, "PUMP_FAN");
        assert_eq!((fan.min_duty, fan.stops, fan.start_duty), (50, false, None));
        assert_eq!(sim.asked, [100, 90, 80, 70, 60, 50]);
        // A pump that reads no speed is a fault, not a stop to explore.
        let mut sim = Sim { index: 1, floor: 50, ..Sim::new(75, 100) };
        let why = run(&mut sim, Run::new(1, header(1), None).unwrap()).unwrap_err();
        assert_eq!(why, "PUMP_FAN is a pump header and reads no speed at 70%. Check the pump.");
        assert!(sim.asked.iter().all(|duty| *duty >= 50));
    }

    #[test]
    fn slow_polls_measure_the_same_fan() {
        for poll_ms in [500, 2500, 5000] {
            let mut sim = Sim { poll_ms, ..Sim::new(28, 37) };
            let fan = run(&mut sim, Run::new(2, header(2), None).unwrap()).unwrap();
            assert_eq!((fan.min_duty, fan.start_duty), (30, Some(40)), "{poll_ms} ms");
            assert!((1485..=1500).contains(&fan.max_rpm), "{poll_ms} ms: {}", fan.max_rpm);
        }
    }

    #[test]
    fn a_run_fails_with_the_reason_when_it_cannot_measure() {
        // No speed signal by configuration.
        let mut config = crate::config::Config::example();
        let channel = config.channels.iter_mut().find(|channel| channel.index == 3).unwrap();
        assert!(!channel.tach);
        assert_eq!(Run::new(3, header(3), Some(channel)).unwrap_err(), "SYS_FAN2 has no speed signal, so there is nothing to measure.");

        // Nothing connected: no speed at full duty.
        let mut sim = Sim { turning: false, rpm: 0.0, ..Sim::new(0, 101) };
        let why = run(&mut sim, Run::new(2, header(2), None).unwrap()).unwrap_err();
        assert!(why.starts_with("SYS_FAN1 reads no speed at full duty"), "{why}");

        // The engine never takes the hold.
        let mut calibration = Run::new(2, header(2), None).unwrap();
        let mut block = StatusBlock { state: EngineState::Paused as u32, ..StatusBlock::default() };
        let mut last = Next::Hold(100);
        for tick in 1..=20 {
            (block.tick, block.unix_ms) = (tick, 1_000 * tick);
            last = calibration.tick(&block);
            if last != Next::Hold(100) {
                break;
            }
        }
        assert_eq!(last, Next::Failed("Calibrating SYS_FAN1 stopped: the engine is not controlling the fans, so there is nothing to hold.".into()));
        assert_eq!(block.tick, 13, "after the time a slow engine may take");

        // The engine ends the hold part-way.
        let mut sim = Sim::new(28, 37);
        let mut calibration = Run::new(2, header(2), None).unwrap();
        for _ in 0..10 {
            let block = sim.step(calibration.duty());
            assert!(matches!(calibration.tick(&block), Next::Hold(_)));
        }
        let mut block = sim.step(calibration.duty());
        block.channels[2].identify = 0;
        block.set_message("Holds ended: a temperature reached 100 °C.");
        assert_eq!(calibration.tick(&block), Next::Failed(
            "Calibrating SYS_FAN1 stopped: the engine ended the hold. Holds ended: a temperature reached 100 °C.".into()));

        // The speed reading goes away.
        let mut sim = Sim::new(28, 37);
        let mut calibration = Run::new(2, header(2), None).unwrap();
        let mut last = Next::Hold(100);
        for _ in 0..12 {
            let mut block = sim.step(calibration.duty());
            block.channels[2].rpm_valid = 0;
            last = calibration.tick(&block);
        }
        assert_eq!(last, Next::Failed("SYS_FAN1 gives no speed reading.".into()));
    }

    #[test]
    fn a_repeated_tick_changes_nothing_and_progress_never_goes_back() {
        let mut sim = Sim::new(28, 37);
        let mut calibration = Run::new(2, header(2), None).unwrap();
        let mut progress = 0.0;
        loop {
            let block = sim.step(calibration.duty());
            let next = calibration.tick(&block);
            assert_eq!(calibration.tick(&block), Next::Hold(calibration.duty()), "the same tick again");
            assert!(calibration.progress() >= progress, "{} then {}", progress, calibration.progress());
            progress = calibration.progress();
            if !matches!(next, Next::Hold(_)) {
                break;
            }
        }
        assert!((0.8..=1.0).contains(&progress));
    }

    #[test]
    fn speeds_between_measured_duties_are_interpolated() {
        let fan = Fan {
            index: 2, header: "SYS_FAN1".into(), max_rpm: 1500, min_duty: 30, min_rpm: 600, stops: true, start_duty: Some(40),
            table: vec![(100, 1500), (50, 900), (30, 600)], unix_s: 0,
        };
        assert_eq!(fan.rpm_at(100), Some(1500));
        assert_eq!(fan.rpm_at(75), Some(1200));
        assert_eq!(fan.rpm_at(40), Some(750));
        assert_eq!(fan.rpm_at(30), Some(600));
        assert_eq!(fan.rpm_at(29), None, "it stops there");
    }

    #[test]
    fn calibrations_are_stored_per_board_and_bad_entries_are_left_out() {
        let dir = std::env::temp_dir().join(format!("mdfan-calibration-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(Calibrations::load(&dir, BOARD).unwrap().fans(), []);
        let fan = |index: u8| Fan {
            index, header: BOARD.headers[usize::from(index)].name.into(), max_rpm: 1500, min_duty: 30, min_rpm: 600, stops: true,
            start_duty: Some(40), table: vec![(100, 1500), (30, 600)], unix_s: 5,
        };
        let mut stored = Calibrations::load(&dir, BOARD).unwrap();
        stored.set(fan(4));
        stored.set(fan(2));
        stored.set(Fan { max_rpm: 1400, ..fan(4) });
        stored.save(&dir).unwrap();
        let loaded = Calibrations::load(&dir, BOARD).unwrap();
        assert_eq!(loaded, stored);
        assert_eq!(loaded.fans().iter().map(|fan| fan.index).collect::<Vec<_>>(), [2, 4]);
        assert_eq!(loaded.fan(4).unwrap().max_rpm, 1400);
        assert!(loaded.fan(3).is_none());
        // Another board reads none of it.
        let other = crate::board::lookup("Gigabyte Technology Co., Ltd.", "B650 GAMING X AX V2").unwrap();
        assert_eq!(Calibrations::load(&dir, other).unwrap().fans(), []);
        // Entries that do not fit the board or themselves are dropped, the rest kept.
        let mut text = std::fs::read_to_string(dir.join(FILE)).unwrap();
        text = text.replacen("\"header\": \"SYS_FAN1\"", "\"header\": \"SYS_FAN9\"", 1);
        std::fs::write(dir.join(FILE), &text).unwrap();
        assert_eq!(Calibrations::load(&dir, BOARD).unwrap().fans().iter().map(|fan| fan.index).collect::<Vec<_>>(), [4]);
        for bad in [Fan { index: 99, ..fan(2) }, Fan { table: vec![], ..fan(2) }, Fan { table: vec![(100, 1500), (100, 600)], ..fan(2) },
            Fan { min_duty: 20, ..fan(2) }, Fan { max_rpm: 0, ..fan(2) }, Fan { start_duty: Some(101), ..fan(2) }] {
            assert!(!bad.valid(BOARD), "{bad:?}");
        }
        std::fs::write(dir.join(FILE), "not json").unwrap();
        assert_eq!(Calibrations::load(&dir, BOARD).unwrap_err().kind(), io::ErrorKind::InvalidData);
        std::fs::write(dir.join(FILE), vec![b' '; MAX_BYTES as usize + 1]).unwrap();
        assert!(Calibrations::load(&dir, BOARD).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
