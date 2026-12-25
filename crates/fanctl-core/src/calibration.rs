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
//! fan, the duties between it and the last steady one are halved, each tried from a turning
//! fan, until the lowest steady duty is known to one percent: nothing between a stop and a
//! steady duty is left to guess. For a fan whose speed does not settle in between, the highest
//! duty that stops it is then found the same way. Then, from rest, the duty is raised in steps
//! of [`START_STEP`] until the fan starts.

use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::board::{BoardDescription, Header, HeaderRole};
use crate::config::{Channel, PUMP_MIN_DUTY};
use crate::hold::{self, Feed, RunOrigin};
use crate::status::StatusBlock;

/// The step of the sweep down from full duty, in percent.
pub const STEP: u8 = 10;
/// The step of the duties tried from rest, in percent.
const START_STEP: u8 = 5;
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
    /// The lowest duty at which the fan kept turning steadily, and its speed there.
    pub min_duty: u8,
    pub min_rpm: u16,
    /// The highest duty that stopped it: one percent below `min_duty`, or lower when the speed
    /// did not settle in between. `None` for a pump, which is never tested below its minimum,
    /// and for a fan that still turns at 0%.
    pub stopped_at: Option<u8>,
    /// The lowest tested duty that started it from rest; `None` when it never stopped.
    pub start_duty: Option<u8>,
    /// How long that duty had been on when the fan was seen to keep turning, in milliseconds:
    /// a shorter pulse may not start it. 0 when it never stopped.
    pub start_ms: u32,
    /// Settled speed per duty, from full duty down.
    pub table: Vec<(u8, u16)>,
    /// When it was measured, in seconds since the Unix epoch.
    pub unix_s: u64,
}

impl Fan {
    pub fn stops(&self) -> bool {
        self.stopped_at.is_some()
    }

    /// The speed expected at `duty`, between the measured points; `None` below the lowest
    /// steady duty of a fan that stops.
    pub fn rpm_at(&self, duty: u8) -> Option<u16> {
        if duty < self.min_duty {
            return (!self.stops()).then_some(self.min_rpm);
        }
        let above = self.table.iter().rev().find(|(d, _)| *d >= duty)?;
        let below = self.table.iter().find(|(d, _)| *d <= duty)?;
        if above.0 == below.0 {
            return Some(above.1);
        }
        let share = f32::from(duty - below.0) / f32::from(above.0 - below.0);
        Some((f32::from(below.1) + (f32::from(above.1) - f32::from(below.1)) * share).round() as u16)
    }


    /// Whether a run on `board` can have found this.
    fn valid(&self, board: &BoardDescription) -> bool {
        let Some(header) = board.headers.get(usize::from(self.index)).filter(|header| header.name == self.header) else { return false };
        self.table.len() <= MAX_TABLE
            && self.table.first() == Some(&(100, self.max_rpm))
            && self.table.last() == Some(&(self.min_duty, self.min_rpm))
            && self.table.windows(2).all(|pair| pair[0].0 > pair[1].0)
            && self.table.iter().all(|(_, rpm)| *rpm > 0)
            && self.stops() == self.start_duty.is_some()
            && self.stops() == (self.start_ms > 0)
            && self.stopped_at.is_none_or(|duty| duty < self.min_duty)
            && self.start_duty.is_none_or(|duty| (self.min_duty..=100).contains(&duty))
            && (header.role != HeaderRole::Pump || (self.min_duty >= PUMP_MIN_DUTY && !self.stops()))
    }
}

/// What a tick of a [`Run`] asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next {
    /// Keep the header held at this duty.
    Hold(u8),
    /// End the hold: the fan is measured.
    Done(Fan),
    /// End the hold: this fan cannot be measured, for this reason.
    Failed(String),
    /// End the hold: the engine does not hold it, or is no longer the one the run began with.
    /// No other fan can be measured now either.
    Stopped(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Down from full duty in steps, noting each settled speed.
    Down,
    /// A duty stopped the fan: full duty until it turns again.
    Kick,
    /// Between the duty that stopped it and the lowest steady one, from a turning fan.
    Narrow,
    /// 0% until it rests.
    Rest,
    /// Up in steps until it starts.
    Start,
}

enum Seen {
    Waiting,
    Steady(u16),
    Stopped,
    /// Speeds and zeros in turn: the fan may well be turning.
    Unsteady,
    /// It turns, at a speed that does not settle.
    Unsettled,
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
    /// The duty [`Phase::Start`] goes on from when the fan had to rest again.
    from: Option<u8>,
    /// The fan may have turned before this starting duty was on, and the last duty that was
    /// tried again from rest for that.
    doubt: bool,
    retried: Option<u8>,
    feed: Feed,
    /// When this duty was first waited for, and when the status first showed it applied.
    asked_ms: Option<u64>,
    applied_ms: Option<u64>,
    /// The latest speeds at this duty, oldest first, and how many were read.
    recent: [u16; SAMPLES],
    count: usize,
    /// Whether the fan turned at the last reading and since when without a break, counting the
    /// readings between two samples too, and whether it turned again after a zero at this duty.
    streak: Option<(bool, u64)>,
    returned: bool,
    sampled_ms: Option<u64>,
    missing_ms: Option<u64>,
    seen_held: bool,
    table: Vec<(u8, u16)>,
    max_rpm: u16,
    min: Option<(u8, u16)>,
    /// The highest duty below that which is no steady one, the highest that stopped the fan, and
    /// the lowest at which it turned without settling.
    stop: Option<u8>,
    stopped: Option<u8>,
    unsettled: Option<u8>,
}

impl Run {
    /// A run for the header at `index`, planned from `origin` and the header's entry in
    /// the active configuration. Refused for a header without a speed signal.
    pub fn new(index: usize, header: Header, channel: Option<&Channel>, origin: RunOrigin) -> Result<Self, String> {
        if !header.has_speed_signal(channel) {
            return Err(format!("{} has no speed signal, so there is nothing to measure.", header.name));
        }
        Ok(Self {
            index,
            name: header.name,
            floor: header.configured(channel).min_duty(),
            phase: Phase::Down,
            duty: 100,
            from: None,
            doubt: false,
            retried: None,
            feed: Feed::new(origin),
            asked_ms: None,
            applied_ms: None,
            recent: [0; SAMPLES],
            count: 0,
            streak: None,
            returned: false,
            sampled_ms: None,
            missing_ms: None,
            seen_held: false,
            table: Vec::new(),
            max_rpm: 0,
            min: None,
            stop: None,
            stopped: None,
            unsettled: None,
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
            Phase::Kick | Phase::Narrow => "finding the lowest steady speed",
            Phase::Rest | Phase::Start => "finding the duty that starts it",
        }
    }

    /// How far along the run is, 0 to 1, for a progress bar. It never goes back.
    pub fn progress(&self) -> f32 {
        let down = f32::from(100 - self.duty.max(self.floor)) / f32::from(100 - self.floor).max(1.0);
        match self.phase {
            Phase::Down => 0.6 * down,
            Phase::Kick | Phase::Narrow => {
                let known = |(low, high): (u8, u8)| f32::from(STEP.saturating_sub(high.saturating_sub(low)));
                if self.steady_found() { 0.73 + 0.002 * known(self.stop_gap()) } else { 0.62 + 0.012 * known(self.gap()) }
            }
            Phase::Rest => self.from.map_or(0.75, |from| 0.8 + 0.2 * f32::from(from) / 100.0),
            Phase::Start => 0.8 + 0.2 * f32::from(self.duty) / 100.0,
        }
    }

    fn go(&mut self, phase: Phase, duty: u8) -> Next {
        self.phase = phase;
        self.duty = duty.clamp(self.floor, 100);
        self.asked_ms = None;
        self.applied_ms = None;
        (self.count, self.streak, self.returned) = (0, None, false);
        self.sampled_ms = None;
        self.missing_ms = None;
        Next::Hold(self.duty)
    }

    fn tail(&self, n: usize) -> Option<&[u16]> {
        (self.count >= n).then(|| &self.recent[SAMPLES - n..])
    }

    /// What the readings at this duty say so far.
    fn seen(&self, elapsed: u64, unbroken: u64) -> Seen {
        // A reading that has come back from zero before has to stay there longer.
        let zeros = if self.returned { SAMPLES } else { 2 };
        let spans = |samples: usize| unbroken >= (samples as u64 - 1) * SAMPLE_MS;
        if elapsed >= STOP_MS && spans(zeros) && self.tail(zeros).is_some_and(|tail| tail.iter().all(|rpm| *rpm == 0)) {
            return Seen::Stopped;
        }
        let Some(tail) = self.tail(SAMPLES) else { return Seen::Waiting };
        let mean = tail.iter().map(|rpm| u32::from(*rpm)).sum::<u32>() / SAMPLES as u32;
        let spread = u32::from(*tail.iter().max().unwrap() - *tail.iter().min().unwrap());
        let turning = spans(SAMPLES) && tail.iter().all(|rpm| *rpm > 0);
        // Close together, and not still on the way: a speed that only rises or only falls
        // has to have nearly stopped changing.
        let drift = u32::from(tail[0].abs_diff(tail[SAMPLES - 1]));
        let one_way = tail.windows(2).all(|pair| pair[0] <= pair[1]) || tail.windows(2).all(|pair| pair[0] >= pair[1]);
        let steady = spread <= (mean / 50).max(20) && (!one_way || drift <= (mean / 100).max(10));
        if elapsed >= SETTLE_MS && turning && steady {
            Seen::Steady(mean as u16)
        } else if elapsed < SETTLE_MAX_MS {
            Seen::Waiting
        } else if turning {
            // Some fans never read quite the same twice.
            if spread <= (mean / 10).max(50) { Seen::Steady(mean as u16) } else { Seen::Unsettled }
        } else if tail[SAMPLES - 1] == 0 && !self.returned {
            // It may just have come to rest: the next reading tells.
            Seen::Waiting
        } else {
            Seen::Unsteady
        }
    }

    /// The highest duty the fan did not keep turning steadily at, and the lowest one it did.
    fn gap(&self) -> (u8, u8) {
        (self.stop.unwrap_or(0), self.min.map_or(100, |(duty, _)| duty))
    }

    /// Whether nothing is left between those two.
    fn steady_found(&self) -> bool {
        let (stop, min) = self.gap();
        min - stop <= 1
    }

    /// The highest duty that stopped the fan, and the lowest one that did not: other than
    /// [`gap`](Self::gap) for a fan whose speed does not settle in between.
    fn stop_gap(&self) -> (u8, u8) {
        let min = self.gap().1;
        (self.stopped.unwrap_or(0), self.unsettled.map_or(min, |duty| duty.min(min)))
    }

    /// To the middle of [`gap`](Self::gap), then of [`stop_gap`](Self::stop_gap), or on to the
    /// start when nothing is left between. `turning` is how the last duty left the fan.
    fn narrow(&mut self, turning: bool) -> Next {
        let (low, high) = if self.steady_found() { self.stop_gap() } else { self.gap() };
        let left = high.saturating_sub(low);
        match (left > 1, turning) {
            (true, true) => self.go(Phase::Narrow, low + left / 2),
            (true, false) => self.go(Phase::Kick, 100),
            // Also after a stop: only a fan seen to rest at 0% can show what starts it.
            (false, _) => self.go(Phase::Rest, 0),
        }
    }

    /// To [`Phase::Start`]: where it was interrupted, or at the lowest steady duty.
    fn start(&mut self) -> Next {
        let from = self.from.take().or(self.min.map(|(duty, _)| duty)).unwrap_or(100);
        self.go(Phase::Start, from)
    }

    fn done(&self, start: Option<(u8, u64)>) -> Next {
        let Some((min_duty, min_rpm)) = self.min else {
            return Next::Failed(format!("{} gave no steady speed.", self.name));
        };
        Next::Done(Fan {
            index: self.index as u8,
            header: self.name.to_string(),
            max_rpm: self.max_rpm,
            min_duty,
            min_rpm,
            stopped_at: self.stopped,
            start_duty: start.map(|(duty, _)| duty),
            start_ms: start.map_or(0, |(_, ms)| ms as u32),
            table: self.table.clone(),
            unix_s: self.feed.unix_s(),
        })
    }

    /// One engine tick. A block of a tick already seen changes nothing.
    pub fn tick(&mut self, block: &StatusBlock) -> Next {
        if let Some(why) = self.feed.changed(block) {
            return Next::Stopped(format!("Calibrating {} stopped: {why}", self.name));
        }
        if !self.feed.take(block) {
            return Next::Hold(self.duty);
        }
        let now = self.feed.ms();
        if now >= RUN_MAX_MS {
            return Next::Failed(format!("Calibrating {} took too long.", self.name));
        }
        let channel = &block.channels[self.index];
        if !hold::applied(block, self.index, self.duty) {
            if self.seen_held && !channel.held() {
                return Next::Stopped(format!("Calibrating {} stopped: {}", self.name, hold::ended(block)));
            }
            self.seen_held |= channel.held();
            // Identify or a failed write may have let the fan turn before the starting duty
            // took effect. Let the fan come to rest before trying that duty again.
            if self.phase == Phase::Start && (self.applied_ms.is_some() || channel.identify_seconds() > 0
                || (channel.held() && !channel.applied_duty.is_finite()))
            {
                self.from = Some(self.duty);
                return self.go(Phase::Rest, 0);
            }
            let asked = *self.asked_ms.get_or_insert(now);
            // A duty the engine showed once is waited for again.
            self.applied_ms = None;
            (self.count, self.streak, self.returned) = (0, None, false);
            self.sampled_ms = None;
            if now - asked >= APPLY_MS {
                return Next::Stopped(format!("Calibrating {} stopped: {}", self.name, hold::refusal(block, self.index, self.name)));
            }
            return Next::Hold(self.duty);
        }
        self.seen_held = true;
        let Some(applied) = self.applied_ms else {
            // The engine reads the speed before it writes the duty: this one belongs to the last.
            self.applied_ms = Some(now);
            // A tick missed on the way here can hide a failed write that let the BIOS start it.
            self.doubt = channel.rpm > 0 || self.feed.missed();
            return Next::Hold(self.duty);
        };
        if channel.rpm_valid != 1 {
            let since = *self.missing_ms.get_or_insert(now);
            if now - since >= MISSING_MS {
                return Next::Failed(format!("{} gives no speed reading.", self.name));
            }
            return Next::Hold(self.duty);
        }
        self.missing_ms = None;
        let turning = channel.rpm > 0;
        let unbroken = match self.streak {
            Some((was, since)) if was == turning => now - since,
            before => {
                self.returned |= turning && before.is_some();
                self.streak = Some((turning, now));
                0
            }
        };
        if self.sampled_ms.is_some_and(|at| now - at < SAMPLE_MS) {
            return Next::Hold(self.duty);
        }
        self.sampled_ms = Some(now);
        self.recent.rotate_left(1);
        self.recent[SAMPLES - 1] = channel.rpm;
        self.count += 1;
        let elapsed = now - applied;
        match (self.phase, self.seen(elapsed, unbroken)) {
            (Phase::Start, _) => {
                if unbroken >= SAMPLE_MS && self.tail(2).is_some_and(|tail| tail.iter().all(|rpm| *rpm > 0)) {
                    if self.doubt && self.retried != Some(self.duty) {
                        self.retried = Some(self.duty);
                        self.from = Some(self.duty);
                        return self.go(Phase::Rest, 0);
                    }
                    self.done(Some((self.duty, elapsed)))
                } else if elapsed >= START_MS && self.count >= 2 && (channel.rpm == 0 || elapsed >= 2 * START_MS) {
                    // A fan that has just begun to turn gets one more reading.
                    if self.duty >= 100 {
                        return Next::Failed(format!("{} did not start again, even at full duty.", self.name));
                    }
                    self.go(Phase::Start, self.duty.saturating_add(START_STEP).min(100))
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
                    self.done(None)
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
                    (self.stop, self.stopped) = (Some(self.duty), Some(self.duty));
                    self.narrow(false)
                }
            }
            (Phase::Kick, Seen::Steady(_) | Seen::Unsettled) => self.narrow(true),
            // Longer than a start gets, so that one clock change cannot use it up.
            (Phase::Kick, Seen::Stopped) if elapsed < 2 * START_MS => Next::Hold(self.duty),
            (Phase::Kick, Seen::Stopped) => Next::Failed(format!("{} did not start again at full duty.", self.name)),
            // Slow polls can see it stand still and turn within three readings.
            (Phase::Kick, Seen::Unsteady) if elapsed < 2 * SETTLE_MAX_MS => Next::Hold(self.duty),
            // Only the highest duty that stops it is still looked for: this one does not, however
            // it turns there.
            (Phase::Narrow, Seen::Steady(_) | Seen::Unsettled) if self.steady_found() => {
                self.unsettled = Some(self.duty);
                self.narrow(false)
            }
            (Phase::Narrow, Seen::Steady(rpm)) => {
                self.table.push((self.duty, rpm));
                self.min = Some((self.duty, rpm));
                self.narrow(true)
            }
            // No duty to rely on, but it says nothing about lower ones.
            (Phase::Down, Seen::Unsettled) if self.duty < 100 && self.duty > self.floor => {
                self.unsettled = Some(self.duty);
                self.go(Phase::Down, self.duty.saturating_sub(STEP))
            }
            (Phase::Down, Seen::Unsettled) => Next::Failed(format!(
                "{} cannot be measured: its speed does not settle at {}%.", self.name, self.duty
            )),
            // Just above where it stops, the fan hunts: not a duty it keeps.
            (Phase::Narrow, Seen::Unsettled) => {
                self.stop = Some(self.duty);
                self.unsettled = Some(self.unsettled.map_or(self.duty, |duty| duty.min(self.duty)));
                self.narrow(true)
            }
            (Phase::Narrow, Seen::Stopped) => {
                (self.stop, self.stopped) = (self.stop.max(Some(self.duty)), Some(self.duty));
                self.narrow(false)
            }
            (Phase::Down | Phase::Kick | Phase::Narrow, Seen::Unsteady) => Next::Failed(format!(
                "{} cannot be measured: its speed reading comes and goes at {}%.", self.name, self.duty
            )),
            (Phase::Rest, Seen::Stopped) => self.start(),
            (Phase::Rest, Seen::Steady(_) | Seen::Unsteady | Seen::Unsettled) => Next::Failed(format!(
                "{} stopped at {}% but turns at 0%: its speed reading is not reliable enough to calibrate.",
                self.name, self.stopped.unwrap_or(0)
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

    /// Stores what `change` makes of the calibrations as they are now: another program may have
    /// stored one meanwhile. A file that cannot be read is left alone.
    pub fn update(root: &Path, board: &BoardDescription, change: impl FnOnce(&mut Self)) -> io::Result<Self> {
        let _lock = crate::configurations::lock_measurements(root)?;
        let mut stored = Self::load(root, board)?;
        change(&mut stored);
        stored.save(root)?;
        Ok(stored)
    }

    /// Stores `fan` in place of an earlier calibration of its header.
    pub fn store(root: &Path, board: &BoardDescription, fan: Fan) -> io::Result<Self> {
        Self::update(root, board, |stored| stored.set(fan))
    }

    /// Puts `fan` in place of an earlier calibration of its header.
    pub fn set(&mut self, fan: Fan) {
        self.fans.retain(|other| other.index != fan.index);
        self.fans.push(fan);
        self.fans.sort_by_key(|fan| fan.index);
    }

    fn save(&self, root: &Path) -> io::Result<()> {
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

    /// A fan as the status block shows it: each tick the engine reads the speed the fan has at
    /// the duty before, then applies the one asked for.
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
        /// How long a resting fan takes to begin turning.
        pub start_ms: u64,
        /// The duty it runs at, and since when it is one that starts it.
        pub duty: u8,
        pub starting_ms: Option<u64>,
        pub ms: u64,
        pub tick: u64,
        pub asked: Vec<u8>,
    }

    impl Sim {
        pub fn new(stops_below: u8, starts_at: u8) -> Self {
            Self { index: 2, stops_below, starts_at, max_rpm: 1500.0, floor: 0, poll_ms: 1000, turning: true, rpm: 600.0, start_ms: 0, duty: 30, starting_ms: None,
                ms: 1_700_000_000_000, tick: 0, asked: Vec::new() }
        }

        pub fn step(&mut self, ask: u8) -> StatusBlock {
            self.tick += 1;
            // The fan, in steps of a tenth of a second, at the duty it has had since the last tick.
            for _ in 0..self.poll_ms / 100 {
                self.ms += 100;
                if self.turning && self.duty < self.stops_below {
                    self.turning = false;
                } else if self.turning || self.duty < self.starts_at {
                    self.starting_ms = None;
                } else if self.ms - *self.starting_ms.get_or_insert(self.ms) >= self.start_ms {
                    self.turning = true;
                }
                let target = if self.turning { self.max_rpm * (0.2 + 0.8 * f32::from(self.duty) / 100.0) } else { 0.0 };
                // About two thirds of the way per second, as a case fan answers.
                self.rpm += (target - self.rpm) * 0.1;
                if !self.turning && self.rpm < 60.0 {
                    self.rpm = 0.0;
                }
            }
            let duty = ask.max(self.floor);
            if self.asked.last() != Some(&duty) {
                self.asked.push(duty);
            }
            self.duty = duty;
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
                Next::Failed(why) | Next::Stopped(why) => return Err(why),
            }
        }
        panic!("the run never ended");
    }

    fn planned_run(index: usize, header: Header, channel: Option<&Channel>) -> Result<Run, String> {
        Run::new(index, header, channel, RunOrigin::from(&StatusBlock::default()))
    }

    fn header(index: usize) -> Header {
        BOARD.headers[index]
    }

    #[test]
    fn a_fan_that_stops_gets_its_lowest_steady_duty_and_its_start_duty() {
        // Stops below 28%, starts from rest at 37%.
        let mut sim = Sim::new(28, 37);
        let fan = run(&mut sim, planned_run(2, header(2), None).unwrap()).unwrap();
        assert_eq!(fan.header, "SYS_FAN1");
        assert!((1485..=1500).contains(&fan.max_rpm), "{}", fan.max_rpm);
        assert_eq!(fan.stopped_at, Some(27));
        assert_eq!(fan.min_duty, 28, "27% stopped it again");
        assert_eq!(fan.start_duty, Some(38));
        assert_eq!(fan.table.iter().map(|(duty, _)| *duty).collect::<Vec<_>>(), [100, 90, 80, 70, 60, 50, 40, 30, 28]);
        assert_eq!(fan.min_rpm, fan.table.last().unwrap().1);
        assert!(fan.table.windows(2).all(|pair| pair[0].1 > pair[1].1), "{:?}", fan.table);
        assert_eq!(fan.unix_s, sim.ms / 1000);
        // Down to the stop, then what is left between it and the last steady duty is halved, with
        // a restart at full duty after each stop. Then from rest up from the lowest steady duty.
        assert_eq!(sim.asked, [100, 90, 80, 70, 60, 50, 40, 30, 20, 100, 25, 100, 27, 100, 28, 0, 28, 33, 38]);
        assert!((90..=180).contains(&sim.tick), "about two minutes at a poll a second: {}", sim.tick);
        assert!(sim.turning, "left turning");
        assert!(fan.valid(BOARD));
    }

    #[test]
    fn the_lowest_steady_duty_is_found_to_one_percent() {
        for poll_ms in [1_000, 5_000] {
            for stops_below in 1..=100 {
                let mut sim = Sim { poll_ms, ..Sim::new(stops_below, (stops_below + 7).min(100)) };
                let fan = run(&mut sim, planned_run(2, header(2), None).unwrap()).unwrap();
                assert_eq!((fan.min_duty, fan.stopped_at), (stops_below, Some(stops_below - 1)), "{poll_ms} ms: {:?}", sim.asked);
                assert!((sim.starts_at..=sim.starts_at + 4).contains(&fan.start_duty.unwrap()), "{poll_ms} ms: {fan:?}");
                assert!(fan.valid(BOARD), "{fan:?}");
            }
        }
        // It starts where it runs.
        let mut sim = Sim::new(23, 23);
        let fan = run(&mut sim, planned_run(2, header(2), None).unwrap()).unwrap();
        assert_eq!((fan.min_duty, fan.start_duty), (23, Some(23)));
        assert_eq!(sim.asked, [100, 90, 80, 70, 60, 50, 40, 30, 20, 100, 25, 22, 100, 23, 0, 23]);
    }

    #[test]
    fn a_speed_reading_that_comes_and_goes_is_not_taken_for_a_stop() {
        // The fan turns at 20%, but every third reading there is zero.
        let mut reads = 0;
        let why = run_over(&mut Sim::new(0, 0), |run, _, block| if run.duty() == 20 {
            reads += 1;
            if reads % 3 == 0 { block.channels[2].rpm = 0; }
        }).unwrap_err();
        assert_eq!(why, "SYS_FAN1 cannot be measured: its speed reading comes and goes at 20%.");
        // Two zeros in a row are no stop either when the speed has come back before.
        let mut reads = 0;
        let why = run_over(&mut Sim::new(0, 0), |run, _, block| if run.duty() == 20 {
            reads += 1;
            if matches!(reads % 5, 0 | 2 | 4) { block.channels[2].rpm = 0; }
        }).unwrap_err();
        assert_eq!(why, "SYS_FAN1 cannot be measured: its speed reading comes and goes at 20%.");
    }

    #[test]
    fn a_fan_that_is_slow_to_come_to_rest_is_measured_like_any_other() {
        for poll_ms in [500, 1_000, 5_000] {
            for coasts in (1_000_u64..=30_000).step_by(1_000) {
                let mut since = None;
                let fan = run_over(&mut Sim { poll_ms, ..Sim::new(28, 37) }, |_, sim, block| {
                    if sim.turning { since = None; return; }
                    let rests = sim.ms - *since.get_or_insert(sim.ms);
                    block.channels[2].rpm = (900 * coasts.saturating_sub(rests) / coasts) as u16;
                });
                match fan {
                    Ok(fan) => assert_eq!((fan.min_duty, fan.start_duty), (28, Some(38)), "{poll_ms} ms, {coasts} ms"),
                    // Beyond the time a duty gets, the run may give up, but not make anything up.
                    Err(why) => assert!(coasts > 15_000, "{poll_ms} ms, {coasts} ms: {why}"),
                }
            }
        }
    }

    #[test]
    fn a_reading_that_flickers_between_two_samples_gives_no_false_start() {
        // It turns at 19% and starts at 40%. Polled twice a second, every second reading at 19%
        // is a zero, and so are the first ones once a start is tried.
        for offset in 0..2 {
            let (mut reads, mut starts) = (0, 0);
            let fan = run_over(&mut Sim { poll_ms: 500, ..Sim::new(19, 40) }, |run, sim, block| {
                let flickers = if run.phase == Phase::Start {
                    starts += 1;
                    starts <= 2
                } else {
                    reads += u32::from(run.duty() == 19);
                    run.duty() == 19 && (reads + offset) % 2 == 0
                };
                if sim.turning && flickers { block.channels[2].rpm = 0; }
            });
            assert_eq!(fan.unwrap_err(), "SYS_FAN1 cannot be measured: its speed reading comes and goes at 19%.", "{offset}");
        }
    }

    #[test]
    fn a_fan_that_turns_at_zero_percent_has_no_stop_and_no_start() {
        let mut sim = Sim::new(0, 0);
        let fan = run(&mut sim, planned_run(2, header(2), None).unwrap()).unwrap();
        assert_eq!((fan.min_duty, fan.stops(), fan.start_duty), (0, false, None));
        assert_eq!(fan.table.len(), 11);
        assert_eq!(sim.asked.last(), Some(&0));
        assert_eq!(fan.rpm_at(0), Some(fan.min_rpm));
        assert!(fan.valid(BOARD));
    }

    #[test]
    fn a_pump_is_never_asked_below_its_minimum() {
        let mut sim = Sim { index: 1, floor: 50, ..Sim::new(0, 0) };
        let fan = run(&mut sim, planned_run(1, header(1), None).unwrap()).unwrap();
        assert_eq!(fan.header, "PUMP_FAN");
        assert_eq!((fan.min_duty, fan.stops(), fan.start_duty), (50, false, None));
        assert_eq!(sim.asked, [100, 90, 80, 70, 60, 50]);
        // A pump that reads no speed is a fault, not a stop to explore.
        let mut sim = Sim { index: 1, floor: 50, ..Sim::new(75, 100) };
        let why = run(&mut sim, planned_run(1, header(1), None).unwrap()).unwrap_err();
        assert_eq!(why, "PUMP_FAN is a pump header and reads no speed at 70%. Check the pump.");
        assert!(sim.asked.iter().all(|duty| *duty >= 50));
    }

    #[test]
    fn slow_polls_measure_the_same_fan() {
        for poll_ms in [500, 2500, 5000] {
            let mut sim = Sim { poll_ms, ..Sim::new(28, 37) };
            let fan = run(&mut sim, planned_run(2, header(2), None).unwrap()).unwrap();
            assert_eq!((fan.min_duty, fan.start_duty), (28, Some(38)), "{poll_ms} ms");
            assert!((1485..=1500).contains(&fan.max_rpm), "{poll_ms} ms: {}", fan.max_rpm);
        }
    }

    #[test]
    fn a_fan_that_starts_late_is_not_given_a_higher_duty() {
        for poll_ms in [500, 1000, 3000, 5000] {
            let mut sim = Sim { poll_ms, start_ms: 4_000, ..Sim::new(28, 37) };
            let fan = run(&mut sim, planned_run(2, header(2), None).unwrap()).unwrap();
            assert_eq!((fan.min_duty, fan.start_duty), (28, Some(38)), "{poll_ms} ms: {:?}", sim.asked);
            assert!((4_000..=4_000 + 3 * poll_ms.max(1_000) as u32).contains(&fan.start_ms), "a pulse this long starts it: {} at {poll_ms}", fan.start_ms);
        }
        let mut quick = Sim::new(28, 37);
        assert!((900..=3_000).contains(&run(&mut quick, planned_run(2, header(2), None).unwrap()).unwrap().start_ms));
    }

    #[test]
    fn a_speed_that_does_not_settle_is_no_steady_duty() {
        let wander_at = |poll_ms: u64, from: u8, to: u8| {
            // One speed for each sample a run takes, however fast the polls are.
            let (mut reads, mut progress, per_sample) = (0, 0.0, 1_000_u64.div_ceil(poll_ms));
            run_over(&mut Sim { poll_ms, ..Sim::new(18, 37) }, |run, sim, block| {
                assert!(run.progress() >= progress, "the bar went back at {}%", run.duty());
                progress = run.progress();
                if sim.turning && (from..=to).contains(&run.duty()) {
                    reads += 1;
                    block.channels[2].rpm = if reads / per_sample % 2 == 0 { 150 } else { 350 };
                }
            })
        };
        let wander = |from: u8, to: u8| wander_at(1_000, from, to);
        // It hunts just above where it stops: only what is above that is steady, and only what is
        // below that stops it.
        for poll_ms in [500, 1_000, 2_500, 5_000] {
            for to in 18..=45 {
                let fan = wander_at(poll_ms, 18, to).unwrap_or_else(|why| panic!("{poll_ms} ms, up to {to}%: {why}"));
                assert_eq!((fan.min_duty, fan.stopped_at), (to + 1, Some(17)), "hunting is no stop, {poll_ms} ms: {fan:?}");
                assert!(fan.table.iter().all(|(duty, _)| *duty > to) && fan.valid(BOARD), "{fan:?}");
            }
        }
        // A reading that comes and goes below that is no more to go by than anywhere else.
        let mut reads = 0;
        let why = run_over(&mut Sim::new(12, 37), |run, sim, block| match run.duty() {
            20 if sim.turning => { reads += 1; block.channels[2].rpm = if reads % 2 == 0 { 150 } else { 350 }; }
            15 => { reads += 1; block.channels[2].rpm = if reads % 2 == 0 { 0 } else { 300 }; }
            _ => {}
        }).unwrap_err();
        assert_eq!(why, "SYS_FAN1 cannot be measured: its speed reading comes and goes at 15%.");
        // At a duty further up it says nothing about where the fan stops.
        let fan = wander(60, 60).unwrap();
        assert_eq!((fan.min_duty, fan.stopped_at), (18, Some(17)), "{fan:?}");
        assert!(fan.table.iter().all(|(duty, _)| *duty != 60), "{fan:?}");
        assert_eq!(wander(100, 100).unwrap_err(), "SYS_FAN1 cannot be measured: its speed does not settle at 100%.");
    }

    /// Runs `sim` with `over` run over the hold: it may change what the engine applies and shows.
    fn run_over(sim: &mut Sim, mut over: impl FnMut(&Run, &mut Sim, &mut StatusBlock)) -> Result<Fan, String> {
        let mut run = planned_run(2, header(2), None).unwrap();
        for _ in 0..2000 {
            let mut block = sim.step(run.duty());
            over(&run, sim, &mut block);
            match run.tick(&block) {
                Next::Hold(_) => {}
                Next::Done(fan) => return Ok(fan),
                Next::Failed(why) | Next::Stopped(why) => return Err(why),
            }
        }
        panic!("the run never ended");
    }

    #[test]
    fn identify_during_the_start_does_not_pass_for_a_start() {
        // It turns at 28% and starts at 57%. Identify sets it turning while a duty that does not
        // start it is tried: before the engine applied that duty, and after.
        for wait in [0, 3] {
            let (mut sim, mut left, mut seen) = (Sim::new(28, 57), 5, 0);
            let fan = run_over(&mut sim, |run, sim, block| {
                seen += u32::from(run.phase == Phase::Start && run.duty() == 33);
                if seen > wait && left > 0 {
                    left -= 1;
                    sim.duty = 100;
                    (block.channels[2].identify, block.channels[2].applied_duty) = (HELD | left, 100.0);
                    if left == 0 { block.channels[2].identify = HELD | 1; }
                }
            }).unwrap();
            assert_eq!((left, fan.min_duty, fan.start_duty), (0, 28, Some(58)), "after {wait}: {:?}", sim.asked);
        }
    }

    #[test]
    fn a_failed_first_start_write_must_let_the_fan_rest_again() {
        let mut sim = Sim::new(33, 43);
        let mut failed_write = false;
        let fan = run_over(&mut sim, |run, sim, block| {
            if run.phase == Phase::Start && !failed_write {
                failed_write = true;
                block.channels[2].applied_duty = f32::NAN;
                // The failed write gave the fan back and the BIOS spun it up.
                sim.turning = true;
            }
        }).unwrap();
        assert!(failed_write);
        assert_eq!(fan.start_duty, Some(43));
    }

    #[test]
    fn a_failed_start_write_between_two_readings_does_not_pass_for_a_start() {
        // The engine polls twice as often as the window reads: the run sees every second tick.
        for fails in [false, true] {
            let mut sim = Sim { poll_ms: 500, ..Sim::new(33, 43) };
            let mut run = planned_run(2, header(2), None).unwrap();
            let mut failed = false;
            let fan = loop {
                sim.step(run.duty());
                if fails && !failed && run.phase == Phase::Start {
                    failed = true;
                    // This write failed: the BIOS spins the fan up until the next one.
                    sim.duty = 100;
                }
                let block = sim.step(run.duty());
                match run.tick(&block) {
                    Next::Hold(_) => assert!(sim.tick < 2000, "the run never ended"),
                    Next::Done(fan) => break fan,
                    over => panic!("{over:?}"),
                }
            };
            assert_eq!((fan.min_duty, fan.start_duty, failed), (33, Some(43), fails), "{:?}", sim.asked);
        }
    }

    #[test]
    fn a_clock_set_forward_does_not_fail_a_fan_that_restarts_slowly() {
        let slow = || Sim { start_ms: 3_000, ..Sim::new(28, 37) };
        let ticks = {
            let mut sim = slow();
            run(&mut sim, planned_run(2, header(2), None).unwrap()).unwrap();
            sim.tick
        };
        for at in 2..ticks {
            let fan = run_over(&mut slow(), |_, sim, block| {
                if sim.tick >= at { block.unix_ms += 10_000; }
            });
            let fan = fan.unwrap_or_else(|why| panic!("set forward at tick {at}: {why}"));
            assert_eq!(fan.min_duty, 28, "at tick {at}");
            assert!(fan.start_duty.unwrap() >= 38, "at tick {at}: {fan:?}");
        }
    }

    #[test]
    fn a_changed_wall_clock_neither_stretches_nor_ends_a_run() {
        let undisturbed = {
            let mut sim = Sim::new(28, 37);
            (run(&mut sim, planned_run(2, header(2), None).unwrap()).unwrap().start_duty, sim.tick)
        };
        for jump in [3_600_000_i64, -3_600_000] {
            for at in (5..undisturbed.1).step_by(7) {
                let mut sim = Sim::new(28, 37);
                let fan = run_over(&mut sim, |_, sim, block| {
                    if sim.tick >= at { block.unix_ms = block.unix_ms.checked_add_signed(jump).unwrap(); }
                }).unwrap();
                assert_eq!(fan.start_duty, undisturbed.0, "{jump} at {at}");
                assert!(sim.tick.abs_diff(undisturbed.1) <= 20, "{jump} at {at}: {} ticks, not {}", sim.tick, undisturbed.1);
            }
        }
    }

    #[test]
    fn a_run_ends_when_the_engine_or_its_configuration_changes() {
        let ends = |change: fn(&mut StatusBlock)| run_over(&mut Sim::new(28, 37), |_, sim, block| if sim.tick >= 40 { change(block) }).unwrap_err();
        assert_eq!(ends(|block| block.config_revision = 9), "Calibrating SYS_FAN1 stopped: the engine took a changed configuration.");
        assert_eq!(ends(|block| block.pid = 9), "Calibrating SYS_FAN1 stopped: the engine was restarted.");
        // Full duty after a hold that a temperature ended is no hold to go on with.
        let why = ends(|block| {
            (block.channels[2].identify, block.channels[2].applied_duty) = (crate::status::AFTER_HOLD, 100.0);
            block.set_message("Holds ended: a temperature reached 100 °C.");
        });
        assert_eq!(why, "Calibrating SYS_FAN1 stopped: the engine ended the hold. Holds ended: a temperature reached 100 °C.");
    }

    #[test]
    fn a_run_fails_with_the_reason_when_it_cannot_measure() {
        // No speed signal by configuration.
        let mut config = crate::config::Config::example();
        let channel = config.channels.iter_mut().find(|channel| channel.index == 3).unwrap();
        assert!(!channel.tach);
        assert_eq!(planned_run(3, header(3), Some(channel)).unwrap_err(), "SYS_FAN2 has no speed signal, so there is nothing to measure.");

        // Nothing connected: no speed at full duty.
        let mut sim = Sim { turning: false, rpm: 0.0, ..Sim::new(0, 101) };
        let why = run(&mut sim, planned_run(2, header(2), None).unwrap()).unwrap_err();
        assert!(why.starts_with("SYS_FAN1 reads no speed at full duty"), "{why}");

        // The engine never takes the hold.
        let mut calibration = planned_run(2, header(2), None).unwrap();
        let mut block = StatusBlock { state: EngineState::Paused as u32, ..StatusBlock::default() };
        let mut last = Next::Hold(100);
        for tick in 1..=20 {
            (block.tick, block.unix_ms) = (tick, 1_000 * tick);
            last = calibration.tick(&block);
            if last != Next::Hold(100) {
                break;
            }
        }
        assert_eq!(last, Next::Stopped("Calibrating SYS_FAN1 stopped: the engine is not controlling the fans, so there is nothing to hold.".into()));
        assert_eq!(block.tick, 13, "after the time a slow engine may take");

        // The engine ends the hold part-way.
        let mut sim = Sim::new(28, 37);
        let mut calibration = planned_run(2, header(2), None).unwrap();
        for _ in 0..10 {
            let block = sim.step(calibration.duty());
            assert!(matches!(calibration.tick(&block), Next::Hold(_)));
        }
        let mut block = sim.step(calibration.duty());
        block.channels[2].identify = 0;
        block.set_message("Holds ended: a temperature reached 100 °C.");
        assert_eq!(calibration.tick(&block), Next::Stopped(
            "Calibrating SYS_FAN1 stopped: the engine ended the hold. Holds ended: a temperature reached 100 °C.".into()));

        // The speed reading goes away.
        let mut sim = Sim::new(28, 37);
        let mut calibration = planned_run(2, header(2), None).unwrap();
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
        let mut calibration = planned_run(2, header(2), None).unwrap();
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
            index: 2, header: "SYS_FAN1".into(), max_rpm: 1500, min_duty: 30, min_rpm: 600, stopped_at: Some(29), start_duty: Some(40), start_ms: 2_000,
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
            index, header: BOARD.headers[usize::from(index)].name.into(), max_rpm: 1500, min_duty: 30, min_rpm: 600, stopped_at: Some(29),
            start_duty: Some(40), start_ms: 2_000, table: vec![(100, 1500), (30, 600)], unix_s: 5,
        };
        let mut stored = Calibrations::load(&dir, BOARD).unwrap();
        stored.set(fan(4));
        stored.set(fan(2));
        stored.save(&dir).unwrap();
        // Another program stores one meanwhile: neither result is lost.
        stored.set(Fan { max_rpm: 1400, table: vec![(100, 1400), (30, 600)], ..fan(4) });
        assert_eq!(Calibrations::store(&dir, BOARD, stored.fan(4).unwrap().clone()).unwrap(), stored);
        std::thread::scope(|scope| for index in [5, 6] {
            let (dir, fan) = (&dir, fan(index));
            scope.spawn(move || Calibrations::store(dir, BOARD, fan).unwrap());
        });
        assert_eq!(Calibrations::load(&dir, BOARD).unwrap().fans().iter().map(|fan| fan.index).collect::<Vec<_>>(), [2, 4, 5, 6]);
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
            Fan { min_duty: 20, ..fan(2) }, Fan { max_rpm: 0, ..fan(2) }, Fan { start_duty: Some(101), ..fan(2) },
            // Nothing a run can have found: a fan that stops and never started, or starts below
            // where it stops, no speed at a steady duty, a pump that stops or runs too slowly.
            Fan { start_duty: None, start_ms: 0, ..fan(2) }, Fan { stopped_at: None, ..fan(2) }, Fan { start_duty: Some(25), ..fan(2) }, Fan { start_ms: 0, ..fan(2) }, Fan { stopped_at: Some(30), ..fan(2) },
            Fan { min_rpm: 0, table: vec![(100, 1500), (30, 0)], ..fan(2) }, Fan { max_rpm: 1400, ..fan(2) }, Fan { min_rpm: 500, ..fan(2) },
            fan(1), Fan { stopped_at: None, start_duty: None, start_ms: 0, ..fan(1) }] {
            assert!(!bad.valid(BOARD), "{bad:?}");
        }
        assert!(Fan { min_duty: 50, table: vec![(100, 1500), (50, 600)], stopped_at: None, start_duty: None, start_ms: 0, ..fan(1) }.valid(BOARD));
        std::fs::write(dir.join(FILE), "not json").unwrap();
        assert_eq!(Calibrations::load(&dir, BOARD).unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert!(Calibrations::store(&dir, BOARD, fan(2)).is_err());
        assert_eq!(std::fs::read_to_string(dir.join(FILE)).unwrap(), "not json", "left for the user to look at");
        std::fs::write(dir.join(FILE), vec![b' '; MAX_BYTES as usize + 1]).unwrap();
        assert!(Calibrations::load(&dir, BOARD).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
