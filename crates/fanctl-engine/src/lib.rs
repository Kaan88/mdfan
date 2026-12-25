//! The fan-control engine, ported from CoolerControl's daemon
//! (`reference/coolercontrol-src/coolercontrold/daemon/src`, commit `0d73fb9`, GPL-3.0-or-later,
//! like this whole app): custom sensors (time average, EMA, mix), graph curves and the function
//! processors (deviance hysteresis, response delay, step limits, threshold hopping, safety
//! latch, the 100 °C missing-temperature rule).
//!
//! Pure logic: no hardware, no async, no allocation per tick in steady state (all history
//! buffers are preallocated with their capacity from the config; the output is reused). The
//! daemon feeds [`Inputs`] once per poll interval and writes the returned [`TickOutput`] to the
//! fans; the UI reads it through [`fill_status`] into a `fanctl_core::status::StatusBlock`.
//!
//! Deliberately NOT ported: the device model, repositories, async runtime, Rc/RefCell plumbing,
//! UIDs and the API. Where CoolerControl's behaviour depends on those, the simplest faithful
//! equivalent is used and marked with a `NOTE(port):` comment; genuine uncertainties are marked
//! `TODO(verify):`.

#![forbid(unsafe_code)]

use fanctl_core::board::Header;
use fanctl_core::config::{Config, Curve, Operation, FunctionKind, Profile, CHANNEL_COUNT};
use fanctl_core::status::{write_padded, StatusBlock, MAX_SENSORS, NAME_LEN};

mod curve;
mod functions;
mod sensors;

use curve::{interpolate_profile, normalize_profile};
use functions::{
    calc_window_sizes, identity_pre_process, latch_end, latch_start, standard_post_process,
    standard_pre_process, threshold_post_process, ChainData, LatchState, StandardState,
    ThresholdState,
};
use sensors::{resolve_sensor_slot, SensorState};

/// Temperature inputs for one tick; `None` when a reading is missing this tick. A missing
/// reading is treated as 100 °C downstream (CoolerControl's `EMERGENCY_MISSING_TEMP`), so fans
/// go up, never down.
#[derive(Debug, Clone, Copy, Default)]
pub struct Inputs {
    pub cpu_package: Option<f32>,
    pub gpu_core: Option<f32>,
}

/// What the engine wants on one fan header this tick.
///
/// For a controlled channel `applied_duty` is always `Some`: it already includes the
/// function's step decision (a "skip this tick" from the step limiter means the duty the fan is
/// already holding), then the channel's `min_duty` floor, then the pump floor
/// for a pump header, clamped to 0..=100 — so the daemon can simply write it.
/// Uncontrolled (BIOS) channels are `controlled: false` with everything `None`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ChannelCommand {
    pub controlled: bool,
    /// The profile's interpolated duty (before step limits and the floor); `None` only before
    /// the first computation.
    pub target_duty: Option<f32>,
    pub applied_duty: Option<u8>,
    /// For graphs this tracks a processor update or the end of a boost. A
    /// held graph can still change its output after edits to the minimum.
    /// The daemon compares applied duty against the last hardware command.
    pub write: bool,
    /// The profile's temperature input is missing or at the critical temperature. The duty is
    /// full duty then, except for a graph at the critical temperature: its response settings
    /// still apply. The daemon lets no hold stand in for it.
    pub failsafe: bool,
}

/// One tick's results, reused by the engine every tick (no per-tick allocation).
#[derive(Debug, Clone, Default)]
pub struct TickOutput {
    /// The custom sensors in config order as `(name, value)`; the value is `None` only before
    /// the first tick.
    pub sensors: Vec<(String, Option<f32>)>,
    /// Per custom sensor, whether this tick's value was computed from valid inputs. When it is
    /// not, `sensors` carries the 100 °C display fallback, which is not a measurement.
    pub sensor_valid: Vec<bool>,
    pub channels: [ChannelCommand; CHANNEL_COUNT],
}

/// NOTE(port): CoolerControl takes a curve's critical temperature and maximum duty from the
/// device model (`device.info.temp_max` and the channel's `max_duty`) when normalising it, so
/// every curve is forced up to full duty at the hardware's critical point. This app has no
/// device model: duties are percent (so 100), and the failsafe point is fixed at 100 °C —
/// Intel's TjMax and the same value CoolerControl uses for a missing temperature, so every
/// curve reaches full duty exactly where the emergency path lands.
/// TODO(verify): confirm 100 °C is also the right failsafe temperature for the GPU core.
/// The daemon ends a hold at the same temperature, so a held header is back on its curve
/// where the curve is at full duty.
pub const CRITICAL_TEMP: f64 = 100.0;
const MAX_DUTY_VALUE: u8 = 100;

/// One configured profile, prepared for the engine: the curve normalised (sorted, monotonic,
/// with the critical-temperature failsafe point) and its temperature source resolved to a slot
/// in the engine's per-tick value table.
struct ProcessedProfile {
    /// The config definition, kept so `Engine::reconfigure` can keep channel state when a
    /// profile is unchanged.
    config: Profile,
    curve: Vec<(f64, u8)>,
    /// The configured curve's end temperatures (first and last point): Fan Control's
    /// "limits", where `ignore_hysteresis_at_limits` applies. Taken from the config's own
    /// points, not the normalised curve, which appends the failsafe point at 100 °C — that
    /// failsafe is the engine's, not an end the user drew. `None` for a profile without
    /// points (the unit-test shape falls back to the curve it passes in).
    limits: Option<(f64, f64)>,
    /// Slot of `config.sensor`: 0/1 built-ins, `2 + index` a custom sensor. `None` when the
    /// name resolves to nothing (validation forbids; it fails safe like a missing source).
    sensor_slot: Option<usize>,
    /// Seconds per poll, from `poll_interval_ms` (CoolerControl's `poll_rate`, also seconds).
    poll_rate: f64,
}

impl ProcessedProfile {
    fn new(profile: &Profile, poll_rate: f64, sensors: &[SensorState]) -> Self {
        let mut curve = normalize_profile(&profile.speed_profile, CRITICAL_TEMP, MAX_DUTY_VALUE);
        if matches!(profile.curve, Curve::Linear) && curve.last().is_some_and(|p| p.0 == CRITICAL_TEMP) {
            curve.pop(); // hold the high endpoint; Demand handles critical temperature
        }
        let ends = |points: &[(f64, u8)]| {
            points.first().zip(points.last()).filter(|(first, last)| first.0 < last.0).map(|(first, last)| (first.0, last.0))
        };
        Self {
            sensor_slot: resolve_sensor_slot(&profile.sensor, sensors),
            limits: if profile.speed_profile.is_empty() {
                ends(&curve) // the unit-test shape, whose curve is passed in directly
            } else {
                ends(&profile.speed_profile.iter().map(|&(t, d)| (f64::from(t), d)).collect::<Vec<_>>())
            },
            curve,
            config: profile.clone(),
            poll_rate,
        }
    }

    /// A stand-in for CoolerControl test profiles: any function, any curve, reading slot 0
    /// (`cpu_package`) at a 1 s poll.
    #[cfg(test)]
    fn for_tests(function: fanctl_core::config::Function, curve: Vec<(f64, u8)>) -> Self {
        Self {
            config: Profile {
                curve: Default::default(),
                name: "test-profile".into(),
                sensor: fanctl_core::config::SOURCE_CPU_PACKAGE.into(),
                speed_profile: vec![],
                function,
            },
            limits: curve.first().zip(curve.last()).map(|(first, last)| (first.0, last.0)),
            curve,
            sensor_slot: Some(0),
            poll_rate: 1.0,
        }
    }
}

/// One controlled fan header and its cross-tick state: CoolerControl keeps this per scheduled
/// channel (NOTE(port): keyed by ProfileUID there, per channel here — see `functions.rs`).
#[derive(Clone)]
struct ChannelState {
    profile_index: usize,
    min_duty: u8,
    start_duty: u8,
    stop_duty: u8,
    start_duration_ms: u32,
    /// The fan may be at rest: the next duty above 0% gets its Start. Survives curve resets
    /// independently of step-limiter history.
    needs_start: bool,
    /// Its curve asks for 0% and no floor keeps it on, though steps may still lead down there.
    stopping: bool,
    /// Deadline on the tick clock.
    start_until: f64,
    /// The duty after Stop and the floor, without a Start: what the steps go on from. A Start
    /// changes only `last_written`.
    settled: Option<u8>,
    /// Present exactly when the profile's function is `Standard`.
    standard: Option<StandardState>,
    threshold: ThresholdState,
    latch: LatchState,
    /// The floored duty written last tick — the duty the fan is holding right now.
    last_written: Option<u8>,
}

impl ChannelState {
    fn new(
        profile_index: usize,
        min_duty: u8,
        start_duty: u8,
        stop_duty: u8,
        start_duration_ms: u32,
        profile: &ProcessedProfile,
        poll_rate: f64,
    ) -> Self {
        let standard = match &profile.config.function.kind {
            FunctionKind::Standard { .. } => Some(StandardState::with_windows(calc_window_sizes(
                &profile.config.function,
                poll_rate,
            ))),
            FunctionKind::Identity => None,
        };
        Self {
            profile_index,
            min_duty,
            start_duty,
            stop_duty,
            start_duration_ms,
            needs_start: true,
            stopping: false,
            start_until: 0.,
            settled: None,
            standard,
            threshold: ThresholdState::new(),
            latch: LatchState::new(),
            last_written: None,
        }
    }
}

// Fan Control's documented idle/load zones, trend and asymmetric timing
// (https://getfancontrol.com/docs/). The precise controller is mdfan's:
// don't replay a short excursion after it has gone away.
#[derive(Default, Clone, Copy)]
struct Feedback {
    duty: Option<f64>,
    previous: Option<f64>,
    pending: i8,
    elapsed: f64,
}

impl Feedback {
    fn ready(&mut self, direction: i8, delay: f64, period: f64) -> bool {
        if self.pending != direction {
            self.pending = direction;
            self.elapsed = 0.;
        } else {
            self.elapsed += period;
        }
        if direction != 0 && self.elapsed >= delay {
            self.elapsed = 0.;
            true
        } else {
            false
        }
    }

    fn update(&mut self, p: &ProcessedProfile, temp: f64) -> Option<u8> {
        let &[(low, min), (high, max)] = p.config.speed_profile.as_slice() else { return None };
        let (low, high) = (f64::from(low), f64::from(high));
        let (min, max) = (f64::from(min), f64::from(max));
        let prior = self.duty.map(|v| v.clamp(min, max));
        let previous = self.previous.replace(temp);
        let linear = |t: f64| min + (max - min) * ((t - low) / (high - low)).clamp(0.0, 1.0);
        let duty = match p.config.curve {
            Curve::Trigger { response, response_down } => {
                let old = prior.unwrap_or(if temp <= low { min } else { max });
                let direction = if temp >= high && old < max { 1 }
                    else if temp <= low && old > min { -1 } else { 0 };
                let delay = if direction < 0 { response_down.unwrap_or(response) } else { response };
                if self.ready(direction, delay.into(), p.poll_rate) {
                    if direction > 0 { max } else { min }
                } else { old }
            }
            Curve::Load { step, deadband, response } => {
                let band = high - f64::from(deadband);
                if temp < band || temp >= high + f64::from(deadband.max(1)) {
                    self.pending = 0;
                    let target = linear(temp);
                    // V288 suppresses ±1 °C noise. Anchor to the last accepted input,
                    // not the previous sample, so gradual warming still accumulates.
                    if deadband > 0 && temp > low && temp < band
                        && let (Some(anchor), Some(old)) = (previous, prior)
                        && anchor > low && anchor < band && (temp - anchor).abs() <= 1.
                        && (target - old).abs() <= 4.
                    {
                        self.previous = previous;
                        old
                    } else {
                        target
                    }
                } else {
                    let old = if previous.is_some_and(|t| t < band) {
                        prior.unwrap_or(min).max(linear(band))
                    } else { prior.unwrap_or_else(|| linear(temp)) };
                    let rising = temp > previous.unwrap_or(temp);
                    let falling = temp < previous.unwrap_or(temp);
                    let direction = if temp > high || rising { 1 } else if falling { -1 } else { 0 };
                    let factor = if direction < 0 { 2. } else { 1. };
                    if self.ready(direction, f64::from(response) * factor, p.poll_rate) {
                        old + f64::from(direction) * f64::from(step) / factor
                    } else { old }
                }
            }
            Curve::Auto => {
                let old = prior.unwrap_or_else(|| linear(temp));
                if temp >= high { max } else { old + (temp - low).clamp(-2.0, 8.0) * p.poll_rate }
            }
            _ => return None,
        }.clamp(min, max);
        self.duty = Some(duty);
        Some(duty.round() as u8)
    }
}

// CoolerControl 0d73fb9, engine/commanders/mix.rs, MixFold.
// NOTE(port): a missing member overrides even Min and Subtract.
fn combine(operation: Operation, mut inputs: impl Iterator<Item = Option<u8>>) -> Option<u8> {
    let first = inputs.next()??;
    let mut result = usize::from(first);
    let mut count = 1;
    for next in inputs {
        let next = usize::from(next?);
        count += 1;
        result = match operation {
            Operation::Max => result.max(next),
            Operation::Min => result.min(next),
            Operation::Average | Operation::Sum => result + next,
            Operation::Subtract => result.saturating_sub(next),
        };
    }
    if operation == Operation::Average { result /= count; }
    Some(result.min(100) as u8)
}

struct Demand {
    sources: Vec<Option<usize>>,
    state: ChannelState,
    duty: Option<u8>,
    adaptive: Feedback,
    referenced: bool,
}

impl Demand {
    // None propagates through every composition, including a minimum or negative offset.
    fn evaluate(&mut self, p: &ProcessedProfile, values: &[Option<f64>], earlier: &[Demand]) -> Option<u8> {
        let mut inputs = self.sources.iter().map(|slot| earlier.get((*slot)?)?.duty);
        let points = &p.config.speed_profile;
        match p.config.curve {
            Curve::Sync { offset, proportional, .. } => {
                let duty = f64::from(inputs.next()??);
                let scale = if proportional { duty / 100.0 } else { 1.0 };
                return Some((duty + f64::from(offset) * scale).round().clamp(0., 100.) as u8);
            }
            Curve::Mix { operation, .. } => return combine(operation, inputs),
            _ => {}
        }
        let temp = values[p.sensor_slot?];
        if temp.is_none_or(|t| t >= CRITICAL_TEMP) {
            self.adaptive = Feedback { duty: Some(100.), ..Feedback::default() };
            if matches!(p.config.curve, Curve::Graph | Curve::Linear) {
                Engine::fail_safe(&mut self.state);
            }
            return None;
        }
        let temp = temp?;
        match p.config.curve {
            Curve::Graph | Curve::Linear => Engine::run_channel(&mut self.state, p, values, 0.).applied_duty,
            Curve::Flat => Some(points.first()?.1),
            Curve::Trigger { .. } | Curve::Load { .. } | Curve::Auto => self.adaptive.update(p, temp),
            Curve::Sync { .. } | Curve::Mix { .. } => unreachable!(),
        }
    }
}

/// How long a source that went missing must deliver fresh samples without a gap before its
/// profiles leave full duty.
pub const RECOVERY_SECONDS: f64 = 3.0;

/// The engine: built from a [`Config`], ticked once per poll interval, reconfigured in place
/// when the config file changes.
pub struct Engine {
    headers: Option<&'static [Header]>,
    poll_rate: f64,
    /// Per-tick value table: slots 0/1 are the built-in sources, `2 + i` the i-th custom
    /// sensor. Filled at the start of every tick; sensors read earlier slots (config order).
    values: Vec<Option<f64>>,
    /// Last finite reading and monotonic sample time for each physical source.
    last_good: [Option<(f64, f64)>; 2],
    /// A source whose grace expired stays missing (its profiles at full duty) until it has
    /// delivered fresh samples without a gap for [`RECOVERY_SECONDS`]: an intermittent source
    /// cannot pull the fans down with one good sample.
    failsafe: [bool; 2],
    /// Start of the current run of fresh samples while in failsafe.
    recovering_since: [Option<f64>; 2],
    /// Scratch source list reused by each mix sensor in turn.
    mix_scratch: Vec<f64>,
    sensors: Vec<SensorState>,
    profiles: Vec<ProcessedProfile>,
    // Virtual channels evaluate shared demands once, before physical header floors.
    demands: Vec<Demand>,
    files: [Option<f32>; 16],
    channels: [Option<ChannelState>; CHANNEL_COUNT],
    output: TickOutput,
}

impl Engine {
    pub fn new(config: &Config) -> Self {
        Self::with_headers(config, None)
    }

    pub fn with_headers(config: &Config, headers: Option<&'static [Header]>) -> Self {
        let poll_rate = f64::from(config.poll_interval_ms) / 1000.0;
        let mut sensors = Vec::with_capacity(config.sensors.len());
        for sensor in &config.sensors {
            // Sensors evaluate in config order and only see built-ins and earlier sensors (the
            // config validation guarantees every source resolves this way).
            sensors.push(SensorState::new(
                sensor.name.clone(),
                sensor.kind.clone(),
                poll_rate,
                &sensors,
            ));
        }
        let profiles: Vec<ProcessedProfile> = config
            .profiles
            .iter()
            .map(|profile| ProcessedProfile::new(profile, poll_rate, &sensors))
            .collect();
        let demands = profiles.iter().enumerate().map(|(i, profile)| {
            let inputs = profile.config.curve.inputs().map(|name|
                profiles[..i].iter().position(|other| other.config.name == name));
            Demand {
                sources: inputs.collect(),
                state: ChannelState::new(i, 0, 0, 0, 0, profile, poll_rate),
                duty: None,
                adaptive: Feedback::default(),
                referenced: profiles[i+1..].iter().any(|p| p.config.curve.inputs().any(|n| n == profile.config.name)),
            }
        }).collect();
        let mut channels: [Option<ChannelState>; CHANNEL_COUNT] = std::array::from_fn(|_| None);
        for channel in &config.channels {
            let index = usize::from(channel.index);
            if index >= headers.map_or(CHANNEL_COUNT, |headers| headers.len().min(CHANNEL_COUNT)) {
                continue; // validation forbids; leave the header to the BIOS
            }
            let Some(profile_index) = config.profile_for(channel)
                .and_then(|name| profiles.iter().position(|p| p.config.name == *name))
            else {
                continue; // no (or unknown) profile: the BIOS controls this header
            };
            channels[index] = Some(ChannelState::new(
                profile_index,
                channel.min_duty.max(headers.map_or(0, |headers| headers[index].configured(Some(channel)).min_duty())),
                channel.start_duty,
                channel.stop_duty,
                channel.start_duration_ms,
                &profiles[profile_index],
                poll_rate,
            ));
        }
        let output = TickOutput {
            sensors: config
                .sensors
                .iter()
                .map(|sensor| (sensor.name.clone(), None))
                .collect(),
            sensor_valid: vec![false; config.sensors.len()],
            channels: [ChannelCommand::default(); CHANNEL_COUNT],
        };
        Self {
            headers,
            poll_rate,
            values: vec![None; 2 + sensors.len()],
            last_good: [None; 2],
            failsafe: [false; 2],
            recovering_since: [None; 2],
            mix_scratch: Vec::new(),
            sensors,
            profiles,
            demands,
            files: [None; 16],
            channels,
            output,
        }
    }

    /// Rebuilds the engine for a new config, keeping cross-tick state where the definition it
    /// depends on is unchanged: a sensor's sample window survives when a sensor with the same
    /// name and the same definition still exists (and its window size is unchanged — a poll
    /// interval change resizes every window, as CoolerControl's reseed does); a channel's
    /// function state survives when the channel still exists and its profile is unchanged.
    /// Everything else starts fresh, which applies right away (the safety latch starts
    /// triggered), like CoolerControl's `init_state` on a schedule change.
    pub fn reconfigure(&mut self, config: &Config) {
        let mut next = Engine::with_headers(config, self.headers);
        next.last_good = self.last_good;
        next.failsafe = self.failsafe;
        next.recovering_since = self.recovering_since;
        let mut unchanged = std::collections::HashSet::from([
            fanctl_core::config::SOURCE_CPU_PACKAGE.to_owned(),
            fanctl_core::config::SOURCE_GPU_CORE.to_owned(),
        ]);
        for sensor in &mut next.sensors {
            if self.poll_rate == next.poll_rate
                && sensor.kind.sources().iter().all(|name| unchanged.contains(*name))
                && let Some(old) = self.sensors.iter().find(|old| old.name == sensor.name && old.kind == sensor.kind)
            {
                sensor.window = old.window.clone();
                unchanged.insert(sensor.name.clone());
            }
        }
        for (i, profile) in next.profiles.iter().enumerate() {
            if unchanged.contains(&profile.config.sensor) && self.poll_rate == next.poll_rate
                && let Some(old) = self.profiles.iter().position(|p| p.config == profile.config)
            {
                let demand = &mut next.demands[i];
                demand.state = self.demands[old].state.clone();
                demand.state.profile_index = i;
                demand.adaptive = self.demands[old].adaptive;
            }
        }
        for (index, channel) in next.channels.iter_mut().enumerate() {
            let Some(new_channel) = channel else { continue };
            let Some(old_channel) = self.channels[index].as_ref() else { continue };
            let same_profile = unchanged.contains(&next.profiles[new_channel.profile_index].config.sensor)
                && self.poll_rate == next.poll_rate
                && self.profiles[old_channel.profile_index].config
                    == next.profiles[new_channel.profile_index].config;
            // Applying edits is not a stop. Keep the original deadline for an unchanged
            // boost, but never extend it or reuse the old curve's pending demand.
            new_channel.needs_start = old_channel.needs_start;
            let same_start = new_channel.start_duty == old_channel.start_duty
                && new_channel.start_duration_ms == old_channel.start_duration_ms;
            if same_start {
                new_channel.start_until = old_channel.start_until;
            }
            if same_profile && same_start && new_channel.stop_duty == old_channel.stop_duty {
                new_channel.settled = old_channel.settled;
                new_channel.standard = old_channel.standard.clone();
                new_channel.threshold = old_channel.threshold.clone();
                new_channel.latch = old_channel.latch.clone();
                new_channel.last_written = old_channel.last_written;
            }
        }
        *self = next;
    }

    /// This header's fan may be at rest, whatever it was commanded: the next duty above 0% gets
    /// its Start. For a header taken from the BIOS, and after a write that failed.
    pub fn restart(&mut self, index: usize) {
        if let Some(Some(channel)) = self.channels.get_mut(index) { channel.needs_start = true; }
    }

    /// [`restart`](Self::restart) for a fan that stands still although it is driven. False, and
    /// nothing changes, when it is driven at its Start or above already, or is to stop anyway.
    pub fn start_again(&mut self, index: usize) -> bool {
        let raises = self.channels.get(index).and_then(Option::as_ref).is_some_and(|channel| {
            !channel.stopping && channel.last_written.is_some_and(|duty| duty > 0 && duty < channel.start_duty)
        });
        if raises { self.restart(index); }
        raises
    }

    /// Whether this header still has a Start to come, at the next duty that needs one.
    pub fn start_due(&self, index: usize) -> bool {
        self.channels.get(index).and_then(Option::as_ref).is_some_and(|channel| channel.needs_start)
    }

    /// Whether this physical header is inside an explicitly timed spin-up window.
    /// Use the same monotonic clock as tick. Legacy one-tick pulses have no grace.
    pub fn starting(&self, index: usize, now_secs: f64) -> bool {
        self.channels.get(index).and_then(Option::as_ref).is_some_and(|channel| {
            channel.start_duty > 0 && channel.start_duration_ms > 0 && now_secs < channel.start_until
        })
    }

    /// Whether a built-in source (0 the CPU package, 1 the GPU core) counts as missing as of
    /// the last tick: no reading for longer than the grace, or not back without a gap for
    /// [`RECOVERY_SECONDS`] yet. Its profiles are at full duty meanwhile.
    pub fn source_missing(&self, slot: usize) -> bool {
        self.failsafe.get(slot).copied().unwrap_or(true)
    }

    /// The daemon supplies a fresh restricted-worker snapshot before each tick.
    pub fn set_files(&mut self, files: [Option<f32>; 16]) {
        self.files = files;
    }

    /// Advances one poll cycle: evaluates the custom sensors in config order (each sees the
    /// built-in sources and the sensors before it), then runs every controlled channel through
    /// its profile's processor chain. The raw-source grace uses the daemon's monotonic clock.
    ///
    /// Returns the reused output: copy what you need before the next tick.
    pub fn tick(&mut self, now_secs: f64, inputs: &Inputs) -> &TickOutput {
        self.tick_with_board(now_secs, inputs, &[None; 3])
    }

    pub fn tick_with_board(&mut self, now_secs: f64, inputs: &Inputs, board: &[Option<u8>; 3]) -> &TickOutput {
        debug_assert!(now_secs.is_finite(), "the daemon passes a monotonic clock");
        // A non-finite reading counts as missing, so it fails safe to 100 °C instead of
        // poisoning averages (CoolerControl's `reported_value` does the same for its sensors).
        for (slot, reading) in [inputs.cpu_package, inputs.gpu_core].into_iter().enumerate() {
            let fresh = reading.filter(|v| v.is_finite());
            if let Some(value) = fresh {
                self.last_good[slot] = Some((now_secs, f64::from(value)));
            }
            let graced = self.last_good[slot]
                .filter(|(at, _)| now_secs - at <= 3.0)
                .map(|(_, value)| value);
            if graced.is_none() {
                self.failsafe[slot] = true;
            }
            if self.failsafe[slot] {
                if fresh.is_some() {
                    let since = *self.recovering_since[slot].get_or_insert(now_secs);
                    if now_secs - since >= RECOVERY_SECONDS {
                        self.failsafe[slot] = false;
                        self.recovering_since[slot] = None;
                    }
                } else {
                    self.recovering_since[slot] = None;
                }
            }
            self.values[slot] = if self.failsafe[slot] { None } else { graced };
        }
        for index in 0..self.sensors.len() {
            // Disjoint-field borrows spelled explicitly: the sensor mutates its own window
            // while reading earlier slots and reusing the mix scratch.
            let value = SensorState::evaluate(
                &mut self.sensors[index],
                &self.values,
                &mut self.mix_scratch,
                &self.files,
                board,
            );
            self.values[2 + index] = value.filter(|v| v.is_finite());
            self.output.sensors[index].1 = match self.sensors[index].kind {
                fanctl_core::config::SensorKind::BoardTemperature { .. } => self.values[2 + index].map(|v| v as f32),
                _ => Some(self.values[2 + index].unwrap_or(sensors::TEMP_FAILSAFE) as f32),
            };
            self.output.sensor_valid[index] = self.values[2 + index].is_some();
        }
        self.files.fill(None);
        for (i, profile) in self.profiles.iter().enumerate() {
            let (earlier, rest) = self.demands.split_at_mut(i);
            let demand = &mut rest[0];
            if demand.referenced || !profile.config.curve.is_graph() {
                demand.duty = demand.evaluate(profile, &self.values, earlier);
            }
        }
        for (out, channel) in self.output.channels.iter_mut().zip(&mut self.channels) {
            let Some(channel) = channel else { *out = ChannelCommand::default(); continue };
            let profile = &self.profiles[channel.profile_index];
            if profile.config.curve.is_graph() {
                *out = Self::run_channel(channel, profile, &self.values, now_secs);
            } else {
                let Some(duty) = self.demands[channel.profile_index].duty else {
                    *out = Self::fail_safe(channel);
                    continue;
                };
                // Imported control rates belong to the destination, after combining demands.
                let f = &profile.config.function;
                let stepped = if let Some(last) = channel.settled
                    && !matches!(profile.config.curve, Curve::Linear)
                    && f.step_size_min_decreasing == 1 {
                    let next = duty.clamp(last.saturating_sub(f.step_size_max_decreasing), last.saturating_add(f.step_size_max));
                    // A step that ends below the stop duty leads back to 0% or the floor, where the
                    // next one starts again: it would never get past the stop duty.
                    if next < channel.stop_duty && duty >= channel.stop_duty { duty } else { next }
                } else { duty };
                let prev = channel.last_written;
                let applied = Self::apply_limits(channel, stepped, duty, now_secs);
                *out = ChannelCommand {
                    controlled: true, target_duty: Some(f32::from(duty)), applied_duty: Some(applied),
                    write: prev != Some(applied), failsafe: false,
                };
            }
        }
        &self.output
    }

    /// The duty to write for this tick's `duty`, on its way by steps to `target`.
    fn apply_limits(channel: &mut ChannelState, duty: u8, target: u8, now_secs: f64) -> u8 {
        // The function's step decision, then stop_duty, then the channel's min_duty floor and
        // pump floor, then any startup pulse from a full stop. NOTE(port): CoolerControl has no
        // min-duty floor in the engine (device-side clamping); the function state tracks the
        // pre-floor duty, so these behave like write-time clamps, not like function inputs.
        let requested = if duty < channel.stop_duty { 0 } else { duty };
        let settled = requested.max(channel.min_duty);
        channel.settled = Some(settled);
        // A fan that already stands still on its way to 0% only stopped a little sooner. Its Start
        // waits for a target that needs it.
        channel.stopping = channel.min_duty == 0 && target < channel.stop_duty.max(1);
        let starting = channel.needs_start && settled > 0 && !channel.stopping;
        channel.needs_start = settled == 0 || (channel.needs_start && !starting);
        if starting {
            channel.start_until = now_secs + f64::from(channel.start_duration_ms) / 1000.;
        } else if settled == 0 {
            channel.start_until = 0.;
        }
        let boosted = settled > 0 && (starting || now_secs < channel.start_until);
        let written = if boosted { settled.max(channel.start_duty) } else { settled };
        channel.last_written = Some(written);
        written
    }

    fn fail_safe(channel: &mut ChannelState) -> ChannelCommand {
        if let Some(standard) = &mut channel.standard {
            standard.temp_hist_stack.clear();
            standard.temp_hist_stack.push_back(CRITICAL_TEMP);
            standard.last_applied_temp = CRITICAL_TEMP;
            standard_post_process(standard, Some(MAX_DUTY_VALUE));
        }
        channel.threshold.last_manual_speeds_set.clear();
        channel.threshold.last_manual_speeds_set.push_back(MAX_DUTY_VALUE);
        channel.latch.no_duty_set_counter = 0;
        let write = channel.last_written != Some(MAX_DUTY_VALUE);
        channel.start_until = 0.;
        (channel.needs_start, channel.stopping) = (false, false);
        (channel.settled, channel.last_written) = (Some(MAX_DUTY_VALUE), Some(MAX_DUTY_VALUE));
        ChannelCommand {
            controlled: true, target_duty: Some(100.0), applied_duty: Some(MAX_DUTY_VALUE), write,
            failsafe: true,
        }
    }

    /// CoolerControl's `process_speed_setting` for one channel: the processors run in the same
    /// order — safety latch, (identity | standard) pre-processor, graph interpolation, duty
    /// threshold post-processor, standard post-processor, safety latch again.
    fn run_channel(channel: &mut ChannelState, profile: &ProcessedProfile, values: &[Option<f64>], now_secs: f64) -> ChannelCommand {
        let source_value = profile
            .sensor_slot
            .and_then(|slot| values.get(slot))
            .copied()
            .flatten();
        if source_value.is_none() {
            return Self::fail_safe(channel);
        }
        let mut data = ChainData {
            profile,
            temp: None,
            duty: None,
            processing_started: false,
            safety_latch_triggered: false,
        };
        latch_start(&mut channel.latch, &mut data);
        match &profile.config.function.kind {
            FunctionKind::Identity => identity_pre_process(&mut data, source_value),
            FunctionKind::Standard { .. } => standard_pre_process(
                channel
                    .standard
                    .as_mut()
                    .expect("standard state exists for a standard function"),
                &mut data,
                source_value,
            ),
        }
        // The graph processor: interpolate the curve at the temp the chain settled on. A
        // hysteresis hold tick leaves `temp` None; the profile then still targets the duty at
        // the last accepted temperature (identity functions always carry a temp).
        let target_duty = match data.temp {
            Some(temp) => {
                let duty = interpolate_profile(&profile.curve, temp);
                data.duty = Some(duty);
                Some(duty)
            }
            None => channel
                .standard
                .as_ref()
                .map(|standard| interpolate_profile(&profile.curve, standard.last_applied_temp)),
        };
        threshold_post_process(&mut channel.threshold, &mut data);
        // From rest the steps would climb through duties below the stop duty, which all mean 0%:
        // the fan would rest for as long as that takes. It goes to the stop duty at once.
        if let (Some(next), Some(target)) = (data.duty, target_duty)
            && next < channel.stop_duty && target >= channel.stop_duty
        {
            data.duty = Some(channel.stop_duty);
            if let Some(last) = channel.threshold.last_manual_speeds_set.back_mut() { *last = channel.stop_duty; }
        }
        if let Some(standard) = channel.standard.as_mut() {
            standard_post_process(standard, data.duty);
        }
        latch_end(&mut channel.latch, &mut data);
        // A held graph keeps its last step-limited demand. Reapply the header
        // limits to that demand so a floor edit can start or stop the fan.
        // Feeding back last_written here would keep a boost or an old floor.
        let (before, boosted) = (channel.last_written, channel.last_written > channel.settled);
        let demand = data.duty.or_else(|| channel.threshold.last_manual_speeds_set.back().copied());
        let applied = demand.map(|duty| Self::apply_limits(channel, duty, target_duty.unwrap_or(duty), now_secs));
        ChannelCommand {
            controlled: true,
            target_duty: target_duty.map(f32::from),
            applied_duty: applied,
            // The end of a Start is written even if hysteresis holds the duty.
            write: data.duty.is_some() || (boosted && applied != before),
            failsafe: source_value.is_some_and(|temp| temp >= CRITICAL_TEMP),
        }
    }
}

/// Fills the engine-owned parts of a shared status block from one tick's output and the tick's
/// inputs. RPM, `pwm_raw`, `manual`, `state`, `tick` and the times are the daemon's to fill and
/// are left untouched.
pub fn fill_status(output: &TickOutput, inputs: &Inputs, block: &mut StatusBlock) {
    block.cpu_package = inputs.cpu_package.unwrap_or(f32::NAN);
    block.gpu_core = inputs.gpu_core.unwrap_or(f32::NAN);
    block.sensor_count = (output.sensors.len().min(MAX_SENSORS)) as u32;
    for (slot, entry) in block.sensors.iter_mut().enumerate() {
        match output.sensors.get(slot) {
            Some((name, value)) => {
                write_padded(&mut entry.name, name);
                entry.value = value.unwrap_or(f32::NAN);
            }
            None => {
                entry.name = [0; NAME_LEN];
                entry.value = f32::NAN;
            }
        }
    }
    for (command, entry) in output.channels.iter().zip(block.channels.iter_mut()) {
        entry.controlled = u8::from(command.controlled);
        entry.target_duty = command.target_duty.unwrap_or(f32::NAN);
        entry.applied_duty = command.applied_duty.map(f32::from).unwrap_or(f32::NAN);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fanctl_core::config::{
        Channel, CustomSensor, Function, MixFunction, SensorKind, SOURCE_CPU_PACKAGE,
        SOURCE_GPU_CORE,
    };

    mod parity { include!("parity.rs"); } // hardware-free recorded inputs

    fn typed(curve: Curve, points: &[(f32,u8)]) -> Config {
        let mut cfg = Config::example();
        cfg.profiles.truncate(1);
        cfg.channels.truncate(1);
        let p = &mut cfg.profiles[0];
        p.curve = curve;
        p.speed_profile = points.to_vec();
        p.function = Function::default();
        p.sensor = SOURCE_CPU_PACKAGE.into();
        cfg.channels[0].min_duty = 0;
        cfg.validate().unwrap();
        cfg
    }

    fn series(c: &Config, temps: &[f32]) -> Vec<u8> {
        let mut engine = Engine::new(c);
        temps.iter().enumerate().map(|(i,&t)| engine.tick(i as f64,
            &Inputs { cpu_package: Some(t), gpu_core: Some(38.0) }).channels[0].applied_duty.unwrap()).collect()
    }

    #[test]
    fn typed_curves_hold_endpoints_and_trigger_remembers_the_crossing() {
        let points = [(40.0, 30), (70.0, 90)];
        assert_eq!(series(&typed(Curve::Flat, &[(0.0, 44)]), &[5., 98., 100.]), [44, 44, 100]);
        assert_eq!(series(&typed(Curve::Linear, &points), &[20., 55., 95., 100.]), [30, 60, 90, 100]);
        assert_eq!(series(&typed(Curve::Trigger { response: 0, response_down: None }, &points), &[55., 40., 55., 70., 55., 40.]), [90,30,30,90,90,30]);
        let out = series(&typed(Curve::Auto, &points), &[30., 45., 45., 40., 39., 70., 100.]);
        assert!(out[2] > out[1] && out[2] == out[3] && out[4] < out[3], "{out:?}");
        assert_eq!(&out[5..], &[90,100]);
    }

    #[test]
    fn nested_mix_and_sync_propagate_failure_and_respect_destination_floor() {
        let mut cfg = typed(Curve::Flat, &[(0.,40)]);
        let mut gpu = cfg.profiles[0].clone();
        gpu.name = "Graphics".into();
        gpu.sensor = SOURCE_GPU_CORE.into();
        gpu.speed_profile[0].1 = 80;
        let mut mix = gpu.clone();
        mix.name = "Mixed".into();
        mix.sensor.clear();
        mix.speed_profile.clear();
        mix.curve = Curve::Mix { first: cfg.profiles[0].name.clone(), second: gpu.name.clone(), operation: Operation::Average, extra: vec![] };
        let mut sync = mix.clone();
        sync.name = "Follower".into();
        sync.curve = Curve::Sync { source: mix.name.clone(), offset: -10, proportional: false };
        cfg.channels[0].profile = Some(sync.name.clone());
        cfg.profiles.extend([gpu,mix,sync]);
        assert_eq!(Config::from_toml(&cfg.to_toml()).unwrap(), cfg);
        assert_eq!(series(&cfg, &[25.,100.]), [50,100]);
        cfg.channels[0].min_duty = 65;
        assert_eq!(series(&cfg, &[25.]), [65]);
        if let Curve::Mix { operation, .. } = &mut cfg.profiles[2].curve { *operation = Operation::Min; }
        let mut engine = Engine::new(&cfg);
        let lost = Inputs { cpu_package: Some(35.), gpu_core: None };
        assert_eq!(engine.tick(0., &lost).channels[0].applied_duty, Some(100));
        cfg.profiles.swap(2,3);
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn file_offset_is_consumed_once_and_cannot_cool_critical_or_missing_data() {
        let mut cfg = typed(Curve::Linear, &[(0.,0), (80.,80)]);
        cfg.sensors = vec![
            CustomSensor { name: "Water".into(), kind: SensorKind::File { slot: 2 } },
            CustomSensor { name: "Adjusted".into(), kind: SensorKind::Offset { source: "Water".into(), degrees: -10., proportional: false } },
        ];
        cfg.profiles[0].sensor = "Adjusted".into();
        assert_eq!(Config::from_toml(&cfg.to_toml()).unwrap(), cfg);
        let mut engine = Engine::new(&cfg);
        let mut files = [None; 16];
        files[1] = Some(60.);
        engine.set_files(files);
        assert_eq!(engine.tick(0., &Inputs::default()).channels[0].applied_duty, Some(50));
        assert_eq!(engine.tick(1., &Inputs::default()).channels[0].applied_duty, Some(100));
        files[1] = Some(100.);
        engine.set_files(files);
        assert_eq!(engine.tick(2., &Inputs::default()).channels[0].applied_duty, Some(100));
        cfg.sensors[0].kind = SensorKind::File { slot: 17 };
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn reload_running_header_preserves_only_the_original_spin_up_window() {
        for duration in [0, 10_000] {
            let mut cfg = typed(Curve::Flat, &[(0., 35)]);
            cfg.channels[0].start_duty = 75;
            cfg.channels[0].start_duration_ms = duration;
            let mut engine = Engine::new(&cfg);
            let tick = |e: &mut Engine, now| {
                e.tick(now, &Inputs { cpu_package: Some(40.), gpu_core: None }).channels[0].applied_duty
            };
            assert_eq!(tick(&mut engine, 0.), Some(75));
            cfg.profiles[0].speed_profile[0].1 = 37;
            engine.reconfigure(&cfg);
            assert_eq!(tick(&mut engine, 5.), Some(if duration == 0 { 37 } else { 75 }));
            assert_eq!(tick(&mut engine, 10.), Some(37));
            cfg.profiles[0].speed_profile[0].1 = 36;
            engine.reconfigure(&cfg);
            assert_eq!(tick(&mut engine, 32.), Some(36));
            assert!(!engine.starting(0, 32.));
            cfg.channels[0].start_duty = 80;
            cfg.channels[0].stop_duty = 40;
            engine.reconfigure(&cfg);
            assert_eq!(tick(&mut engine, 33.), Some(0));
            cfg.channels[0].stop_duty = 30;
            engine.reconfigure(&cfg);
            assert_eq!(tick(&mut engine, 34.), Some(80));
            cfg.channels[0].start_duration_ms = 5000;
            engine.reconfigure(&cfg);
            assert_eq!(tick(&mut engine, 35.), Some(36));
            assert!(!engine.starting(0, 35.));
        }
    }

    #[test]
    fn start_duration_uses_elapsed_time_and_survives_reload_for_dc_fans() {
        for (start, stop) in [(28, 16), (44, 26)] {
            for curve in [Curve::Graph, Curve::Linear] {
                let mut cfg = typed(curve, &[(20., 0), (90., 70)]);
                cfg.profiles[0].function.step_size_max = 100;
                cfg.profiles[0].function.step_size_min = 1;
                cfg.channels[0].start_duty = start;
                cfg.channels[0].stop_duty = stop;
                cfg.channels[0].start_duration_ms = 1500;
                let run = 20. + f32::from(stop);
                let mut engine = Engine::new(&cfg);
                let duty = |e: &mut Engine, now, temp| {
                    e.tick(now, &Inputs { cpu_package: Some(temp), gpu_core: None }).channels[0].applied_duty.unwrap()
                };
                assert_eq!(duty(&mut engine, 0., 20.), 0);
                assert_eq!(duty(&mut engine, 1., run), start);
                assert_eq!(duty(&mut engine, 1.2, run), start);
                engine.reconfigure(&cfg);
                assert_eq!(duty(&mut engine, 2.499, run), start);
                assert!(engine.starting(0, 2.499));
                assert!(!engine.starting(0, 2.5));
                assert!(!engine.starting(CHANNEL_COUNT, 2.499));
                assert_eq!(duty(&mut engine, 2.5, run), stop);
                assert_eq!(duty(&mut engine, 3., 20.), 0);
                assert_eq!(duty(&mut engine, 4., run), start);
                assert_eq!(duty(&mut engine, 4.2, 80.), 60);
                assert_eq!(duty(&mut engine, 4.4, 20.), 0);
                assert!(!engine.starting(0, 4.4));
                assert_eq!(duty(&mut engine, 5., run), start);
                assert_eq!(duty(&mut engine, 5.7, run), start);
                assert_eq!(duty(&mut engine, 6., 100.), 100);
            }
        }
    }

    #[test]
    fn start_duration_does_not_feed_the_destination_step_limiter() {
        let mut cfg = typed(Curve::Flat, &[(0., 20)]);
        cfg.channels[0].start_duty = 50;
        cfg.channels[0].start_duration_ms = 2000;
        let f = &mut cfg.profiles[0].function;
        f.step_size_min_decreasing = 1;
        f.step_size_max_decreasing = 2;
        assert_eq!(series(&cfg, &[30.; 4]), [50, 50, 20, 20]);
        cfg.channels[0].min_duty = 60;
        assert_eq!(series(&cfg, &[30.; 3]), [60, 60, 60]);
    }

    #[test]
    fn a_start_given_again_never_leaves_a_step_limited_fan_behind() {
        // Low duty 10% under a Minimum of 30%, then five points more per poll of five seconds.
        for duration_ms in [0, 2_000, 10_000] {
            let mut cfg = typed(Curve::Trigger { response: 0, response_down: None }, &[(40., 10), (70., 100)]);
            let f = &mut cfg.profiles[0].function;
            (f.step_size_max, f.step_size_min_decreasing, f.step_size_max_decreasing) = (5, 1, 100);
            let channel = &mut cfg.channels[0];
            (channel.min_duty, channel.start_duty, channel.start_duration_ms) = (30, 40, duration_ms);
            let run = |again: Option<usize>| {
                let mut engine = Engine::new(&cfg);
                (0..24).map(|i| {
                    if again == Some(i) { assert!(engine.start_again(0)); }
                    let temp = if i < 6 { 30. } else { 80. };
                    engine.tick(5. * i as f64, &Inputs { cpu_package: Some(temp), gpu_core: None }).channels[0].applied_duty.unwrap()
                }).collect::<Vec<_>>()
            };
            let plain = run(None);
            for at in 4..7 {
                let again = run(Some(at));
                assert!(again.iter().zip(&plain).all(|(again, plain)| again >= plain), "{duration_ms} ms, at {at}:\n{again:?}\n{plain:?}");
            }
        }
    }

    #[test]
    fn every_mix_of_minimum_stop_start_and_steps_reaches_what_its_curve_asks_for() {
        // Long enough for steps of one point, and for the longest Start.
        const PHASES: [(usize, f32); 4] = [(12, 30.), (120, 80.), (120, 30.), (120, 80.)];
        const FALLING: std::ops::Range<usize> = 132..252;
        let trigger = Curve::Trigger { response: 0, response_down: None };
        let mut checked = 0;
        for (curve, low) in [(Curve::Graph, 0), (Curve::Graph, 25), (trigger.clone(), 0), (trigger, 25)] {
            for (min_duty, stop_duty) in [0, 20, 50].into_iter().flat_map(|min| [0, 30, 40, 60].map(|stop| (min, stop))) {
                for (start_duty, start_duration_ms) in [(45, 0), (45, 10_000), (80, 0), (80, 10_000)] {
                    for (up, down) in [(1, 1), (1, 100), (8, 1), (8, 100), (100, 1), (100, 100)] {
                        let mut cfg = typed(curve.clone(), &[(40., low), (70., 100)]);
                        let f = &mut cfg.profiles[0].function;
                        (f.step_size_min, f.step_size_max, f.step_size_min_decreasing, f.step_size_max_decreasing) = (1, up, 1, down);
                        let channel = &mut cfg.channels[0];
                        (channel.min_duty, channel.stop_duty) = (min_duty, stop_duty);
                        (channel.start_duty, channel.start_duration_ms) = (start_duty, start_duration_ms);
                        if cfg.validate().is_err() { continue; }
                        checked += 1;
                        let what = format!("{curve:?} from {low}%, Minimum {min_duty}, Stop {stop_duty}, Start {start_duty} for {start_duration_ms} ms, steps {up} up and {down} down");
                        let run = |poke: fn(&mut Engine)| {
                            let mut engine = Engine::new(&cfg);
                            let mut out = Vec::new();
                            for (ticks, temp) in PHASES {
                                for _ in 0..ticks {
                                    if out.len() % 7 == 6 { poke(&mut engine); }
                                    let inputs = Inputs { cpu_package: Some(temp), gpu_core: None };
                                    out.push(engine.tick(out.len() as f64, &inputs).channels[0].applied_duty.unwrap());
                                }
                            }
                            out
                        };
                        let plain = run(|_| {});
                        let rest = if low < stop_duty { min_duty } else { min_duty.max(low) };
                        assert_eq!([plain[11], plain[131], plain[251], plain[371]], [rest, 100, rest, 100], "{what}: {plain:?}");
                        assert!(plain.iter().all(|duty| *duty >= stop_duty || [min_duty, start_duty].contains(duty)), "{what}: {plain:?}");
                        assert!(plain.windows(2).all(|pair| pair[0] > 0 || pair[1] == 0 || pair[1] >= start_duty), "{what}: {plain:?}");
                        // A Start given again only ever raises the duty, and never on the way to rest.
                        for again in [run(|engine| { engine.start_again(0); }), run(|engine| engine.restart(0))] {
                            assert!(again.iter().zip(&plain).all(|(again, plain)| again >= plain), "{what}:\n{again:?}\n{plain:?}");
                            if rest == 0 { assert_eq!(again[FALLING], plain[FALLING], "{what}"); }
                        }
                    }
                }
            }
        }
        assert!(checked > 500, "{checked} valid configurations");
    }

    #[test]
    fn typed_curves_apply_start_stop_and_combine_file_and_board_sensors() {
        let mut cfg = typed(Curve::Linear, &[(20., 0), (80., 60)]);
        cfg.sensors = vec![
            CustomSensor { name: "Board".into(), kind: SensorKind::BoardTemperature { input: 2 } },
            CustomSensor { name: "Water".into(), kind: SensorKind::File { slot: 1 } },
            CustomSensor {
                name: "Peak".into(),
                kind: SensorKind::Mix { mix_function: MixFunction::Max, sources: vec!["Board".into(), "Water".into()] },
            },
        ];
        cfg.profiles[0].sensor = "Peak".into();
        cfg.channels[0].start_duty = 40;
        cfg.channels[0].stop_duty = 20;
        let mut engine = Engine::new(&cfg);
        let mut step = |t: f64, board_t2: Option<u8>, file1: Option<f32>| {
            let mut files = [None; 16];
            files[0] = file1;
            engine.set_files(files);
            engine.tick_with_board(t, &Inputs::default(), &[None, board_t2, None]).channels[0].applied_duty
        };
        assert_eq!(step(0., Some(35), Some(30.)), Some(0));
        assert_eq!(step(1., Some(40), Some(30.)), Some(40));
        assert_eq!(step(2., Some(40), Some(30.)), Some(20));
        assert_eq!(step(3., Some(35), Some(30.)), Some(0));
        assert_eq!(step(4., None, Some(30.)), Some(100));
    }

    struct Runner {
        engine: Engine,
        seconds: f64,
    }

    impl Runner {
        fn new(config: &Config) -> Self {
            Self { engine: Engine::with_headers(config, Some(fanctl_core::board::MSI_MPG_Z790_CARBON_WIFI.headers)), seconds: 0.0 }
        }
        fn tick(&mut self, cpu: Option<f32>, gpu: Option<f32>) -> &TickOutput {
            self.seconds += 1.0;
            self.engine.tick(self.seconds, &Inputs { cpu_package: cpu, gpu_core: gpu })
        }
    }

    fn sensor_value(output: &TickOutput, name: &str) -> f32 {
        output
            .sensors
            .iter()
            .find(|(sensor_name, _)| sensor_name == name)
            .and_then(|(_, value)| *value)
            .unwrap_or_else(|| panic!("sensor {name} missing"))
    }

    /// Consecutive-different values: what CoolerControl's tests see as `set_speeds` writes
    /// (this engine's `applied_duty` repeats the held duty on skipped ticks).
    fn dedup(applied: &[u8]) -> Vec<u8> {
        let mut result = Vec::with_capacity(applied.len());
        for &duty in applied {
            if result.last() != Some(&duty) {
                result.push(duty);
            }
        }
        result
    }

    /// One profile on channel 0 reading `cpu_package`, no floors — the shape of CoolerControl's
    /// `engine/tests.rs` scenarios.
    fn flat_engine(curve: Vec<(f32, u8)>, function: Function) -> Engine {
        Engine::new(&Config {
            poll_interval_ms: 1000,
            nvidia_profile: None,
            sensors: vec![],
            tray_sensors: vec![],
            profiles: vec![Profile {
                curve: Default::default(),
                name: "Test Profile".into(),
                sensor: SOURCE_CPU_PACKAGE.into(),
                speed_profile: curve,
                function,
            }],
            channels: vec![Channel {
                index: 0,
                name: "fan1".into(),
                profile: Some("Test Profile".into()),
                min_duty: 0,
                start_duty: 0, start_duration_ms: 0, stop_duty: 0, case_fan: false,
                tach: true,
            }],
            fan_layout: Vec::new(),
        })
    }

    fn run_ticks(engine: &mut Engine, cpu_temps: &[Option<f32>]) -> Vec<u8> {
        let mut seconds = 0.0;
        let mut applied = Vec::with_capacity(cpu_temps.len());
        for &temp in cpu_temps {
            seconds += 1.0;
            let output = engine.tick(seconds, &Inputs { cpu_package: temp, gpu_core: Some(30.0) });
            applied.push(
                output.channels[0]
                    .applied_duty
                    .expect("a controlled channel always has a duty"),
            );
        }
        applied
    }

    /// Per tick, the duty CoolerControl would have written (`None` = no write), so tests can
    /// assert on writes as its `set_speeds` tests do.
    fn run_ticks_writes(engine: &mut Engine, cpu_temps: &[Option<f32>]) -> Vec<Option<u8>> {
        let mut seconds = 0.0;
        cpu_temps
            .iter()
            .map(|&temp| {
                seconds += 1.0;
                let output = engine.tick(seconds, &Inputs { cpu_package: temp, gpu_core: Some(30.0) });
                let command = output.channels[0];
                command.write.then(|| command.applied_duty.expect("a write carries a duty"))
            })
            .collect()
    }

    fn standard_function(response_delay: u8, deviance: f32, only_downward: bool) -> Function {
        standard_function_with_steps(response_delay, deviance, only_downward, 2, 100)
    }

    fn standard_function_with_steps(
        response_delay: u8,
        deviance: f32,
        only_downward: bool,
        step_size_min: u8,
        step_size_max: u8,
    ) -> Function {
        Function {
            step_size_min,
            step_size_max,
            kind: FunctionKind::Standard {
                deviance: Some(deviance),
                only_downward: Some(only_downward),
                response_delay: Some(response_delay),
                deviance_decreasing: None,
                response_delay_decreasing: None,
                ignore_hysteresis_at_limits: None,
            },
            ..Default::default()
        }
    }

    fn standard_function_with_asymmetric_steps(
        response_delay: u8,
        deviance: f32,
        only_downward: bool,
        step_size_min: u8,
        step_size_max: u8,
        step_size_min_decreasing: u8,
        step_size_max_decreasing: u8,
    ) -> Function {
        Function {
            step_size_min,
            step_size_max,
            step_size_min_decreasing,
            step_size_max_decreasing,
            kind: FunctionKind::Standard {
                deviance: Some(deviance),
                only_downward: Some(only_downward),
                response_delay: Some(response_delay),
                deviance_decreasing: None,
                response_delay_decreasing: None,
                ignore_hysteresis_at_limits: None,
            },
            ..Default::default()
        }
    }

    fn latch_counter(engine: &Engine) -> u8 {
        engine.channels[0]
            .as_ref()
            .expect("channel 0 controlled")
            .latch
            .no_duty_set_counter
    }

    // ---- Ports of CoolerControl engine/tests.rs scenarios ----

    #[test]
    fn fan_group_drives_all_members_from_one_profile_or_releases_all() {
        let mut cfg = Config::from_toml(&format!("fan_layout = [[2,3,4]]\n{}", Config::example().to_toml())).unwrap();
        cfg.fan_layout[0].profile = Some("CPU".into());
        let engine = Engine::new(&cfg);
        for ch in &engine.channels[2..5] {
            assert_eq!(ch.as_ref().unwrap().profile_index, 0);
        }
        cfg.fan_layout[0].profile = None;
        assert!(Engine::new(&cfg).channels[2..5].iter().all(Option::is_none));
    }

    #[test]
    fn test_simple_profile_speeds() {
        let mut engine = flat_engine(vec![(30.0, 50), (50.0, 75), (70.0, 100)], Function::default());
        let applied = run_ticks(&mut engine, &[Some(30.0), Some(50.0), Some(70.0)]);
        assert_eq!(dedup(&applied), vec![50, 75, 100]);
    }

    #[test]
    fn test_initial_application() {
        let mut engine = flat_engine(vec![(30.0, 50), (50.0, 75), (70.0, 100)], Function::default());
        let applied = run_ticks(&mut engine, &[Some(50.0)]);
        assert_eq!(dedup(&applied), vec![75]);
    }

    /// CoolerControl's `test_safety_latch_fires`: with the duty settled, the latch fires after
    /// 30 skipped ticks and the duty is written again. The rewrite carries the same value, so
    /// the observable here is the latch counter (the value-visible variant is
    /// `test_safety_latch_fires_despite_duty_thresholds`).
    #[test]
    fn test_safety_latch_fires() {
        let mut engine = flat_engine(vec![(30.0, 50), (50.0, 75), (70.0, 100)], Function::default());
        let applied = run_ticks(&mut engine, &[Some(50.0); 30]);
        assert!(applied.iter().all(|&duty| duty == 75));
        assert_eq!(latch_counter(&engine), 29, "30 ticks minus the first application");
        let applied = run_ticks(&mut engine, &[Some(50.0), Some(50.0)]);
        assert!(applied.iter().all(|&duty| duty == 75));
        assert_eq!(latch_counter(&engine), 0, "tick 32 fired the latch and reset the counter");
    }

    #[test]
    fn test_safety_latch_fires_despite_duty_thresholds() {
        // The safety latch applies whatever duty is due, so the target duty is hit even if
        // it's 1% away from the currently applied duty.
        let function = Function { step_size_min: 5, step_size_max: 10, ..Default::default() };
        let mut engine = flat_engine(vec![(30.0, 50), (50.0, 75), (100.0, 100)], function);
        let mut temps = vec![Some(30.0)];
        temps.extend(std::iter::repeat_n(Some(32.0), 31));
        let applied = run_ticks(&mut engine, &temps);
        assert_eq!(dedup(&applied), vec![50, 53]);
    }

    #[test]
    fn test_duty_thresholds() {
        let function = Function { step_size_min: 5, step_size_max: 10, ..Default::default() };
        let mut engine = flat_engine(vec![(30.0, 50), (50.0, 75), (100.0, 100)], function);
        let mut temps = vec![Some(30.0), Some(31.0), Some(32.0), Some(33.0), Some(34.0)];
        temps.extend([Some(50.0), Some(65.0), Some(80.0), Some(95.0)]);
        temps.extend(std::iter::repeat_n(Some(95.0), 16));
        let applied = run_ticks(&mut engine, &temps);
        assert_eq!(dedup(&applied), vec![50, 55, 65, 75, 85, 95]);
    }

    #[test]
    fn test_standard_function_zero_delay_response() {
        let function = standard_function(0, 2.0, false);
        let mut engine =
            flat_engine(vec![(20.0, 25), (40.0, 50), (60.0, 75), (80.0, 100)], function);
        let applied = run_ticks(&mut engine, &[Some(40.0)]);
        assert_eq!(
            dedup(&applied),
            vec![50],
            "with response_delay=0, speed should apply on first cycle"
        );
    }

    #[test]
    fn test_standard_function_delay_respected() {
        let function = standard_function(3, 2.0, false);
        let mut engine =
            flat_engine(vec![(20.0, 25), (40.0, 50), (60.0, 75), (80.0, 100)], function);
        let applied = run_ticks(&mut engine, &[Some(20.0), Some(60.0), Some(60.0), Some(60.0)]);
        let changes = dedup(&applied);
        assert_eq!(changes.first(), Some(&25), "first cycle should apply initial temp speed");
        assert_eq!(changes.last(), Some(&75), "speed should change after response delay");
    }

    #[test]
    fn test_standard_function_spike_normalization() {
        let function = standard_function(3, 2.0, false);
        let mut engine =
            flat_engine(vec![(20.0, 25), (40.0, 50), (60.0, 75), (80.0, 100)], function);
        let mut temps = vec![Some(40.0), Some(40.0), Some(40.0), Some(40.0)];
        temps.extend([Some(44.0), Some(41.0), Some(41.0)]);
        let writes = run_ticks_writes(&mut engine, &temps);
        assert_eq!(writes[0], Some(50), "warmup applies 50% right away");
        assert!(
            writes[4..].iter().all(Option::is_none),
            "spike normalization should prevent any write: {writes:?}"
        );
    }

    // ---- mdfan: separate up/down values and the "held for the whole window" rule ----

    fn directional_function(delay_up: u8, delay_down: u8, deviance_up: f32, deviance_down: f32) -> Function {
        Function {
            kind: FunctionKind::Standard {
                deviance: Some(deviance_up),
                only_downward: Some(false),
                response_delay: Some(delay_up),
                deviance_decreasing: Some(deviance_down),
                response_delay_decreasing: Some(delay_down),
                ignore_hysteresis_at_limits: None,
            },
            ..Default::default()
        }
    }

    const LINEAR_CURVE: [(f32, u8); 4] = [(20.0, 25), (40.0, 50), (60.0, 75), (80.0, 100)];

    #[test]
    fn a_spike_that_ended_within_the_delay_is_never_applied() {
        // CoolerControl's oldest-reading rule applies this 2 s spike one tick after it ended
        // (the stack is [80, 80, 40] then); Fan Control's response time does the same.
        let mut engine = flat_engine(LINEAR_CURVE.to_vec(), standard_function(3, 2.0, false));
        let mut temps = vec![Some(40.0); 4];
        temps.extend([Some(80.0), Some(80.0)]);
        temps.extend(vec![Some(40.0); 6]);
        let writes = run_ticks_writes(&mut engine, &temps);
        assert_eq!(writes[0], Some(50));
        assert!(writes[1..].iter().all(Option::is_none), "the spike must not reach the fan: {writes:?}");
    }

    #[test]
    fn noise_flipping_sides_of_the_band_is_never_applied() {
        // ±3 °C around 60 with a 2 °C band: each reading is outside the band, but never on the
        // same side for the whole 3 s window.
        let mut engine = flat_engine(LINEAR_CURVE.to_vec(), standard_function(3, 2.0, false));
        let mut temps = vec![Some(60.0); 4];
        temps.extend([63.0, 57.0, 63.0, 57.0, 63.0, 57.0, 63.0, 57.0].map(Some));
        let writes = run_ticks_writes(&mut engine, &temps);
        assert_eq!(writes[0], Some(75));
        assert!(writes[1..].iter().all(Option::is_none), "noise must not reach the fan: {writes:?}");
    }

    #[test]
    fn rises_and_falls_wait_for_their_own_delay() {
        let mut engine = flat_engine(LINEAR_CURVE.to_vec(), directional_function(3, 8, 2.0, 2.0));
        let mut temps = vec![Some(40.0); 4];
        temps.extend(vec![Some(60.0); 3]);
        temps.extend(vec![Some(40.0); 10]);
        let writes = run_ticks_writes(&mut engine, &temps);
        assert_eq!(writes[0], Some(50));
        assert!(writes[1..6].iter().all(Option::is_none), "{writes:?}");
        assert_eq!(writes[6], Some(75), "the rise applies once it held for 3 s");
        assert!(writes[7..14].iter().all(Option::is_none), "the fall waits 8 s: {writes:?}");
        assert_eq!(writes[14], Some(50), "the fall applies once it held for 8 s");
        assert!(writes[15..].iter().all(Option::is_none), "{writes:?}");
    }

    #[test]
    fn rises_and_falls_use_their_own_band() {
        // 2 °C band up, 4 °C down, no delay: +3 follows, -3 holds, -5 follows.
        let mut engine = flat_engine(LINEAR_CURVE.to_vec(), directional_function(1, 1, 2.0, 4.0));
        let writes = run_ticks_writes(&mut engine, &[Some(50.0), Some(53.0), Some(50.0), Some(48.0)]);
        assert_eq!(writes[0], Some(63), "50 °C on the curve");
        assert_eq!(writes[1], Some(66), "a 3 °C rise is outside the 2 °C band");
        assert_eq!(writes[2], None, "a 3 °C fall is inside the 4 °C band");
        assert_eq!(writes[3], Some(60), "a 5 °C fall is outside it");
    }

    // ---- mdfan: Fan Control's "Ignore hysteresis at limits" ----

    /// A standard response with the hysteresis exception at curve limits enabled.
    fn standard_function_at_limits(response_delay: u8, deviance: f32) -> Function {
        let mut function = standard_function(response_delay, deviance, false);
        if let FunctionKind::Standard { ignore_hysteresis_at_limits, .. } = &mut function.kind {
            *ignore_hysteresis_at_limits = Some(true);
        }
        function
    }

    /// A curve with steep end segments, so sitting one degree inside an end leaves the duty
    /// clearly short of what the end gives, and past the 2 % smallest step: 21 °C reads 13 %
    /// against the 10 % of the 20 °C end, 79 °C reads 96 % against the 100 % of the 80 °C end.
    const STEEP_ENDS: [(f32, u8); 4] = [(20.0, 10), (30.0, 40), (70.0, 55), (80.0, 100)];

    #[test]
    fn without_the_flag_a_reading_holding_at_an_end_is_held_back_by_the_band() {
        // The old rule, at both ends: a reading that sits on the curve's end temperature but
        // within the deviance band of the accepted one never moves the duty, so it stops short
        // of the end of the curve (Fan Control's "hysteresis leaves a steady offset").
        let mut engine = flat_engine(STEEP_ENDS.to_vec(), standard_function(3, 2.0, false));
        let mut temps = vec![Some(79.0)];
        temps.extend(vec![Some(80.0); 6]);
        temps.extend(vec![Some(21.0); 4]);
        temps.extend(vec![Some(20.0); 6]);
        let writes = run_ticks_writes(&mut engine, &temps);
        assert_eq!(writes[0], Some(96), "79 °C on the curve");
        assert!(
            writes[1..7].iter().all(Option::is_none),
            "80 °C held at the top end is inside the 2 °C band of 79: {writes:?}"
        );
        assert_eq!(writes[9], Some(13), "the fall to 21 °C applies through the band");
        assert!(
            writes[10..].iter().all(Option::is_none),
            "20 °C held at the bottom end is inside the band of 21: {writes:?}"
        );
    }

    #[test]
    fn at_the_top_end_the_duty_reaches_the_curve_maximum_within_the_up_delay() {
        // Same scenario with the flag on: the band no longer holds at the end, but the reading
        // must still hold there for the whole up window, so the write lands on the third 80.
        let mut engine = flat_engine(STEEP_ENDS.to_vec(), standard_function_at_limits(3, 2.0));
        let mut temps = vec![Some(79.0)];
        temps.extend(vec![Some(80.0); 6]);
        let writes = run_ticks_writes(&mut engine, &temps);
        assert_eq!(writes[0], Some(96));
        assert!(writes[1..3].iter().all(Option::is_none), "the up delay still applies: {writes:?}");
        assert_eq!(writes[3], Some(100), "3 s held at the 80 °C end applies without the band");
        assert!(writes[4..].iter().all(Option::is_none), "and then it has settled: {writes:?}");
    }

    #[test]
    fn at_the_bottom_end_the_duty_reaches_the_curve_minimum_within_the_down_delay() {
        let mut engine = flat_engine(STEEP_ENDS.to_vec(), standard_function_at_limits(3, 2.0));
        let mut temps = vec![Some(21.0)];
        temps.extend(vec![Some(20.0); 6]);
        let writes = run_ticks_writes(&mut engine, &temps);
        assert_eq!(writes[0], Some(13), "21 °C on the curve");
        assert!(writes[1..3].iter().all(Option::is_none), "the down delay still applies: {writes:?}");
        assert_eq!(writes[3], Some(10), "3 s held at the 20 °C end applies without the band");
        assert!(writes[4..].iter().all(Option::is_none), "{writes:?}");
    }

    #[test]
    fn a_spike_to_an_end_that_ends_within_the_delay_is_still_never_applied() {
        // Fan Control's response-time counters only fire after Value ticks at the end
        // (docs/03-engine.md §2.2), so a short spike applies there either way; mdfan's
        // held-window rule reads the same and is kept on purpose.
        let mut engine = flat_engine(STEEP_ENDS.to_vec(), standard_function_at_limits(3, 2.0));
        let mut temps = vec![Some(79.0); 4];
        temps.extend([Some(80.0), Some(80.0)]);
        temps.extend(vec![Some(79.0); 4]);
        let writes = run_ticks_writes(&mut engine, &temps);
        assert_eq!(writes[0], Some(96));
        assert!(writes[1..].iter().all(Option::is_none), "the spike must not reach the fan: {writes:?}");
    }

    #[test]
    fn a_dip_below_the_end_restarts_the_wait_at_it() {
        // A reading below the end is a tick the band governs again: the window of
        // at-the-end readings must start over.
        let mut engine = flat_engine(STEEP_ENDS.to_vec(), standard_function_at_limits(3, 2.0));
        let mut temps = vec![Some(79.0)];
        temps.extend([Some(80.0), Some(80.0), Some(79.0)]);
        temps.extend(vec![Some(80.0); 4]);
        let writes = run_ticks_writes(&mut engine, &temps);
        assert_eq!(writes[0], Some(96));
        assert!(
            writes[1..6].iter().all(Option::is_none),
            "no window without three 80s in a row holds: {writes:?}"
        );
        assert_eq!(writes[6], Some(100));
    }

    #[test]
    fn the_step_limits_still_apply_at_an_end() {
        // The bypass only picks the target; the post-processor still ramps to it by at most
        // the max step per tick.
        let function = Function {
            step_size_min: 1,
            step_size_max: 2,
            kind: FunctionKind::Standard {
                deviance: Some(2.0),
                only_downward: Some(false),
                response_delay: Some(3),
                deviance_decreasing: None,
                response_delay_decreasing: None,
                ignore_hysteresis_at_limits: Some(true),
            },
            ..Default::default()
        };
        let mut engine = flat_engine(STEEP_ENDS.to_vec(), function);
        let mut temps = vec![Some(40.0); 4];
        temps.extend(vec![Some(80.0); 40]);
        let applied = run_ticks(&mut engine, &temps);
        assert_eq!(applied[0], 44, "40 °C on the curve");
        assert_eq!(applied[6], 46, "the first accepted step is one max step above 44, not 100");
        for index in 6..34 {
            assert_eq!(
                applied[index + 1],
                (applied[index] + 2).min(100),
                "every step at the end is still the 2 % max step at index {index}"
            );
        }
        assert_eq!(applied[34], 100, "the ramp reaches the curve's top duty");
        assert_eq!(applied[43], 100);
    }

    #[test]
    fn a_rise_applies_the_level_that_held_not_the_newest_reading() {
        // Readings 55, 54, 58 after a settled 40: with a 3 s window the rise is accepted on
        // the third high reading, at the lowest of the window (54 °C), not the newest.
        let mut engine = flat_engine(LINEAR_CURVE.to_vec(), standard_function(3, 2.0, false));
        let mut temps = vec![Some(40.0); 4];
        temps.extend([Some(55.0), Some(54.0), Some(58.0)]);
        let writes = run_ticks_writes(&mut engine, &temps);
        assert_eq!(writes[6], Some(68), "54 °C on the curve");
    }

    #[test]
    fn unset_decreasing_values_fall_back_to_the_common_ones() {
        let explicit = directional_function(3, 3, 2.0, 2.0);
        let mut fallback = explicit.clone();
        if let FunctionKind::Standard { deviance_decreasing, response_delay_decreasing, .. } = &mut fallback.kind {
            *deviance_decreasing = None;
            *response_delay_decreasing = None;
        }
        let mut temps = vec![Some(40.0); 4];
        temps.extend(vec![Some(60.0); 4]);
        temps.extend([Some(57.0), Some(57.0), Some(57.0), Some(50.0), Some(50.0), Some(50.0)]);
        let a = run_ticks_writes(&mut flat_engine(LINEAR_CURVE.to_vec(), explicit), &temps);
        let b = run_ticks_writes(&mut flat_engine(LINEAR_CURVE.to_vec(), fallback), &temps);
        assert_eq!(a, b);
    }

    #[test]
    fn test_only_downward_delays_decrease() {
        // The duty-based bypass must not fire on a drop: the target duty is lower
        // than the current duty, so the hysteresis delay is respected.
        let function = standard_function_with_steps(5, 2.0, true, 2, 100);
        let mut engine = flat_engine(vec![(20.0, 25), (50.0, 50), (90.0, 100)], function);
        let mut temps = vec![Some(80.0); 7];
        temps.extend(vec![Some(50.0); 5]);
        let writes = run_ticks_writes(&mut engine, &temps);
        assert_eq!(writes[0], Some(88), "warmup applies the 80C target right away");
        assert!(
            writes[7..=10].iter().all(Option::is_none),
            "no write before the response delay elapsed: {writes:?}"
        );
        assert_eq!(writes[11], Some(50), "duty matches the profile target at 50C after the delay");
    }

    #[test]
    fn test_only_downward_no_oscillation_with_temp_noise() {
        // The bypass requires target_duty >= last_duty + step_min, so noise that creates duty
        // diffs below step_min is filtered out.
        let function = standard_function_with_steps(3, 2.0, true, 5, 100);
        let mut engine = flat_engine(vec![(20.0, 25), (50.0, 50), (90.0, 100)], function);
        let mut temps = vec![Some(80.0); 5];
        temps.extend(vec![Some(50.0); 5]);
        temps.extend([51.0, 49.0, 52.0, 48.0, 50.0, 51.0, 49.0, 50.0, 52.0, 50.0].map(Some));
        let writes = run_ticks_writes(&mut engine, &temps);
        assert_eq!(writes[..10].iter().flatten().last(), Some(&50), "settled on 50% after the drop");
        assert!(
            writes[10..].iter().all(Option::is_none),
            "temp noise should not cause any write: {:?}",
            &writes[10..]
        );
    }

    #[test]
    fn test_standard_function_continues_stepping_up_with_small_steps() {
        // Issue #602: with a max step of 1% the ramp must advance one step per cycle once the
        // temp is accepted, instead of waiting on the 30 second safety latch.
        // Two cycles flush the hysteresis stack, the third accepts 75C and steps, and from
        // there every cycle steps exactly +1%.
        let function = standard_function_with_asymmetric_steps(3, 2.0, false, 1, 1, 1, 1);
        let mut engine = flat_engine(vec![(40.0, 30), (60.0, 45), (75.0, 65), (85.0, 100)], function);
        let mut temps = vec![Some(45.0); 10];
        temps.extend(vec![Some(75.0); 60]);
        let applied = run_ticks(&mut engine, &temps);
        assert_eq!(applied[0], 34, "the 45C target of 34% applies on the first cycle");
        assert_eq!(&applied[10..=11], &[34, 34], "the stack holds while 75C is not yet accepted");
        assert_eq!(applied[12], 35, "then the limiter takes its first 1% step");
        for index in 12..42 {
            assert_eq!(
                applied[index + 1],
                applied[index] + 1,
                "every step must be exactly the 1% max increasing step at index {index}"
            );
        }
        assert_eq!(applied[69], 65, "the ramp settles exactly on the 75C target");
    }

    #[test]
    fn test_standard_function_continues_stepping_down_with_small_steps() {
        // Issue #602, downward: 1% max decreasing step, one step per cycle.
        let function = standard_function_with_asymmetric_steps(3, 2.0, false, 1, 100, 1, 1);
        let mut engine = flat_engine(vec![(40.0, 30), (60.0, 45), (75.0, 65), (85.0, 100)], function);
        let mut temps = vec![Some(75.0); 6];
        temps.extend(vec![Some(45.0); 20]);
        let applied = run_ticks(&mut engine, &temps);
        assert_eq!(applied[0], 65, "the 75C target of 65% applies on the first cycle");
        assert_eq!(&applied[6..=7], &[65, 65], "the stack holds while 45C is not yet accepted");
        assert_eq!(applied[8], 64, "then the limiter takes its first 1% step down");
        for index in 8..25 {
            assert_eq!(
                applied[index + 1],
                applied[index] - 1,
                "every step must be exactly the 1% max decreasing step at index {index}"
            );
        }
    }

    #[test]
    fn test_standard_function_stops_stepping_at_target() {
        // The 31 step ramp gets far more cycles than it needs and must settle exactly.
        let function = standard_function_with_asymmetric_steps(3, 2.0, false, 1, 100, 1, 1);
        let mut engine = flat_engine(vec![(40.0, 30), (60.0, 45), (75.0, 65), (85.0, 100)], function);
        let mut temps = vec![Some(75.0); 6];
        temps.extend(vec![Some(45.0); 100]);
        let writes = run_ticks_writes(&mut engine, &temps);
        let ramp: Vec<u8> = writes[6..].iter().flatten().copied().collect();
        assert_eq!(ramp.last().copied(), Some(34), "ramp must settle exactly on the 45C target");
        assert!(
            ramp.iter().all(|duty| (34..65).contains(duty)),
            "every ramp write lies between the two targets: {ramp:?}"
        );
        assert!(
            ramp.windows(2).all(|window| window[1] <= window[0]),
            "a downward ramp must never step back up: {ramp:?}"
        );
    }

    #[test]
    fn test_standard_function_holds_within_deadband_when_not_clamped() {
        // Without a max clamp the limiter reaches the target in a single write, so a later
        // temp drift inside the deviance band must apply nothing at all.
        let function = standard_function_with_steps(3, 2.0, false, 1, 100);
        let mut engine = flat_engine(vec![(40.0, 30), (60.0, 45), (75.0, 65), (85.0, 100)], function);
        let mut temps = vec![Some(60.0); 6];
        temps.extend(vec![Some(61.0); 20]);
        let writes = run_ticks_writes(&mut engine, &temps);
        assert_eq!(writes[0], Some(45), "warmup applies 45% right away");
        assert!(
            writes[6..].iter().all(Option::is_none),
            "drift inside the deviance band must not write anything: {writes:?}"
        );
    }

    #[test]
    fn test_bypass_min_at_extremes_reaches_100_below_min_diff() {
        // step_size_min=20 so a +5 final jump would normally be filtered.
        let function = Function {
            step_size_min: 20,
            step_size_max: 100,
            bypass_min_at_extremes: true,
            ..Default::default()
        };
        let mut engine = flat_engine(vec![(20.0, 0), (80.0, 95), (90.0, 100)], function);
        let applied = run_ticks(&mut engine, &[Some(80.0), Some(90.0), Some(90.0), Some(90.0)]);
        assert_eq!(
            dedup(&applied),
            vec![95, 100],
            "bypass should let the fan reach exactly 100% despite step_size_min=20"
        );
    }

    // ---- Scenario tests on Config::example() ----

    #[test]
    fn sensors_report_in_config_order() {
        let mut runner = Runner::new(&Config::example());
        let output = runner.tick(Some(40.0), Some(40.0));
        let names: Vec<&str> = output.sensors.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["CPU Avg", "GPU Avg", "Case Temp"]);
    }

    #[test]
    fn example_constant_40_settles_at_the_curve_low_duties() {
        let mut runner = Runner::new(&Config::example());
        for _ in 0..40 {
            runner.tick(Some(40.0), Some(40.0));
        }
        let output = runner.tick(Some(40.0), Some(40.0));
        let cpu = &output.channels[0];
        assert!(cpu.controlled);
        assert_eq!(cpu.target_duty, Some(30.0), "the curve's low duty at 40C");
        assert_eq!(cpu.applied_duty, Some(30), "the min_duty floor of 30");
        let pump = &output.channels[1];
        assert_eq!(pump.target_duty, Some(70.0));
        assert_eq!(pump.applied_duty, Some(70));
        for index in [2usize, 3, 4] {
            let case = &output.channels[index];
            assert_eq!(case.target_duty, Some(30.0), "channel {index}");
            assert_eq!(case.applied_duty, Some(30), "channel {index} at the case floor");
        }
        for index in [5usize, 6, 7] {
            let bios = &output.channels[index];
            assert!(!bios.controlled, "channel {index}");
            assert_eq!(bios.target_duty, None);
            assert_eq!(bios.applied_duty, None);
        }
        assert!((sensor_value(output, "CPU Avg") - 40.0).abs() < 1e-4);
        assert!((sensor_value(output, "Case Temp") - 40.0).abs() < 1e-4);
    }

    #[test]
    fn example_step_from_40_to_90_rises_at_most_step_size_max_and_reaches_the_curve() {
        let config = Config::example();
        let mut runner = Runner::new(&config);
        for _ in 0..40 {
            runner.tick(Some(40.0), Some(40.0));
        }
        let (mut previous_cpu, mut previous_pump) = (30u8, 70u8);
        for _ in 0..240 {
            let tick = runner.tick(Some(90.0), Some(40.0));
            let cpu = tick.channels[0].applied_duty.expect("applied");
            assert!(
                cpu <= previous_cpu + 4,
                "the CPU fan rose {previous_cpu} -> {cpu} in one tick (step_size_max is 4)"
            );
            let pump = tick.channels[1].applied_duty.expect("applied");
            assert!(
                pump <= previous_pump + 4,
                "pump rose {previous_pump} -> {pump} in one tick (step_size_max is 4)"
            );
            previous_cpu = cpu;
            previous_pump = pump;
        }
        let output = runner.tick(Some(90.0), Some(40.0));
        let cpu_avg = f64::from(sensor_value(output, "CPU Avg"));
        assert!(
            (89.0..=90.0).contains(&cpu_avg),
            "the CPU average should have reached ~90C, got {cpu_avg}"
        );
        let cpu_fan = &output.channels[0];
        let cpu_applied = cpu_fan.applied_duty.expect("applied");
        assert_eq!(cpu_fan.target_duty, Some(f32::from(cpu_applied)), "settled on its own target");
        // The deviance deadband holds the accepted temperature up to ~2C (plus one stack slot)
        // behind the live average, so "reaching the curve" means the settled duty sits between
        // the curve duty at that accepted temperature and the curve duty at the average.
        let curve = normalize_profile(&config.profiles[0].speed_profile, CRITICAL_TEMP, MAX_DUTY_VALUE);
        let lower = interpolate_profile(&curve, (cpu_avg - 3.0).max(20.0));
        let upper = interpolate_profile(&curve, cpu_avg);
        assert!(
            cpu_applied >= lower && cpu_applied <= upper,
            "settled at {cpu_applied}; the curve band over the average is {lower}..{upper}"
        );
        let pump = &output.channels[1];
        let pump_applied = pump.applied_duty.expect("applied");
        assert_eq!(pump.target_duty, Some(f32::from(pump_applied)));
        let pump_curve =
            normalize_profile(&config.profiles[1].speed_profile, CRITICAL_TEMP, MAX_DUTY_VALUE);
        let pump_lower = interpolate_profile(&pump_curve, (cpu_avg - 3.0).max(20.0));
        let pump_upper = interpolate_profile(&pump_curve, cpu_avg);
        assert!(
            pump_applied >= pump_lower && pump_applied <= pump_upper,
            "pump settled at {pump_applied}; its curve band is {pump_lower}..{pump_upper}"
        );
    }

    #[test]
    fn example_dropping_back_falls_at_most_step_size_max_decreasing() {
        let config = Config::example();
        let mut runner = Runner::new(&config);
        for _ in 0..40 {
            runner.tick(Some(40.0), Some(40.0));
        }
        let mut previous_cpu = 0u8;
        let mut previous_pump = 0u8;
        for _ in 0..240 {
            let tick = runner.tick(Some(90.0), Some(40.0));
            previous_cpu = tick.channels[0].applied_duty.expect("applied");
            previous_pump = tick.channels[1].applied_duty.expect("applied");
        }
        assert!(previous_cpu > 30, "the hot phase must have raised the CPU fan");
        for _ in 0..300 {
            let tick = runner.tick(Some(40.0), Some(40.0));
            let cpu = tick.channels[0].applied_duty.expect("applied");
            assert!(
                previous_cpu <= cpu + 2,
                "the CPU fan fell {previous_cpu} -> {cpu} in one tick (step_size_max_decreasing is 2)"
            );
            let pump = tick.channels[1].applied_duty.expect("applied");
            assert!(
                previous_pump <= pump + 2,
                "pump fell {previous_pump} -> {pump} in one tick (step_size_max_decreasing is 2)"
            );
            previous_cpu = cpu;
            previous_pump = pump;
        }
        let output = runner.tick(Some(40.0), Some(40.0));
        let cpu_fan = &output.channels[0];
        assert_eq!(cpu_fan.target_duty, Some(30.0), "back at the curve's low duty");
        assert_eq!(cpu_fan.applied_duty, Some(30));
        let pump = &output.channels[1];
        assert_eq!(pump.target_duty, Some(70.0));
        assert_eq!(pump.applied_duty, Some(70));
    }

    #[test]
    fn example_deviance_holds_the_duty_for_small_wiggles() {
        let mut runner = Runner::new(&Config::example());
        for _ in 0..60 {
            runner.tick(Some(60.0), Some(60.0));
        }
        let settled = runner.tick(Some(60.0), Some(60.0));
        assert_eq!(settled.channels[0].applied_duty, Some(37), "the 60C curve duty");
        let mut wiggle = true;
        for _ in 0..12 {
            let cpu = if wiggle { 61.0 } else { 59.0 };
            wiggle = !wiggle;
            let output = runner.tick(Some(cpu), Some(cpu));
            assert_eq!(
                output.channels[0].applied_duty,
                Some(37),
                "a ±1C wiggle is inside the 2C deviance and must not move the duty"
            );
        }
    }

    #[test]
    fn sensor_grace_uses_elapsed_time_and_survives_a_reload() {
        for interval in [500, 1000, 5000] {
            let mut cfg = Config::example();
            cfg.poll_interval_ms = interval;
            cfg.profiles[0].sensor = SOURCE_CPU_PACKAGE.into();
            cfg.profiles[0].function.threshold_hopping = false;
            let mut engine = Engine::new(&cfg);
            let healthy = Inputs { cpu_package: Some(45.0), gpu_core: Some(40.0) };
            let lost = Inputs { cpu_package: None, ..healthy };
            let duty = engine.tick(0.0, &healthy).channels[0].applied_duty;
            assert!(duty.unwrap() < 100);
            assert_eq!(engine.tick(0.5, &lost).channels[0].applied_duty, duty);
            assert_eq!(engine.tick(2.9, &lost).channels[0].applied_duty, duty);
            assert_eq!(engine.tick(3.0, &healthy).channels[0].applied_duty, duty);
            engine.reconfigure(&cfg);
            assert_eq!(engine.tick(5.9, &lost).channels[0].applied_duty, duty);
            assert_eq!(engine.tick(6.1, &lost).channels[0].applied_duty, Some(100));
            let mut previous = 100;
            for tick in 1..=100 {
                let next = engine.tick(6.1 + f64::from(tick * interval) / 1000.0, &healthy).channels[0].applied_duty.unwrap();
                assert!(previous <= next + 2, "recovery ignored downward step");
                previous = next;
            }
            assert_eq!(Some(previous), duty);
        }
    }

    #[test]
    fn an_intermittent_source_keeps_full_duty_until_it_reports_steadily() {
        let mut cfg = Config::example();
        cfg.profiles[0].sensor = SOURCE_CPU_PACKAGE.into();
        cfg.profiles[0].function.kind = FunctionKind::Identity;
        cfg.profiles[0].function.threshold_hopping = false;
        cfg.profiles[0].function.step_size_min_decreasing = 0;
        cfg.profiles[0].function.step_size_max_decreasing = 0;
        let mut engine = Engine::new(&cfg);
        let cool = Inputs { cpu_package: Some(30.0), gpu_core: Some(40.0) };
        let lost = Inputs { cpu_package: None, ..cool };
        let normal = engine.tick(0.0, &cool).channels[0].applied_duty.unwrap();
        assert!(normal < 100);
        for t in 1..=4 { engine.tick(f64::from(t), &lost); }
        assert_eq!(engine.tick(5.0, &lost).channels[0].applied_duty, Some(100));
        // One cool sample every five seconds: never steady, so never below full duty.
        for t in 6..=59 {
            let inputs = if t % 5 == 0 { &cool } else { &lost };
            assert_eq!(engine.tick(f64::from(t), inputs).channels[0].applied_duty, Some(100), "t={t}");
        }
        // Steady again: full duty until three seconds of fresh samples, then the normal response.
        for t in 60..=62 {
            assert_eq!(engine.tick(f64::from(t), &cool).channels[0].applied_duty, Some(100), "t={t}");
        }
        assert!(engine.tick(63.0, &cool).channels[0].applied_duty.unwrap() < 100);
        for t in 64..=200 { engine.tick(f64::from(t), &cool); }
        assert_eq!(engine.tick(201.0, &cool).channels[0].applied_duty, Some(normal));
    }

    #[test]
    fn a_never_seen_or_expired_source_reaches_full_duty_through_a_minimum_mix() {
        let mut cfg = Config::example();
        let SensorKind::Mix { mix_function, .. } = &mut cfg.sensors[2].kind else { panic!("expected mix") };
        *mix_function = MixFunction::Min;
        cfg.profiles[2].function.threshold_hopping = false;
        let mut engine = Engine::new(&cfg);
        let lost = Inputs { cpu_package: Some(40.0), gpu_core: None };
        let first = engine.tick(0.0, &lost);
        assert_eq!(first.channels[2].applied_duty, Some(100));
        assert!(first.channels[0].applied_duty.unwrap() < 100);
        let healthy = Inputs { gpu_core: Some(50.0), ..lost };
        for t in 1..=80 { engine.tick(f64::from(t), &healthy); }
        assert!(engine.tick(82.9, &lost).channels[2].applied_duty.unwrap() < 100);
        assert_eq!(engine.tick(83.1, &lost).channels[2].applied_duty, Some(100));
    }

    #[test]
    fn example_missing_cpu_drives_the_cpu_channels_up() {
        let mut runner = Runner::new(&Config::example());
        for _ in 0..30 {
            runner.tick(Some(60.0), Some(50.0));
        }
        let settled = runner.tick(Some(60.0), Some(50.0));
        let cpu_before = settled.channels[0].applied_duty.expect("applied");
        let case_before = settled.channels[2].applied_duty.expect("applied");
        let mut previous_cpu = cpu_before;
        for _ in 0..60 {
            let tick = runner.tick(None, Some(50.0));
            let cpu = tick.channels[0].applied_duty.expect("applied");
            assert!(
                cpu >= previous_cpu,
                "with the CPU reading missing, fans go up, never down"
            );
            previous_cpu = cpu;
        }
        let output = runner.tick(None, Some(50.0));
        assert_eq!(sensor_value(output, "CPU Avg"), 100.0, "the missing temperature is 100C");
        let cpu_fan = &output.channels[0];
        assert_eq!(cpu_fan.target_duty, Some(100.0), "100C is the top of the curve");
        assert_eq!(cpu_fan.applied_duty, Some(100));
        assert_eq!(output.channels[1].applied_duty, Some(100), "the pump also follows CPU Avg");
        let case = &output.channels[2];
        // Case Temp = max(CPU Avg, GPU Avg) = max(100, 50) = 100, the top of the case curve.
        assert_eq!(case.target_duty, Some(100.0));
        assert_eq!(case.applied_duty, Some(100));
        assert!(case.applied_duty.expect("applied") > case_before, "the case fans were driven up as well");
        assert!(cpu_before < 100);
    }

    #[test]
    fn a_start_pulse_lasts_one_tick_and_missing_input_forces_full_speed() {
        let mut e = flat_engine(vec![(20.0, 0), (80.0, 60)], Function::default());
        let ch = e.channels[0].as_mut().unwrap();
        ch.start_duty = 40;
        ch.stop_duty = 20;
        assert_eq!(run_ticks(&mut e, &[Some(35.0), Some(40.0), Some(40.0), Some(35.0), None]),
            [0, 40, 20, 0, 0]);
        // A lost sensor overrides stop after the normal three-second grace period.
        assert_eq!(e.tick(8.0, &Inputs { cpu_package: None, gpu_core: None }).channels[0].applied_duty, Some(100));
    }

    #[test]
    fn a_graph_starts_a_resting_fan_at_its_stop_duty_and_not_after_the_steps_below_it() {
        // 2% a tick from 0 would take 18 ticks to a stop duty of 35%.
        for (min, max) in [(1, 2), (1, 1), (4, 6)] {
            let mut cfg = typed(Curve::Graph, &[(20., 0), (45., 0), (50., 35), (90., 100)]);
            cfg.profiles[0].function = Function { step_size_min: min, step_size_max: max, ..Function::default() };
            (cfg.channels[0].stop_duty, cfg.channels[0].start_duty) = (35, 40);
            let out = series(&cfg, &[30., 30., 85., 85., 85., 30., 30.]);
            assert_eq!(&out[..3], [0, 0, 40], "steps of {min} to {max}: {out:?}");
            assert_eq!((out[3], out[4]), (35 + max, 35 + 2 * max), "then by its steps: {out:?}");
            assert!(out[5] >= 35 && out[6] < out[4], "down by its steps too: {out:?}");
            // Below the stop duty it is still off, and without one nothing changes.
            assert_eq!(series(&cfg, &[30., 49., 49.]), [0, 0, 0]);
            cfg.channels[0].stop_duty = 0;
            cfg.channels[0].start_duty = 0;
            assert_eq!(series(&cfg, &[30., 85., 85.]), [0, max, 2 * max]);
        }
    }

    #[test]
    fn a_generated_silent_graph_starts_when_its_accepted_target_reaches_stop_duty() {
        use fanctl_core::board::MSI_MPG_Z790_CARBON_WIFI as BOARD;
        use fanctl_core::calibration::{Calibrations, Fan};
        use fanctl_core::cooling_map::{GroupMap, LoadMap, Maps, Reading};
        use fanctl_core::generator;

        let mut calibrations = Calibrations::new(BOARD);
        calibrations.set(Fan {
            index: 2, header: BOARD.headers[2].name.into(), max_rpm: 1500, min_duty: 35, min_rpm: 500,
            stopped_at: Some(34), start_duty: Some(40), start_ms: 2000, table: vec![(100, 1500), (35, 500)], unix_s: 0,
        });
        let mut maps = Maps::new(BOARD);
        maps.set(LoadMap {
            load: "Render".into(), unix_s: 1, limit_c: 90., groups: vec![GroupMap {
                name: "Case".into(), headers: vec![2], limited: false,
                readings: [(100, 65.), (70, 66.), (35, 82.)].map(|(duty, cpu)| Reading {
                    duty, cpu, gpu: None, rpm: None, settled: true, seconds: 90,
                }).to_vec(),
            }],
        });
        for period_ms in [500, 1000, 5000] {
            let mut config = Config::example();
            config.channels[2].min_duty = 0;
            config.poll_interval_ms = period_ms;
            let presets = generator::generate(BOARD, &config, &calibrations, &maps).unwrap();
            let mut engine = Engine::with_headers(&presets[0].config, Some(BOARD.headers));
            let period = f64::from(period_ms) / 1000.;
            let mut started = false;
            for ms in (0..=120_000).step_by(period_ms as usize) {
                let cpu = if ms < 30_000 { 35. } else { 70. };
                let channel = engine.tick(f64::from(ms) / 1000., &Inputs { cpu_package: Some(cpu), gpu_core: None }).channels[2];
                if started {
                    assert!(channel.applied_duty.unwrap() >= 35, "poll period {period} s");
                } else if channel.target_duty.is_some_and(|duty| duty >= 35.) {
                    assert_eq!(channel.applied_duty, Some(40), "poll period {period} s");
                    started = true;
                } else {
                    assert_eq!(channel.applied_duty, Some(0), "poll period {period} s");
                }
            }
            assert!(started, "poll period {period} s");
        }
    }

    #[test]
    fn a_graph_at_the_critical_temperature_says_so_and_keeps_its_response() {
        let mut cfg = typed(Curve::Graph, &[(20., 30), (90., 100)]);
        cfg.profiles[0].function = standard_function(5, 3., false);
        let mut engine = Engine::new(&cfg);
        let mut at = |second: f64, cpu: f32| engine.tick(second, &Inputs { cpu_package: Some(cpu), gpu_core: None }).channels[0];
        assert!(!at(0., 40.).failsafe && !at(1., 99.9).failsafe);
        let critical = at(2., 100.);
        assert!(critical.failsafe && critical.applied_duty.unwrap() < 100, "{critical:?}");
        assert!(!at(3., 99.).failsafe);
    }

    #[test]
    fn min_duty_and_pump_floors_hold() {
        let config = Config {
            poll_interval_ms: 1000,
            nvidia_profile: None,
            sensors: vec![],
            tray_sensors: vec![],
            profiles: vec![Profile {
                curve: Default::default(),
                name: "Flat".into(),
                sensor: SOURCE_CPU_PACKAGE.into(),
                speed_profile: vec![(0.0, 0), (150.0, 0)],
                function: Function::default(),
            }],
            channels: vec![
                Channel { index: 0, name: "Fan".into(), profile: Some("Flat".into()), min_duty: 30, start_duty: 0, start_duration_ms: 0, stop_duty: 0, case_fan: false, tach: true },
                Channel { index: 1, name: "Pump".into(), profile: Some("Flat".into()), min_duty: 0, start_duty: 0, start_duration_ms: 0, stop_duty: 0, case_fan: false, tach: true },
                Channel { index: 2, name: "BIOS".into(), profile: None, min_duty: 0, start_duty: 0, start_duration_ms: 0, stop_duty: 0, case_fan: false, tach: true },
            ],
            fan_layout: Vec::new(),
        };
        let mut runner = Runner::new(&config);
        let output = runner.tick(Some(20.0), Some(20.0));
        // The normalised curve is [(0,0), (100,100)]: the failsafe point turns the flat curve
        // into a ramp, so 20C interpolates to 20%.
        let fan = &output.channels[0];
        assert_eq!(fan.target_duty, Some(20.0));
        assert_eq!(fan.applied_duty, Some(30), "the channel min_duty floor of 30");
        let pump = &output.channels[1];
        assert_eq!(pump.target_duty, Some(20.0));
        assert_eq!(pump.applied_duty, Some(50), "the pump floor applies even with min_duty 0");
        assert!(!output.channels[2].controlled);
    }

    #[test]
    fn changing_the_floor_on_a_held_graph_starts_only_from_a_stop() {
        for duration in [0, 2000] {
            let mut cfg = typed(Curve::Graph, &[(20., 0), (80., 60)]);
            cfg.profiles[0].function = standard_function(5, 3., false);
            cfg.channels[0].start_duty = 75;
            cfg.channels[0].start_duration_ms = duration;
            let mut engine = Engine::new(&cfg);
            let held = |engine: &mut Engine, at| {
                engine.tick(at, &Inputs { cpu_package: Some(20.), gpu_core: None }).channels[0]
            };
            assert_eq!(held(&mut engine, 0.).applied_duty, Some(0));
            assert!(!held(&mut engine, 1.).write);
            cfg.channels[0].min_duty = 25;
            engine.reconfigure(&cfg);
            assert_eq!(held(&mut engine, 2.).applied_duty, Some(75));
            assert_eq!(engine.starting(0, 2.), duration != 0);
            assert_eq!(held(&mut engine, 3.).applied_duty, Some(if duration == 0 { 25 } else { 75 }));
            assert_eq!(held(&mut engine, 4.).applied_duty, Some(25));
            cfg.channels[0].min_duty = 30;
            engine.reconfigure(&cfg);
            assert_eq!(held(&mut engine, 5.).applied_duty, Some(30));
            assert!(!engine.starting(0, 5.));
            cfg.channels[0].min_duty = 0;
            engine.reconfigure(&cfg);
            assert_eq!(held(&mut engine, 6.).applied_duty, Some(0));
            cfg.channels[0].min_duty = 25;
            engine.reconfigure(&cfg);
            assert_eq!(held(&mut engine, 7.).applied_duty, Some(75));
        }
    }

    #[test]
    fn a_raised_min_duty_applies_on_hold_ticks_after_a_reload() {
        let mut config = Config {
            poll_interval_ms: 1000,
            nvidia_profile: None,
            sensors: vec![],
            tray_sensors: vec![],
            profiles: vec![Profile {
                curve: Default::default(),
                name: "Flat".into(),
                sensor: SOURCE_CPU_PACKAGE.into(),
                speed_profile: vec![(0.0, 0), (150.0, 0)],
                function: Function::default(),
            }],
            channels: vec![Channel { index: 0, name: "Fan".into(), profile: Some("Flat".into()), min_duty: 30, start_duty: 0, start_duration_ms: 0, stop_duty: 0, case_fan: false, tach: true }],
            fan_layout: Vec::new(),
        };
        let mut runner = Runner::new(&config);
        assert!(runner.tick(Some(20.0), None).channels[0].write);
        let held = runner.tick(Some(20.0), None).channels[0];
        assert!(!held.write, "an unchanged duty is not rewritten");
        assert_eq!(held.applied_duty, Some(30));
        config.channels[0].min_duty = 40;
        runner.engine.reconfigure(&config);
        let held = runner.tick(Some(20.0), None).channels[0];
        assert!(!held.write, "the profile is unchanged, so its state (and the hold) survives");
        assert_eq!(held.applied_duty, Some(40), "the raised floor applies without waiting for a write");
    }

    #[test]
    fn a_non_finite_reading_fails_safe_instead_of_poisoning_the_average() {
        let mut runner = Runner::new(&Config::example());
        for _ in 0..5 {
            runner.tick(Some(40.0), Some(40.0));
        }
        let output = runner.tick(Some(f32::NAN), Some(f32::INFINITY));
        for sensor in &output.sensors {
            let value = sensor.1.expect("every sensor reports after a tick");
            assert!(value.is_finite(), "sensor {} reported {value}", sensor.0);
        }
        // Treated as missing: a time average skips the empty slot (it only fails safe to 100 C
        // once its whole window is empty), as CoolerControl does.
        let output = runner.tick(Some(40.0), Some(40.0));
        let cpu_avg = sensor_value(output, "CPU Avg");
        assert!((cpu_avg - 40.0).abs() < 1e-6, "the NaN tick was skipped, not averaged in: {cpu_avg}");
    }

    #[test]
    fn redefining_a_source_resets_its_distant_window_and_profile() {
        let mut cfg = Config::example();
        cfg.sensors.push(CustomSensor { name: "Outer".into(), kind: SensorKind::TimeAverage {
            source: cfg.sensors[2].name.clone(), time_window_seconds: 20,
        } });
        cfg.profiles[0].sensor = "Outer".into();
        let mut runner = Runner::new(&cfg);
        for _ in 0..20 { runner.tick(Some(40.0), Some(40.0)); }
        cfg.sensors[0].kind = SensorKind::TimeAverage { source: SOURCE_GPU_CORE.into(), time_window_seconds: 5 };
        runner.engine.reconfigure(&cfg);
        let output = runner.tick(Some(40.0), Some(100.0));
        assert_eq!(sensor_value(output, "Outer"), 100.0);
        assert_eq!(output.channels[0].applied_duty, Some(100));
    }

    #[test]
    fn reconfigure_keeps_sensor_averages_when_sensors_are_unchanged() {
        let config = Config::example();
        let mut runner = Runner::new(&config);
        for _ in 0..15 {
            runner.tick(Some(60.0), Some(50.0));
        }
        // Same config: the CPU Avg window (15 samples of 60.0) must survive the reconfigure.
        runner.engine.reconfigure(&config);
        let output = runner.tick(Some(61.0), Some(50.0));
        let cpu_avg = sensor_value(output, "CPU Avg");
        assert!(
            (cpu_avg - 60.0625).abs() < 1e-3,
            "a kept window averages the new reading into the old ones, got {cpu_avg}"
        );
        // A changed definition rebuilds the window, which starts from the current reading.
        let mut changed = Config::example();
        changed.sensors[0].kind =
            SensorKind::TimeAverage { source: SOURCE_CPU_PACKAGE.into(), time_window_seconds: 5 };
        runner.engine.reconfigure(&changed);
        let output = runner.tick(Some(62.0), Some(50.0));
        assert!(
            (sensor_value(output, "CPU Avg") - 62.0).abs() < 1e-4,
            "a changed sensor starts a fresh window"
        );
    }

    // ---- Ports of the custom-sensors-repo failsafe tests ----

    fn sensor_only_config(sensors: Vec<CustomSensor>) -> Config {
        Config { sensors, profiles: vec![], channels: vec![], ..Config::generic() }
    }

    #[test]
    fn time_average_with_no_samples_reports_the_failsafe() {
        let config = sensor_only_config(vec![CustomSensor {
            name: "CPU Avg".into(),
            kind: SensorKind::TimeAverage {
                source: SOURCE_CPU_PACKAGE.into(),
                time_window_seconds: 5,
            },
        }]);
        let mut runner = Runner::new(&config);
        let output = runner.tick(None, None);
        assert_eq!(sensor_value(output, "CPU Avg"), 100.0);
    }

    #[test]
    fn ema_with_no_samples_reports_the_failsafe() {
        let config = sensor_only_config(vec![CustomSensor {
            name: "GPU EMA".into(),
            kind: SensorKind::ExponentialMovingAvg {
                source: SOURCE_GPU_CORE.into(),
                time_window_seconds: 5,
            },
        }]);
        let mut runner = Runner::new(&config);
        let output = runner.tick(None, None);
        assert_eq!(sensor_value(output, "GPU EMA"), 100.0);
    }

    #[test]
    fn ema_with_a_present_source_reports_a_real_value() {
        let config = sensor_only_config(vec![CustomSensor {
            name: "GPU EMA".into(),
            kind: SensorKind::ExponentialMovingAvg {
                source: SOURCE_GPU_CORE.into(),
                time_window_seconds: 10,
            },
        }]);
        let mut runner = Runner::new(&config);
        let output = runner.tick(None, Some(70.0));
        let value = sensor_value(output, "GPU EMA");
        assert_ne!(value, 100.0, "EMA must not failsafe on a present source");
        assert!((0.0..=70.0).contains(&value), "EMA must be bounded by input range, got {value}");
    }

    #[test]
    fn mix_with_a_missing_source_reports_the_failsafe() {
        // Delta over the one remaining source would silently be 0, so a missing source must
        // short-circuit to the failsafe instead.
        let config = sensor_only_config(vec![CustomSensor {
            name: "Delta".into(),
            kind: SensorKind::Mix {
                mix_function: MixFunction::Delta,
                sources: vec![SOURCE_CPU_PACKAGE.into(), SOURCE_GPU_CORE.into()],
            },
        }]);
        let mut runner = Runner::new(&config);
        let output = runner.tick(Some(70.0), None);
        assert_eq!(sensor_value(output, "Delta"), 100.0);
    }

    #[test]
    fn mix_avg_reports_the_source_average() {
        let config = sensor_only_config(vec![CustomSensor {
            name: "Mix".into(),
            kind: SensorKind::Mix {
                mix_function: MixFunction::Avg,
                sources: vec![SOURCE_CPU_PACKAGE.into(), SOURCE_GPU_CORE.into()],
            },
        }]);
        let mut runner = Runner::new(&config);
        let output = runner.tick(Some(70.0), Some(50.0));
        assert!((sensor_value(output, "Mix") - 60.0).abs() < 1e-4);
    }

    #[test]
    fn a_sensor_reads_the_sensors_before_it() {
        let config = sensor_only_config(vec![
            CustomSensor {
                name: "GPU Avg".into(),
                kind: SensorKind::TimeAverage {
                    source: SOURCE_GPU_CORE.into(),
                    time_window_seconds: 5,
                },
            },
            CustomSensor {
                name: "Max".into(),
                kind: SensorKind::Mix {
                    mix_function: MixFunction::Max,
                    sources: vec![SOURCE_CPU_PACKAGE.into(), "GPU Avg".into()],
                },
            },
        ]);
        let mut runner = Runner::new(&config);
        let output = runner.tick(Some(70.0), Some(50.0));
        assert!((sensor_value(output, "GPU Avg") - 50.0).abs() < 1e-4);
        assert!((sensor_value(output, "Max") - 70.0).abs() < 1e-4);
    }

    // ---- fill_status ----

    #[test]
    fn fill_status_maps_outputs_into_the_status_block() {
        let mut runner = Runner::new(&Config::example());
        let output = runner.tick(Some(40.0), Some(40.0));
        let inputs = Inputs { cpu_package: Some(40.0), gpu_core: Some(40.0) };
        let mut block = StatusBlock::default();
        fill_status(output, &inputs, &mut block);
        assert_eq!(block.cpu_package, 40.0);
        assert_eq!(block.gpu_core, 40.0);
        assert_eq!(block.sensor_count, 3);
        let sensors: Vec<_> = block.sensors().collect();
        assert_eq!(sensors[0].0, "CPU Avg");
        assert!((sensors[0].1 - 40.0).abs() < 1e-4);
        assert_eq!(sensors[2].0, "Case Temp");
        assert_eq!(block.channels[0].controlled, 1);
        assert_eq!(block.channels[0].target_duty, 30.0);
        assert_eq!(block.channels[0].applied_duty, 30.0);
        assert_eq!(block.channels[5].controlled, 0, "SYS_FAN4 is the BIOS's");
        assert!(block.channels[5].target_duty.is_nan());
        assert!(block.channels[5].applied_duty.is_nan());
        // Daemon-owned fields stay untouched.
        assert_eq!(block.channels[0].rpm, 0);
        assert_eq!(block.channels[0].pwm_raw, 0);
        assert_eq!(block.channels[0].manual, 0);
        assert_eq!(block.tick, 0);
        assert_eq!(block.state(), fanctl_core::status::EngineState::Starting);
    }

    #[test]
    fn fill_status_marks_missing_inputs_as_nan() {
        let mut runner = Runner::new(&Config::example());
        let output = runner.tick(None, None);
        let mut block = StatusBlock::default();
        fill_status(output, &Inputs { cpu_package: None, gpu_core: None }, &mut block);
        assert!(block.cpu_package.is_nan());
        assert!(block.gpu_core.is_nan());
        assert_eq!(sensor_value(output, "CPU Avg"), 100.0, "sensors still fail safe");
    }
}
