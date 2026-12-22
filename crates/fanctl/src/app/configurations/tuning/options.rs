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
const FIRST_LIMIT: usize = 3;

impl Options {
    /// Idle is the baseline every comparison needs, so it always runs.
    pub(super) fn load(&self, i: usize) -> bool {
        [
            true,
            self.rust_build,
            self.cpu_render,
            self.gpu_render,
            self.combined,
        ][i]
    }

    /// What would make a run with these options incomparable to one with `other`. Stop limits
    /// do not change what is measured.
    pub(super) fn differs(&self, other: &Self) -> Option<&'static str> {
        if (1..5).any(|i| self.load(i) != other.load(i)) {
            return Some("Workloads");
        }
        let timing = |o: &Self| (o.warmup_seconds, o.measure_seconds, o.cooldown_seconds);
        (timing(self) != timing(other)).then_some("Times")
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

    /// A limit that is off sits above its highest value.
    fn step(mut self, i: usize, up: bool) -> Option<Self> {
        let (min, max, step) = TUNING_RANGES[i];
        let limit = i >= FIRST_LIMIT;
        let value = self.slot(i);
        let old = *value;
        *value = match (up, old) {
            (true, 0) if limit => 0,
            (false, 0) if limit => max,
            (true, _) if limit && old == max => 0,
            (true, _) => (old + step).min(max),
            (false, _) => old.saturating_sub(step).max(min),
        };
        (*value != old).then_some(self)
    }

    /// The options after this action, or `None` when it would change nothing.
    pub(super) fn after(self, action: TuneAction) -> Option<Self> {
        match action {
            TuneAction::Load(i) => self.flip(i),
            TuneAction::Less(i) => self.step(i, false),
            TuneAction::More(i) => self.step(i, true),
            TuneAction::Defaults => (self != Self::default()).then(Self::default),
            _ => None,
        }
    }

    pub(super) fn text(mut self, i: usize) -> String {
        match *self.slot(i) {
            0 if i >= FIRST_LIMIT => "Off".into(),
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
