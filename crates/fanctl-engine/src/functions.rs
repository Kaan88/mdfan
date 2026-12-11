//! The function processors, ported from CoolerControl's
//! `daemon/src/engine/processors/functions.rs` (commit `0d73fb9`, GPL-3.0-or-later):
//! `FunctionStandardPreProcessor` (deviance hysteresis, response delay via the temperature
//! history stack, `only_downward`), `FunctionDutyThresholdPostProcessor` (step size min/max,
//! separate decreasing sizes, threshold hopping, `bypass_min_at_extremes`),
//! `FunctionSafetyLatchProcessor` and `FunctionIdentityPreProcessor`, plus
//! `calc_ideal_stack_size` and `determine_step_sizes`.
//!
//! NOTE(port): CoolerControl keys the per-function metadata by `ProfileUID`, so every device
//! channel a profile drives shares one hysteresis stack and duty history. This engine keys the
//! same state per channel (the state is identical anyway while the inputs are identical, and
//! per-channel state survives adding or removing a channel on reconfigure).
//!
//! NOTE(port): the `FunctionStandardPostProcessor` ("record the applied duty") is kept as
//! [`standard_post_process`]; the shared `Rc<RefCell<HashMap<ProfileUID, _>>>` plumbing is not
//! ported — the state lives in the [`crate::ChannelState`].

use std::cmp::Ordering;
use std::collections::VecDeque;

use fanctl_core::config::{Function, FunctionKind};

use crate::curve::interpolate_profile;
use crate::ProcessedProfile;

const MIN_TEMP_HIST_STACK_SIZE: u8 = 1;
const MAX_DUTY_SAMPLE_SIZE: usize = 20;
const DEFAULT_MAX_NO_DUTY_SET_SECONDS: f64 = 30.;
const MIN_NO_DUTY_SET_SECONDS: f64 = 30.;
const MAX_NO_DUTY_SET_SECONDS: f64 = 60.;
/// A missing temperature counts as 100 °C (`EMERGENCY_MISSING_TEMP`), so fans go up, never down.
pub(crate) const EMERGENCY_MISSING_TEMP: f64 = 100.;
const MAX_DUTY: u8 = 100;

/// The named `Function` fields CoolerControl reads through accessor methods.
pub(crate) fn response_delay(function: &Function) -> Option<u8> {
    match &function.kind {
        FunctionKind::Standard { response_delay, .. } => *response_delay,
        FunctionKind::Identity => None,
    }
}

pub(crate) fn deviance(function: &Function) -> Option<f64> {
    match &function.kind {
        FunctionKind::Standard { deviance, .. } => deviance.map(f64::from),
        FunctionKind::Identity => None,
    }
}

pub(crate) fn only_downward(function: &Function) -> Option<bool> {
    match &function.kind {
        FunctionKind::Standard { only_downward, .. } => *only_downward,
        FunctionKind::Identity => None,
    }
}

/// mdfan addition: the hysteresis for falling temperatures, `deviance` when unset.
pub(crate) fn deviance_decreasing(function: &Function) -> Option<f64> {
    match &function.kind {
        FunctionKind::Standard { deviance, deviance_decreasing, .. } => {
            deviance_decreasing.or(*deviance).map(f64::from)
        }
        FunctionKind::Identity => None,
    }
}

/// mdfan addition: the response delay for falling temperatures, `response_delay` when unset.
pub(crate) fn response_delay_decreasing(function: &Function) -> Option<u8> {
    match &function.kind {
        FunctionKind::Standard { response_delay, response_delay_decreasing, .. } => {
            response_delay_decreasing.or(*response_delay)
        }
        FunctionKind::Identity => None,
    }
}

/// Fan Control's `IgnoreHysteresisAtLimits`: at the curve's ends the hysteresis band is
/// skipped, while the response delay still applies. False when unset.
pub(crate) fn ignore_hysteresis_at_limits(function: &Function) -> bool {
    match &function.kind {
        FunctionKind::Standard { ignore_hysteresis_at_limits, .. } => {
            ignore_hysteresis_at_limits.unwrap_or(false)
        }
        FunctionKind::Identity => false,
    }
}

fn window_len(response_delay_secs: u8, poll_rate: f64) -> usize {
    let len = (f64::from(response_delay_secs) / poll_rate).ceil() as u8;
    usize::from(MIN_TEMP_HIST_STACK_SIZE.max(len))
}

/// The up and down response windows, in poll cycles. Derived once when a profile is scheduled.
pub(crate) fn calc_window_sizes(function: &Function, poll_rate: f64) -> (usize, usize) {
    debug_assert!(poll_rate > 0.0, "poll_rate must be positive");
    (
        window_len(response_delay(function).unwrap_or(30), poll_rate),
        window_len(response_delay_decreasing(function).unwrap_or(30), poll_rate),
    )
}

/// The depth of the hysteresis temp stack that holds a Function's response delays (the longer
/// of the two), in poll cycles.
#[cfg(test)]
pub(crate) fn calc_ideal_stack_size(function: &Function, poll_rate: f64) -> usize {
    let (up, down) = calc_window_sizes(function, poll_rate);
    up.max(down)
}

/// The Standard function's cross-tick state (CoolerControl's `ChannelSettingMetadata`).
#[derive(Debug, Clone)]
pub(crate) struct StandardState {
    pub(crate) temp_hist_stack: VecDeque<f64>,
    ideal_stack_size: usize,
    /// How many of the newest readings a rise / a fall must hold for (mdfan addition).
    up_window: usize,
    down_window: usize,
    /// The last temperature a duty was computed from; `0.` is the "nothing applied yet"
    /// sentinel, exactly as in CoolerControl.
    pub(crate) last_applied_temp: f64,
    last_applied_duty: Option<u8>,
}

impl StandardState {
    /// The same window both ways, as in CoolerControl.
    #[cfg(test)]
    pub(crate) fn new(ideal_stack_size: usize) -> Self {
        Self::with_windows((ideal_stack_size, ideal_stack_size))
    }

    /// Separate up and down windows, from [`calc_window_sizes`].
    pub(crate) fn with_windows((up_window, down_window): (usize, usize)) -> Self {
        let ideal_stack_size = up_window.max(down_window).max(1);
        // One slot more than the stack: `fill_temp_stack` pushes before the pop that trims the
        // stack back to `ideal_stack_size`, so the transient length reaches size + 1 at most
        // and the deque never reallocates after construction (no allocation per tick).
        Self {
            temp_hist_stack: VecDeque::with_capacity(ideal_stack_size + 1),
            ideal_stack_size,
            up_window: up_window.max(1),
            down_window: down_window.max(1),
            last_applied_temp: 0.,
            last_applied_duty: None,
        }
    }
    // NOTE(port): CoolerControl's `sync_ideal_stack_size` follows a live Function edit while a
    // profile stays scheduled. Here a changed profile definition rebuilds the channel state in
    // `Engine::reconfigure`, so the size is always the one the state was built with.
}

/// The duty-threshold post-processor's cross-tick state (CoolerControl's `DutySettingMetadata`).
#[derive(Debug, Clone)]
pub(crate) struct ThresholdState {
    /// Tracks applied settings to not re-apply the same setting over and over again
    /// needlessly. eg: [20, 25, 30]
    pub(crate) last_manual_speeds_set: VecDeque<u8>,
}

impl ThresholdState {
    pub(crate) fn new() -> Self {
        Self {
            last_manual_speeds_set: VecDeque::with_capacity(MAX_DUTY_SAMPLE_SIZE + 1),
        }
    }
}

/// The safety latch's cross-tick state (CoolerControl's `SafetyLatchMetadata`).
#[derive(Debug, Clone)]
pub(crate) struct LatchState {
    /// a counter to be able to know how many times the to-be-applied duty was under
    /// the various processor thresholds. This will help hit the target profile duty regardless of
    /// various threshold settings
    pub(crate) no_duty_set_counter: u8,
    pub(crate) max_no_duty_set_count: u8,
}

impl LatchState {
    pub(crate) fn new() -> Self {
        Self {
            // This will force the SafetyLatch to trigger on latch initialization. (such as when
            // applying the profile to a second device channel)
            no_duty_set_counter: u8::MAX,
            max_no_duty_set_count: 0,
        }
    }
}

/// The per-tick data flowing through the processor chain (CoolerControl's `SpeedProfileData`).
pub(crate) struct ChainData<'a> {
    pub(crate) profile: &'a ProcessedProfile,
    pub(crate) temp: Option<f64>,
    pub(crate) duty: Option<u8>,
    pub(crate) processing_started: bool,
    /// When this is triggered by the safety latch, all subsequent processors
    /// MUST return a temp or duty value
    pub(crate) safety_latch_triggered: bool,
}

/// `FunctionIdentityPreProcessor`: the curve reads the current temperature directly.
/// The source value is `None` when the built-in reading is missing this tick.
pub(crate) fn identity_pre_process(data: &mut ChainData, source_value: Option<f64>) {
    // NOTE(port): CoolerControl applies no duty while the source device has no readings at all
    // (device.history_len() == 0). This engine keeps no device history and the daemon must have
    // a duty to write on every tick, so a missing reading is always the 100 °C emergency value.
    data.temp = Some(source_value.unwrap_or(EMERGENCY_MISSING_TEMP));
}

/// `FunctionStandardPreProcessor::process`: fill the temperature history stack, then run the
/// deviance hysteresis over it. The source value is `None` when the built-in reading is missing.
pub(crate) fn standard_pre_process(
    state: &mut StandardState,
    data: &mut ChainData,
    source_value: Option<f64>,
) {
    // CoolerControl's `data_is_sane` logs an error and applies nothing when a Standard function
    // lacks a field; the config UI fills all three, so this stays a silent skip here.
    if response_delay(&data.profile.config.function).is_none()
        || deviance(&data.profile.config.function).is_none()
        || only_downward(&data.profile.config.function).is_none()
    {
        return;
    }

    fill_temp_stack(state, source_value);

    if state.temp_hist_stack.len() > state.ideal_stack_size {
        state.temp_hist_stack.pop_front();
    } else if state.last_applied_temp == 0.
        && state.temp_hist_stack.len() < state.ideal_stack_size
    {
        // Very first run after boot/wakeup, let's apply something right away
        if let Some(&temp_to_apply) = state.temp_hist_stack.front() {
            data.temp = Some(temp_to_apply);
            state.last_applied_temp = temp_to_apply;
        }
        return;
    }

    apply_hysteresis(state, data);
}

/// CoolerControl's `fill_temp_stack`.
///
/// NOTE(port): the first-application branch is seeded from the source device's reading history
/// (`temp_tail`). This engine keeps no device history, so the stack starts with this tick's
/// reading and fills as ticks arrive — the same shape CoolerControl has on a just-started daemon
/// where the history is shorter than the stack.
fn fill_temp_stack(state: &mut StandardState, source_value: Option<f64>) {
    if state.last_applied_temp == 0. {
        // this is needed for the first application
        state.temp_hist_stack.clear();
        match source_value {
            Some(current_temp_celsius) => {
                state.temp_hist_stack.push_back(current_temp_celsius);
            }
            None => {
                // The temperature sensor is missing: the emergency temp applies right away.
                state.temp_hist_stack.push_back(EMERGENCY_MISSING_TEMP);
            }
        }
    } else {
        let current_temp_celsius = source_value.unwrap_or(EMERGENCY_MISSING_TEMP);
        state.temp_hist_stack.push_back(current_temp_celsius);
    }
    debug_assert!(
        !state.temp_hist_stack.is_empty(),
        "temp stack must not be empty after fill"
    );
}

/// CoolerControl's `apply_hysteresis`, with mdfan's decision rule.
///
/// NOTE(mdfan): CoolerControl accepts a change when the *oldest* reading in the delay window is
/// outside the deviance band, and flattens the stack when the oldest and newest readings are both
/// inside it. A spike as long as the window minus one tick therefore reaches the oldest slot
/// after it has already ended, and is applied late: the fans ramp for a temperature that is
/// gone. Fan Control's response time does the same (docs/FANCONTROL-FINDINGS.md). Here a change
/// is accepted only when it held for the whole window (see [`held_temp`]), so a spike that ended
/// or noise that flips sides is never applied, and rises and falls have their own band and
/// window (`deviance_decreasing`, `response_delay_decreasing`).
fn apply_hysteresis(state: &mut StandardState, data: &mut ChainData) {
    let function = &data.profile.config.function;
    let only_downward = only_downward(function).unwrap_or(false);
    let deviance_up = deviance(function).unwrap_or(2.0);
    let deviance_down = deviance_decreasing(function).unwrap_or(deviance_up);
    debug_assert!(deviance_up >= 0.0 && deviance_down >= 0.0, "deviance must not be negative");

    if only_downward && should_bypass_for_upward_temp(state, data) {
        return;
    }
    if state.temp_hist_stack.is_empty() {
        return;
    }
    let last = state.last_applied_temp;
    let held = held_temp(state);
    let at_curve_limit = held_at_curve_limit(state, data);
    if data.safety_latch_triggered {
        if data.profile.config.function.threshold_hopping {
            // Hop over the band: apply whatever level has held, however small the change.
            data.temp = Some(held);
            state.last_applied_temp = held;
        } else {
            // Re-apply the last applied temp, which keeps the hysteresis thresholds.
            data.temp = Some(last);
        }
    } else if at_curve_limit.is_some() || held > last + deviance_up || held < last - deviance_down {
        data.temp = Some(held);
        state.last_applied_temp = held;
    } else if should_continue_stepping(state, data) {
        // Replay the accepted temp so the step limiter can take its
        // next step. The stack and last_applied_temp stay untouched,
        // so the hysteresis deadband is unaffected.
        data.temp = Some(last);
    }
}

/// The lowest (or highest) of the `n` newest readings; `None` when the stack does not fill the
/// window yet, which has not held.
fn window_extreme(stack: &VecDeque<f64>, n: usize, lowest: bool) -> Option<f64> {
    let window = (stack.len() >= n).then(|| stack.iter().skip(stack.len() - n).copied())?;
    Some(if lowest {
        window.fold(f64::INFINITY, f64::min)
    } else {
        window.fold(f64::NEG_INFINITY, f64::max)
    })
}

/// mdfan: the temperature that has held on one side of `last_applied_temp` for a whole response
/// window. When every reading of the up window is above it, the lowest of them (the level that
/// held throughout); when every reading of the down window is below it, the highest of them;
/// otherwise `last_applied_temp` itself. A window the stack doesn't fill yet (right after the
/// `only_downward` bypass cleared it) has not held.
fn held_temp(state: &StandardState) -> f64 {
    let last = state.last_applied_temp;
    let stack = &state.temp_hist_stack;
    if let Some(lowest) = window_extreme(stack, state.up_window, true)
        && lowest > last
    {
        return lowest;
    }
    if let Some(highest) = window_extreme(stack, state.down_window, false)
        && highest < last
    {
        return highest;
    }
    last
}

/// Fan Control's `IgnoreHysteresisAtLimits` (docs/FANCONTROL-FINDINGS.md, `docs/03-engine.md`
/// §2.2 of the decompiled notes): while the input temperature sits at or beyond one of the
/// curve's end temperatures, the deviance band no longer holds the duty — but the response
/// delay still does. Fan Control implements that by ticking its response-time counters every
/// tick the reading is at a limit and firing when one runs out; here the same rule reads as
/// "every reading of the direction's window is at that end", so a reading that held at the end
/// for a whole window applies within the response delay (`up_window` on the way up,
/// `down_window` on the way down), and a spike that ended inside the window never does —
/// mdfan's held-window filter, kept on purpose (see `apply_hysteresis`).
///
/// `Some(level)` only for an actual change (the level past `last_applied_temp`): once the
/// applied duty sits on the end of the curve, re-applying it would write the same duty every
/// tick. The step limits apply downstream, as always.
fn held_at_curve_limit(state: &StandardState, data: &ChainData) -> Option<f64> {
    if !ignore_hysteresis_at_limits(&data.profile.config.function) {
        return None;
    }
    let (_, top) = data.profile.limits?;
    let newest = *state.temp_hist_stack.back()?;
    let stack = &state.temp_hist_stack;
    let level = if newest >= top {
        // At the top end: the level that held for the whole up window, at or above the end.
        let lowest = window_extreme(stack, state.up_window, true)?;
        (lowest >= top && lowest > state.last_applied_temp).then_some(lowest)
    } else {
        let (bottom, _) = data.profile.limits?;
        // At the bottom end: the level that held for the whole down window, at or below it.
        let highest = window_extreme(stack, state.down_window, false)?;
        (highest <= bottom && highest < state.last_applied_temp).then_some(highest)
    };
    level.filter(|&level| level != state.last_applied_temp)
}

/// CoolerControl's `should_bypass_for_upward_temp`: bypasses the hysteresis stack when
/// `only_downward` is set and either the temperature is rising or the target duty has not
/// dropped meaningfully (within `step_decrease_min` of the last applied duty).
/// This prevents the stack from allowing an unwanted duty drop when
/// temps dip and then slowly rise again.
fn should_bypass_for_upward_temp(state: &mut StandardState, data: &mut ChainData) -> bool {
    let Some(&newest_temp_celsius) = state.temp_hist_stack.back() else {
        return false;
    };
    let Some(last_applied_duty) = state.last_applied_duty else {
        return false;
    };
    debug_assert!(last_applied_duty <= 100, "duty must be in valid range");
    let temp_rising = newest_temp_celsius > state.last_applied_temp;
    let duty_not_dropping = || {
        let target_duty = interpolate_profile(&data.profile.curve, newest_temp_celsius);
        let function = &data.profile.config.function;
        let step_decrease_min = if function.step_size_min_decreasing == 0 {
            function.step_size_min
        } else {
            function.step_size_min_decreasing
        };
        target_duty > last_applied_duty.saturating_sub(step_decrease_min)
    };
    if temp_rising || duty_not_dropping() {
        state.temp_hist_stack.clear();
        state.temp_hist_stack.push_back(newest_temp_celsius);
        state.last_applied_temp = newest_temp_celsius;
        data.temp = Some(newest_temp_celsius);
        return true;
    }
    false
}

/// CoolerControl's `should_continue_stepping`: true when the duty step limiter clamped the last
/// write short of the target duty for the already-accepted temp. Without this the chain stops
/// running as soon as the temp goes flat, which leaves the 30 second safety
/// latch as the only thing that advances a rate-limited ramp.
/// Compares against `last_applied_temp` rather than the live temp so that
/// the target is fixed for the length of the ramp and the deadband holds.
/// Each continuation cycle sets a duty, which resets the safety latch
/// counter, so threshold hopping cannot hop mid-ramp. The target stays
/// pinned until the temp leaves the deviance band, which is the deadband
/// working as intended.
fn should_continue_stepping(state: &StandardState, data: &ChainData) -> bool {
    let Some(last_applied_duty) = state.last_applied_duty else {
        return false;
    };
    debug_assert!(last_applied_duty <= MAX_DUTY, "duty must be in valid range");
    if data.profile.curve.is_empty() {
        return false;
    }
    let (step_increase_min, step_increase_max, step_decrease_min, step_decrease_max) =
        determine_step_sizes(&data.profile.config.function);
    // A duty diff can never exceed 100, so a max step of 100 never clamps
    // and there is never a remainder to continue. This is the default
    // function, so keep it off the interpolation below entirely.
    // (CoolerControl checks the two maxima as nested ifs; collapsed here.)
    if step_increase_max >= MAX_DUTY && step_decrease_max >= MAX_DUTY {
        return false;
    }
    let target_duty = interpolate_profile(&data.profile.curve, state.last_applied_temp);
    debug_assert!(
        target_duty <= MAX_DUTY,
        "interpolated duty must be in valid range"
    );
    // The post-processor applies a sub-min step at the extremes when
    // bypass_min_at_extremes is set, so the continuation has to keep
    // feeding it or that last remainder falls back to the safety latch.
    let extreme_bypass_active = data.profile.config.function.bypass_min_at_extremes
        && (target_duty == 0 || target_duty == MAX_DUTY);
    // An equal target needs no step. Anything short of the min step is the
    // limiter's own deadband and belongs to the safety latch, not here.
    match target_duty.cmp(&last_applied_duty) {
        Ordering::Less => {
            extreme_bypass_active || last_applied_duty - target_duty >= step_decrease_min
        }
        Ordering::Greater => {
            extreme_bypass_active || target_duty - last_applied_duty >= step_increase_min
        }
        Ordering::Equal => false,
    }
}

/// CoolerControl's `FunctionStandardPostProcessor`: records the applied duty back into the
/// Standard function's metadata so that `only_downward` bypass decisions use the actual fan
/// duty. Only called with a duty (the chain produced one this tick).
pub(crate) fn standard_post_process(state: &mut StandardState, duty: Option<u8>) {
    if duty.is_none() {
        return;
    }
    state.last_applied_duty = duty;
}

/// CoolerControl's `FunctionDutyThresholdPostProcessor::process`. Only meaningful with a duty;
/// a `None` result means "skip this tick" (the fan keeps its current duty).
pub(crate) fn threshold_post_process(state: &mut ThresholdState, data: &mut ChainData) {
    if data.duty.is_none() {
        return; // CoolerControl's is_applicable: nothing to threshold without a duty
    }
    if let Some(duty_to_set) = apply_step_size_thresholds(state, data) {
        state.last_manual_speeds_set.push_back(duty_to_set);
        if state.last_manual_speeds_set.len() > MAX_DUTY_SAMPLE_SIZE {
            state.last_manual_speeds_set.pop_front();
        }
        data.duty = Some(duty_to_set);
    } else {
        data.duty = None; // Duty not above threshold to be applied to device. Skipping.
    }
}

/// CoolerControl's `FunctionDutyThresholdPostProcessor::apply_step_size_thresholds`.
fn apply_step_size_thresholds(state: &ThresholdState, data: &ChainData) -> Option<u8> {
    if state.last_manual_speeds_set.is_empty() {
        return data.duty; // first application (startup)
    }
    let last_duty = *state.last_manual_speeds_set.back().expect("already checked to exist");
    let (step_increase_min, step_increase_max, step_decrease_min, step_decrease_max) =
        determine_step_sizes(&data.profile.config.function);

    let target_duty = data.duty.expect("only called with a duty");
    let extreme_bypass_active = data.profile.config.function.bypass_min_at_extremes
        && (target_duty == 0 || target_duty == 100);

    let diff_to_last_duty: i8 = target_duty as i8 - last_duty as i8;
    let duty_has_decreased = diff_to_last_duty < 0;
    let abs_diff_to_last_duty = diff_to_last_duty.unsigned_abs();

    if data.safety_latch_triggered {
        // If the safety-latch is triggered, we want to bypass only the MIN step size thresholds
        // as that is the only case where a duty is possibly not applied.
        // MAX step size limits we will respect in all cases.
        if data.profile.config.function.threshold_hopping || extreme_bypass_active {
            if duty_has_decreased {
                if abs_diff_to_last_duty < step_decrease_min {
                    return data.duty;
                }
            } else if abs_diff_to_last_duty < step_increase_min {
                return data.duty;
            }
        } else {
            // if hopping is disabled, we apply the last duty and NOT bypass the min step size thresholds.
            // The last_duty is guaranteed to be within threshold limits and the purpose here to
            // apply the last duty again to make sure the device is doing what it's supposed to.
            if duty_has_decreased {
                if abs_diff_to_last_duty < step_decrease_min {
                    return Some(last_duty);
                }
            } else if abs_diff_to_last_duty < step_increase_min {
                return Some(last_duty);
            }
        }
    }

    // Extreme bypass skips the min check; max clamp still applies.
    if duty_has_decreased {
        if abs_diff_to_last_duty < step_decrease_min && !extreme_bypass_active {
            None
        } else if abs_diff_to_last_duty > step_decrease_max {
            Some(last_duty - step_decrease_max)
        } else {
            data.duty
        }
    } else if abs_diff_to_last_duty < step_increase_min && !extreme_bypass_active {
        None
    } else if abs_diff_to_last_duty > step_increase_max {
        Some(last_duty + step_increase_max)
    } else {
        data.duty
    }
}

/// CoolerControl's `FunctionDutyThresholdPostProcessor::determine_step_sizes`.
pub(crate) fn determine_step_sizes(function: &Function) -> (u8, u8, u8, u8) {
    let step_is_symmetric = function.step_size_min_decreasing == 0;
    let step_has_fixed_increase = function.step_size_max == 0;
    let step_has_fixed_decrease = function.step_size_max_decreasing == 0;
    let step_increase_min = function.step_size_min;
    let step_increase_max = if step_has_fixed_increase {
        step_increase_min
    } else {
        function.step_size_max
    };
    let step_decrease_min = if step_is_symmetric {
        step_increase_min
    } else {
        function.step_size_min_decreasing
    };
    let step_decrease_max = if step_is_symmetric {
        step_increase_max
    } else if step_has_fixed_decrease {
        step_decrease_min
    } else {
        function.step_size_max_decreasing
    };
    (
        step_increase_min,
        step_increase_max,
        step_decrease_min,
        step_decrease_max,
    )
}

/// CoolerControl's `FunctionSafetyLatchProcessor` at the start of the chain: it makes sure that
/// actual fan profile targets are hit, regardless of thresholds set. It also makes sure that the
/// device is actually doing what it should. It runs at both the start and end of the chain.
pub(crate) fn latch_start(state: &mut LatchState, data: &mut ChainData) {
    if !data.processing_started {
        if state.max_no_duty_set_count == 0 {
            state.max_no_duty_set_count = initial_max_no_duty_set_count(
                &data.profile.config.function,
                data.profile.poll_rate,
            );
        }
        if state.no_duty_set_counter >= state.max_no_duty_set_count {
            data.safety_latch_triggered = true;
        }
        data.processing_started = true;
    }
}

/// The same processor at the end of the chain.
pub(crate) fn latch_end(state: &mut LatchState, data: &mut ChainData) {
    if data.duty.is_some() {
        state.no_duty_set_counter = 0;
    } else {
        // NOTE(port): saturating, unlike CoolerControl's plain `+= 1`; a None with the latch
        // already triggered "should not happen" (the latch bypass guarantees a duty), and this
        // engine always feeds the chain a temperature, so the counter stays bounded.
        state.no_duty_set_counter = state.no_duty_set_counter.saturating_add(1);
    }
}

/// CoolerControl's `FunctionSafetyLatchProcessor::initial_max_no_duty_set_count`.
fn initial_max_no_duty_set_count(function: &Function, poll_rate: f64) -> u8 {
    if let Some(response_delay) = response_delay(function) {
        // mdfan: the longer of the two delays.
        let response_delay = response_delay.max(response_delay_decreasing(function).unwrap_or(0));
        let response_delay_secs = f64::from(response_delay);
        let response_delay_count = response_delay_secs / poll_rate;
        // use response_delay but within a reasonable limit
        let min_count = (MIN_NO_DUTY_SET_SECONDS / poll_rate).ceil();
        let max_count = (MAX_NO_DUTY_SET_SECONDS / poll_rate).ceil();
        response_delay_count.clamp(min_count, max_count) as u8
    } else {
        (DEFAULT_MAX_NO_DUTY_SET_SECONDS / poll_rate).ceil() as u8
    }
}

#[cfg(test)]
mod tests {
    use super::{
        apply_step_size_thresholds, calc_ideal_stack_size, determine_step_sizes,
        should_bypass_for_upward_temp, should_continue_stepping, ChainData, StandardState,
        ThresholdState, EMERGENCY_MISSING_TEMP, MIN_TEMP_HIST_STACK_SIZE,
    };
    use crate::ProcessedProfile;
    use fanctl_core::config::Function;

    fn create_test_function(
        step_size_min: u8,
        step_size_max: u8,
        step_size_min_decreasing: u8,
        step_size_max_decreasing: u8,
        threshold_hopping: bool,
    ) -> Function {
        Function {
            step_size_min,
            step_size_max,
            step_size_min_decreasing,
            step_size_max_decreasing,
            threshold_hopping,
            ..Default::default()
        }
    }

    fn test_profile(function: Function) -> ProcessedProfile {
        ProcessedProfile::for_tests(function, vec![])
    }

    fn test_profile_with_curve(function: Function, curve: Vec<(f64, u8)>) -> ProcessedProfile {
        ProcessedProfile::for_tests(function, curve)
    }

    #[test]
    fn determine_step_sizes_symmetric_variable() {
        let function = create_test_function(2, 100, 0, 0, true);
        let (inc_min, inc_max, dec_min, dec_max) = determine_step_sizes(&function);

        assert_eq!(inc_min, 2, "increase min should be step_size_min");
        assert_eq!(inc_max, 100, "increase max should be step_size_max");
        assert_eq!(dec_min, 2, "decrease min should mirror increase min (symmetric)");
        assert_eq!(dec_max, 100, "decrease max should mirror increase max (symmetric)");
    }

    #[test]
    fn determine_step_sizes_symmetric_fixed() {
        let function = create_test_function(5, 0, 0, 0, true);
        let (inc_min, inc_max, dec_min, dec_max) = determine_step_sizes(&function);

        assert_eq!(inc_min, 5);
        assert_eq!(inc_max, 5, "fixed step: max should equal min");
        assert_eq!(dec_min, 5, "symmetric: decrease min mirrors increase");
        assert_eq!(dec_max, 5, "symmetric + fixed: decrease max mirrors increase");
    }

    #[test]
    fn determine_step_sizes_asymmetric_variable() {
        let function = create_test_function(2, 50, 5, 30, true);
        let (inc_min, inc_max, dec_min, dec_max) = determine_step_sizes(&function);

        assert_eq!(inc_min, 2);
        assert_eq!(inc_max, 50);
        assert_eq!(dec_min, 5, "asymmetric: uses step_size_min_decreasing");
        assert_eq!(dec_max, 30, "asymmetric: uses step_size_max_decreasing");
    }

    #[test]
    fn determine_step_sizes_asymmetric_fixed_decrease() {
        let function = create_test_function(2, 50, 10, 0, true);
        let (inc_min, inc_max, dec_min, dec_max) = determine_step_sizes(&function);

        assert_eq!(inc_min, 2);
        assert_eq!(inc_max, 50);
        assert_eq!(dec_min, 10);
        assert_eq!(dec_max, 10, "fixed decrease: max equals min");
    }

    #[test]
    fn determine_step_sizes_asymmetric_fixed_increase() {
        let function = create_test_function(3, 0, 5, 20, true);
        let (inc_min, inc_max, dec_min, dec_max) = determine_step_sizes(&function);

        assert_eq!(inc_min, 3);
        assert_eq!(inc_max, 3, "fixed increase: max equals min");
        assert_eq!(dec_min, 5);
        assert_eq!(dec_max, 20);
    }

    fn threshold_with_last_duty(last_duty: u8) -> ThresholdState {
        let mut state = ThresholdState::new();
        state.last_manual_speeds_set.push_back(last_duty);
        state
    }

    fn chain_data_for<'a>(
        profile: &'a ProcessedProfile,
        duty: Option<u8>,
        safety_latch_triggered: bool,
    ) -> ChainData<'a> {
        ChainData {
            profile,
            temp: None,
            duty,
            processing_started: true,
            safety_latch_triggered,
        }
    }

    #[test]
    fn apply_step_size_first_application_returns_duty() {
        let profile = test_profile(create_test_function(2, 100, 0, 0, true));
        let state = ThresholdState::new();

        let data = chain_data_for(&profile, Some(50), false);
        let result = apply_step_size_thresholds(&state, &data);
        assert_eq!(result, Some(50), "first application should return duty as-is");
    }

    #[test]
    fn apply_step_size_increase_below_min_threshold() {
        let profile = test_profile(create_test_function(5, 100, 0, 0, true));
        let state = threshold_with_last_duty(50);

        let data = chain_data_for(&profile, Some(53), false);
        let result = apply_step_size_thresholds(&state, &data);
        assert_eq!(result, None, "increase below min threshold should return None");
    }

    #[test]
    fn apply_step_size_increase_within_range() {
        let profile = test_profile(create_test_function(5, 100, 0, 0, true));
        let state = threshold_with_last_duty(50);

        let data = chain_data_for(&profile, Some(60), false);
        let result = apply_step_size_thresholds(&state, &data);
        assert_eq!(result, Some(60), "increase within range should return duty");
    }

    #[test]
    fn apply_step_size_increase_above_max_threshold() {
        let profile = test_profile(create_test_function(2, 20, 0, 0, true));
        let state = threshold_with_last_duty(30);

        let data = chain_data_for(&profile, Some(80), false);
        let result = apply_step_size_thresholds(&state, &data);
        assert_eq!(result, Some(50), "increase above max should be limited to last_duty + max");
    }

    #[test]
    fn apply_step_size_decrease_below_min_threshold() {
        let profile = test_profile(create_test_function(5, 100, 0, 0, true));
        let state = threshold_with_last_duty(50);

        let data = chain_data_for(&profile, Some(47), false);
        let result = apply_step_size_thresholds(&state, &data);
        assert_eq!(result, None, "decrease below min threshold should return None");
    }

    #[test]
    fn apply_step_size_decrease_within_range() {
        let profile = test_profile(create_test_function(5, 100, 0, 0, true));
        let state = threshold_with_last_duty(50);

        let data = chain_data_for(&profile, Some(40), false);
        let result = apply_step_size_thresholds(&state, &data);
        assert_eq!(result, Some(40), "decrease within range should return duty");
    }

    #[test]
    fn apply_step_size_decrease_above_max_threshold() {
        let profile = test_profile(create_test_function(2, 20, 0, 0, true));
        let state = threshold_with_last_duty(70);

        let data = chain_data_for(&profile, Some(20), false);
        let result = apply_step_size_thresholds(&state, &data);
        assert_eq!(result, Some(50), "decrease above max should be limited to last_duty - max");
    }

    #[test]
    fn apply_step_size_asymmetric_decrease() {
        let profile = test_profile(create_test_function(2, 100, 10, 100, true));
        let state = threshold_with_last_duty(50);

        let data = chain_data_for(&profile, Some(45), false);
        let result = apply_step_size_thresholds(&state, &data);
        assert_eq!(result, None, "asymmetric decrease below min should return None");
    }

    #[test]
    fn apply_step_size_asymmetric_decrease_within_range() {
        let profile = test_profile(create_test_function(2, 100, 10, 100, true));
        let state = threshold_with_last_duty(50);

        let data = chain_data_for(&profile, Some(35), false);
        let result = apply_step_size_thresholds(&state, &data);
        assert_eq!(result, Some(35), "asymmetric decrease within range should return duty");
    }

    #[test]
    fn apply_step_size_safety_latch_hopping_bypasses_min_increase() {
        let profile = test_profile(create_test_function(10, 100, 0, 0, true));
        let state = threshold_with_last_duty(50);

        let data = chain_data_for(&profile, Some(55), true);
        let result = apply_step_size_thresholds(&state, &data);
        assert_eq!(result, Some(55), "safety latch + hopping should bypass min threshold");
    }

    #[test]
    fn apply_step_size_safety_latch_hopping_bypasses_min_decrease() {
        let profile = test_profile(create_test_function(10, 100, 0, 0, true));
        let state = threshold_with_last_duty(50);

        let data = chain_data_for(&profile, Some(45), true);
        let result = apply_step_size_thresholds(&state, &data);
        assert_eq!(
            result,
            Some(45),
            "safety latch + hopping should bypass min threshold for decrease"
        );
    }

    #[test]
    fn apply_step_size_safety_latch_hopping_respects_max() {
        let profile = test_profile(create_test_function(2, 20, 0, 0, true));
        let state = threshold_with_last_duty(50);

        let data = chain_data_for(&profile, Some(90), true);
        let result = apply_step_size_thresholds(&state, &data);
        assert_eq!(result, Some(70), "safety latch + hopping should still respect max threshold");
    }

    #[test]
    fn apply_step_size_safety_latch_no_hopping_returns_last_duty() {
        let profile = test_profile(create_test_function(10, 100, 0, 0, false));
        let state = threshold_with_last_duty(50);

        let data = chain_data_for(&profile, Some(55), true);
        let result = apply_step_size_thresholds(&state, &data);
        assert_eq!(result, Some(50), "safety latch without hopping should return last_duty");
    }

    #[test]
    fn apply_step_size_safety_latch_no_hopping_decrease_returns_last_duty() {
        let profile = test_profile(create_test_function(10, 100, 0, 0, false));
        let state = threshold_with_last_duty(50);

        let data = chain_data_for(&profile, Some(45), true);
        let result = apply_step_size_thresholds(&state, &data);
        assert_eq!(
            result,
            Some(50),
            "safety latch without hopping should return last_duty for decrease"
        );
    }

    #[test]
    fn apply_step_size_fixed_step_size() {
        let profile = test_profile(create_test_function(5, 0, 0, 0, true));
        let state = threshold_with_last_duty(50);

        let data = chain_data_for(&profile, Some(60), false);
        let result = apply_step_size_thresholds(&state, &data);
        assert_eq!(result, Some(55), "fixed step size should limit to exactly step_size_min");
    }

    #[test]
    fn apply_step_size_fixed_step_size_exact_match() {
        let profile = test_profile(create_test_function(5, 0, 0, 0, true));
        let state = threshold_with_last_duty(50);

        let data = chain_data_for(&profile, Some(55), false);
        let result = apply_step_size_thresholds(&state, &data);
        assert_eq!(result, Some(55), "exact fixed step size match should return duty");
    }

    fn create_test_function_with_bypass_extremes(
        step_size_min: u8,
        step_size_max: u8,
        step_size_min_decreasing: u8,
        step_size_max_decreasing: u8,
        threshold_hopping: bool,
    ) -> Function {
        Function {
            step_size_min,
            step_size_max,
            step_size_min_decreasing,
            step_size_max_decreasing,
            threshold_hopping,
            bypass_min_at_extremes: true,
            ..Default::default()
        }
    }

    #[test]
    fn apply_step_size_bypass_increase_to_100_below_min() {
        let profile = test_profile(create_test_function_with_bypass_extremes(5, 100, 0, 0, true));
        let state = threshold_with_last_duty(98);

        let data = chain_data_for(&profile, Some(100), false);
        let result = apply_step_size_thresholds(&state, &data);
        assert_eq!(result, Some(100), "bypass should apply target=100 even when below min threshold");
    }

    #[test]
    fn apply_step_size_bypass_decrease_to_0_below_min() {
        let profile = test_profile(create_test_function_with_bypass_extremes(5, 100, 0, 0, true));
        let state = threshold_with_last_duty(2);

        let data = chain_data_for(&profile, Some(0), false);
        let result = apply_step_size_thresholds(&state, &data);
        assert_eq!(result, Some(0), "bypass should apply target=0 even when below min threshold");
    }

    #[test]
    fn apply_step_size_bypass_target_99_not_extreme() {
        let profile = test_profile(create_test_function_with_bypass_extremes(5, 100, 0, 0, true));
        let state = threshold_with_last_duty(98);

        let data = chain_data_for(&profile, Some(99), false);
        let result = apply_step_size_thresholds(&state, &data);
        assert_eq!(result, None, "bypass should not fire for target=99 (not strictly extreme)");
    }

    #[test]
    fn apply_step_size_bypass_target_1_not_extreme() {
        let profile = test_profile(create_test_function_with_bypass_extremes(5, 100, 0, 0, true));
        let state = threshold_with_last_duty(2);

        let data = chain_data_for(&profile, Some(1), false);
        let result = apply_step_size_thresholds(&state, &data);
        assert_eq!(result, None, "bypass should not fire for target=1 (not strictly extreme)");
    }

    #[test]
    fn apply_step_size_bypass_disabled_unchanged_behavior() {
        let profile = test_profile(create_test_function(5, 100, 0, 0, true));
        let state = threshold_with_last_duty(98);

        let data = chain_data_for(&profile, Some(100), false);
        let result = apply_step_size_thresholds(&state, &data);
        assert_eq!(result, None, "with bypass disabled, increase below min should still return None");
    }

    #[test]
    fn apply_step_size_bypass_increase_above_max_still_clamps() {
        let profile = test_profile(create_test_function_with_bypass_extremes(2, 10, 0, 0, true));
        let state = threshold_with_last_duty(80);

        let data = chain_data_for(&profile, Some(100), false);
        let result = apply_step_size_thresholds(&state, &data);
        assert_eq!(
            result,
            Some(90),
            "max clamp must still apply when target=100 and diff > step_size_max"
        );
    }

    #[test]
    fn apply_step_size_bypass_decrease_above_max_still_clamps() {
        let profile = test_profile(create_test_function_with_bypass_extremes(2, 100, 2, 10, true));
        let state = threshold_with_last_duty(20);

        let data = chain_data_for(&profile, Some(0), false);
        let result = apply_step_size_thresholds(&state, &data);
        assert_eq!(
            result,
            Some(10),
            "max clamp must still apply when target=0 and diff > step_size_max_decreasing"
        );
    }

    #[test]
    fn apply_step_size_bypass_asymmetric_decrease_to_0() {
        let profile = test_profile(create_test_function_with_bypass_extremes(5, 100, 15, 100, true));
        let state = threshold_with_last_duty(10);

        let data = chain_data_for(&profile, Some(0), false);
        let result = apply_step_size_thresholds(&state, &data);
        assert_eq!(result, Some(0), "bypass should apply target=0 below the asymmetric decrease min");
    }

    #[test]
    fn apply_step_size_bypass_safety_latch_no_hopping_extreme_applies() {
        // Bypass is independent of threshold_hopping: with hopping off and the safety latch
        // triggered, the normal path replays last_duty when below min.
        let profile = test_profile(create_test_function_with_bypass_extremes(10, 100, 0, 0, false));
        let state = threshold_with_last_duty(98);

        let data = chain_data_for(&profile, Some(100), true);
        let result = apply_step_size_thresholds(&state, &data);
        assert_eq!(
            result,
            Some(100),
            "bypass should apply target=100 even with safety_latch and threshold_hopping=false"
        );
    }

    #[test]
    fn apply_step_size_bypass_last_equals_target_extreme() {
        // With no diff, bypass still re-applies the extreme. The device-level dedup handles
        // redundant writes; the post-processor just needs to not return None.
        let profile = test_profile(create_test_function_with_bypass_extremes(5, 100, 0, 0, true));
        let state = threshold_with_last_duty(100);

        let data = chain_data_for(&profile, Some(100), false);
        let result = apply_step_size_thresholds(&state, &data);
        assert_eq!(result, Some(100), "bypass should re-apply target=100 even when diff is zero");
    }

    #[test]
    fn apply_step_size_bypass_first_application_target_100() {
        let profile = test_profile(create_test_function_with_bypass_extremes(5, 100, 0, 0, true));
        let state = ThresholdState::new();

        let data = chain_data_for(&profile, Some(100), false);
        let result = apply_step_size_thresholds(&state, &data);
        assert_eq!(
            result,
            Some(100),
            "first application should apply target=100 (bypass irrelevant here)"
        );
    }

    /// The standard-function harness with a curve, for the `only_downward` bypass and the
    /// continuation tests. CoolerControl's `create_bypass_test_data`: only_downward = true,
    /// deviance = 2.0, response_delay = 5, poll_rate 1.0.
    fn bypass_test_data(profile: &ProcessedProfile) -> ChainData<'_> {
        ChainData {
            profile,
            temp: None,
            duty: None,
            processing_started: true,
            safety_latch_triggered: false,
        }
    }

    fn bypass_profile(step_size_min: u8, curve: Vec<(f64, u8)>) -> ProcessedProfile {
        let function = Function {
            step_size_min,
            kind: fanctl_core::config::FunctionKind::Standard {
                deviance: Some(2.0),
                only_downward: Some(true),
                response_delay: Some(5),
                deviance_decreasing: None,
                response_delay_decreasing: None,
                ignore_hysteresis_at_limits: None,
            },
            ..Default::default()
        };
        test_profile_with_curve(function, curve)
    }

    /// The curve is linear from 20C/20% to 80C/100%, so 50C interpolates to 60%.
    fn linear_curve() -> Vec<(f64, u8)> {
        vec![(20.0, 20), (80.0, 100)]
    }

    #[test]
    fn bypass_returns_false_when_temp_steady_and_duty_dropping_beyond_step() {
        let profile = bypass_profile(2, linear_curve());
        let mut metadata = StandardState::new(calc_ideal_stack_size(&profile.config.function, 1.0));
        metadata.last_applied_temp = 50.0;
        metadata.last_applied_duty = Some(80);
        metadata.temp_hist_stack.push_back(50.0);
        // At 50C with profile (20,20)-(80,100), target duty = 60.
        // step_size_min=2 (symmetric), so threshold = 80-2 = 78.
        // 60 < 78, so neither condition fires.
        let mut data = bypass_test_data(&profile);

        assert!(
            !should_bypass_for_upward_temp(&mut metadata, &mut data),
            "should not bypass when duty drops beyond step_decrease_min"
        );
    }

    #[test]
    fn bypass_returns_true_when_temp_steady_and_duty_within_step() {
        let profile = bypass_profile(5, linear_curve());
        let mut metadata = StandardState::new(calc_ideal_stack_size(&profile.config.function, 1.0));
        metadata.last_applied_temp = 50.0;
        metadata.last_applied_duty = Some(62);
        metadata.temp_hist_stack.push_back(50.0);
        // At 50C with profile (20,20)-(80,100), target duty = 60.
        // step_size_min=5 (symmetric), so threshold = 62-5 = 57.
        // 60 >= 57, so duty condition fires.
        let mut data = bypass_test_data(&profile);

        assert!(
            should_bypass_for_upward_temp(&mut metadata, &mut data),
            "should bypass when duty drop is within step_decrease_min"
        );
    }

    #[test]
    fn bypass_returns_true_when_temp_steady_and_duty_equal() {
        let profile = bypass_profile(2, linear_curve());
        let mut metadata = StandardState::new(calc_ideal_stack_size(&profile.config.function, 1.0));
        metadata.last_applied_temp = 50.0;
        metadata.last_applied_duty = Some(60);
        metadata.temp_hist_stack.push_back(50.0);
        // At 50C with profile (20,20)-(80,100), target duty = 60.
        // 60 >= 60-2 = 58, so duty condition fires.
        let mut data = bypass_test_data(&profile);

        assert!(
            should_bypass_for_upward_temp(&mut metadata, &mut data),
            "should bypass when target duty equals last applied duty"
        );
    }

    #[test]
    fn bypass_returns_false_when_temp_decreasing_and_duty_dropping_beyond_step() {
        let profile = bypass_profile(2, linear_curve());
        let mut metadata = StandardState::new(calc_ideal_stack_size(&profile.config.function, 1.0));
        metadata.last_applied_temp = 50.0;
        metadata.last_applied_duty = Some(80);
        metadata.temp_hist_stack.push_back(45.0);
        // At 45C with profile (20,20)-(80,100), target duty = 53.
        // step_size_min=2 (symmetric), so threshold = 80-2 = 78.
        // 53 < 78, so neither condition fires.
        let mut data = bypass_test_data(&profile);

        assert!(
            !should_bypass_for_upward_temp(&mut metadata, &mut data),
            "should not bypass when temp decreasing and duty drops beyond step"
        );
    }

    #[test]
    fn bypass_returns_true_when_temp_rising_even_if_duty_dropping() {
        let profile = bypass_profile(2, linear_curve());
        let mut metadata = StandardState::new(calc_ideal_stack_size(&profile.config.function, 1.0));
        metadata.last_applied_temp = 49.0;
        metadata.last_applied_duty = Some(80);
        metadata.temp_hist_stack.push_back(50.0);
        // At 50C with profile (20,20)-(80,100), target duty = 60.
        // 60 < 80-2 = 78 (duty drops beyond step), but temp is rising
        // so bypass fires anyway.
        let mut data = bypass_test_data(&profile);

        assert!(
            should_bypass_for_upward_temp(&mut metadata, &mut data),
            "should bypass when temp is rising even if duty would drop"
        );
    }

    #[test]
    fn bypass_returns_true_when_duty_above_last_even_if_temp_steady() {
        let profile = bypass_profile(2, linear_curve());
        let mut metadata = StandardState::new(calc_ideal_stack_size(&profile.config.function, 1.0));
        metadata.last_applied_temp = 50.0;
        metadata.last_applied_duty = Some(20);
        metadata.temp_hist_stack.push_back(50.0);
        // At 50C with profile (20,20)-(80,100), target duty = 60.
        // 60 >= 20-2 = 18, so duty condition fires.
        let mut data = bypass_test_data(&profile);

        assert!(
            should_bypass_for_upward_temp(&mut metadata, &mut data),
            "should bypass when target duty exceeds last applied even if temp steady"
        );
    }

    #[test]
    fn bypass_uses_asymmetric_step_decrease_min() {
        let function = Function {
            step_size_min: 2,
            step_size_min_decreasing: 10,
            kind: fanctl_core::config::FunctionKind::Standard {
                deviance: Some(2.0),
                only_downward: Some(true),
                response_delay: Some(5),
                deviance_decreasing: None,
                response_delay_decreasing: None,
                ignore_hysteresis_at_limits: None,
            },
            ..Default::default()
        };
        let profile = test_profile_with_curve(function, linear_curve());
        let mut metadata = StandardState::new(calc_ideal_stack_size(&profile.config.function, 1.0));
        metadata.last_applied_temp = 50.0;
        metadata.last_applied_duty = Some(65);
        metadata.temp_hist_stack.push_back(50.0);
        // At 50C with profile (20,20)-(80,100), target duty = 60.
        // step_size_min_decreasing=10, so threshold = 65-10 = 55.
        // 60 >= 55, so duty condition fires.
        let mut data = bypass_test_data(&profile);

        assert!(
            should_bypass_for_upward_temp(&mut metadata, &mut data),
            "should use asymmetric step_size_min_decreasing"
        );
    }

    #[test]
    fn bypass_returns_false_when_no_duty_history() {
        let profile = bypass_profile(2, linear_curve());
        let mut metadata = StandardState::new(calc_ideal_stack_size(&profile.config.function, 1.0));
        metadata.last_applied_temp = 30.0;
        metadata.temp_hist_stack.push_back(50.0);
        let mut data = bypass_test_data(&profile);

        assert!(
            !should_bypass_for_upward_temp(&mut metadata, &mut data),
            "should not bypass when there is no duty history"
        );
    }

    #[test]
    fn bypass_returns_false_when_no_temp_history() {
        let profile = bypass_profile(2, linear_curve());
        let mut metadata = StandardState::new(calc_ideal_stack_size(&profile.config.function, 1.0));
        metadata.last_applied_temp = 30.0;
        metadata.last_applied_duty = Some(20);
        let mut data = bypass_test_data(&profile);

        assert!(
            !should_bypass_for_upward_temp(&mut metadata, &mut data),
            "should not bypass when there is no temp history"
        );
    }

    /// The continuation harness: same curve as the bypass tests, with the four step sizes set.
    fn continuation_test_data<'a>(
        profile: &'a ProcessedProfile,
    ) -> ChainData<'a> {
        ChainData {
            profile,
            temp: None,
            duty: None,
            processing_started: true,
            safety_latch_triggered: false,
        }
    }

    fn continuation_profile(
        step_size_min: u8,
        step_size_max: u8,
        step_size_min_decreasing: u8,
        step_size_max_decreasing: u8,
    ) -> ProcessedProfile {
        let function = Function {
            step_size_min,
            step_size_max,
            step_size_min_decreasing,
            step_size_max_decreasing,
            kind: fanctl_core::config::FunctionKind::Standard {
                deviance: Some(2.0),
                only_downward: Some(true),
                response_delay: Some(5),
                deviance_decreasing: None,
                response_delay_decreasing: None,
                ignore_hysteresis_at_limits: None,
            },
            ..Default::default()
        };
        test_profile_with_curve(function, linear_curve())
    }

    fn continuation_metadata(
        last_applied_temp: f64,
        last_applied_duty: Option<u8>,
    ) -> StandardState {
        let mut metadata = StandardState::new(5);
        metadata.last_applied_temp = last_applied_temp;
        metadata.last_applied_duty = last_applied_duty;
        metadata
    }

    #[test]
    fn continue_stepping_fires_on_a_clamped_decrease() {
        // 50C targets 60%, the fan sits at 80%.
        let profile = continuation_profile(1, 100, 1, 1);
        let data = continuation_test_data(&profile);
        let metadata = continuation_metadata(50.0, Some(80));

        assert!(
            should_continue_stepping(&metadata, &data),
            "a 20% remainder above the 1% min step must continue"
        );
    }

    #[test]
    fn continue_stepping_fires_on_a_clamped_increase() {
        // 50C targets 60%, the fan sits at 40%.
        let profile = continuation_profile(1, 1, 1, 1);
        let data = continuation_test_data(&profile);
        let metadata = continuation_metadata(50.0, Some(40));

        assert!(
            should_continue_stepping(&metadata, &data),
            "a 20% remainder above the 1% min step must continue"
        );
    }

    #[test]
    fn continue_stepping_stops_on_target() {
        // Without this the chain would run and re-write the same duty forever.
        let profile = continuation_profile(1, 100, 1, 1);
        let data = continuation_test_data(&profile);
        let metadata = continuation_metadata(50.0, Some(60));

        assert!(
            !should_continue_stepping(&metadata, &data),
            "an exact target match must not continue"
        );
    }

    #[test]
    fn continue_stepping_stops_below_the_min_decreasing_step() {
        // 50C targets 60%, the fan sits at 65%, min decreasing step is 10.
        let profile = continuation_profile(2, 100, 10, 20);
        let data = continuation_test_data(&profile);
        let metadata = continuation_metadata(50.0, Some(65));

        assert!(
            !should_continue_stepping(&metadata, &data),
            "a 5% remainder under the 10% min decreasing step must not continue"
        );
    }

    #[test]
    fn continue_stepping_stops_below_the_min_increasing_step() {
        // 50C targets 60%, the fan sits at 55%, min increasing step is 10.
        let profile = continuation_profile(10, 20, 0, 0);
        let data = continuation_test_data(&profile);
        let metadata = continuation_metadata(50.0, Some(55));

        assert!(
            !should_continue_stepping(&metadata, &data),
            "a 5% remainder under the 10% min increasing step must not continue"
        );
    }

    #[test]
    fn continue_stepping_uses_the_symmetric_min_step() {
        // With step_size_min_decreasing=0 the decrease side must mirror step_size_min,
        // matching determine_step_sizes.
        let profile = continuation_profile(10, 100, 0, 0);
        let data = continuation_test_data(&profile);
        let metadata = continuation_metadata(50.0, Some(65));

        assert!(
            !should_continue_stepping(&metadata, &data),
            "the symmetric min step must apply to the decrease side"
        );
    }

    #[test]
    fn continue_stepping_skips_interpolation_without_a_max_clamp() {
        // The fast path is verified through behaviour: a remainder that would otherwise
        // continue must not.
        let profile = continuation_profile(2, 100, 0, 0);
        let data = continuation_test_data(&profile);
        let metadata = continuation_metadata(50.0, Some(80));

        assert!(
            !should_continue_stepping(&metadata, &data),
            "a max step of 100 never clamps, so there is nothing to continue"
        );
    }

    #[test]
    fn continue_stepping_fires_when_only_one_direction_is_clamped() {
        let profile = continuation_profile(2, 100, 1, 1);
        let data = continuation_test_data(&profile);
        let metadata = continuation_metadata(50.0, Some(80));

        assert!(
            should_continue_stepping(&metadata, &data),
            "a clamped decrease must continue even when the increase is free"
        );
    }

    #[test]
    fn continue_stepping_fires_below_the_min_step_at_an_extreme_target() {
        // Without the continuation the last remainder stalls on the 30 second safety latch,
        // which is the exact symptom this fix exists to remove.
        // 80C targets 100%, the fan sits at 95%, min increasing step is 10.
        let mut profile = continuation_profile(10, 20, 0, 0);
        profile.config.function.bypass_min_at_extremes = true;
        let data = continuation_test_data(&profile);
        let metadata = continuation_metadata(80.0, Some(95));

        assert!(
            should_continue_stepping(&metadata, &data),
            "a sub-min remainder at an extreme target must continue"
        );
    }

    #[test]
    fn continue_stepping_stops_below_the_min_step_without_extreme_bypass() {
        let profile = continuation_profile(10, 20, 0, 0);
        let data = continuation_test_data(&profile);
        let metadata = continuation_metadata(80.0, Some(95));

        assert!(
            !should_continue_stepping(&metadata, &data),
            "the extreme bypass must not apply when the option is disabled"
        );
    }

    #[test]
    fn continue_stepping_ignores_extreme_bypass_off_the_extremes() {
        // 50C targets 60%, the fan sits at 65%, min decreasing step is 10.
        let mut profile = continuation_profile(2, 100, 10, 20);
        profile.config.function.bypass_min_at_extremes = true;
        let data = continuation_test_data(&profile);
        let metadata = continuation_metadata(50.0, Some(65));

        assert!(
            !should_continue_stepping(&metadata, &data),
            "a mid-curve target must not use the extreme bypass"
        );
    }

    #[test]
    fn continue_stepping_stops_without_duty_history() {
        let profile = continuation_profile(1, 100, 1, 1);
        let data = continuation_test_data(&profile);
        let metadata = continuation_metadata(50.0, None);

        assert!(
            !should_continue_stepping(&metadata, &data),
            "no duty history must not continue"
        );
    }

    #[test]
    fn continue_stepping_stops_on_an_empty_speed_profile() {
        // Goal: an empty curve cannot be interpolated, so refuse rather than
        // ramp toward the 0% that interpolate_profile returns for one.
        let profile = continuation_profile(1, 100, 1, 1);
        let mut profile = profile;
        profile.curve.clear();
        let data = continuation_test_data(&profile);
        let metadata = continuation_metadata(50.0, Some(80));

        assert!(
            !should_continue_stepping(&metadata, &data),
            "an empty speed profile must not continue"
        );
    }

    #[test]
    fn test_calc_ideal_stack_size_zero_delay_clamps_to_min() {
        // A zero response_delay still leaves room for one temp, since the stack is what the
        // hysteresis reads from.
        let function = Function {
            kind: fanctl_core::config::FunctionKind::Standard {
                deviance: None,
                only_downward: None,
                response_delay: Some(0),
                deviance_decreasing: None,
                response_delay_decreasing: None,
                ignore_hysteresis_at_limits: None,
            },
            ..Default::default()
        };
        let size = calc_ideal_stack_size(&function, 1.0);
        assert_eq!(size, usize::from(MIN_TEMP_HIST_STACK_SIZE));
    }

    #[test]
    fn test_calc_ideal_stack_size_exact() {
        // response_delay=5 with poll_rate=1.0 gives exactly 5, not 6 (the old off-by-one
        // behavior).
        let function = Function {
            kind: fanctl_core::config::FunctionKind::Standard {
                deviance: None,
                only_downward: None,
                response_delay: Some(5),
                deviance_decreasing: None,
                response_delay_decreasing: None,
                ignore_hysteresis_at_limits: None,
            },
            ..Default::default()
        };
        let size = calc_ideal_stack_size(&function, 1.0);
        assert_eq!(size, 5);
    }

    #[test]
    fn test_calc_ideal_stack_size_fractional_poll() {
        // response_delay=3 / poll_rate=0.5 = 6.0 (exact, no rounding needed).
        let function = Function {
            kind: fanctl_core::config::FunctionKind::Standard {
                deviance: None,
                only_downward: None,
                response_delay: Some(3),
                deviance_decreasing: None,
                response_delay_decreasing: None,
                ignore_hysteresis_at_limits: None,
            },
            ..Default::default()
        };
        let size = calc_ideal_stack_size(&function, 0.5);
        assert_eq!(size, 6);
    }

    #[test]
    fn missing_temp_is_the_emergency_value() {
        // The emergency constant keeps fans up when a reading is lost.
        assert_eq!(EMERGENCY_MISSING_TEMP, 100.0);
    }
}
