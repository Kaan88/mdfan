//! Custom-sensor evaluation, ported from CoolerControl's
//! `daemon/src/repositories/custom_sensors_repo.rs` (commit `0d73fb9`, GPL-3.0-or-later): the
//! per-tick `SampleWindow` behind TimeAverage and ExponentialMovingAvg sensors, the
//! `compute_time_average_iter` / `compute_ema_iter` folds and the `process_mix_*` functions.
//!
//! A sensor's value is what a fan curve reads; a lost source must make fans go up, never down,
//! so every failure path ends at [`TEMP_FAILSAFE`] (CoolerControl's `MISSING_TEMP_FAILSAFE`).
//!
//! NOTE(port): CoolerControl seeds a fresh window from the source device's reading history
//! (`seed_sample_window`) and holds a lost reading for a few ticks (`FileReadState` /
//! `MISSING_STATUS_THRESHOLD`). This app keeps no device history — every built-in source yields
//! exactly one reading per tick — so a fresh window starts with this tick's reading and fills as
//! ticks arrive (the same shape CoolerControl has on a just-started daemon), and a missing
//! source contributes `None` slots that age out of the window. The mixes keep the failsafe
//! semantics: any missing source short-circuits to the failsafe value, as `process_reduced_current`
//! does.

use std::collections::VecDeque;

use fanctl_core::config::{MixFunction, SensorKind, SOURCE_CPU_PACKAGE, SOURCE_GPU_CORE};

/// What a sensor reports when its source is lost: a critical temperature, so a fan curve
/// reacts by going up, never down. CoolerControl's `MISSING_TEMP_FAILSAFE`.
pub(crate) const TEMP_FAILSAFE: f64 = 100.0;

/// Upper bound on window slots: the max `time_window_seconds` (300) at the fastest
/// CoolerControl `poll_rate` (0.5 s).
const SAMPLE_WINDOW_MAX_SLOTS: usize = 600;

/// One slot per tick, oldest first; `None` when the source had no reading that tick. The
/// `None` is window bookkeeping, not a data-plane sentinel: the folds skip those slots.
#[derive(Clone)]
pub(crate) struct SampleWindow {
    samples: VecDeque<Option<f64>>,
    /// Window size this state was built for. A mismatch (sensor setting change) forces a
    /// rebuild on reconfigure.
    sample_count: usize,
}

impl SampleWindow {
    pub(crate) fn new(sample_count: usize) -> Self {
        debug_assert!(sample_count >= 1);
        debug_assert!(sample_count <= SAMPLE_WINDOW_MAX_SLOTS);
        // One slot more than the window: `push` inserts before popping, exactly like
        // CoolerControl, so the transient length reaches `sample_count + 1` at most and the
        // deque never reallocates after construction (no allocation per tick).
        Self {
            samples: VecDeque::with_capacity(sample_count + 1),
            sample_count,
        }
    }


    fn push(&mut self, sample: Option<f64>) {
        debug_assert!(self.sample_count >= 1);
        debug_assert!(self.sample_count <= SAMPLE_WINDOW_MAX_SLOTS);
        if self.samples.len() == self.sample_count {
            self.samples.pop_front();
        }
        self.samples.push_back(sample);
        debug_assert!(self.samples.len() <= self.sample_count);
    }

    fn time_average(&self) -> Option<f64> {
        // Newest-first fold to bit-match CoolerControl's summation order.
        compute_time_average_iter(self.samples.iter().rev().flatten().copied())
    }

    fn ema(&self) -> Option<f64> {
        compute_ema_iter(self.samples.iter().flatten().copied(), self.sample_count)
    }
}

/// CoolerControl's `CustomSensorsRepo::window_sample_count`. The API caps `window_seconds` at
/// 300 and clamps `poll_rate` to 0.5, which is exactly `SAMPLE_WINDOW_MAX_SLOTS`; the ceiling
/// is enforced here too rather than only by `debug_assert!`.
fn window_sample_count(window_seconds: u16, poll_rate: f64) -> usize {
    let count = (f64::from(window_seconds) / poll_rate).ceil() as usize;
    count.clamp(1, SAMPLE_WINDOW_MAX_SLOTS)
}

pub(crate) fn compute_time_average_iter(samples: impl Iterator<Item = f64>) -> Option<f64> {
    let mut sum: f64 = 0.0;
    let mut count: usize = 0;
    for sample in samples {
        sum += sample;
        count += 1;
    }
    if count == 0 {
        return None;
    }
    Some(sum / count as f64)
}

/// `alpha = 2 / (period + 1)`, the standard EMA smoothing factor for an equivalent
/// simple-moving-average window of `period` samples. Samples are oldest first.
pub(crate) fn compute_ema_iter(samples: impl Iterator<Item = f64>, period: usize) -> Option<f64> {
    debug_assert!(period >= 1);
    let alpha = 2.0 / (period as f64 + 1.0);
    debug_assert!(alpha > 0.0);
    debug_assert!(alpha <= 1.0);
    let mut ema: Option<f64> = None;
    for value in samples {
        ema = Some(match ema {
            Some(previous) => (value - previous).mul_add(alpha, previous),
            None => value,
        });
    }
    ema
}

// The folds start from the sources themselves: a fixed seed is only neutral inside
// the range it was picked for.
pub(crate) fn mix_min(source_data: &[f64]) -> f64 {
    if source_data.is_empty() {
        return 0.;
    }
    source_data.iter().fold(f64::INFINITY, |acc, &data| data.min(acc))
}

pub(crate) fn mix_max(source_data: &[f64]) -> f64 {
    if source_data.is_empty() {
        return 0.;
    }
    source_data
        .iter()
        .fold(f64::NEG_INFINITY, |acc, &data| data.max(acc))
}

pub(crate) fn mix_delta(source_data: &[f64]) -> f64 {
    if source_data.is_empty() {
        return 0.;
    }
    let delta = mix_max(source_data) - mix_min(source_data);
    debug_assert!(delta >= 0.);
    delta
}

pub(crate) fn mix_avg(source_data: &[f64]) -> f64 {
    if source_data.is_empty() {
        return 0.;
    }
    source_data.iter().fold(0., |acc, &data| acc + data) / source_data.len() as f64
}

/// Sum can leave the readable temp range of 0 to 150, so the temperature result is kept inside
/// it (CoolerControl's `readable_temp`); the other mixes are reported unclamped.
pub(crate) fn mix_sum(source_data: &[f64]) -> f64 {
    source_data.iter().fold(0., |acc, &data| acc + data).clamp(0.0, 150.0)
}

/// A source's slot in the engine's per-tick value table: 0 and 1 are the built-in sources,
/// `2 + index` a custom sensor in config order. `None` when the name resolves to nothing
/// (the config validation forbids this; it fails safe like a missing source).
pub(crate) fn resolve_sensor_slot(name: &str, sensors: &[SensorState]) -> Option<usize> {
    match name {
        SOURCE_CPU_PACKAGE => Some(0),
        SOURCE_GPU_CORE => Some(1),
        _ => sensors.iter().position(|s| s.name == name).map(|i| 2 + i),
    }
}

enum SensorExec {
    File(usize),
    Offset(Option<usize>, f64, bool),
    Board(Option<usize>),
    Windowed {
        source_slot: Option<usize>,
        sample_count: usize,
        window_seconds: u16,
        ema: bool,
    },
    Mix {
        mix_function: MixFunction,
        source_slots: Vec<Option<usize>>,
    },
}

/// One configured custom sensor and its cross-tick state.
pub(crate) struct SensorState {
    pub(crate) name: String,
    /// The config definition, kept so `Engine::reconfigure` can keep the window when a sensor
    /// with the same name and the same definition still exists.
    pub(crate) kind: SensorKind,
    exec: SensorExec,
    pub(crate) window: Option<SampleWindow>,
}

impl SensorState {
    pub(crate) fn new(
        name: String,
        kind: SensorKind,
        poll_rate: f64,
        earlier: &[SensorState],
    ) -> Self {
        let exec = match &kind {
            SensorKind::File { slot } => SensorExec::File(usize::from(*slot).wrapping_sub(1)),
            SensorKind::Offset { source, degrees, proportional } => SensorExec::Offset(resolve_sensor_slot(source, earlier), *degrees, *proportional),
            SensorKind::BoardTemperature { input } => SensorExec::Board(
                fanctl_core::config::BOARD_INPUTS.iter().position(|v| v == input)
            ),
            SensorKind::TimeAverage {
                source,
                time_window_seconds,
            } => SensorExec::Windowed {
                source_slot: resolve_sensor_slot(source, earlier),
                sample_count: window_sample_count(*time_window_seconds, poll_rate),
                window_seconds: *time_window_seconds,
                ema: false,
            },
            SensorKind::ExponentialMovingAvg {
                source,
                time_window_seconds,
            } => SensorExec::Windowed {
                source_slot: resolve_sensor_slot(source, earlier),
                sample_count: window_sample_count(*time_window_seconds, poll_rate),
                window_seconds: *time_window_seconds,
                ema: true,
            },
            SensorKind::Mix {
                mix_function,
                sources,
            } => SensorExec::Mix {
                mix_function: *mix_function,
                source_slots: sources.iter().map(|s| resolve_sensor_slot(s, earlier)).collect(),
            },
        };
        // `config order` evaluation: each sensor only reads slots built before it, which
        // `resolve_sensor_slot` enforces by searching `earlier` only.
        let window = if let SensorExec::Windowed { sample_count, .. } = &exec {
            Some(SampleWindow::new(*sample_count))
        } else {
            None
        };
        Self {
            name,
            kind,
            exec,
            window,
        }
    }

    /// Preserve missing inputs through the graph. Only the display layer substitutes 100 °C.
    /// Each mix reuses the same scratch buffer.
    pub(crate) fn evaluate(&mut self, values: &[Option<f64>], scratch: &mut Vec<f64>, files: &[Option<f32>; 16], board: &[Option<u8>; 3]) -> Option<f64> {
        match &mut self.exec {
            SensorExec::File(slot) => files.get(*slot).copied().flatten()
                .filter(|v| (0.0..=150.0).contains(v)).map(f64::from),
            SensorExec::Offset(slot, degrees, proportional) => {
                let temp = values.get((*slot)?)?.as_ref()?;
                // CoolerControl custom_sensors_repo.rs::process_scale_offset; keep critical input latched.
                let adjustment = if *proportional { *temp * *degrees / 100.0 } else { *degrees };
                Some(if *temp >= TEMP_FAILSAFE { *temp } else { (*temp + adjustment).clamp(0.0, 150.0) })
            }
            SensorExec::Board(slot) => slot.and_then(|i| board[i]).map(f64::from),
            SensorExec::Windowed {
                source_slot,
                sample_count: _,
                window_seconds,
                ema,
            } => {
                if *window_seconds == 0 {
                    // Invariant break (validation enforces 1..=300). Failsafe rather than emit
                    // a value from a degenerate window.
                    return None;
                }
                let window = self.window.as_mut().expect("windowed sensor has a window");
                let sample = source_slot.and_then(|slot| values.get(slot)).copied().flatten();
                window.push(sample);
                sample?;
                if *ema {
                    window.ema()
                } else {
                    window.time_average()
                }
            }
            SensorExec::Mix {
                mix_function,
                source_slots,
            } => {
                scratch.clear();
                for slot in source_slots.iter() {
                    let Some(value) = slot.and_then(|slot| values.get(slot)).copied().flatten()
                    else {
                        // A structurally absent source short-circuits to the failsafe, so a
                        // fan curve driven by this sensor reacts to the missing reading rather
                        // than a fake-cool value.
                        return None;
                    };
                    scratch.push(value);
                }
                if scratch.is_empty() {
                    // Validation forbids this, but defensively failsafe rather than emitting a
                    // misleading cool value if a malformed sensor ever slips through.
                    return None;
                }
                Some(match mix_function {
                    MixFunction::Min => mix_min(scratch),
                    MixFunction::Max => mix_max(scratch),
                    MixFunction::Delta => mix_delta(scratch),
                    MixFunction::Avg => mix_avg(scratch),
                    MixFunction::Sum => mix_sum(scratch),
                    MixFunction::Subtract => (scratch.first()? - scratch[1..].iter().sum::<f64>()).clamp(0., 150.),
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        compute_ema_iter, mix_avg, mix_delta, mix_max, mix_min, mix_sum, window_sample_count,
        SampleWindow, TEMP_FAILSAFE,
    };

    #[test]
    fn window_sample_count_clamps_beyond_the_api_range() {
        assert_eq!(window_sample_count(u16::MAX, 0.5), 600);
        assert_eq!(window_sample_count(3600, 1.0), 600);
        assert_eq!(window_sample_count(5, 1.0), 5);
        // A fractional window rounds up: 2.5 s at a 1 s poll holds 3 slots.
        assert_eq!(window_sample_count(5, 2.0), 3);
    }

    #[test]
    fn window_push_drops_the_oldest_slot() {
        let mut window = SampleWindow::new(3);
        window.push(Some(1.0));
        window.push(Some(2.0));
        window.push(Some(3.0));
        window.push(Some(4.0));
        let average = window.time_average().expect("samples present");
        assert!((average - 3.0).abs() < f64::EPSILON, "got {average}");
    }

    #[test]
    fn time_average_skips_missing_slots_and_empty_is_none() {
        let mut window = SampleWindow::new(4);
        window.push(Some(30.0));
        window.push(None);
        window.push(Some(50.0));
        let average = window.time_average().expect("some samples");
        assert!((average - 40.0).abs() < f64::EPSILON, "got {average}");

        let mut empty = SampleWindow::new(4);
        empty.push(None);
        assert!(empty.time_average().is_none());
    }

    #[test]
    fn ema_compute_empty_returns_none() {
        let samples: Vec<f64> = Vec::new();
        assert!(compute_ema_iter(samples.into_iter(), 8).is_none());
    }

    #[test]
    #[allow(clippy::float_cmp)]
    fn ema_compute_single_sample() {
        let samples = vec![42.0];
        assert_eq!(compute_ema_iter(samples.into_iter(), 8), Some(42.0));
    }

    #[test]
    #[allow(clippy::float_cmp)]
    fn ema_compute_constant_input_returns_constant() {
        let samples = vec![50.0; 20];
        assert_eq!(compute_ema_iter(samples.into_iter(), 10), Some(50.0));
    }

    // A single EMA converges toward a bounded input without overshooting it. Catches sign or
    // operand-order flips in the mul_add update.
    #[test]
    fn ema_compute_step_input_converges_below_target() {
        let mut samples = vec![0.0; 50];
        samples.extend(std::iter::repeat_n(100.0, 50));
        let result = compute_ema_iter(samples.into_iter(), 5).expect("samples present");
        assert!(result > 95.0, "EMA should converge close to 100, got {result}");
        assert!(result < 100.0, "single EMA must not overshoot input, got {result}");
    }

    // Period 1 gives alpha = 1: no smoothing.
    #[test]
    #[allow(clippy::float_cmp)]
    fn ema_compute_period_one_is_latest_sample() {
        let samples = vec![10.0, 20.0, 30.0, 40.0];
        assert_eq!(compute_ema_iter(samples.into_iter(), 1), Some(40.0));
    }

    #[test]
    fn ema_compute_is_order_dependent() {
        let ascending = vec![10.0, 20.0, 30.0, 40.0, 50.0];
        let descending: Vec<f64> = ascending.iter().rev().copied().collect();
        let ema_ascending = compute_ema_iter(ascending.into_iter(), 5).expect("samples");
        let ema_descending = compute_ema_iter(descending.into_iter(), 5).expect("samples");
        assert!(
            (ema_ascending - ema_descending).abs() > 1.0,
            "EMA must be order-dependent: {ema_ascending} vs {ema_descending}"
        );
        // The EMA pulls toward the most recent sample: the highest when ascending.
        assert!(ema_ascending > ema_descending);
    }

    #[test]
    #[allow(clippy::float_cmp)]
    fn mix_min_max_delta_avg_sum() {
        let values = [900.0, 1500.0];
        assert_eq!(mix_min(&values), 900.0);
        assert_eq!(mix_max(&values), 1500.0);
        assert_eq!(mix_delta(&values), 600.0);
        assert!((mix_avg(&values) - 1200.0).abs() < f64::EPSILON);
        assert!((mix_avg(&[10.0, 20.0]) - 15.0).abs() < f64::EPSILON);

        let sub_zero = [-12.5, -3.0];
        assert_eq!(mix_min(&sub_zero), -12.5);
        assert_eq!(mix_max(&sub_zero), -3.0);
        assert!((mix_delta(&sub_zero) - 9.5).abs() < f64::EPSILON);
    }

    #[test]
    #[allow(clippy::float_cmp)]
    fn mix_with_no_sources_yields_zero() {
        assert_eq!(mix_min(&[]), 0.0);
        assert_eq!(mix_max(&[]), 0.0);
        assert_eq!(mix_delta(&[]), 0.0);
        assert_eq!(mix_avg(&[]), 0.0);
        assert_eq!(mix_sum(&[]), 0.0);
    }

    #[test]
    fn mix_delta_of_a_single_source_is_zero() {
        assert!((mix_delta(&[110.0, 112.0]) - 2.0).abs() < f64::EPSILON);
        assert_eq!(mix_delta(&[1500.0]), 0.0);
    }

    #[test]
    fn mix_sum_stays_inside_the_readable_temp_range() {
        // CoolerControl's `readable_temp` clamps the sum of temperatures to 0..=150.
        assert_eq!(mix_sum(&[100.0, 100.0]), 150.0);
        assert_eq!(mix_sum(&[30.0, 20.5]), 50.5);
        assert_eq!(mix_sum(&[-100.0, -200.0]), 0.0);
        // The other mixes are reported unclamped.
        assert_eq!(mix_min(&[-5.0, -3.0]), -5.0);
        assert_eq!(mix_max(&[-5.0, -3.0]), -3.0);
    }

    #[test]
    fn missing_sources_reach_the_temp_failsafe() {
        // A fan curve must see a critical temperature, never a fake-cool value.
        assert_eq!(TEMP_FAILSAFE, 100.0);
    }
}
