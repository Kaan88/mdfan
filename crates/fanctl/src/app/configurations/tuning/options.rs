//! What the suite runs, for how long, and the optional temperature limits.
use super::TuneAction;
use crate::window_settings::TUNING_RANGES;
pub(super) use crate::window_settings::Tuning as Options;

pub(super) const OFF: &str = "Turned off in Options";
pub(super) const FIELDS: [&str; TUNING_RANGES.len()] = [
    "Warm-up",
    "Measurement",
    "Cooldown",
    "CPU stop limit",
    "GPU stop limit",
];
pub(super) const FIRST_LIMIT: usize = 3;
/// Where the CPU and GPU limits start when they are turned on.
const LIMITS_ON: [u16; 2] = [95, 85];

/// Warm-up, measurement and cooldown in seconds. Workloads and limits are not part of a preset.
pub(super) const PRESETS: [(&str, [u16; 3]); 3] = [
    ("Quick", [30, 90, 15]),
    ("Standard", [60, 180, 30]),
    ("Thorough", [120, 300, 60]),
];

impl Options {
    /// Idle is the baseline every comparison needs, so it always runs.
    pub(in crate::app::configurations) fn load(&self, i: usize) -> bool {
        [
            true,
            self.rust_build,
            self.cpu_render,
            self.gpu_render,
            self.combined,
        ][i]
    }

    fn timing(&self) -> [u16; 3] {
        [
            self.warmup_seconds,
            self.measure_seconds,
            self.cooldown_seconds,
        ]
    }

    /// The preset these times match, if any.
    pub(super) fn preset(&self) -> Option<usize> {
        PRESETS.iter().position(|(_, t)| *t == self.timing())
    }

    /// What would make a run with these options incomparable to one with `other`. Stop limits
    /// do not change what is measured.
    pub(super) fn differs(&self, other: &Self) -> Option<&'static str> {
        if (1..5).any(|i| self.load(i) != other.load(i)) {
            return Some("Workloads");
        }
        (self.timing() != other.timing()).then_some("Times")
    }

    /// The loads and timing of `other` with this user's current stop limits.
    pub(super) fn matching(self, other: &Self) -> Self {
        Self {
            cpu_limit_c: self.cpu_limit_c,
            gpu_limit_c: self.gpu_limit_c,
            ..*other
        }
    }

    fn slot(&mut self, i: usize) -> &mut u16 {
        match i {
            0 => &mut self.warmup_seconds,
            1 => &mut self.measure_seconds,
            2 => &mut self.cooldown_seconds,
            3 => &mut self.cpu_limit_c,
            _ => &mut self.gpu_limit_c,
        }
    }

    /// `None` when the last load would be turned off.
    fn flip(mut self, i: usize) -> Option<Self> {
        let load = match i {
            1 => &mut self.rust_build,
            2 => &mut self.cpu_render,
            3 => &mut self.gpu_render,
            4 => &mut self.combined,
            _ => return None,
        };
        *load = !*load;
        (1..5).any(|i| self.load(i)).then_some(self)
    }

    /// The CPU (0) or GPU (1) stop limit is set.
    pub(super) fn limited(&self, i: usize) -> bool {
        [self.cpu_limit_c, self.gpu_limit_c][i] != 0
    }

    /// A limit that is off has its own switch and no steps.
    fn step(mut self, i: usize, up: bool) -> Option<Self> {
        let (min, max, step) = TUNING_RANGES[i];
        let value = self.slot(i);
        let old = *value;
        if i >= FIRST_LIMIT && old == 0 {
            return None;
        }
        *value = if up {
            (old + step).min(max)
        } else {
            old.saturating_sub(step).max(min)
        };
        (*value != old).then_some(self)
    }

    /// The options after this action, or `None` when it would change nothing.
    pub(in crate::app::configurations) fn after(mut self, action: TuneAction) -> Option<Self> {
        match action {
            TuneAction::Load(i) => self.flip(i),
            TuneAction::Less(i) => self.step(i, false),
            TuneAction::More(i) => self.step(i, true),
            TuneAction::Limit(i) => {
                *self.slot(FIRST_LIMIT + i) = if self.limited(i) { 0 } else { LIMITS_ON[i] };
                Some(self)
            }
            TuneAction::Preset(i) => {
                let old = self;
                [
                    self.warmup_seconds,
                    self.measure_seconds,
                    self.cooldown_seconds,
                ] = PRESETS[i].1;
                (self != old).then_some(self)
            }
            TuneAction::Defaults => (self != Self::default()).then(Self::default),
            _ => None,
        }
    }

    pub(super) fn text(mut self, i: usize) -> String {
        match *self.slot(i) {
            v if i >= FIRST_LIMIT => format!("{v} °C"),
            v => duration(v),
        }
    }

    /// Seconds from the start of a phase to the end of its measurement.
    pub(super) fn phase_seconds(&self) -> u64 {
        u64::from(self.warmup_seconds) + u64::from(self.measure_seconds)
    }

    pub(super) fn suite_minutes(&self) -> u64 {
        let phases = (0..5).filter(|&i| self.load(i)).count() as u64;
        (phases * self.phase_seconds() + (phases - 1) * u64::from(self.cooldown_seconds))
            .div_ceil(60)
    }
}

pub(super) fn duration(seconds: u16) -> String {
    match (seconds / 60, seconds % 60) {
        (0, s) => format!("{s} s"),
        (m, 0) => format!("{m} min"),
        (m, s) => format!("{m} min {s} s"),
    }
}
