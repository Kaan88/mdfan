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
use crate::hold;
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
/// The most time one tick counts for. The status carries the wall clock, which can be set.
const TICK_MAX_MS: u64 = 15_000;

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
    /// A group's steps end when the CPU or the GPU reaches this, in °C.
    pub limit_c: f32,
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
        let groups: Vec<Group> = found
            .into_iter()
            .map(|(_, group, floor)| Group { steps: steps_to(floor), ..group })
            .filter(|group| !group.steps.is_empty())
            .collect();
        if groups.is_empty() {
            return Err("No controlled fan keeps turning below full speed, so there is nothing to map.".into());
        }
        Ok(Self { load: load.to_string(), groups, limit_c })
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
    /// The lowest tested duty at which both temperatures stayed within [`TOLERANCE_C`] of the
    /// reference: more speed than this did not help under this load.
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
            knee: tested.iter().rev().find(unchanged).unwrap_or(reference).duty,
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
    /// The engine tick last seen and its wall clock.
    tick: Option<u64>,
    unix_ms: Option<u64>,
    /// The run's own clock, which follows the wall clock but never jumps.
    clock_ms: u64,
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
        Ok(Self {
            plan,
            group: 0,
            step: 0,
            tick: None,
            unix_ms: None,
            clock_ms: 0,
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
            (None, Some(applied)) if self.clock_ms - applied < self.lead_ms() => {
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
            (self.clock_ms - applied) as f32 / (self.lead_ms() + STEP_MAX_MS) as f32
        });
        let behind = (steps(&self.plan.groups[..self.group]) + self.step) as f32;
        (behind + part.min(1.0)) / steps(&self.plan.groups) as f32
    }

    /// One engine tick. A block of a tick already seen changes nothing.
    pub fn tick(&mut self, block: &StatusBlock) -> Next {
        if let Some(over) = &self.over {
            return over.clone();
        }
        if self.tick == Some(block.tick) {
            return Next::Hold(self.holds());
        }
        self.tick = Some(block.tick);
        let passed = self.unix_ms.map_or(0, |last| block.unix_ms.saturating_sub(last));
        self.unix_ms = Some(block.unix_ms);
        self.clock_ms += passed.min(TICK_MAX_MS);
        let over = match self.advance(block) {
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
        let now = self.clock_ms;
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
        let recent = self.samples.iter().filter(|sample| self.clock_ms - sample.ms < LIMIT_MS).count().max(LIMIT_SAMPLES);
        let limit = self.plan.limit_c;
        // Without a GPU reading its value is NaN, which is never at the limit.
        let hot = self.samples.iter().rev().take(recent).filter(|sample| sample.cpu >= limit || sample.gpu >= limit).count();
        hot * 2 > recent
    }

    /// Whether the temperatures have stopped changing: the last window's mean is that of the
    /// window before it.
    fn still(&self) -> bool {
        let (before, last): (Vec<Sample>, Vec<Sample>) =
            self.samples.iter().copied().partition(|sample| self.clock_ms - sample.ms >= WINDOW_MS);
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
            unix_s: self.unix_ms.unwrap_or(0) / 1000,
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
                group.valid(board)
                    && group.headers.iter().all(|header| {
                        seen.get_mut(usize::from(*header)).is_some_and(|seen| !std::mem::replace(seen, true))
                    })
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

    pub fn save(&self, root: &Path) -> io::Result<()> {
        let bytes = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        // A larger file would be refused by every later load, with all its maps.
        if bytes.len() as u64 > MAX_BYTES {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "there are too many cooling maps to store; remove one first"));
        }
        std::fs::create_dir_all(root)?;
        crate::configurations::write_atomic(&root.join(FILE), &bytes)
    }
}
