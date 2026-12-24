//! The generator: Silent, Balanced and Cool configurations built from what was measured,
//! the fans' calibration ([`calibration`](crate::calibration)) and the cooling map
//! ([`cooling_map`](crate::cooling_map)), without an AI.
//!
//! Pure. Every configuration it returns is valid for the board.
//!
//! How a configuration comes about:
//!
//! 1. The rises in the map say which temperatures a group of fans lowers. That is its input.
//! 2. Under each load, each style chooses a duty per group between the lowest tested one and
//!    the knee. The rises of the groups are added up to predict the temperatures.
//! 3. The duty and the temperature chosen for each load are one point of the group's curve.
//!    The curve starts at an idle duty and ends at full duty at a high temperature.
//! 4. The prediction is where the finished curves and the map agree.

use std::collections::BTreeSet;

use crate::board::{BoardDescription, HeaderRole};
use crate::calibration::{Calibrations, Fan};
use crate::config::{
    BUILTIN_SOURCES, Channel, Config, Curve, CustomSensor, Function, FunctionKind, MAX_NAME_LEN, MixFunction, Profile, SOURCE_CPU_PACKAGE,
    SOURCE_GPU_CORE, SensorKind,
};
use crate::cooling_map::{DEFAULT_LIMIT_C, GroupMap, Maps, REFERENCE, TOLERANCE_C};

/// What a generated configuration favors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Style {
    /// The lowest fan speeds that keep temperatures under the limit.
    Silent,
    Balanced,
    /// The lowest temperatures the fans can reach, without speed that does not help.
    Cool,
}

impl Style {
    pub const ALL: [Style; 3] = [Style::Silent, Style::Balanced, Style::Cool];

    /// "Silent", "Balanced" or "Cool": the configuration's suggested name.
    pub fn name(self) -> &'static str {
        match self {
            Style::Silent => "Silent",
            Style::Balanced => "Balanced",
            Style::Cool => "Cool",
        }
    }

    fn aim(self) -> &'static Aim {
        match self {
            Style::Silent => &SILENT,
            Style::Balanced => &BALANCED,
            Style::Cool => &COOL,
        }
    }
}

/// What the map predicts for a generated configuration under one measured load.
#[derive(Debug, Clone, PartialEq)]
pub struct Expected {
    pub load: String,
    /// Where the CPU and the GPU are expected to settle, in °C.
    pub cpu: f32,
    pub gpu: Option<f32>,
    /// The mean duty of the mapped fans there, in percent.
    pub duty: f32,
}

/// One generated configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct Preset {
    pub style: Style,
    /// The whole configuration: the input's, with new profiles for the fans the map covers.
    pub config: Config,
    /// What was decided for each group of fans and why, one line each, for the user to read.
    pub notes: Vec<String>,
    /// One entry per measured load.
    pub expected: Vec<Expected>,
}

/// A rise from here on matters by itself, in °C.
const CLEAR_RISE_C: f32 = 3.0;
/// A smaller rise matters above this, if it is at least a third of the group's other one.
/// Settled readings differ by up to [`TOLERANCE_C`] without a cause.
const SMALL_RISE_C: f32 = 1.5;
/// A load says whether a group cools the CPU or the GPU only when it heats it at least this
/// far with every fan at the reference, in °C.
const WARM_CPU_C: f32 = 65.0;
const WARM_GPU_C: f32 = 55.0;
/// Silent stays this far below the limit of the map, in °C.
const LIMIT_MARGIN_C: f32 = 5.0;
/// Under a load too hot for Silent's target, what it allows above the fans' best, in °C.
const SILENT_SLACK_C: f32 = 4.0;
/// Balanced allows this share of the rise from Cool to Silent. The first speed above the
/// lowest helps most, so a third of the rise is well below the knee and close to its result.
const BALANCED_SHARE: f32 = 1.0 / 3.0;
/// The lowest duty of a fan that was not calibrated, and of such a pump: those of the
/// built-in default configuration.
const UNKNOWN_FAN_DUTY: u8 = 30;
const UNKNOWN_PUMP_DUTY: u8 = 60;
/// A CPU fan turns at least this fast, also one that still turns at 0%.
const CPU_FAN_DUTY: u8 = 20;
/// Where a fan that stops at idle starts again, in °C, unless a measured load is close.
const START_C: f32 = 50.0;
/// Not stopped at all when it would have to start below this: an idle PC gets there.
const LOWEST_START_C: f32 = 42.0;
/// As long as the calibration gives a duty to start a fan.
const START_MS: u32 = 6_000;
/// Temperatures of a curve that are closer than this become one point, in °C.
const MERGE_C: f32 = 3.0;
/// A curve takes at least this long from its last measured point to full duty, in °C.
const RAMP_C: f32 = 5.0;
/// Curves reach full duty by here, just below the engine's own 100 °C.
const LAST_C: f32 = 98.0;
/// A load the fans cannot hold gets full duty from this far below its temperature, in °C, so
/// that ordinary swings stay at full duty.
const HOT_MARGIN_C: f32 = 2.0;
/// Time windows of the averages case fans follow, in seconds, as in the example configuration.
const CPU_WINDOW_S: u16 = 20;
const GPU_WINDOW_S: u16 = 10;

/// What a style asks for beyond the measurements.
struct Aim {
    /// No speed is added for a CPU or a GPU at or below these, in °C.
    cpu_c: f32,
    gpu_c: f32,
    /// Fans may stay at their idle duty up to here, in °C.
    quiet_c: f32,
    /// The duty at idle where neither the fan nor a measured load says otherwise.
    idle_duty: u8,
    /// Where a curve is at full duty, in °C, following the CPU, the GPU or the hotter of both.
    full_c: [f32; 3],
}

const SILENT: Aim = Aim { cpu_c: 82.0, gpu_c: 78.0, quiet_c: 55.0, idle_duty: 0, full_c: [95.0, 88.0, 92.0] };
const BALANCED: Aim = Aim { cpu_c: 60.0, gpu_c: 60.0, quiet_c: 50.0, idle_duty: 20, full_c: [92.0, 85.0, 89.0] };
const COOL: Aim = Aim { cpu_c: 50.0, gpu_c: 50.0, quiet_c: 40.0, idle_duty: 30, full_c: [88.0, 82.0, 86.0] };

/// The temperature a group's curve reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Input {
    Cpu,
    Gpu,
    /// The hotter of the two.
    Both,
}

impl Input {
    fn new(cpu: bool, gpu: bool) -> Self {
        match (cpu, gpu) {
            (true, true) => Input::Both,
            (false, true) => Input::Gpu,
            _ => Input::Cpu,
        }
    }

    /// `None` when it reads a GPU that was not there.
    fn read(self, cpu: f32, gpu: Option<f32>) -> Option<f32> {
        match self {
            Input::Cpu => Some(cpu),
            Input::Gpu => gpu,
            Input::Both => Some(gpu.map_or(cpu, |gpu| gpu.max(cpu))),
        }
    }

    fn full_c(self, aim: &Aim) -> f32 {
        aim.full_c[match self {
            Input::Cpu => 0,
            Input::Gpu => 1,
            Input::Both => 2,
        }]
    }

    fn words(self) -> &'static str {
        match self {
            Input::Cpu => "the CPU temperature",
            Input::Gpu => "the GPU temperature",
            Input::Both => "the hotter of the CPU and the GPU",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Role {
    Case,
    Cpu,
    Pump,
}

/// What a group's readings under one load say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Finding {
    /// Lower duties were read.
    Measured,
    /// Too hot for any lower duty, even at the reference.
    Hot,
    /// Only the reference was read, for no known reason.
    Unknown,
}

/// One group's answer to one load, as rises over its own reference at every whole duty. Below
/// the lowest tested duty the rise stays what it was there: a lower bound, not a guess.
struct Answer {
    finding: Finding,
    reference_cpu: f32,
    reference_gpu: Option<f32>,
    cpu: Vec<f32>,
    gpu: Vec<f32>,
    lowest: u8,
    knee: u8,
}

/// The value of a table of whole duties at any duty.
fn at(table: &[f32], duty: f32) -> f32 {
    let duty = duty.clamp(0.0, 100.0);
    let below = duty.floor() as usize;
    let above = (below + 1).min(table.len() - 1);
    table[below] + (table[above] - table[below]) * (duty - below as f32)
}

impl Answer {
    /// `None` for readings without a usable reference.
    fn new(map: &GroupMap) -> Option<Self> {
        let finite = |value: Option<f32>| value.filter(|value| value.is_finite());
        let first = map.readings.first()?;
        let reference_cpu = finite(map.cpu_at(REFERENCE)).or(finite(Some(first.cpu)))?;
        let reference_gpu = finite(map.gpu_at(REFERENCE)).or(finite(first.gpu));
        let lowest = map.readings.iter().filter(|reading| reading.cpu.is_finite()).map(|reading| reading.duty).min()?.min(REFERENCE);
        let rises = |reference: Option<f32>, read: &dyn Fn(u8) -> Option<f32>| {
            let mut table = vec![0.0_f32; usize::from(REFERENCE) + 1];
            let mut rise = 0.0;
            for duty in (0..REFERENCE).rev() {
                if duty >= lowest
                    && let (Some(value), Some(reference)) = (finite(read(duty)), reference)
                {
                    rise = (value - reference).max(0.0);
                }
                table[usize::from(duty)] = rise;
            }
            table
        };
        let effect = map.effect().filter(|_| lowest < REFERENCE);
        let finding = match effect {
            Some(_) => Finding::Measured,
            None if map.limited => Finding::Hot,
            None => Finding::Unknown,
        };
        Some(Self {
            finding,
            reference_cpu,
            reference_gpu,
            cpu: rises(Some(reference_cpu), &|duty| map.cpu_at(duty)),
            gpu: rises(reference_gpu, &|duty| map.gpu_at(duty)),
            lowest: if effect.is_some() { lowest } else { REFERENCE },
            knee: effect.map_or(REFERENCE, |effect| effect.knee.clamp(lowest, REFERENCE)),
        })
    }

    fn cpu_rise(&self) -> f32 {
        self.cpu[usize::from(self.lowest)]
    }

    fn gpu_rise(&self) -> f32 {
        self.gpu[usize::from(self.lowest)]
    }
}

/// One measured load.
struct Load<'a> {
    name: &'a str,
    /// The temperatures with every fan at the reference: the mean of the groups' references.
    cpu: f32,
    gpu: Option<f32>,
    limit_c: f32,
    /// It covers fans that keep their profile, so their part is not predicted.
    partial: bool,
}

/// A group of fans that gets one new profile.
struct Unit {
    name: String,
    headers: Vec<u8>,
    role: Role,
    input: Input,
    /// No fan of it goes below this while it turns.
    floor: u8,
    calibrated: bool,
    /// Every fan of it may stop at idle.
    may_stop: bool,
    /// It could stop, but a minimum duty the user set keeps it turning.
    held_by_minimum: bool,
    /// It lowers a temperature under some load.
    useful: bool,
    /// The input that no load tested, if it is followed for that reason.
    untested: Option<&'static str>,
    /// Per load. `None` where the load has no reading of it.
    answers: Vec<Option<Answer>>,
}

/// The lowest duty for one fan while it turns: the board's and the user's minimum, and the
/// lowest duty it was seen turning at.
fn floor(role: Role, minimum: u8, channel: &Channel, fan: Option<&Fan>) -> u8 {
    let known = match (fan, role) {
        (Some(fan), Role::Cpu) => fan.min_duty.max(CPU_FAN_DUTY),
        (Some(fan), _) => fan.min_duty,
        (None, Role::Pump) => UNKNOWN_PUMP_DUTY,
        (None, _) => UNKNOWN_FAN_DUTY,
    };
    known.max(minimum).max(channel.min_duty).min(100)
}

fn can_stop(role: Role, fan: Option<&Fan>) -> bool {
    role == Role::Case && fan.is_some_and(|fan| fan.stops && fan.start_duty.is_some() && fan.min_duty > 0)
}

fn channel(config: &Config, index: u8) -> Option<&Channel> {
    config.channels.iter().find(|channel| channel.index == index)
}

fn role(board: &BoardDescription, config: &Config, index: u8) -> Option<(Role, u8)> {
    let header = board.headers.get(usize::from(index))?.configured(channel(config, index));
    let role = match header.role {
        HeaderRole::Cpu => Role::Cpu,
        HeaderRole::Pump | HeaderRole::FanOrPump => Role::Pump,
        HeaderRole::System => Role::Case,
    };
    Some((role, header.min_duty()))
}

/// Whether these headers can get one new profile without changing any other fan.
fn assignable(board: &BoardDescription, config: &Config, headers: &[u8]) -> bool {
    !headers.is_empty()
        && headers.iter().all(|&index| {
            usize::from(index) < board.headers.len()
                && channel(config, index).is_some_and(|channel| config.profile_for(channel).is_some())
                && config.fan_group(index).is_none_or(|group| group.members.iter().all(|member| headers.contains(member)))
        })
}

fn sorted(headers: &[u8]) -> Vec<u8> {
    headers.iter().copied().collect::<BTreeSet<_>>().into_iter().collect()
}

/// The name of the group in the configuration when it is one there, a fan group or one fan.
fn own_name(config: &Config, headers: &[u8]) -> Option<String> {
    let first = *headers.first()?;
    match config.fan_group(first) {
        Some(group) => (sorted(&group.members) == headers).then(|| group.name.clone()).flatten(),
        None => (headers.len() == 1).then(|| channel(config, first).map(|channel| channel.name.clone())).flatten(),
    }
}

/// The groups of the maps that can get a profile, and the names of those that cannot. Loads
/// may have been measured with other fan groups: the configuration's own come first, and no
/// fan is in two.
fn units(board: &BoardDescription, config: &Config, calibrations: &Calibrations, maps: &Maps) -> (Vec<Unit>, Vec<String>) {
    let mut found: Vec<(Vec<u8>, &str)> = Vec::new();
    for group in maps.loads().iter().flat_map(|map| &map.groups) {
        let headers = sorted(&group.headers);
        if !found.iter().any(|(other, _)| *other == headers) {
            found.push((headers, &group.name));
        }
    }
    let mut taken = BTreeSet::new();
    let mut kept = vec![false; found.len()];
    for own in [true, false] {
        for (place, (headers, _)) in found.iter().enumerate() {
            if own_name(config, headers).is_some() == own
                && assignable(board, config, headers)
                && headers.iter().all(|index| !taken.contains(index))
            {
                taken.extend(headers.iter().copied());
                kept[place] = true;
            }
        }
    }
    let mut units = Vec::new();
    let mut left = Vec::new();
    for ((headers, name), kept) in found.into_iter().zip(kept) {
        if !kept {
            left.push(name.to_string());
            continue;
        }
        let answers = maps.loads().iter().map(|map| {
            map.groups.iter().find(|group| sorted(&group.headers) == headers).and_then(Answer::new)
        });
        let mut unit = Unit {
            name: own_name(config, &headers).unwrap_or_else(|| name.to_string()),
            role: Role::Case,
            input: Input::Cpu,
            floor: 0,
            calibrated: true,
            may_stop: true,
            held_by_minimum: true,
            useful: false,
            untested: None,
            answers: answers.collect(),
            headers,
        };
        for &index in &unit.headers {
            let (Some(channel), Some((role, minimum))) = (channel(config, index), role(board, config, index)) else { continue };
            let fan = calibrations.fan(usize::from(index));
            let stops = can_stop(role, fan);
            unit.role = unit.role.max(role);
            unit.floor = unit.floor.max(floor(role, minimum, channel, fan));
            unit.calibrated &= fan.is_some();
            unit.may_stop &= stops && channel.min_duty == 0;
            unit.held_by_minimum &= stops;
        }
        unit.held_by_minimum &= !unit.may_stop;
        units.push(unit);
    }
    (units, left)
}

fn mean(values: impl Iterator<Item = f32>) -> Option<f32> {
    let (sum, count) = values.fold((0.0, 0), |(sum, count), value| (sum + value, count + 1));
    (count > 0).then(|| sum / count as f32)
}

/// The loads, in the order of the maps. `None` for one without a usable reading.
fn loads<'a>(maps: &'a Maps, units: &[Unit]) -> Vec<Option<Load<'a>>> {
    maps.loads().iter().enumerate().map(|(l, map)| {
        let covered = |group: &GroupMap| units.iter().any(|unit| unit.headers == sorted(&group.headers));
        let others: Vec<Answer> = map.groups.iter().filter(|group| !covered(group)).filter_map(Answer::new).collect();
        let answers = || units.iter().filter_map(|unit| unit.answers[l].as_ref());
        let cpu = mean(answers().map(|answer| answer.reference_cpu)).or_else(|| mean(others.iter().map(|answer| answer.reference_cpu)))?;
        let gpu = mean(answers().filter_map(|answer| answer.reference_gpu)).or_else(|| mean(others.iter().filter_map(|answer| answer.reference_gpu)));
        Some(Load {
            name: &map.load,
            cpu,
            gpu,
            limit_c: if map.limit_c.is_finite() { map.limit_c } else { DEFAULT_LIMIT_C },
            partial: map.groups.iter().any(|group| !covered(group)),
        })
    }).collect()
}

/// Which temperatures a too hot load was too hot for: at its limit, or else the hotter one.
fn hot_sources(load: &Load) -> (bool, bool) {
    let limit = load.limit_c - TOLERANCE_C;
    let gpu = load.gpu.unwrap_or(f32::NEG_INFINITY);
    match (load.cpu >= limit, gpu >= limit) {
        (false, false) => (load.cpu >= gpu, load.cpu < gpu),
        hot => hot,
    }
}

/// Decides what the unit follows. A CPU fan and a pump always follow the CPU. Case fans follow
/// what they were seen to cool, and also what no load has tested.
fn decide_input(unit: &mut Unit, loads: &[Option<Load>], has_gpu: bool) {
    let (mut cpu, mut gpu) = (0.0_f32, 0.0_f32);
    let (mut cpu_tested, mut gpu_tested) = (false, false);
    let (mut cpu_hot, mut gpu_hot) = (false, false);
    for (answer, load) in unit.answers.iter().zip(loads) {
        let (Some(answer), Some(load)) = (answer, load) else { continue };
        match answer.finding {
            Finding::Measured => {
                cpu = cpu.max(answer.cpu_rise());
                gpu = gpu.max(answer.gpu_rise());
                cpu_tested |= load.cpu >= WARM_CPU_C;
                gpu_tested |= load.gpu.is_some_and(|gpu| gpu >= WARM_GPU_C);
            }
            Finding::Hot => {
                let hot = hot_sources(load);
                cpu_hot |= hot.0;
                gpu_hot |= hot.1;
            }
            Finding::Unknown => {}
        }
    }
    let matters = |rise: f32, other: f32| rise >= CLEAR_RISE_C || (rise > SMALL_RISE_C && rise * 3.0 >= other);
    let (cools_cpu, cools_gpu) = (matters(cpu, gpu), matters(gpu, cpu));
    unit.useful = cools_cpu || cools_gpu;
    if unit.role == Role::Case {
        let cpu_untested = !cpu_tested && !cpu_hot && !cools_cpu;
        let gpu_untested = !gpu_tested && !gpu_hot && !cools_gpu && has_gpu;
        // Fans that cool neither still have to answer to whichever gets hot.
        let either = !unit.useful;
        unit.input = Input::new(
            cools_cpu || cpu_hot || cpu_untested || either,
            has_gpu && (cools_gpu || gpu_hot || gpu_untested || either),
        );
        unit.untested = match (cpu_untested, gpu_untested) {
            (false, true) => Some("GPU"),
            (true, false) if has_gpu => Some("CPU"),
            _ => None,
        };
    } else {
        unit.input = Input::new(true, has_gpu && (gpu >= CLEAR_RISE_C || gpu_hot));
    }
}

/// The temperatures under load `l` with each unit at its duty: every group's rise added to the
/// temperatures with all fans at the reference.
fn temperatures(units: &[Unit], load: &Load, l: usize, duty: impl Fn(usize) -> f32) -> (f32, Option<f32>) {
    let (mut cpu, mut gpu) = (0.0, 0.0);
    for (u, unit) in units.iter().enumerate() {
        if let Some(answer) = &unit.answers[l] {
            cpu += at(&answer.cpu, duty(u));
            gpu += at(&answer.gpu, duty(u));
        }
    }
    (load.cpu + cpu, load.gpu.map(|reference| reference + gpu))
}

/// Raises duties, never above `top`, until the temperatures are at the targets or no speed
/// helps any more. The noise of a fan grows faster than its speed, so each step goes where it
/// takes off the most for the cube of the duty: a few fans at medium speed before one at full.
fn raise(units: &[Unit], load: &Load, l: usize, duties: &mut [u8], top: &[u8], target: (f32, f32)) {
    let excess = |duties: &[u8]| {
        let (cpu, gpu) = temperatures(units, load, l, |u| f32::from(duties[u]));
        (cpu - target.0).max(0.0) + gpu.map_or(0.0, |gpu| (gpu - target.1).max(0.0))
    };
    let noise = |u: usize, duty: u8| units[u].headers.len() as f32 * (f32::from(duty) / 100.0).powi(3);
    loop {
        let now = excess(duties);
        if now <= 0.05 {
            return;
        }
        let mut best: Option<(f32, usize, u8)> = None;
        for u in 0..units.len() {
            let from = duties[u];
            for duty in from.saturating_add(1)..=top[u] {
                duties[u] = duty;
                let gain = now - excess(duties);
                let worth = gain / (noise(u, duty) - noise(u, from));
                if gain > 0.01 && best.is_none_or(|(other, ..)| worth > other) {
                    best = Some((worth, u, duty));
                }
            }
            duties[u] = from;
        }
        let Some((_, u, duty)) = best else { return };
        duties[u] = duty;
    }
}

/// The duty of each unit under load `l`, per style. Silent's are never above Balanced's, nor
/// those above Cool's.
fn choose(units: &[Unit], load: &Load, l: usize) -> [Vec<u8>; 3] {
    let range = |unit: &Unit| match &unit.answers[l] {
        Some(answer) if answer.finding == Finding::Measured => {
            let lowest = answer.lowest.max(unit.floor);
            (lowest, answer.knee.max(lowest))
        }
        _ => (REFERENCE, REFERENCE),
    };
    let (lowest, knee): (Vec<u8>, Vec<u8>) = units.iter().map(range).unzip();
    let settled = |duties: &[u8]| temperatures(units, load, l, |u| f32::from(duties[u]));
    let within = |duties: &[u8], aim: &Aim| {
        let (cpu, gpu) = settled(duties);
        cpu <= aim.cpu_c && gpu.is_none_or(|gpu| gpu <= aim.gpu_c)
    };

    let mut silent = lowest.clone();
    let target = |wanted: f32, best: f32| {
        let wanted = wanted.min(load.limit_c - LIMIT_MARGIN_C);
        if best + SILENT_SLACK_C <= wanted {
            wanted
        } else {
            (best + SILENT_SLACK_C).min(load.limit_c - HOT_MARGIN_C).max(best + TOLERANCE_C)
        }
    };
    let targets = (target(SILENT.cpu_c, load.cpu), target(SILENT.gpu_c, load.gpu.unwrap_or(0.0)));
    raise(units, load, l, &mut silent, &knee, targets);

    let cool = if within(&lowest, &COOL) { silent.clone() } else { knee };

    let mut balanced = silent.clone();
    let ((warm_cpu, warm_gpu), (cool_cpu, cool_gpu)) = (settled(&silent), settled(&cool));
    let between = |warm: f32, cool: f32, enough: f32| (cool + (warm - cool) * BALANCED_SHARE).max(enough);
    let targets = (
        between(warm_cpu, cool_cpu, BALANCED.cpu_c),
        between(warm_gpu.unwrap_or(0.0), cool_gpu.unwrap_or(0.0), BALANCED.gpu_c),
    );
    raise(units, load, l, &mut balanced, &cool, targets);
    [silent, balanced, cool]
}

/// A curve as the engine runs it.
struct Shape {
    points: Vec<(f32, u8)>,
    /// Duties below this stop the fans; 0 when they never stop.
    stop: u8,
    /// The hottest measured point below full duty.
    last: Option<(f32, u8)>,
}

impl Shape {
    fn duty_at(&self, temp: f32) -> f32 {
        let above = self.points.iter().position(|(at, _)| *at >= temp);
        let duty = match above {
            Some(0) => f32::from(self.points[0].1),
            Some(i) => {
                let ((t0, d0), (t1, d1)) = (self.points[i - 1], self.points[i]);
                f32::from(d0) + (f32::from(d1) - f32::from(d0)) * (temp - t0) / (t1 - t0)
            }
            None => 100.0,
        };
        if duty < f32::from(self.stop) { 0.0 } else { duty }
    }

    fn idle(&self) -> u8 {
        self.points.first().map_or(100, |point| point.1)
    }

    fn full_c(&self) -> f32 {
        self.points.last().map_or(LAST_C, |point| point.0)
    }

    /// Where stopped fans start.
    fn start_c(&self) -> Option<f32> {
        (self.stop > 0).then(|| self.points.iter().find(|point| point.1 >= self.stop).map(|point| point.0)).flatten()
    }
}

/// Builds the unit's curve for a style from the duty chosen under each load.
fn shape(unit: &Unit, u: usize, style: Style, loads: &[Option<Load>], chosen: &[Option<[Vec<u8>; 3]>], units: &[Unit]) -> Shape {
    let aim = style.aim();
    let s = style as usize;
    let mut anchors: Vec<(f32, u8)> = Vec::new();
    let mut hot: Option<f32> = None;
    for (l, load) in loads.iter().enumerate() {
        let (Some(load), Some(chosen), Some(answer)) = (load, &chosen[l], &unit.answers[l]) else { continue };
        match answer.finding {
            Finding::Measured => {
                let (cpu, gpu) = temperatures(units, load, l, |other| f32::from(chosen[s][other]));
                if let Some(temp) = unit.input.read(cpu, gpu) {
                    anchors.push((temp.floor(), chosen[s][u]));
                }
            }
            Finding::Hot => {
                if let Some(temp) = unit.input.read(load.cpu, load.gpu) {
                    hot = Some(hot.map_or(temp, |other| other.min(temp)));
                }
            }
            Finding::Unknown => {}
        }
    }
    anchors.sort_by(|a, b| a.0.total_cmp(&b.0).then(b.1.cmp(&a.1)));

    let mut full = unit.input.full_c(aim);
    if let Some(&(temp, _)) = anchors.last() {
        full = full.max(temp + RAMP_C);
    }
    full = full.min(hot.map_or(LAST_C, |temp| (temp - HOT_MARGIN_C).floor().max(30.0))).min(LAST_C);

    // A hotter load never gets less duty than a cooler one.
    let mut points: Vec<(f32, u8)> = Vec::new();
    for (temp, duty) in anchors {
        let temp = temp.max(25.0);
        if temp >= full {
            break;
        }
        let duty = duty.max(unit.floor).max(points.last().map_or(0, |point| point.1));
        match points.last_mut() {
            Some(last) if temp - last.0 < MERGE_C => last.1 = duty,
            _ => points.push((temp, duty)),
        }
        if duty >= 100 {
            break;
        }
    }
    if points.last().is_some_and(|point| point.1 >= 100) {
        full = points.pop().map_or(full, |point| point.0);
    }
    let last = points.last().copied();
    let first = points.first().copied().unwrap_or((full, 100));
    let idle = aim.idle_duty.min(first.1).max(unit.floor);

    let start = START_C.min(first.0 - RAMP_C).floor();
    let stops = style == Style::Silent && unit.may_stop && idle > 0 && start >= LOWEST_START_C;
    let mut curve = vec![(20.0, if stops { 0 } else { idle })];
    if stops {
        curve.extend([(start - RAMP_C, 0), (start, idle)]);
    }
    if first.1 > idle {
        curve.push((aim.quiet_c.min(first.0 - 2.0 * RAMP_C).floor(), idle));
    }
    curve.extend(points);
    // Speed that did nothing under any load is kept for the emergency.
    if !unit.useful && let Some((_, duty)) = last {
        curve.push((full - 2.0 * RAMP_C, duty));
    }
    curve.push((full, 100));

    let mut points: Vec<(f32, u8)> = Vec::with_capacity(curve.len());
    for (temp, duty) in curve {
        let before = points.last().copied();
        if before.is_some_and(|before| temp <= before.0) {
            continue;
        }
        let duty = duty.max(before.map_or(0, |before| before.1));
        // The middle one of three equal duties says nothing.
        if points.len() >= 2 && points[points.len() - 2..].iter().all(|point| point.1 == duty) {
            points.pop();
        }
        points.push((temp, duty));
    }
    Shape { points, stop: if stops { idle } else { 0 }, last }
}

fn duties(units: &[Unit], shapes: &[Shape], cpu: f32, gpu: Option<f32>) -> Vec<f32> {
    units.iter().zip(shapes).map(|(unit, shape)| shape.duty_at(unit.input.read(cpu, gpu).unwrap_or(0.0))).collect()
}

/// Where a falling function of a temperature meets it, between two temperatures.
fn meet(mut low: f32, mut high: f32, answer: impl Fn(f32) -> f32) -> f32 {
    for _ in 0..30 {
        let middle = (low + high) / 2.0;
        if answer(middle) > middle {
            low = middle;
        } else {
            high = middle;
        }
    }
    (low + high) / 2.0
}

/// Where the temperatures settle under load `l` with these curves, and the duties there. The
/// duties give the temperatures and the temperatures the duties, so it looks for the point
/// where both agree, always between the reference and the hottest readings.
fn settle(units: &[Unit], shapes: &[Shape], load: &Load, l: usize) -> (f32, Option<f32>, Vec<f32>) {
    let (hottest_cpu, hottest_gpu) = temperatures(units, load, l, |_| 0.0);
    let answer = |cpu: f32, gpu: Option<f32>| {
        let duties = duties(units, shapes, cpu, gpu);
        temperatures(units, load, l, |u| duties[u])
    };
    let cpu_with = |gpu: Option<f32>| meet(load.cpu, hottest_cpu, |cpu| answer(cpu, gpu).0);
    let gpu = load.gpu.zip(hottest_gpu).map(|(reference, hottest)| {
        meet(reference, hottest, |gpu| answer(cpu_with(Some(gpu)), Some(gpu)).1.unwrap_or(gpu))
    });
    let cpu = cpu_with(gpu);
    (cpu, gpu, duties(units, shapes, cpu, gpu))
}

/// The response for a role and style. A CPU fan and a pump answer sooner than case fans, whose
/// air takes longer to matter; every style slows down later than it speeds up, Silent most.
fn response(role: Role, style: Style, poll_interval_ms: u32) -> Function {
    // Rise in °C, for how many seconds, and percent per second, up and then down.
    let (up, down) = match (role, style) {
        (Role::Case, Style::Silent) => ((3.0, 8, 2.0), (6.0, 30, 1.0)),
        (Role::Case, Style::Balanced) => ((3.0, 5, 3.0), (4.0, 15, 2.0)),
        (Role::Case, Style::Cool) => ((2.0, 4, 4.0), (4.0, 10, 2.0)),
        (_, Style::Silent) => ((3.0, 4, 4.0), (5.0, 15, 1.0)),
        (_, Style::Balanced) => ((2.0, 3, 5.0), (4.0, 8, 2.0)),
        (_, Style::Cool) => ((2.0, 2, 8.0), (3.0, 6, 3.0)),
    };
    // The engine counts steps per tick.
    let per_tick = |rate: f32| (rate * poll_interval_ms as f32 / 1000.0).round().clamp(1.0, 100.0) as u8;
    Function {
        step_size_min: 1,
        step_size_max: per_tick(up.2),
        step_size_min_decreasing: 1,
        step_size_max_decreasing: per_tick(down.2),
        threshold_hopping: true,
        bypass_min_at_extremes: false,
        kind: FunctionKind::Standard {
            deviance: Some(up.0),
            only_downward: Some(false),
            response_delay: Some(up.1),
            deviance_decreasing: Some(down.0),
            response_delay_decreasing: Some(down.1),
            ignore_hysteresis_at_limits: Some(true),
        },
    }
}

/// `wanted`, cut to the name limit and numbered when another has it.
fn unique_name<'a>(wanted: &str, taken: impl Iterator<Item = &'a str> + Clone) -> String {
    let cut = |length: usize| wanted.trim()[..wanted.trim().floor_char_boundary(length)].trim_end().to_string();
    let base = if wanted.trim().is_empty() { "Fans".to_string() } else { cut(MAX_NAME_LEN) };
    let free = |name: &str| !taken.clone().any(|other| other.eq_ignore_ascii_case(name));
    if free(&base) {
        return base;
    }
    (2..).map(|number: u32| {
        let suffix = format!(" {number}");
        let head = base[..base.floor_char_boundary(MAX_NAME_LEN - suffix.len())].trim_end();
        format!("{head}{suffix}")
    }).find(|name| free(name)).unwrap_or(base)
}

/// The name of a sensor of this kind: the configuration's own when it has one, else a new one.
fn sensor(config: &mut Config, name: &str, kind: SensorKind) -> String {
    let same = |other: &SensorKind| match (other, &kind) {
        (SensorKind::Mix { mix_function: a, sources: x }, SensorKind::Mix { mix_function: b, sources: y }) => {
            a == b && x.iter().collect::<BTreeSet<_>>() == y.iter().collect()
        }
        (other, kind) => other == kind,
    };
    if let Some(sensor) = config.sensors.iter().find(|sensor| same(&sensor.kind)) {
        return sensor.name.clone();
    }
    let name = unique_name(name, BUILTIN_SOURCES.into_iter().chain(config.sensors.iter().map(|sensor| sensor.name.as_str())));
    config.sensors.push(CustomSensor { name: name.clone(), kind });
    name
}

/// What the unit's profile reads. A CPU fan reads the CPU itself, and its response skips
/// spikes. Case fans read averages: their air follows the heat of the last seconds.
fn input_sensor(config: &mut Config, role: Role, input: Input) -> String {
    let (cpu, gpu) = if role == Role::Case {
        let average = |source: &str, time_window_seconds| SensorKind::TimeAverage { source: source.into(), time_window_seconds };
        let cpu = (input != Input::Gpu).then(|| sensor(config, "CPU Avg", average(SOURCE_CPU_PACKAGE, CPU_WINDOW_S)));
        let gpu = (input != Input::Cpu).then(|| sensor(config, "GPU Avg", average(SOURCE_GPU_CORE, GPU_WINDOW_S)));
        (cpu, gpu)
    } else {
        ((input != Input::Gpu).then(|| SOURCE_CPU_PACKAGE.to_string()), (input != Input::Cpu).then(|| SOURCE_GPU_CORE.to_string()))
    };
    match (cpu, gpu) {
        (Some(cpu), Some(gpu)) => {
            let name = if role == Role::Case { "Case Temp" } else { "CPU or GPU" };
            sensor(config, name, SensorKind::Mix { mix_function: MixFunction::Max, sources: vec![cpu, gpu] })
        }
        (cpu, gpu) => cpu.or(gpu).unwrap_or_else(|| SOURCE_CPU_PACKAGE.into()),
    }
}

/// Whether anything in the configuration names this profile.
fn in_use(config: &Config, name: &str) -> bool {
    config.nvidia_profile.as_deref() == Some(name)
        || config.channels.iter().any(|channel| channel.profile.as_deref() == Some(name))
        || config.fan_layout.iter().any(|group| group.profile.as_deref() == Some(name))
        || config.profiles.iter().any(|profile| profile.curve.inputs().any(|input| input == name))
}

fn assign(config: &mut Config, headers: &[u8], profile: Option<&str>) {
    for &index in headers {
        let profile = profile.map(str::to_string);
        if let Some(group) = config.fan_layout.iter_mut().find(|group| group.name.is_some() && group.members.contains(&index)) {
            group.profile = profile;
        } else if let Some(channel) = config.channels.iter_mut().find(|channel| channel.index == index) {
            channel.profile = profile;
        }
    }
}

/// The configuration with a new profile for each unit. Nothing else in it changes, except that
/// a profile the new ones replace goes when nothing names it any more.
fn apply(board: &BoardDescription, config: &Config, calibrations: &Calibrations, units: &[Unit], shapes: &[Shape], style: Style) -> Config {
    let mut new = config.clone();
    let mapped = || units.iter().flat_map(|unit| unit.headers.iter().copied());
    let replaced: BTreeSet<String> =
        mapped().filter_map(|index| channel(config, index).and_then(|channel| config.profile_for(channel)).cloned()).collect();
    for unit in units {
        assign(&mut new, &unit.headers, None);
    }
    // One of them may have been the last to name another.
    while let Some(place) = new.profiles.iter().position(|profile| replaced.contains(&profile.name) && !in_use(&new, &profile.name)) {
        new.profiles.remove(place);
    }
    for (unit, shape) in units.iter().zip(shapes) {
        let sensor = input_sensor(&mut new, unit.role, unit.input);
        let name = unique_name(&unit.name, new.profiles.iter().map(|profile| profile.name.as_str()));
        new.profiles.push(Profile {
            curve: Curve::Graph,
            name: name.clone(),
            sensor,
            speed_profile: shape.points.clone(),
            function: response(unit.role, style, config.poll_interval_ms),
        });
        assign(&mut new, &unit.headers, Some(&name));
        for &index in &unit.headers {
            let Some((role, minimum)) = role(board, config, index) else { continue };
            let Some(channel) = new.channels.iter_mut().find(|channel| channel.index == index) else { continue };
            let fan = calibrations.fan(usize::from(index));
            // A fan at rest needs its starting duty in every style: the BIOS may have stopped it.
            if let Some(fan) = fan.filter(|_| can_stop(role, fan)) {
                channel.start_duty = fan.start_duty.unwrap_or(fan.min_duty).max(fan.min_duty);
                channel.start_duration_ms = channel.start_duration_ms.max(START_MS);
            }
            if shape.stop > 0 {
                channel.stop_duty = fan.map_or(shape.stop, |fan| fan.min_duty);
            } else {
                channel.stop_duty = 0;
                channel.min_duty = floor(role, minimum, channel, fan);
            }
        }
    }
    new
}

/// The largest rise of one temperature: how much, at which duty and under which load.
fn largest<'a>(unit: &Unit, loads: &[Option<Load<'a>>], rise: impl Fn(&Answer) -> f32) -> Option<(f32, u8, &'a str)> {
    unit.answers.iter().zip(loads).filter_map(|(answer, load)| {
        let (answer, load) = (answer.as_ref()?, load.as_ref()?);
        (answer.finding == Finding::Measured).then(|| (rise(answer), answer.lowest, load.name))
    }).reduce(|best, next| if next.0 > best.0 { next } else { best })
}

/// The sentence for one group: what it does, and the readings behind it.
fn note(unit: &Unit, shape: &Shape, style: Style, loads: &[Option<Load>]) -> String {
    let idle = shape.idle();
    let mut text = match shape.start_c() {
        Some(start) => format!("{}: off while cool, {}% from {start:.0} °C", unit.name, shape.stop),
        None => format!("{}: {idle}% while cool", unit.name),
    };
    if let Some((temp, duty)) = shape.last.filter(|(_, duty)| *duty > idle.max(shape.stop)) {
        text += &format!(", {duty}% at {temp:.0} °C");
    }
    text += &format!(" and 100% from {:.0} °C, following {}", shape.full_c(), unit.input.words());

    let cpu = largest(unit, loads, Answer::cpu_rise);
    let gpu = largest(unit, loads, Answer::gpu_rise);
    if unit.useful {
        let mut rises = Vec::new();
        for (what, rise) in [("CPU", cpu), ("GPU", gpu)] {
            if let Some((rise, duty, load)) = rise.filter(|(rise, ..)| *rise > SMALL_RISE_C) {
                rises.push(format!("the {what} ran {rise:.1} °C hotter at {duty}% than at full speed under {load}"));
            }
        }
        text += &format!(", because {}", rises.join(" and "));
        let knee = unit.answers.iter().flatten().filter(|answer| answer.finding == Finding::Measured).map(|answer| answer.knee).max();
        if let Some(knee) = knee.filter(|knee| *knee < REFERENCE) {
            text += &format!(", and more than {knee}% did not help");
        }
    } else if let Some((rise, duty, _)) = cpu {
        let most = rise.max(gpu.map_or(0.0, |gpu| gpu.0));
        text += &format!(", because at {duty}% no temperature rose by more than {most:.1} °C");
    } else {
        text += ", because no lower speed could be measured";
    }
    // The coolest of the loads the fans cannot hold is the one that sets full duty.
    let held = unit.answers.iter().zip(loads).filter_map(|(answer, load)| {
        let load = load.as_ref()?;
        let temp = unit.input.read(load.cpu, load.gpu)?;
        (answer.as_ref()?.finding == Finding::Hot).then_some((temp, load.name))
    }).reduce(|best, next| if next.0 < best.0 { next } else { best });
    if let Some((temp, load)) = held {
        text += &format!("; under {load} it was {temp:.0} °C even with every fan at full speed");
    }
    if let Some(what) = unit.untested {
        text += &format!("; no measured load heated the {what}, so it follows that too");
    }
    if !unit.calibrated {
        text += &format!("; not calibrated, so never below {}%", unit.floor);
    }
    if style == Style::Silent && unit.held_by_minimum {
        text += "; it could stop while cool if its minimum duty were 0%";
    }
    text + "."
}

/// The three configurations, in the order of [`Style::ALL`]. `config` is the configuration
/// the map was measured with. Refused, with the reason, when there is no map to build from.
pub fn generate(
    board: &BoardDescription,
    config: &Config,
    calibrations: &Calibrations,
    maps: &Maps,
) -> Result<Vec<Preset>, String> {
    if maps.loads().iter().all(|map| map.groups.is_empty()) {
        return Err("There is no cooling map to build from. Measure one first.".into());
    }
    let (mut units, left) = units(board, config, calibrations, maps);
    units.retain(|unit| unit.answers.iter().any(Option::is_some));
    if units.is_empty() {
        return Err("The cooling map does not fit the fans of this configuration. Measure it again.".into());
    }
    // A GPU that is gone now would keep its fans at full duty.
    let newest = maps.loads().iter().max_by_key(|map| map.unix_s);
    let has_gpu = newest.is_some_and(|map| {
        map.groups.iter().flat_map(|group| &group.readings).any(|reading| reading.gpu.is_some_and(f32::is_finite))
    });
    let loads = loads(maps, &units);
    for unit in &mut units {
        decide_input(unit, &loads, has_gpu);
    }
    let chosen: Vec<Option<[Vec<u8>; 3]>> =
        loads.iter().enumerate().map(|(l, load)| load.as_ref().map(|load| choose(&units, load, l))).collect();

    Style::ALL.into_iter().map(|style| {
        let shapes: Vec<Shape> =
            units.iter().enumerate().map(|(u, unit)| shape(unit, u, style, &loads, &chosen, &units)).collect();
        let new = apply(board, config, calibrations, &units, &shapes, style);
        new.validate_for_board(Some(board))
            .map_err(|errors| format!("The {} configuration would not be valid: {}", style.name(), errors.join("; ")))?;

        let mut notes: Vec<String> = units.iter().zip(&shapes).map(|(unit, shape)| note(unit, shape, style, &loads)).collect();
        for name in &left {
            notes.push(format!("{name}: keeps its profile, because its fans are grouped differently now or left to the BIOS."));
        }
        let fans: usize = units.iter().map(|unit| unit.headers.len()).sum();
        let mut expected = Vec::new();
        for (l, load) in loads.iter().enumerate() {
            let Some(load) = load else { continue };
            let (cpu, gpu, duties) = settle(&units, &shapes, load, l);
            let beyond = units.iter().zip(&duties).any(|(unit, duty)| {
                duty + 0.5 < unit.answers[l].as_ref().map_or(f32::from(REFERENCE), |answer| f32::from(answer.lowest))
            });
            if beyond || load.partial {
                let gpu = gpu.map_or(String::new(), |gpu| format!(" and {gpu:.0} °C for the GPU"));
                notes.push(format!(
                    "{}: expect at least {cpu:.0} °C for the CPU{gpu}, only a lower bound, because some fans would run at speeds that were not measured under this load.",
                    load.name
                ));
            }
            let total: f32 = units.iter().zip(&duties).map(|(unit, duty)| unit.headers.len() as f32 * duty).sum();
            expected.push(Expected { load: load.name.to_string(), cpu, gpu, duty: total / fans as f32 });
        }
        Ok(Preset { style, config: new, notes, expected })
    }).collect()
}

#[cfg(test)]
mod tests;
