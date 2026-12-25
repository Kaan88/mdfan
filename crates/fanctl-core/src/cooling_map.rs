//! The cooling map: under one load, where the temperatures settle with each group of fans
//! held at each of a few duties while the others stay at the reference duty.
//!
//! Pure, like [`calibration`](crate::calibration). A [`Run`] is fed one status block per
//! engine tick and answers with the duty to hold on every header. Whoever drives it posts
//! the holds (`MSG_HOLD` in [`control`](crate::control)) and keeps them renewed
//! ([`hold`](crate::hold)); the load is the driver's business too. The engine keeps every
//! limit of a hold. A run only asks, and fails when the engine ends a hold.
//!
//! The run, per group: every fan at [`REFERENCE`] until the temperatures settle (the group's
//! reference reading), then the group down through its steps, each until the temperatures
//! settle, then back to the reference. A step that takes a temperature to the plan's limit
//! ends that group's steps.

use std::collections::VecDeque;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::board::{BoardDescription, HeaderRole};
use crate::calibration::Calibrations;
use crate::config::{CHANNEL_COUNT, Config, PUMP_MIN_DUTY};
use crate::hold::{self, Feed, RunOrigin};
use crate::status::StatusBlock;

/// The file the maps of one board are kept in, beside the configurations.
pub const FILE: &str = "cooling-map.json";
/// The duty every fan of a run is held at while another group is stepped, and the duty each
/// group steps down from, in percent.
pub const REFERENCE: u8 = 100;
/// A temperature within this of its reference reading counts as unchanged, in °C.
pub const TOLERANCE_C: f32 = 1.0;
/// The limit of a plan when its maker gives none, in °C.
pub const DEFAULT_LIMIT_C: f32 = 90.0;

/// The lowest duty tested on a fan that has not been calibrated: most fans still turn there.
const UNMEASURED_FLOOR: u8 = 30;
/// The most duties tested per group, and the least distance between two of them.
const STEPS: u8 = 4;
const STEP_APART: u8 = 10;

/// The engine takes a hold on its next tick, at most five seconds away.
const APPLY_MS: u64 = 12_000;
/// A step starts again when a header leaves its duty (Identify runs over a hold). More often
/// than this in one step fails the run.
const INTERRUPTIONS: u8 = 3;
/// No temperature reading for this long fails the run.
const MISSING_MS: u64 = 8_000;
/// The temperatures have settled when the mean over this long is within [`STILL_C`] of the
/// mean over as long before it. A mean, as the CPU's reading jumps with its load, and a long
/// one, as a heatsink and the air in the case take minutes to warm through.
const WINDOW_MS: u64 = 45_000;
const STILL_C: f32 = 0.3;
/// The fewest readings each of the two means needs. The slowest engine gives nine.
const WINDOW_SAMPLES: usize = 5;
/// How long a step may take before the mean of its last readings is taken as it is.
const STEP_MAX_MS: u64 = 180_000;
/// Added to the first step of a run, while the load warms the whole machine up.
const WARM_UP_MS: u64 = 120_000;
/// Added to every later reference: the way back from the group before is a run's largest
/// change, and a reference read too warm makes the next group look useless.
const COOL_DOWN_MS: u64 = 60_000;
/// A step is over the limit when most of the readings of this long are, and never by fewer
/// than this many readings.
const LIMIT_MS: u64 = 5_000;
const LIMIT_SAMPLES: usize = 3;

const MAX_BYTES: u64 = 256 * 1024;

/// Fans stepped together: a fan group of the configuration, or one header.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    /// The group's or the fan's name in the configuration.
    pub name: String,
    /// Board header indices.
    pub headers: Vec<u8>,
    /// The duties to test below [`REFERENCE`], highest first. A pump header's are never
    /// below its minimum.
    pub steps: Vec<u8>,
}

/// What one run measures.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    /// The load's name, as the map is stored and shown: "CPU load", "Rust build".
    pub load: String,
    pub groups: Vec<Group>,
    /// Header indices the engine controls that have nothing to test: fans that only turn at
    /// full speed. They stay at [`REFERENCE`] too, or their curves would move the temperatures.
    pub steady: Vec<u8>,
    /// A group's steps end when the CPU or the GPU reaches this, in °C.
    pub limit_c: f32,
    origin: RunOrigin,
}

impl Plan {
    /// The plan for the configuration the engine runs: one group per fan group or lone header
    /// the engine controls (`block`), each stepped down to its fans' lowest steady duty where
    /// `calibrations` knows it.
    pub fn for_config(
        load: &str,
        board: &BoardDescription,
        config: &Config,
        calibrations: &Calibrations,
        block: &StatusBlock,
        limit_c: f32,
    ) -> Result<Self, String> {
        // The fan group's name (`None` for a lone header), the group and its lowest duty.
        let mut found: Vec<(Option<&str>, Group, u8)> = Vec::new();
        for (index, header) in board.headers.iter().enumerate().take(CHANNEL_COUNT) {
            if block.channels[index].controlled != 1 {
                continue;
            }
            let id = index as u8;
            let channel = config.channels.iter().find(|channel| channel.index == id);
            let steady = calibrations.fan(index).map_or(UNMEASURED_FLOOR, |fan| fan.min_duty);
            let floor = steady.max(header.configured(channel).min_duty());
            let shared = config.fan_group(id).and_then(|group| group.name.as_deref());
            if let Some((_, group, lowest)) = found.iter_mut().find(|(name, ..)| shared.is_some() && *name == shared) {
                group.headers.push(id);
                *lowest = floor.max(*lowest);
                continue;
            }
            let name = shared.or(channel.map(|channel| channel.name.as_str())).unwrap_or(header.name);
            found.push((shared, Group { name: name.to_string(), headers: vec![id], steps: Vec::new() }, floor));
        }
        if found.is_empty() {
            return Err("The engine controls no fan, so there is nothing to map. Give a fan a profile first.".into());
        }
        let (groups, steady): (Vec<Group>, Vec<Group>) =
            found.into_iter().map(|(_, group, floor)| Group { steps: steps_to(floor), ..group }).partition(|group| !group.steps.is_empty());
        if groups.is_empty() {
            return Err("No controlled fan keeps turning below full speed, so there is nothing to map.".into());
        }
        let steady = steady.into_iter().flat_map(|group| group.headers).collect();
        Ok(Self { load: load.to_string(), groups, steady, limit_c, origin: RunOrigin::from(block) })
    }
}

/// The duties to test from below [`REFERENCE`] down to `floor`, evenly spread, those between
/// at whole fives. Empty when there is none.
fn steps_to(floor: u8) -> Vec<u8> {
    let span = REFERENCE.saturating_sub(floor);
    if span == 0 {
        return Vec::new();
    }
    let count = (span / STEP_APART).clamp(1, STEPS);
    let between = (1..count).map(|step| {
        let duty = f32::from(REFERENCE) - f32::from(span) * f32::from(step) / f32::from(count);
        ((duty / 5.0).round() * 5.0) as u8
    });
    between.chain([floor]).collect()
}

/// Where the temperatures settled with one group at one duty and every other fan at
/// [`REFERENCE`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Reading {
    /// The duty the group was held at.
    pub duty: u8,
    /// The CPU package and the GPU core, in °C: the mean of the step's last readings.
    pub cpu: f32,
    pub gpu: Option<f32>,
    /// The mean speed of the group's fans that report one.
    pub rpm: Option<u16>,
    /// The temperatures stopped changing before the step's time was up.
    pub settled: bool,
    /// How long the step took.
    pub seconds: u16,
}

/// One group's readings under one load.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupMap {
    pub name: String,
    pub headers: Vec<u8>,
    /// The reference reading first, then each tested duty, highest first.
    pub readings: Vec<Reading>,
    /// A temperature reached the limit, so the lower duties were not tested.
    pub limited: bool,
}

/// What a group's speed does for the temperatures under one load.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Effect {
    /// How much hotter the CPU and the GPU settled at the group's lowest tested duty than
    /// at the reference, in °C.
    pub cpu_rise: f32,
    pub gpu_rise: Option<f32>,
    /// The lowest duty down to which, at every tested one, both temperatures stayed within
    /// [`TOLERANCE_C`] of the reference: more speed than this did not help under this load.
    pub knee: u8,
}

impl GroupMap {
    /// The group's effect; `None` when no duty below the reference was read.
    pub fn effect(&self) -> Option<Effect> {
        let (reference, tested) = self.readings.split_first()?;
        let lowest = tested.last()?;
        let gpu_rise = |reading: &Reading| Some(reading.gpu? - reference.gpu?);
        // Cooler than the reference is no reason for more speed either.
        let unchanged = |reading: &&Reading| {
            reading.cpu - reference.cpu <= TOLERANCE_C && gpu_rise(reading).is_none_or(|rise| rise <= TOLERANCE_C)
        };
        Some(Effect {
            cpu_rise: lowest.cpu - reference.cpu,
            gpu_rise: gpu_rise(lowest),
            knee: tested.iter().take_while(unchanged).last().unwrap_or(reference).duty,
        })
    }

    /// `value` at `duty`, on the line between the readings around it.
    fn at(&self, duty: u8, value: impl Fn(&Reading) -> Option<f32>) -> Option<f32> {
        let duty = duty.min(REFERENCE);
        let position = self.readings.iter().position(|reading| reading.duty <= duty)?;
        let below = &self.readings[position];
        if below.duty == duty || position == 0 {
            return value(below);
        }
        let above = &self.readings[position - 1];
        let (low, high) = (value(below)?, value(above)?);
        let share = f32::from(duty - below.duty) / f32::from(above.duty - below.duty);
        Some(low + (high - low) * share)
    }

    /// Whether the group's headers are on `board` and its readings are in order.
    fn valid(&self, board: &BoardDescription) -> bool {
        // A dual-purpose header may be declared a case fan, which only the configuration knows.
        let floor = |header: &u8| match board.headers.get(usize::from(*header)).map(|header| header.role) {
            Some(HeaderRole::Pump) => Some(PUMP_MIN_DUTY),
            Some(_) => Some(0),
            None => None,
        };
        let Some(floor) = self.headers.iter().map(floor).collect::<Option<Vec<_>>>().and_then(|floors| floors.into_iter().max()) else {
            return false;
        };
        self.readings.first().is_some_and(|reading| reading.duty == REFERENCE)
            && self.readings.windows(2).all(|pair| pair[0].duty > pair[1].duty)
            && self.readings.iter().all(|reading| {
                reading.duty >= floor && reading.cpu.is_finite() && reading.gpu.is_none_or(f32::is_finite)
            })
    }

    /// The CPU temperature expected with the group at `duty`, between the readings; `None`
    /// below the lowest tested duty.
    pub fn cpu_at(&self, duty: u8) -> Option<f32> {
        self.at(duty, |reading| Some(reading.cpu))
    }

    /// As [`cpu_at`](Self::cpu_at), for the GPU.
    pub fn gpu_at(&self, duty: u8) -> Option<f32> {
        self.at(duty, |reading| reading.gpu)
    }
}

/// The map of one load.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoadMap {
    pub load: String,
    /// When it was measured, in seconds since the Unix epoch.
    pub unix_s: u64,
    pub limit_c: f32,
    pub groups: Vec<GroupMap>,
}

/// What a tick of a [`Run`] asks for.
#[derive(Debug, Clone, PartialEq)]
pub enum Next {
    /// Keep every header that is `Some` held at that duty, and end the hold of any other
    /// header this run held before.
    Hold([Option<u8>; CHANNEL_COUNT]),
    /// End every hold: the load is mapped.
    Done(LoadMap),
    /// End every hold: the run cannot go on, for this reason.
    Failed(String),
}

/// What one tick read, with every header at its duty.
#[derive(Debug, Clone, Copy)]
struct Sample {
    /// On the run's clock.
    ms: u64,
    cpu: f32,
    /// NaN on a machine without a GPU reading.
    gpu: f32,
    /// The mean of the stepped group's fans that report a speed.
    rpm: Option<f32>,
}

/// `None` for no value at all.
fn mean(values: impl Iterator<Item = f32>) -> Option<f32> {
    let (sum, count) = values.fold((0.0, 0u32), |(sum, count), value| (sum + f64::from(value), count + 1));
    (count > 0).then(|| (sum / f64::from(count)) as f32)
}

/// One load's map in progress.
#[derive(Debug, Clone)]
pub struct Run {
    plan: Plan,
    /// The group being tested, and its step: 0 is the reference, n the plan's nth duty.
    group: usize,
    step: usize,
    feed: Feed,
    /// When this step's duties were first waited for, and when the status first showed all of
    /// them applied.
    asked_ms: Option<u64>,
    applied_ms: Option<u64>,
    interruptions: u8,
    missing_ms: Option<u64>,
    seen_held: [bool; CHANNEL_COUNT],
    /// The headers that ever reported a speed. A zero from another one says nothing.
    turned: [bool; CHANNEL_COUNT],
    /// The GPU had a reading during the first step, so every step needs one.
    has_gpu: bool,
    /// This step's readings of the last two windows, oldest first.
    samples: VecDeque<Sample>,
    /// The current group's readings, and the finished groups.
    readings: Vec<Reading>,
    finished: Vec<GroupMap>,
    progress: f32,
    /// How the run ended.
    over: Option<Next>,
}

impl Run {
    /// Refused for a plan without a group, with a header in two groups or with a step that
    /// is not below [`REFERENCE`].
    pub fn new(plan: Plan) -> Result<Self, String> {
        if plan.groups.is_empty() {
            return Err("There is no group of fans to map.".into());
        }
        if !plan.limit_c.is_finite() {
            return Err("The temperature limit is not a number.".into());
        }
        let mut seen = [false; CHANNEL_COUNT];
        for header in &plan.steady {
            match seen.get_mut(usize::from(*header)) {
                Some(seen) if !*seen => *seen = true,
                Some(_) => return Err(format!("Fan header {header} is in the plan twice.")),
                None => return Err(format!("The plan names a fan header that does not exist: {header}.")),
            }
        }
        for group in &plan.groups {
            let name = &group.name;
            if group.headers.is_empty() {
                return Err(format!("{name} has no fan to map."));
            }
            for header in &group.headers {
                let Some(seen) = seen.get_mut(usize::from(*header)) else {
                    return Err(format!("{name} names a fan header that does not exist: {header}."));
                };
                if std::mem::replace(seen, true) {
                    return Err(format!("Fan header {header} is in the plan twice."));
                }
            }
            if group.steps.is_empty() {
                return Err(format!("{name} has no duty to test."));
            }
            if group.steps.iter().any(|duty| *duty >= REFERENCE) {
                return Err(format!("{name} has a duty to test that is not below {REFERENCE}%."));
            }
            if group.steps.windows(2).any(|pair| pair[0] <= pair[1]) {
                return Err(format!("The duties to test on {name} are not in falling order."));
            }
        }
        let feed = Feed::new(plan.origin);
        Ok(Self {
            plan,
            group: 0,
            step: 0,
            feed,
            asked_ms: None,
            applied_ms: None,
            interruptions: 0,
            missing_ms: None,
            seen_held: [false; CHANNEL_COUNT],
            turned: [false; CHANNEL_COUNT],
            has_gpu: false,
            samples: VecDeque::new(),
            readings: Vec::new(),
            finished: Vec::new(),
            progress: 0.0,
            over: None,
        })
    }

    /// The duties to hold now.
    pub fn holds(&self) -> [Option<u8>; CHANNEL_COUNT] {
        let mut holds = [None; CHANNEL_COUNT];
        if self.over.is_some() {
            return holds;
        }
        for header in &self.plan.steady {
            holds[usize::from(*header)] = Some(REFERENCE);
        }
        for (position, group) in self.plan.groups.iter().enumerate() {
            let duty = if position == self.group { self.duty() } else { REFERENCE };
            for header in &group.headers {
                holds[usize::from(*header)] = Some(duty);
            }
        }
        holds
    }

    /// What the run is doing, for a progress line: "Rear at 40%: settling".
    pub fn stage(&self) -> String {
        let doing = match (&self.over, self.applied_ms) {
            (Some(Next::Done(_)), _) => return format!("{}: finished", self.plan.load),
            (Some(_), _) => return format!("{}: stopped", self.plan.load),
            (None, None) => "setting the fans",
            (None, Some(applied)) if self.feed.ms() - applied < self.lead_ms() => {
                if self.first() { "warming up" } else { "cooling down" }
            }
            (None, Some(_)) => "settling",
        };
        format!("{} at {}%: {doing}", self.plan.groups[self.group].name, self.duty())
    }

    /// How far along the run is, 0 to 1. It never goes back.
    pub fn progress(&self) -> f32 {
        self.progress
    }

    /// The duty of the group being tested.
    fn duty(&self) -> u8 {
        match self.step {
            0 => REFERENCE,
            step => self.plan.groups[self.group].steps[step - 1],
        }
    }

    /// The run's first step: every fan at the reference while the load warms the machine up.
    fn first(&self) -> bool {
        self.group == 0 && self.step == 0
    }

    /// What this step takes before its readings can count.
    fn lead_ms(&self) -> u64 {
        match self.step {
            0 if self.first() => WARM_UP_MS,
            0 => COOL_DOWN_MS,
            _ => 0,
        }
    }

    /// The share of the plan's steps that is behind, this one by its time.
    fn reached(&self) -> f32 {
        let steps = |groups: &[Group]| groups.iter().map(|group| 1 + group.steps.len()).sum::<usize>();
        let part = self.applied_ms.map_or(0.0, |applied| {
            (self.feed.ms() - applied) as f32 / (self.lead_ms() + STEP_MAX_MS) as f32
        });
        let behind = (steps(&self.plan.groups[..self.group]) + self.step) as f32;
        (behind + part.min(1.0)) / steps(&self.plan.groups) as f32
    }

    /// One engine tick. A block of a tick already seen changes nothing.
    pub fn tick(&mut self, block: &StatusBlock) -> Next {
        if let Some(over) = &self.over {
            return over.clone();
        }
        let step = match self.feed.changed(block) {
            Some(why) => Err(why.to_string()),
            None if self.feed.take(block) => self.advance(block),
            None => return Next::Hold(self.holds()),
        };
        let over = match step {
            Ok(None) => {
                self.progress = self.progress.max(self.reached());
                return Next::Hold(self.holds());
            }
            Ok(Some(map)) => {
                self.progress = 1.0;
                Next::Done(map)
            }
            Err(why) => Next::Failed(format!("Mapping {} stopped: {why}", self.plan.load)),
        };
        self.over = Some(over.clone());
        over
    }

    /// Takes the readings of one new tick: the map when they end the run, or why it failed.
    fn advance(&mut self, block: &StatusBlock) -> Result<Option<LoadMap>, String> {
        let now = self.feed.ms();
        let mut waiting = None;
        for (index, duty) in self.holds().into_iter().enumerate() {
            let Some(duty) = duty else { continue };
            let channel = &block.channels[index];
            if self.seen_held[index] && !channel.held() {
                return Err(hold::ended(block));
            }
            self.seen_held[index] |= channel.held();
            self.turned[index] |= channel.rpm_valid == 1 && channel.rpm > 0;
            if waiting.is_none() && !hold::applied(block, index, duty) {
                waiting = Some(index);
            }
        }

        if self.first() && !self.has_gpu && block.gpu_core.is_finite() {
            self.has_gpu = true;
            self.samples.clear();
        }
        let missing = if !block.cpu_package.is_finite() {
            Some("CPU")
        } else if self.has_gpu && !block.gpu_core.is_finite() {
            Some("GPU")
        } else {
            None
        };
        match missing {
            Some(which) => {
                let since = *self.missing_ms.get_or_insert(now);
                if now - since >= MISSING_MS {
                    return Err(format!("the {which} temperature reading is missing."));
                }
            }
            None => self.missing_ms = None,
        }

        if let Some(index) = waiting {
            // The step starts again from its beginning: what ran over the hold also moved the
            // temperatures.
            if self.applied_ms.take().is_some() {
                self.interruptions += 1;
                self.samples.clear();
            }
            let asked = *self.asked_ms.get_or_insert(now);
            if now - asked >= APPLY_MS || self.interruptions > INTERRUPTIONS {
                return Err(hold::refusal(block, index, self.name_of(index)));
            }
            return Ok(None);
        }
        self.asked_ms = None;
        let elapsed = now - *self.applied_ms.get_or_insert(now);
        if missing.is_some() {
            return Ok(None);
        }

        self.samples.retain(|sample| now - sample.ms < 2 * WINDOW_MS);
        let speeds = self.plan.groups[self.group].headers.iter().map(|header| usize::from(*header))
            .filter(|index| self.turned[*index] && block.channels[*index].rpm_valid == 1)
            .map(|index| f32::from(block.channels[index].rpm));
        let rpm = mean(speeds);
        self.samples.push_back(Sample { ms: now, cpu: block.cpu_package, gpu: block.gpu_core, rpm });

        // The reference is read whatever it is: a CPU may run at the limit with every fan at
        // full speed. The unsettled temperatures of a step that ends here are no reading.
        if self.step > 0 && self.over_limit() {
            return Ok(self.finish_group(true));
        }
        let settled = elapsed >= self.lead_ms() + 2 * WINDOW_MS && self.still();
        if !settled && elapsed < self.lead_ms() + STEP_MAX_MS {
            return Ok(None);
        }
        let last = || self.samples.iter().filter(|sample| now - sample.ms < WINDOW_MS);
        let Some(cpu) = mean(last().map(|sample| sample.cpu)) else { return Ok(None) };
        let gpu = if self.has_gpu { mean(last().map(|sample| sample.gpu)) } else { None };
        let rpm = mean(last().filter_map(|sample| sample.rpm)).map(|rpm| rpm.round() as u16);
        let seconds = u16::try_from(elapsed / 1000).unwrap_or(u16::MAX);
        self.readings.push(Reading { duty: self.duty(), cpu, gpu, rpm, settled, seconds });
        let limited = cpu >= self.plan.limit_c || gpu.is_some_and(|gpu| gpu >= self.plan.limit_c);
        if limited || self.step == self.plan.groups[self.group].steps.len() {
            return Ok(self.finish_group(limited));
        }
        self.go(self.group, self.step + 1);
        Ok(None)
    }

    fn go(&mut self, group: usize, step: usize) {
        self.group = group;
        self.step = step;
        self.asked_ms = None;
        self.applied_ms = None;
        self.interruptions = 0;
        self.samples.clear();
    }

    /// Goes on with the next group; the map when this was the last one.
    fn finish_group(&mut self, limited: bool) -> Option<LoadMap> {
        let group = &self.plan.groups[self.group];
        self.finished.push(GroupMap {
            name: group.name.clone(),
            headers: group.headers.clone(),
            readings: std::mem::take(&mut self.readings),
            limited,
        });
        if self.finished.len() == self.plan.groups.len() {
            return self.partial();
        }
        self.go(self.group + 1, 0);
        None
    }

    /// The name the plan has for the header at `index`.
    fn name_of(&self, index: usize) -> &str {
        self.plan.groups.iter()
            .find(|group| group.headers.iter().any(|header| usize::from(*header) == index))
            .map_or("The fan", |group| group.name.as_str())
    }

    /// Whether most of the latest readings are at the limit or above. One spike is not.
    fn over_limit(&self) -> bool {
        let recent = self.samples.iter().filter(|sample| self.feed.ms() - sample.ms < LIMIT_MS).count().max(LIMIT_SAMPLES);
        let limit = self.plan.limit_c;
        // Without a GPU reading its value is NaN, which is never at the limit.
        let hot = self.samples.iter().rev().take(recent).filter(|sample| sample.cpu >= limit || sample.gpu >= limit).count();
        hot * 2 > recent
    }

    /// Whether the temperatures have stopped changing: the last window's mean is that of the
    /// window before it.
    fn still(&self) -> bool {
        let (before, last): (Vec<Sample>, Vec<Sample>) =
            self.samples.iter().copied().partition(|sample| self.feed.ms() - sample.ms >= WINDOW_MS);
        if before.len().min(last.len()) < WINDOW_SAMPLES {
            return false;
        }
        let still = |value: fn(&Sample) -> f32| {
            mean(last.iter().map(value)).zip(mean(before.iter().map(value))).is_some_and(|(last, before)| (last - before).abs() <= STILL_C)
        };
        still(|sample| sample.cpu) && (!self.has_gpu || still(|sample| sample.gpu))
    }

    /// The map of the groups finished so far, for a run that is stopped early; `None` when
    /// no group is finished.
    pub fn partial(&self) -> Option<LoadMap> {
        (!self.finished.is_empty()).then(|| LoadMap {
            load: self.plan.load.clone(),
            unix_s: self.feed.unix_s(),
            limit_c: self.plan.limit_c,
            groups: self.finished.clone(),
        })
    }
}

/// The maps of one board, one per load, kept in [`FILE`] beside the configurations.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Maps {
    board: String,
    loads: Vec<LoadMap>,
}

impl Maps {
    /// No map yet, for `board`.
    pub fn new(board: &BoardDescription) -> Self {
        Self { board: board.name.to_string(), loads: Vec::new() }
    }

    /// The stored maps for `board`. None stored, or another board's, is an empty set. Groups
    /// that do not fit the board are left out.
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
        for map in &mut stored.loads {
            let mut seen = [false; CHANNEL_COUNT];
            map.groups.retain(|group| {
                // A group left out takes no header from the ones after it.
                let mut with = seen;
                let fits = group.valid(board)
                    && group.headers.iter().all(|header| {
                        with.get_mut(usize::from(*header)).is_some_and(|seen| !std::mem::replace(seen, true))
                    });
                if fits { seen = with; }
                fits
            });
        }
        stored.loads.retain(|map| map.limit_c.is_finite() && !map.groups.is_empty());
        stored.loads.sort_by(|a, b| a.load.cmp(&b.load));
        stored.loads.dedup_by(|a, b| a.load == b.load);
        Ok(stored)
    }

    pub fn loads(&self) -> &[LoadMap] {
        &self.loads
    }

    pub fn get(&self, load: &str) -> Option<&LoadMap> {
        self.loads.iter().find(|map| map.load == load)
    }

    /// Stores what `change` makes of the maps as they are now: another program may have stored
    /// one meanwhile. A file that cannot be read is left alone.
    pub fn update(root: &Path, board: &BoardDescription, change: impl FnOnce(&mut Self)) -> io::Result<Self> {
        let _lock = crate::configurations::lock_measurements(root)?;
        let mut maps = Self::load(root, board)?;
        let before = maps.clone();
        change(&mut maps);
        if maps != before {
            maps.save(root)?;
        }
        Ok(maps)
    }

    /// Puts `map` in place of an earlier map of its load. The maps stay in the order of their
    /// loads' names.
    pub fn set(&mut self, map: LoadMap) {
        self.loads.retain(|other| other.load != map.load);
        self.loads.push(map);
        self.loads.sort_by(|a, b| a.load.cmp(&b.load));
    }

    pub fn remove(&mut self, load: &str) {
        self.loads.retain(|map| map.load != load);
    }

    fn save(&self, root: &Path) -> io::Result<()> {
        let bytes = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        // A larger file would be refused by every later load, with all its maps.
        if bytes.len() as u64 > MAX_BYTES {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "there are too many cooling maps to store; remove one first"));
        }
        std::fs::create_dir_all(root)?;
        crate::configurations::write_atomic(&root.join(FILE), &bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::MSI_MPG_Z790_CARBON_WIFI as BOARD;
    use crate::calibration::Fan;
    use crate::config::FanGroup;
    use crate::status::{EngineState, HELD};

    /// A machine under a steady load: each header adds its rise at 0% and nothing at full
    /// duty, the temperatures follow with a lag, and holds apply on the next tick.
    struct Sim {
        poll_ms: u64,
        ms: u64,
        tick: u64,
        base: (f32, Option<f32>),
        cpu_rise: [f32; CHANNEL_COUNT],
        gpu_rise: [f32; CHANNEL_COUNT],
        now: (f32, f32),
        noise: f32,
        /// Every different set of duties asked for, in order.
        asked: Vec<[Option<u8>; CHANNEL_COUNT]>,
    }

    const LAG_S: f32 = 20.0;

    impl Sim {
        fn new(cpu: f32, gpu: Option<f32>) -> Self {
            Self {
                poll_ms: 1000, ms: 1_700_000_000_000, tick: 0, base: (cpu, gpu), cpu_rise: [0.0; CHANNEL_COUNT],
                gpu_rise: [0.0; CHANNEL_COUNT], now: (40.0, 40.0), noise: 0.0, asked: Vec::new(),
            }
        }

        fn step(&mut self, holds: [Option<u8>; CHANNEL_COUNT]) -> StatusBlock {
            self.tick += 1;
            self.ms += self.poll_ms;
            if self.asked.last() != Some(&holds) {
                self.asked.push(holds);
            }
            let slow = |index: usize| holds[index].map_or(0.0, |duty| 1.0 - f32::from(duty) / 100.0);
            let rise = |rises: &[f32; CHANNEL_COUNT]| (0..CHANNEL_COUNT).map(|index| rises[index] * slow(index)).sum::<f32>();
            let share = 1.0 - (-(self.poll_ms as f32) / 1000.0 / LAG_S).exp();
            self.now.0 += (self.base.0 + rise(&self.cpu_rise) - self.now.0) * share;
            self.now.1 += (self.base.1.unwrap_or(0.0) + rise(&self.gpu_rise) - self.now.1) * share;
            let noise = ((self.tick * 7 % 5) as f32 - 2.0) / 2.0 * self.noise;
            let mut block = StatusBlock {
                state: EngineState::Running as u32, tick: self.tick, unix_ms: self.ms, cpu_package: self.now.0 + noise,
                gpu_core: if self.base.1.is_some() { self.now.1 } else { f32::NAN }, ..StatusBlock::default()
            };
            for (channel, duty) in block.channels.iter_mut().zip(holds) {
                let Some(duty) = duty else { continue };
                (channel.identify, channel.controlled, channel.applied_duty) = (HELD, 1, f32::from(duty));
                (channel.rpm, channel.rpm_valid) = (300 + 12 * u16::from(duty), 1);
            }
            block
        }
    }

    fn group(name: &str, headers: &[u8], steps: &[u8]) -> Group {
        Group { name: name.into(), headers: headers.to_vec(), steps: steps.to_vec() }
    }

    fn plan(limit_c: f32) -> Plan {
        Plan { load: "CPU load".into(), groups: vec![group("CPU", &[0], &[80, 50]), group("Case", &[2, 4], &[70, 40])], steady: vec![], limit_c,
            origin: RunOrigin::from(&StatusBlock::default()) }
    }

    /// Runs to the end. `change` may alter each block before the run sees it.
    fn drive(sim: &mut Sim, run: &mut Run, mut change: impl FnMut(u64, &mut StatusBlock)) -> Result<LoadMap, String> {
        for _ in 0..20_000 {
            let mut block = sim.step(run.holds());
            change(sim.tick, &mut block);
            let before = run.progress();
            let next = run.tick(&block);
            assert!(run.progress() >= before && run.progress() <= 1.0, "{before} then {}", run.progress());
            assert_eq!(run.tick(&block), next, "the same tick again");
            match next {
                Next::Hold(holds) => assert_eq!(holds, run.holds()),
                Next::Done(map) => {
                    assert_eq!((run.holds(), run.progress()), ([None; CHANNEL_COUNT], 1.0));
                    return Ok(map);
                }
                Next::Failed(why) => {
                    assert_eq!(run.holds(), [None; CHANNEL_COUNT]);
                    return Err(why);
                }
            }
        }
        panic!("the run never ended");
    }

    fn duties(map: &GroupMap) -> Vec<u8> {
        map.readings.iter().map(|reading| reading.duty).collect()
    }

    #[test]
    fn each_group_is_stepped_down_with_every_other_fan_at_full_speed() {
        for (poll_ms, noise) in [(500, 3.0), (1000, 3.0), (5000, 0.5)] {
            let mut sim = Sim { poll_ms, noise, ..Sim::new(60.0, Some(50.0)) };
            sim.cpu_rise[0] = 20.0;
            (sim.gpu_rise[2], sim.gpu_rise[4]) = (10.0, 10.0);
            sim.cpu_rise[5] = 0.8;
            let mut plan = plan(90.0);
            plan.groups.push(group("Top", &[5], &[65, 30]));
            let map = drive(&mut sim, &mut Run::new(plan).unwrap(), |_, _| {}).unwrap();

            let held = |cpu, case, top| {
                let mut holds = [None; CHANNEL_COUNT];
                (holds[0], holds[2], holds[4], holds[5]) = (Some(cpu), Some(case), Some(case), Some(top));
                holds
            };
            assert_eq!(sim.asked, [held(100, 100, 100), held(80, 100, 100), held(50, 100, 100), held(100, 100, 100),
                held(100, 70, 100), held(100, 40, 100), held(100, 100, 100), held(100, 100, 65), held(100, 100, 30)]);
            assert_eq!((map.load.as_str(), map.limit_c, map.unix_s), ("CPU load", 90.0, sim.ms / 1000));
            let near = |value: f32, truth: f32| assert!((value - truth).abs() < 1.0, "{poll_ms} ms: {value}, not {truth}");
            let [cpu, case, top] = &map.groups[..] else { panic!("{:?}", map.groups) };
            assert_eq!((duties(cpu), duties(case), duties(top)), (vec![100, 80, 50], vec![100, 70, 40], vec![100, 65, 30]));
            for (reading, truth) in cpu.readings.iter().zip([60.0, 64.0, 70.0]) {
                near(reading.cpu, truth);
                near(reading.gpu.unwrap(), 50.0);
            }
            for (reading, truth) in case.readings.iter().zip([50.0, 56.0, 62.0]) {
                near(reading.cpu, 60.0);
                near(reading.gpu.unwrap(), truth);
            }
            assert_eq!(case.readings[2].rpm, Some(780));
            assert!(map.groups.iter().all(|group| !group.limited));
            // More speed helps the CPU's fan and the case fans, and not the top one.
            let effect = |group: &GroupMap| group.effect().unwrap();
            near(effect(cpu).cpu_rise, 10.0);
            near(effect(case).gpu_rise.unwrap(), 12.0);
            assert_eq!((effect(cpu).knee, effect(case).knee, effect(top).knee), (100, 100, 30));
            for (position, reading) in map.groups.iter().flat_map(|group| group.readings.iter().enumerate()).collect::<Vec<_>>().into_iter().enumerate() {
                let (step, reading) = reading;
                let lead = if position == 0 { 120 } else if step == 0 { 60 } else { 0 };
                assert!((lead + 90..=lead + 185).contains(&reading.seconds), "{poll_ms} ms: {reading:?}");
            }
        }
    }

    #[test]
    fn a_step_at_the_limit_ends_its_group_and_a_hot_reference_is_still_a_reading() {
        // 88 °C at 80%, over the limit at 50%. The case fans change nothing.
        let mut sim = Sim::new(80.0, None);
        sim.cpu_rise[0] = 40.0;
        let map = drive(&mut sim, &mut Run::new(plan(90.0)).unwrap(), |_, _| {}).unwrap();
        assert_eq!((duties(&map.groups[0]), map.groups[0].limited), (vec![100, 80], true));
        assert_eq!((duties(&map.groups[1]), map.groups[1].limited), (vec![100, 70, 40], false));

        // Over it at the first step already: only the reference is left, which has no effect.
        let mut sim = Sim::new(86.0, None);
        sim.cpu_rise[0] = 40.0;
        let map = drive(&mut sim, &mut Run::new(plan(90.0)).unwrap(), |_, _| {}).unwrap();
        assert_eq!((duties(&map.groups[0]), map.groups[0].limited, map.groups[0].effect()), (vec![100], true, None));
        assert_eq!(duties(&map.groups[1]), [100, 70, 40]);

        // Some CPUs run past the limit with every fan at full speed. That is no failure.
        let mut sim = Sim::new(96.0, Some(60.0));
        let map = drive(&mut sim, &mut Run::new(plan(90.0)).unwrap(), |_, _| {}).unwrap();
        for group in &map.groups {
            assert_eq!((duties(group), group.limited), (vec![100], true));
            assert!((group.readings[0].cpu - 96.0).abs() < 1.0);
        }
        assert!(sim.asked.iter().flatten().flatten().all(|duty| *duty == 100));

        // The GPU counts too, and one spike does not.
        let mut sim = Sim::new(60.0, Some(80.0));
        sim.gpu_rise[2] = 30.0;
        let map = drive(&mut sim, &mut Run::new(plan(90.0)).unwrap(), |_, _| {}).unwrap();
        assert_eq!((duties(&map.groups[1]), map.groups[1].limited), (vec![100, 70], true));
        let mut sim = Sim::new(60.0, None);
        let map = drive(&mut sim, &mut Run::new(plan(90.0)).unwrap(), |tick, block| {
            if tick == 260 { block.cpu_package = 99.0; }
        }).unwrap();
        assert!(map.groups.iter().all(|group| !group.limited && group.readings.len() == 3));
    }

    #[test]
    fn a_run_fails_with_the_reason_and_keeps_the_groups_it_finished() {
        let start = || (Sim::new(60.0, Some(50.0)), Run::new(plan(90.0)).unwrap());
        let (mut sim, mut run) = start();
        let why = drive(&mut sim, &mut run, |_, block| {
            block.state = EngineState::Paused as u32;
            for channel in &mut block.channels { channel.identify = 0; }
        }).unwrap_err();
        assert_eq!(why, "Mapping CPU load stopped: the engine is not controlling the fans, so there is nothing to hold.");
        assert_eq!((sim.tick, run.partial()), (13, None));

        // One hold ends while the second group is tested: the first group's map is still there.
        let (mut sim, mut run) = start();
        let mut second = 0;
        let why = drive(&mut sim, &mut run, |_, block| {
            second += u32::from(block.channels[2].applied_duty == 70.0);
            if second > 10 {
                block.channels[4].identify = 0;
                block.set_message("Holds ended: a temperature reached 100 °C.");
            }
        }).unwrap_err();
        assert_eq!(why, "Mapping CPU load stopped: the engine ended the hold. Holds ended: a temperature reached 100 °C.");
        let partial = run.partial().unwrap();
        assert_eq!(partial.groups.iter().map(|group| group.name.as_str()).collect::<Vec<_>>(), ["CPU"]);

        let (mut sim, mut run) = start();
        let why = drive(&mut sim, &mut run, |tick, block| if tick >= 50 { block.cpu_package = f32::NAN }).unwrap_err();
        assert_eq!((why.as_str(), sim.tick), ("Mapping CPU load stopped: the CPU temperature reading is missing.", 58));
        let (mut sim, mut run) = start();
        let why = drive(&mut sim, &mut run, |tick, block| if tick >= 300 { block.gpu_core = f32::NAN }).unwrap_err();
        assert_eq!(why, "Mapping CPU load stopped: the GPU temperature reading is missing.");
        // A short gap is bridged, and a machine without a GPU reading is mapped without one.
        let (mut sim, mut run) = start();
        assert!(drive(&mut sim, &mut run, |tick, block| if (50..55).contains(&tick) { block.cpu_package = f32::NAN }).is_ok());
        let mut sim = Sim::new(60.0, None);
        let map = drive(&mut sim, &mut Run::new(plan(90.0)).unwrap(), |_, _| {}).unwrap();
        assert!(map.groups.iter().flat_map(|group| &group.readings).all(|reading| reading.gpu.is_none()));
        assert_eq!((map.groups[0].effect().unwrap().gpu_rise, map.groups[0].gpu_at(80)), (None, None));
    }

    #[test]
    fn identify_starts_a_step_again_and_too_many_of_them_end_the_run() {
        let undisturbed = {
            let mut sim = Sim::new(60.0, None);
            drive(&mut sim, &mut Run::new(plan(90.0)).unwrap(), |_, _| {}).unwrap();
            sim.tick
        };
        let identify = |block: &mut StatusBlock| block.channels[0].identify = HELD | 4;
        let mut sim = Sim::new(60.0, None);
        let map = drive(&mut sim, &mut Run::new(plan(90.0)).unwrap(), |tick, block| if (100..105).contains(&tick) { identify(block) }).unwrap();
        assert_eq!(map.groups.len(), 2);
        assert!(sim.tick >= undisturbed + 90, "{} after {undisturbed}", sim.tick);
        let mut sim = Sim::new(60.0, None);
        let why = drive(&mut sim, &mut Run::new(plan(90.0)).unwrap(), |tick, block| if tick >= 20 && tick % 20 < 3 { identify(block) }).unwrap_err();
        assert_eq!((why.as_str(), sim.tick), ("Mapping CPU load stopped: Identify is running on CPU. Try again when it is over.", 80));
    }

    #[test]
    fn a_changed_wall_clock_cuts_no_step_short() {
        for jump in [3_600_000_i64, -3_600_000] {
            let mut sim = Sim::new(60.0, None);
            let mut first = 0;
            let map = drive(&mut sim, &mut Run::new(plan(90.0)).unwrap(), |tick, block| {
                if tick >= 30 { block.unix_ms = block.unix_ms.checked_add_signed(jump).unwrap(); }
                if block.channels[0].applied_duty == 100.0 && first == tick - 1 { first = tick; }
            }).unwrap();
            assert_eq!(map.groups.iter().map(duties).collect::<Vec<_>>(), [vec![100, 80, 50], vec![100, 70, 40]]);
            assert!(first >= 195, "{jump}: the first step took {first} s");
        }
    }

    #[test]
    fn a_fan_with_nothing_to_test_stays_at_full_speed_for_the_whole_run() {
        let mut sim = Sim::new(60.0, None);
        let map = drive(&mut sim, &mut Run::new(Plan { steady: vec![5], ..plan(90.0) }).unwrap(), |_, _| {}).unwrap();
        assert!(sim.asked.iter().all(|holds| holds[5] == Some(100)), "{:?}", sim.asked);
        assert_eq!(map.groups.len(), 2, "it is no group of the map");
        // The run needs its hold as much as the others.
        let mut sim = Sim::new(60.0, None);
        let why = drive(&mut sim, &mut Run::new(Plan { steady: vec![5], ..plan(90.0) }).unwrap(), |tick, block| {
            if tick >= 30 { block.channels[5].identify = 0; }
        }).unwrap_err();
        assert_eq!(why, "Mapping CPU load stopped: the engine ended the hold.");
    }

    #[test]
    fn a_run_ends_when_the_engine_or_its_configuration_changes() {
        let ends = |change: fn(&mut StatusBlock)| {
            let mut run = Run::new(plan(90.0)).unwrap();
            drive(&mut Sim::new(60.0, None), &mut run, |tick, block| if tick >= 500 { change(block) }).map_err(|why| (why, run.partial().map(|map| map.groups.len()))).unwrap_err()
        };
        assert_eq!(ends(|block| block.config_revision = 9), ("Mapping CPU load stopped: the engine took a changed configuration.".into(), Some(1)));
        assert_eq!(ends(|block| block.pid = 9).0, "Mapping CPU load stopped: the engine was restarted.");
    }

    #[test]
    fn a_plan_that_cannot_run_is_refused() {
        let refused = |change: fn(&mut Plan)| {
            let mut plan = plan(90.0);
            change(&mut plan);
            Run::new(plan).unwrap_err()
        };
        assert!(refused(|plan| plan.groups.clear()).contains("no group"));
        assert!(refused(|plan| plan.limit_c = f32::NAN).contains("not a number"));
        assert!(refused(|plan| plan.groups[0].headers.clear()).contains("no fan"));
        assert!(refused(|plan| plan.groups[0].headers = vec![CHANNEL_COUNT as u8]).contains("does not exist"));
        assert!(refused(|plan| plan.groups[1].headers = vec![0]).contains("twice"));
        assert!(refused(|plan| plan.steady = vec![4]).contains("twice"));
        assert!(refused(|plan| plan.steady = vec![5, 5]).contains("twice"));
        assert!(refused(|plan| plan.steady = vec![CHANNEL_COUNT as u8]).contains("does not exist"));
        assert!(refused(|plan| plan.groups[0].steps.clear()).contains("no duty"));
        assert!(refused(|plan| plan.groups[0].steps = vec![100, 50]).contains("not below 100%"));
        assert!(refused(|plan| plan.groups[0].steps = vec![50, 80]).contains("falling order"));
        assert!(refused(|plan| plan.groups[0].steps = vec![50, 50]).contains("falling order"));
    }

    fn fan(index: u8, min_duty: u8) -> Fan {
        Fan {
            index, header: BOARD.headers[usize::from(index)].name.into(), max_rpm: 1500, min_duty, min_rpm: 600, stopped_at: Some(min_duty - 1),
            start_duty: Some(min_duty), start_ms: 2_000, table: vec![(100, 1500), (min_duty, 600)], unix_s: 0,
        }
    }

    fn controlled(config: &Config) -> StatusBlock {
        let mut block = StatusBlock::default();
        for channel in &config.channels {
            block.channels[usize::from(channel.index)].controlled = u8::from(config.profile_for(channel).is_some());
        }
        block
    }

    #[test]
    fn a_map_rejects_a_change_since_planning_on_its_first_tick() {
        let config = Config::example();
        let original = StatusBlock { pid: 42, config_revision: 7, ..controlled(&config) };
        for (block, why) in [
            (StatusBlock { pid: 43, ..original }, "the engine was restarted."),
            (StatusBlock { config_revision: 8, ..original }, "the engine took a changed configuration."),
        ] {
            let plan = Plan::for_config("CPU load", BOARD, &config, &Calibrations::new(BOARD), &original, 90.0).unwrap();
            let mut run = Run::new(plan).unwrap();
            assert_eq!(run.tick(&block), Next::Failed(format!("Mapping CPU load stopped: {why}")));
            assert_eq!(run.holds(), [None; CHANNEL_COUNT]);
        }
    }

    #[test]
    fn a_plan_follows_the_configuration_the_floors_and_the_measurements() {
        let mut config = Config::example();
        let mut calibrations = Calibrations::new(BOARD);
        let of = |config: &Config, calibrations: &Calibrations| Plan::for_config("CPU load", BOARD, config, calibrations, &controlled(config), 90.0);
        let plan = of(&config, &calibrations).unwrap();
        assert_eq!(plan.groups.iter().map(|group| group.headers.clone()).collect::<Vec<_>>(), [vec![0], vec![1], vec![2], vec![3], vec![4]]);
        assert_eq!(plan.groups[0].name, config.channels[0].name);
        assert_eq!(plan.groups[0].steps, [85, 65, 50, 30], "not measured: a cautious floor");
        assert_eq!(plan.groups[1].steps, [90, 75, 65, 50], "a pump keeps its minimum");
        assert!(Run::new(plan).is_ok());

        // A fan group is stepped as one, down to the highest of its fans' floors.
        config.fan_layout.push(FanGroup { name: Some("Chassis".into()), members: vec![2, 3], profile: Some("Case".into()), color: None });
        for channel in &mut config.channels[2..=3] {
            channel.profile = None;
        }
        calibrations.set(fan(2, 45));
        calibrations.set(fan(3, 20));
        calibrations.set(fan(1, 20));
        // A fan that only turns at full speed has nothing to test.
        calibrations.set(fan(4, 100));
        let plan = of(&config, &calibrations).unwrap();
        assert_eq!(plan.groups[1].steps, [90, 75, 65, 50]);
        assert_eq!(plan.groups[2], group("Chassis", &[2, 3], &[85, 75, 60, 45]));
        assert_eq!((plan.groups.len(), &plan.steady), (3, &vec![4]));
        for index in 0..4 {
            calibrations.set(fan(index, 100));
        }
        assert!(of(&config, &calibrations).unwrap_err().contains("below full speed"));
        let none = Plan::for_config("CPU load", BOARD, &config, &calibrations, &StatusBlock::default(), 90.0);
        assert!(none.unwrap_err().contains("controls no fan"));

        // A dual-purpose header counts as a pump until the configuration says case fan.
        let board = crate::board::lookup("Gigabyte Technology Co., Ltd.", "B650 GAMING X AX V2").unwrap();
        let mut config = Config::generic_for(board);
        let mut block = StatusBlock::default();
        block.channels[3].controlled = 1;
        for (case_fan, lowest) in [(false, 50), (true, 30)] {
            config.channels[3].case_fan = case_fan;
            let plan = Plan::for_config("CPU load", board, &config, &Calibrations::new(board), &block, 90.0).unwrap();
            assert_eq!(plan.groups[0].steps.last(), Some(&lowest));
        }
    }

    #[test]
    fn steps_fall_evenly_to_the_floor() {
        for floor in 0..=100 {
            let steps = steps_to(floor);
            assert_eq!(steps.last().copied(), (floor < 100).then_some(floor));
            assert!(steps.len() <= usize::from(STEPS) && steps.iter().all(|duty| (floor..REFERENCE).contains(duty)), "{floor}: {steps:?}");
            assert!(steps.windows(2).all(|pair| pair[0] > pair[1]), "{floor}: {steps:?}");
        }
    }

    fn reading(duty: u8, cpu: f32, gpu: Option<f32>) -> Reading {
        Reading { duty, cpu, gpu, rpm: Some(900), settled: true, seconds: 90 }
    }

    fn mapped(name: &str, headers: &[u8], readings: Vec<Reading>) -> GroupMap {
        GroupMap { name: name.into(), headers: headers.to_vec(), readings, limited: false }
    }

    #[test]
    fn temperatures_between_readings_are_interpolated() {
        let map = mapped("Case", &[2], vec![reading(100, 60.0, Some(50.0)), reading(60, 60.5, Some(50.8)), reading(40, 66.5, None)]);
        assert_eq!((map.cpu_at(100), map.cpu_at(255), map.cpu_at(80)), (Some(60.0), Some(60.0), Some(60.25)));
        assert_eq!((map.cpu_at(50), map.cpu_at(40), map.cpu_at(39)), (Some(63.5), Some(66.5), None));
        assert_eq!((map.gpu_at(60), map.gpu_at(50), map.gpu_at(40)), (Some(50.8), None, None));
        let effect = map.effect().unwrap();
        assert_eq!((effect.cpu_rise, effect.gpu_rise, effect.knee), (6.5, None, 60));
        // Settling cooler than the reference is no reason for more speed.
        let cooler = mapped("Case", &[2], vec![reading(100, 60.0, None), reading(50, 57.0, None)]);
        assert_eq!(cooler.effect().unwrap().knee, 50);
        assert_eq!(mapped("Case", &[2], vec![]).effect(), None);
        // A load that dipped at the last step does not make the speeds above it useless.
        let dipped = mapped("CPU", &[0], vec![reading(100, 70.0, None), reading(75, 70.6, None), reading(50, 78.0, None), reading(25, 70.8, None)]);
        assert_eq!(dipped.effect().unwrap().knee, 75);
    }

    #[test]
    fn maps_are_stored_per_board_and_groups_that_do_not_fit_are_left_out() {
        let dir = std::env::temp_dir().join(format!("mdfan-cooling-map-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(Maps::load(&dir, BOARD).unwrap(), Maps::new(BOARD));
        let good = || vec![reading(100, 60.0, None), reading(50, 65.0, Some(40.0))];
        let load = |name: &str, groups: Vec<GroupMap>| LoadMap { load: name.into(), unix_s: 5, limit_c: 90.0, groups };
        let mut maps = Maps::new(BOARD);
        maps.set(load("Rust build", vec![mapped("CPU", &[0], good())]));
        maps.set(load("CPU load", vec![mapped("Pump", &[1], good())]));
        maps.set(LoadMap { unix_s: 9, ..load("Rust build", vec![mapped("CPU", &[0], good())]) });
        maps.save(&dir).unwrap();
        let stored = Maps::load(&dir, BOARD).unwrap();
        assert_eq!(stored, maps);
        assert_eq!(stored.loads().iter().map(|map| map.load.as_str()).collect::<Vec<_>>(), ["CPU load", "Rust build"]);
        assert_eq!(stored.get("Rust build").map(|map| map.unix_s), Some(9));
        let other = crate::board::lookup("Gigabyte Technology Co., Ltd.", "B650 GAMING X AX V2").unwrap();
        assert_eq!(Maps::load(&dir, other).unwrap().loads(), []);
        // Another program stores a map meanwhile: neither is lost.
        std::thread::scope(|scope| for name in ["One", "Two"] {
            let (dir, map) = (&dir, load(name, vec![mapped("CPU", &[0], good())]));
            scope.spawn(move || Maps::update(dir, BOARD, |maps| maps.set(map)).unwrap());
        });
        assert_eq!(Maps::load(&dir, BOARD).unwrap().loads().len(), 4);
        maps.remove("CPU load");
        assert!(maps.get("CPU load").is_none());

        maps.set(load("Mixed", vec![
            mapped("CPU", &[0], good()),
            mapped("CPU and top", &[4, 0], good()),
            mapped("Top", &[4], good()),
            mapped("Nowhere", &[99], good()),
            mapped("Slow pump", &[1], vec![reading(100, 60.0, None), reading(40, 65.0, None)]),
            mapped("No reference", &[2], vec![reading(80, 60.0, None)]),
            mapped("Out of order", &[3], vec![reading(100, 60.0, None), reading(40, 65.0, None), reading(60, 62.0, None)]),
            mapped("Empty", &[4], vec![]),
            mapped("Nobody", &[], good()),
        ]));
        maps.set(load("Nothing left", vec![mapped("Empty", &[4], vec![])]));
        maps.save(&dir).unwrap();
        let stored = Maps::load(&dir, BOARD).unwrap();
        assert_eq!(stored.loads().iter().map(|map| map.load.as_str()).collect::<Vec<_>>(), ["Mixed", "Rust build"]);
        assert_eq!(stored.get("Mixed").unwrap().groups, [mapped("CPU", &[0], good()), mapped("Top", &[4], good())]);

        // A map too large to read back is refused and leaves the stored file alone.
        maps.set(load(&"x".repeat(MAX_BYTES as usize), vec![mapped("CPU", &[0], good())]));
        assert_eq!(maps.save(&dir).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(Maps::load(&dir, BOARD).unwrap(), stored);
        std::fs::write(dir.join(FILE), "not json").unwrap();
        assert_eq!(Maps::load(&dir, BOARD).unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert!(Maps::update(&dir, BOARD, |maps| maps.set(load("CPU load", vec![mapped("CPU", &[0], good())]))).is_err());
        assert_eq!(std::fs::read_to_string(dir.join(FILE)).unwrap(), "not json", "left for the user to look at");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
