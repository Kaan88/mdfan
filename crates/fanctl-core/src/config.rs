//! The config file: custom sensors, profiles (curves with their function) and the channel
//! assignments. Field names follow CoolerControl's `setting.rs` (commit 0d73fb9) where the concept
//! is the same, so the engine port reads naturally.
//!
//! Named TOML files are stored and selected through [`crate::configurations`].

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::board::{BoardDescription, HeaderRole, MSI_MPG_Z790_CARBON_WIFI};

/// Maximum number of fan channels in the config and status block.
pub const CHANNEL_COUNT: usize = 16;

/// Built-in temperature source: CPU package temperature (MSR).
pub const SOURCE_CPU_PACKAGE: &str = "cpu_package";
/// Built-in temperature source: GPU core temperature (NVML).
pub const SOURCE_GPU_CORE: &str = "gpu_core";
/// All built-in sources, in display order.
pub const BUILTIN_SOURCES: [&str; 2] = [SOURCE_CPU_PACKAGE, SOURCE_GPU_CORE];

/// Longest name accepted for a sensor, profile or channel (fits the status block's name field).
pub const MAX_NAME_LEN: usize = 31;
/// Longest time window of a time-average or EMA sensor, in seconds (CoolerControl's limit is 300).
pub const MAX_TIME_WINDOW_SECONDS: u16 = 300;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Engine tick in milliseconds.
    #[serde(default = "default_poll_interval_ms")]
    pub poll_interval_ms: u32,
    /// Opt-in NVML device 0 control. Unset leaves the driver alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nvidia_profile: Option<String>,
    /// Custom sensors, evaluated in order; a sensor may only use built-in sources and sensors
    /// listed before it.
    #[serde(default, rename = "sensor")]
    pub sensors: Vec<CustomSensor>,
    #[serde(default, rename = "tray_sensor", skip_serializing_if = "Vec::is_empty")]
    pub tray_sensors: Vec<TraySensor>,
    #[serde(default, rename = "profile")]
    pub profiles: Vec<Profile>,
    /// Channels not listed are left to the BIOS.
    #[serde(rename = "channel")]
    pub channels: Vec<Channel>,
    /// Display order in groups of physical header IDs. A group shares its profile.
    #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "read_layout")]
    pub fan_layout: Vec<FanGroup>,
}

/// A named group owns one curve. An unnamed row orders a single independent fan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FanGroup {
    pub members: Vec<u8>,
    pub name: Option<String>,
    pub profile: Option<String>,
    pub color: Option<String>,
}

const GROUP_COLORS: [[u8; 3]; CHANNEL_COUNT] = [
    [34, 184, 176], [249, 117, 104], [172, 132, 242], [240, 177, 57],
    [85, 152, 242], [137, 202, 91], [233, 111, 169], [66, 198, 235],
    [243, 142, 66], [129, 134, 242], [67, 196, 135], [222, 95, 110],
    [206, 189, 82], [184, 107, 204], [98, 169, 196], [209, 147, 135],
];

fn parse_group_color(value: &str) -> Option<[u8; 3]> {
    let hex = value.strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) { return None; }
    let [_, r, g, b] = u32::from_str_radix(hex, 16).ok()?.to_be_bytes();
    Some([r, g, b])
}

impl FanGroup {
    pub fn single(index: u8) -> Self {
        Self { members: vec![index], name: None, profile: None, color: None }
    }
}

fn read_layout<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<FanGroup>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Row { Group(FanGroup), Legacy(Vec<u8>) }
    Ok(Vec::<Row>::deserialize(d)?.into_iter().map(|row| match row {
        Row::Group(group) => group,
        Row::Legacy(members) => FanGroup { members, name: None, profile: None, color: None },
    }).collect())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TraySensor {
    pub source: String,
    pub color: String,
}

impl TraySensor {
    pub fn rgb(&self) -> Option<u32> {
        let hex = self.color.strip_prefix('#')?;
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) { return None; }
        u32::from_str_radix(hex, 16).ok()
    }
}

fn default_poll_interval_ms() -> u32 {
    1000
}

// No `deny_unknown_fields` here: serde does not support it together with `flatten`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CustomSensor {
    pub name: String,
    #[serde(flatten)]
    pub kind: SensorKind,
}

/// Derived inputs, evaluated in declaration order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SensorKind {
    Offset { source: String, degrees: f64, #[serde(default)] proportional: bool },
    File { slot: u8 },
    /// One-based IT8689E temperature input. Never a fan header index.
    BoardTemperature { input: u8 },
    TimeAverage {
        source: String,
        time_window_seconds: u16,
    },
    ExponentialMovingAvg {
        source: String,
        time_window_seconds: u16,
    },
    Mix {
        mix_function: MixFunction,
        sources: Vec<String>,
    },
}

/// Inputs in the same order as the three channels in the driver snapshot.
pub const BOARD_INPUTS: [u8; 3] = [1, 2, 5];

impl SensorKind {
    /// The sources this sensor reads.
    pub fn sources(&self) -> Vec<&str> {
        match self {
            SensorKind::BoardTemperature { .. } => Vec::new(),
            SensorKind::TimeAverage { source, .. } | SensorKind::ExponentialMovingAvg { source, .. } => {
                vec![source.as_str()]
            }
            SensorKind::Offset { source, .. } => vec![source],
            SensorKind::File { .. } => vec![],
            SensorKind::Mix { sources, .. } => sources.iter().map(String::as_str).collect(),
        }
    }
}

/// CoolerControl's `CustomSensorMixFunctionType` (WeightedAvg left out).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MixFunction {
    Min,
    Max,
    Delta,
    Avg,
    Sum,
    Subtract,
}

/// A Mix or Sync references earlier curves only. This makes evaluation order explicit.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Curve {
    #[default]
    Graph,
    Flat,
    Linear,
    Trigger {
        #[serde(default)]
        response: u8,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        response_down: Option<u8>,
    },
    // Keep the original two-point feedback controller for saved profiles.
    Auto,
    #[serde(rename = "auto_load")]
    Load { step: u8, deadband: u8, response: u8 },
    Sync { source: String, offset: i16, #[serde(default)] proportional: bool },
    Mix {
        first: String,
        second: String,
        operation: Operation,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        extra: Vec<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation { Max, Min, Average, Sum, Subtract }

impl Curve {
    pub fn is_graph(&self) -> bool { matches!(self, Self::Graph) }

    pub fn inputs(&self) -> impl Iterator<Item = &str> {
        let refs = match self {
            Self::Sync { source, .. } => [Some(source.as_str()), None],
            Self::Mix { first, second, .. } => [Some(first.as_str()), Some(second.as_str())],
            _ => [None, None],
        };
        let extra: &[String] = match self { Self::Mix { extra, .. } => extra, _ => &[] };
        refs.into_iter().flatten().chain(extra.iter().map(String::as_str))
    }

    pub fn composed(&self) -> bool { matches!(self, Self::Sync { .. } | Self::Mix { .. }) }
}

/// A named temperature curve or a composition of earlier curve outputs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    #[serde(default, skip_serializing_if = "Curve::is_graph")]
    pub curve: Curve,
    pub name: String,
    /// Temperature source, empty for a composition.
    pub sensor: String,
    /// `(temperature °C, duty %)` points, ascending by temperature (CoolerControl's
    /// `speed_profile`; normalised by the engine as `normalize_profile` does).
    pub speed_profile: Vec<(f32, u8)>,
    #[serde(default)]
    pub function: Function,
}

/// CoolerControl's `Function`: step sizes, threshold hopping and the type-specific fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Function {
    /// Smallest duty change applied (`duty_minimum` in CoolerControl).
    #[serde(default = "default_step_size_min")]
    pub step_size_min: u8,
    /// Largest duty change per tick (`duty_maximum`); 0 = a fixed step of `step_size_min`.
    #[serde(default = "default_step_size_max")]
    pub step_size_max: u8,
    /// Smallest change when decreasing; 0 = decreases use the increase sizes
    /// (`step_size_min` / `step_size_max`) and `step_size_max_decreasing` is ignored.
    #[serde(default)]
    pub step_size_min_decreasing: u8,
    /// Largest change per tick when decreasing; 0 = a fixed step of `step_size_min_decreasing`
    /// (only when that is non-zero, see above).
    #[serde(default)]
    pub step_size_max_decreasing: u8,
    /// Bypass the thresholds when the duty has not changed for 30+ s and is off target.
    #[serde(default = "default_true")]
    pub threshold_hopping: bool,
    /// Bypass `step_size_min` when the target is exactly 0% or 100%.
    #[serde(default)]
    pub bypass_min_at_extremes: bool,
    #[serde(default)]
    pub kind: FunctionKind,
}

fn default_step_size_min() -> u8 {
    2
}
fn default_step_size_max() -> u8 {
    100
}
fn default_true() -> bool {
    true
}

impl Default for Function {
    fn default() -> Self {
        Self {
            step_size_min: default_step_size_min(),
            step_size_max: default_step_size_max(),
            step_size_min_decreasing: 0,
            step_size_max_decreasing: 0,
            threshold_hopping: true,
            bypass_min_at_extremes: false,
            kind: FunctionKind::Identity,
        }
    }
}

/// CoolerControl's `FunctionKind`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "f_type", rename_all = "snake_case")]
pub enum FunctionKind {
    #[default]
    Identity,
    Standard {
        /// Temperature rise (°C) needed before the duty follows (hysteresis).
        deviance: Option<f32>,
        /// Apply changes only on the way down.
        only_downward: Option<bool>,
        /// Seconds a temperature rise must persist before the duty follows: every reading in
        /// this window has to be beyond the hysteresis band, and the duty follows the lowest of
        /// them (the level that held for the whole window).
        response_delay: Option<u8>,
        /// Temperature fall (°C) needed before the duty follows; `None` = `deviance`.
        /// mdfan addition (CoolerControl has one value for both directions).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        deviance_decreasing: Option<f32>,
        /// Seconds a temperature fall must persist; `None` = `response_delay`. The duty follows
        /// the highest reading in the window. mdfan addition.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        response_delay_decreasing: Option<u8>,
        /// Ignore hysteresis at limits: while the input temperature sits at or
        /// beyond one of the curve's end temperatures, the hysteresis band no longer holds the
        /// duty, so a sustained reading at an end applies within the response delay of its
        /// direction. The response delay itself still applies. `None` = false.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ignore_hysteresis_at_limits: Option<bool>,
    },
}

/// One fan header and what drives it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Channel {
    /// Board header index.
    pub index: u8,
    pub name: String,
    /// The profile driving it; `None` leaves it to the BIOS.
    #[serde(default)]
    pub profile: Option<String>,
    /// Floor for the duty written, in percent.
    #[serde(default)]
    pub min_duty: u8,
    /// Minimum startup duty when leaving zero.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub start_duty: u8,
    /// Hold startup duty this many milliseconds. Zero preserves a single tick.
    #[serde(default, skip_serializing_if = "duration_is_zero")]
    pub start_duration_ms: u32,
    /// Positive commands below this value request a stop.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub stop_duty: u8,
    /// Explicit hardware declaration for a dual-purpose fan/pump connector only.
    #[serde(default, skip_serializing_if = "is_false")]
    pub case_fan: bool,
    /// Whether the connected fan provides a speed signal. Omitted means true.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub tach: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn duration_is_zero(ms: &u32) -> bool { *ms == 0 }

fn is_zero(value: &u8) -> bool {
    *value == 0
}

fn is_true(value: &bool) -> bool {
    *value
}

pub const PUMP_MIN_DUTY: u8 = 50;

/// The Standard function both built-in configs share: Fan Control's hysteresis up/down (°C)
/// and response time up/down (s) map to `deviance` / `deviance_decreasing` and
/// `response_delay` / `response_delay_decreasing`, the curve's "Ignore hysteresis at limits"
/// is on (as in every Fan Control profile that keeps the default).
fn standard(step_up: u8, step_down: u8, hysteresis_down: f32, response_down: u8) -> Function {
    Function {
        step_size_min: 1,
        step_size_max: step_up,
        step_size_min_decreasing: 1,
        step_size_max_decreasing: step_down,
        threshold_hopping: true,
        bypass_min_at_extremes: false,
        kind: FunctionKind::Standard {
            deviance: Some(2.0),
            only_downward: Some(false),
            response_delay: Some(3),
            deviance_decreasing: Some(hysteresis_down),
            response_delay_decreasing: Some(response_down),
            ignore_hysteresis_at_limits: Some(true),
        },
    }
}

fn fnv1a(seed: u32, bytes: impl IntoIterator<Item = u8>) -> u32 {
    bytes.into_iter().fold(seed, |hash, byte| (hash ^ u32::from(byte)).wrapping_mul(16777619))
}

/// The revision the engine publishes in the status block for an accepted configuration: the
/// settings fingerprint `revision` combined with the selected configuration's name, compared
/// without case like Windows file names. Two names with identical settings publish different
/// revisions, so the window sees when the engine has taken up a switch. Zero means unknown.
pub fn named_revision(revision: u32, name: &str) -> u32 {
    if revision == 0 {
        return 0;
    }
    let settings = fnv1a(2166136261, revision.to_le_bytes());
    fnv1a(settings, std::iter::once(0).chain(name.bytes().map(|b| b.to_ascii_lowercase()))).max(1)
}

impl Config {
    pub fn fan_group(&self, index: u8) -> Option<&FanGroup> {
        self.fan_layout.iter().find(|g| g.name.is_some() && g.members.contains(&index))
    }

    pub fn profile_for<'a>(&'a self, channel: &'a Channel) -> Option<&'a String> {
        match self.fan_group(channel.index) {
            Some(group) => group.profile.as_ref(),
            None => channel.profile.as_ref(),
        }
    }

    pub fn ungroup(&mut self, index: u8) {
        if let Some(pos) = self.fan_layout.iter().position(|g| g.name.is_some() && g.members.contains(&index)) {
            let group = &mut self.fan_layout[pos];
            if let Some(ch) = self.channels.iter_mut().find(|c| c.index == index) {
                ch.profile.clone_from(&group.profile);
            }
            group.members.retain(|&i| i != index);
            if group.members.is_empty() {
                self.fan_layout[pos] = FanGroup::single(index);
            } else {
                self.fan_layout.insert(pos + 1, FanGroup::single(index));
            }
        }
    }

    /// Resolve by physical header so moving a group never changes its color.
    pub fn group_color(&self, id: u8) -> [u8; 3] {
        self.fan_group(id).and_then(|g| g.color.as_deref())
            .and_then(parse_group_color).unwrap_or(GROUP_COLORS[0])
    }

    /// Reserve even later custom colors before assigning any defaults.
    pub fn assign_group_colors(&mut self) {
        let mut used: HashSet<_> = self.fan_layout.iter()
            .filter_map(|g| g.color.as_deref().and_then(parse_group_color)).collect();
        for group in &mut self.fan_layout {
            if group.name.is_none() || group.color.is_some() { continue; }
            if let Some([r, g, b]) = GROUP_COLORS.into_iter().find(|rgb| used.insert(*rgb)) {
                group.color = Some(format!("#{r:02X}{g:02X}{b:02X}"));
            }
        }
    }

    fn migrate_groups(&mut self) -> Result<(), String> {
        for (pos, group) in self.fan_layout.iter_mut().enumerate() {
            if group.name.is_some() || group.members.len() < 2 { continue; }
            if group.profile.is_some() || group.color.is_some() || group.members.len() > CHANNEL_COUNT {
                return Err("Invalid unnamed fan group".into());
            }
            let mut shared = None;
            for id in &group.members {
                let ch = self.channels.iter_mut().find(|c| c.index == *id).ok_or("Missing grouped header")?;
                if *shared.get_or_insert_with(|| ch.profile.clone()) != ch.profile {
                    return Err("Legacy fan group has different profiles".into());
                }
                ch.profile = None;
            }
            group.profile = shared.flatten();
            group.name = Some(format!("Group {}", pos + 1));
        }
        self.assign_group_colors();
        Ok(())
    }

    /// Stable fingerprint of the settings alone. Zero means unknown.
    pub fn revision(&self) -> u32 {
        fnv1a(2166136261, self.to_toml().bytes()).max(1)
    }

    pub fn from_toml(text: &str) -> Result<Self, String> {
        Self::from_toml_for_board(text, None)
    }

    pub fn from_toml_for_board(text: &str, board: Option<&BoardDescription>) -> Result<Self, String> {
        let mut config: Config = toml::from_str(text).map_err(|e| e.to_string())?;
        config.migrate_groups()?;
        config.validate_for_board(board).map_err(|errors| errors.join("\n"))?;
        Ok(config)
    }

    pub fn to_toml(&self) -> String {
        toml::to_string(self).expect("config serialises")
    }

    /// Every problem found, or `Ok` when the engine can run this config.
    pub fn validate(&self) -> Result<(), Vec<String>> {
        self.validate_for_board(None)
    }

    pub fn validate_for_board(&self, board: Option<&BoardDescription>) -> Result<(), Vec<String>> {
        let mut errors = Diagnostics::default();
        if self.sensors.len() > 128 || self.profiles.len() > 128 || self.channels.len() > CHANNEL_COUNT {
            return Err(vec!["Configuration exceeds 128 sensors, 128 profiles or 16 channels".into()]);
        }
        // CoolerControl clamps its poll rate to 0.5..=5 s; below that the stack, latch and window
        // caps (255 / 255 / 600 slots) would start shortening the configured delays.
        if !(500..=5_000).contains(&self.poll_interval_ms) {
            errors.push(format!("poll_interval_ms {} is outside 500..=5000", self.poll_interval_ms));
        }

        let mut known: HashSet<&str> = BUILTIN_SOURCES.into_iter().collect();
        for sensor in &self.sensors {
            // An oversized name or input list ends this sensor's checks: its diagnostics would
            // otherwise repeat a long name once per input.
            if !check_name(&mut errors, "sensor", &sensor.name) {
                continue;
            }
            if known.contains(sensor.name.as_str()) {
                errors.push(format!("sensor name \"{}\" is used twice or is a built-in source", sensor.name));
            }
            if let SensorKind::BoardTemperature { input } = sensor.kind
                && (!BOARD_INPUTS.contains(&input) || board.is_some_and(|b| b.chip != "IT8689E"))
            {
                errors.push(format!("Unsupported board temperature input T{input}"));
            }
            let sources = sensor.kind.sources();
            if sources.len() > 128 {
                errors.push(format!("sensor \"{}\": at most 128 inputs are supported", sensor.name));
                continue;
            }
            match sensor.kind {
                SensorKind::Offset { degrees, .. } if !(-100.0..=100.0).contains(&degrees) =>
                    errors.push(format!("{}: offset must be -100..100", sensor.name)),
                SensorKind::File { slot } if !(1..=16).contains(&slot) =>
                    errors.push(format!("{}: file slot must be 1..16", sensor.name)),
                _ => {}
            }
            if sources.is_empty()
                && !matches!(sensor.kind, SensorKind::File { .. } | SensorKind::BoardTemperature { .. })
            {
                errors.push(format!("sensor \"{}\" has no sources", sensor.name));
            }
            for source in sources {
                if !known.contains(source) {
                    errors.push(format!(
                        "sensor \"{}\" reads \"{}\", which is not a built-in source or a sensor listed before it",
                        sensor.name, shown(source)
                    ));
                }
            }
            if let SensorKind::TimeAverage { time_window_seconds, .. }
            | SensorKind::ExponentialMovingAvg { time_window_seconds, .. } = &sensor.kind
                && !(1..=MAX_TIME_WINDOW_SECONDS).contains(time_window_seconds)
            {
                errors.push(format!(
                    "sensor \"{}\": time window {time_window_seconds} s is outside 1..={MAX_TIME_WINDOW_SECONDS}",
                    sensor.name
                ));
            }
            known.insert(sensor.name.as_str());
        }

        let mut pinned = HashSet::new();
        for sensor in &self.tray_sensors {
            if !known.contains(sensor.source.as_str()) || !pinned.insert(&sensor.source) || sensor.rgb().is_none() {
                errors.push("Tray icons require unique temperature sources and #RRGGBB colors".into());
                break;
            }
        }

        let mut profiles: HashMap<&str, &Profile> = HashMap::new();
        for profile in &self.profiles {
            if !check_name(&mut errors, "profile", &profile.name) {
                continue;
            }
            if matches!(&profile.curve, Curve::Mix { extra, .. } if extra.len() > 126) {
                errors.push(format!("{}: too many mix inputs", profile.name));
                continue;
            }
            let mut seen = HashSet::new();
            for input in profile.curve.inputs() {
                if !seen.insert(input) {
                    errors.push(format!("{}: choose distinct curves", profile.name));
                }
                if !profiles.contains_key(input) {
                    errors.push(format!("{}: {} must be an earlier curve", profile.name, shown(input)));
                }
            }
            let points = &profile.speed_profile;
            match &profile.curve {
                Curve::Sync { offset, .. } if !(-100..=100).contains(offset) =>
                    errors.push(format!("{}: sync offset must be -100..100", profile.name)),
                Curve::Trigger { response, response_down } if *response > 60 || response_down.is_some_and(|s| s > 60) =>
                    errors.push(format!("{}: response must be 0..60 s", profile.name)),
                Curve::Load { step, deadband, response } if !(1..=100).contains(step)
                    || *response > 60 || *deadband > 50
                    || (points.len() == 2 && f32::from(*deadband) >= points[1].0 - points[0].0) =>
                    errors.push(format!("{}: use step 1..100, response 0..60 s and a deadband 0..50 °C smaller than the temperature span", profile.name)),
                Curve::Flat if points.len() != 1 =>
                    errors.push(format!("{}: Flat needs one duty point", profile.name)),
                Curve::Linear | Curve::Trigger { .. } | Curve::Load { .. } | Curve::Auto if points.len() != 2
                    || points[0].1 > points[1].1 || points[1].0 >= 100.0 =>
                    errors.push(format!("{}: use two increasing temperatures below 100 °C and nondecreasing duties", profile.name)),
                _ => {}
            }
            if profile.curve.composed() && (!profile.sensor.is_empty() || !points.is_empty()) {
                errors.push(format!("{}: composed curves use curve inputs only", profile.name));
            }
            if !matches!(profile.curve, Curve::Graph | Curve::Linear) && profile.function != Function::default()
                && !(profile.function.step_size_min == 1 && profile.function.step_size_min_decreasing == 1
                    && profile.function.step_size_max > 0 && profile.function.step_size_max_decreasing > 0
                    && matches!(profile.function.kind, FunctionKind::Identity)
                    && profile.function.threshold_hopping && !profile.function.bypass_min_at_extremes) {
                errors.push(format!("{}: only direct up/down step limits are supported for this type", profile.name));
            }
            if profiles.insert(profile.name.as_str(), profile).is_some() {
                errors.push(format!("profile name \"{}\" is used twice", profile.name));
            }
            if !profile.curve.composed() && !known.contains(profile.sensor.as_str()) {
                errors.push(format!("profile \"{}\" reads unknown sensor \"{}\"", profile.name, shown(&profile.sensor)));
            }
            if profile.speed_profile.len() > 512 {
                errors.push(format!("profile \"{}\": at most 512 curve points are supported", profile.name));
                continue;
            }
            if !profile.curve.composed() && profile.speed_profile.is_empty() {
                errors.push(format!("profile \"{}\" has no points", profile.name));
            }
            for window in profile.speed_profile.windows(2) {
                if window[1].0 <= window[0].0 {
                    errors.push(format!("profile \"{}\": temperatures must strictly increase", profile.name));
                    break;
                }
            }
            for &(temp, duty) in &profile.speed_profile {
                if !temp.is_finite() || !(0.0..=150.0).contains(&temp) {
                    errors.push(format!("profile \"{}\": temperature {temp} is outside 0..=150", profile.name));
                }
                if duty > 100 {
                    errors.push(format!("profile \"{}\": duty {duty} is above 100", profile.name));
                }
            }
            let f = &profile.function;
            if f.step_size_min == 0 || f.step_size_min > 100 || f.step_size_max > 100 {
                errors.push(format!("profile \"{}\": step sizes must be within 1..=100", profile.name));
            }
            if f.step_size_min_decreasing > 100 || f.step_size_max_decreasing > 100 {
                errors.push(format!(
                    "profile \"{}\": decreasing step sizes must be within 0..=100",
                    profile.name
                ));
            }
            for (direction, min, max) in [
                ("up", f.step_size_min, f.step_size_max),
                ("down", f.step_size_min_decreasing, f.step_size_max_decreasing),
            ] {
                if max != 0 && min > max {
                    errors.push(format!("profile \"{}\": {direction} minimum step {min} exceeds maximum {max}", profile.name));
                }
            }
            if let FunctionKind::Standard { deviance, response_delay, only_downward, deviance_decreasing, .. } = f.kind {
                for (field, present) in [
                    ("deviance", deviance.is_some()),
                    ("response_delay", response_delay.is_some()),
                    ("only_downward", only_downward.is_some()),
                ] {
                    if !present {
                        errors.push(format!("profile \"{}\": Standard requires {field}", profile.name));
                    }
                }
                for (field, value) in [("deviance", deviance), ("deviance_decreasing", deviance_decreasing)] {
                    if let Some(d) = value
                        && !(0.0..=20.0).contains(&d)
                    {
                        errors.push(format!("profile \"{}\": {field} {d} is outside 0..=20", profile.name));
                    }
                }
            }
        }

        if let Some(name) = &self.nvidia_profile {
            if !self.profiles.iter().any(|p| &p.name == name && p.sensor == SOURCE_GPU_CORE) {
                errors.push("nvidia_profile must name a profile reading gpu_core directly".into());
            }
            if self.poll_interval_ms > 1000 {
                errors.push("NVIDIA control requires a poll interval of at most 1000 ms".into());
            }
        }

        let mut seen = [false; CHANNEL_COUNT];
        for channel in &self.channels {
            check_name(&mut errors, "channel", &channel.name);
            let name = shown(&channel.name);
            let index = usize::from(channel.index);
            if index >= CHANNEL_COUNT {
                errors.push(format!("channel \"{}\": index {} is outside 0..={}", name, channel.index, CHANNEL_COUNT - 1));
                continue;
            }
            if board.is_some_and(|b| index >= b.headers.len()) {
                errors.push(format!("channel \"{}\": this board has no header at index {index}", name));
            }
            if std::mem::replace(&mut seen[index], true) {
                errors.push(format!("channel index {} is listed twice", channel.index));
            }
            let header = board.and_then(|b| b.headers.get(index));
            if channel.case_fan && header.is_some_and(|h| h.role != HeaderRole::FanOrPump) {
                errors.push(format!("channel {name}: case_fan requires a dual-purpose fan/pump header"));
            }
            if channel.start_duration_ms > 10_000 {
                errors.push(format!("channel {name}: start_duration_ms must be in 0-10000"));
            }
            if channel.start_duty > 100 || channel.stop_duty > 100 {
                errors.push(format!("channel {name}: start_duty and stop_duty must be in 0-100"));
            }
            if channel.min_duty > 100 {
                errors.push(format!("channel \"{}\": min_duty {} is above 100", name, channel.min_duty));
            }
            if let Some(profile) = self.profile_for(channel) {
                if !profiles.contains_key(profile.as_str()) {
                    errors.push(format!("channel \"{}\" uses unknown profile \"{}\"", name, shown(profile)));
                }
                let floor = header.map_or(0, |h| h.configured(Some(channel)).min_duty());
                if channel.min_duty < floor {
                    errors.push(format!("the pump channel needs min_duty of at least {floor}"));
                }
            }
        }

        let mut listed = [false; CHANNEL_COUNT];
        let mut names = HashSet::new();
        for group in &self.fan_layout {
            if let Some(name) = &group.name {
                if check_name(&mut errors, "fan group", name) {
                    let key = name.trim().to_lowercase();
                    if matches!(key.as_str(), "independent" | "new group") {
                        errors.push("Reserved fan group name".into());
                    } else if !names.insert(key) {
                        errors.push("Duplicate fan group name".into());
                    }
                }
                if group.color.as_deref().is_some_and(|s| parse_group_color(s).is_none()) {
                    errors.push("Fan group color must use #RRGGBB".into());
                }
            } else if group.members.len() != 1 || group.profile.is_some() || group.color.is_some() {
                errors.push("Unnamed rows must contain one independent fan".into());
            }
            if group.members.is_empty() || group.members.len() > CHANNEL_COUNT {
                errors.push("fan_layout requires nonempty groups of physical headers".into());
                break;
            }
            for &index in &group.members {
                let Some(slot) = listed.get_mut(usize::from(index)) else {
                    errors.push("fan_layout contains an invalid header".into());
                    break;
                };
                if std::mem::replace(slot, true) || board.is_some_and(|b| usize::from(index) >= b.headers.len()) {
                    errors.push("fan_layout contains a duplicate or unavailable header".into());
                    break;
                }
                if group.name.is_some() {
                    let Some(ch) = self.channels.iter().find(|c| c.index == index) else {
                        errors.push("grouped headers must be configured".into());
                        break;
                    };
                    if board.and_then(|b| b.headers.get(usize::from(index))).is_some_and(|h| h.configured(Some(ch)).min_duty() > 0) {
                        errors.push("Keep pump headers independent".into());
                    }
                    if ch.profile.is_some() {
                        errors.push("Set the profile on the group, not on a member".into());
                    }
                }
            }
        }
        errors.finish()
    }

    /// A fuller example for the demo, the screenshots and the tests; not a default. It shows
    /// what a working config looks like: a CPU average and a GPU average, a case sensor that
    /// takes the warmer of the two, three curves on them and five assigned headers (every
    /// remaining system header stays with the BIOS). The curves and functions are
    /// [`Config::generic()`]'s.
    pub fn example() -> Self {
        let channel = |index: u8, name: &str, profile: Option<&str>, min_duty: u8| Channel {
            index,
            name: name.to_string(),
            profile: profile.map(str::to_string),
            min_duty,
            start_duty: 0, start_duration_ms: 0, stop_duty: 0, case_fan: false,
            tach: true,
        };
        let profile = |name: &str, sensor: &str, points: &[(f64, u8)]| Profile {
            curve: Default::default(),
            name: name.to_string(),
            sensor: sensor.into(),
            speed_profile: points.iter().map(|&(t, d)| (t as f32, d)).collect(),
            function: standard(4, 2, 4.0, 8),
        };
        Config {
            poll_interval_ms: 1000,
            nvidia_profile: None,
            sensors: vec![
                CustomSensor {
                    name: "CPU Avg".into(),
                    kind: SensorKind::TimeAverage { source: SOURCE_CPU_PACKAGE.into(), time_window_seconds: 20 },
                },
                CustomSensor {
                    name: "GPU Avg".into(),
                    kind: SensorKind::TimeAverage { source: SOURCE_GPU_CORE.into(), time_window_seconds: 10 },
                },
                CustomSensor {
                    name: "Case Temp".into(),
                    kind: SensorKind::Mix {
                        mix_function: MixFunction::Max,
                        sources: vec!["CPU Avg".into(), "GPU Avg".into()],
                    },
                },
            ],
            tray_sensors: vec![],
            profiles: vec![
                profile("CPU", "CPU Avg", &[(20.0, 30), (50.0, 30), (65.0, 40), (75.0, 55), (85.0, 80), (92.0, 100)]),
                profile("Pump", "CPU Avg", &[(20.0, 70), (60.0, 70), (80.0, 85), (90.0, 100)]),
                profile("Case", "Case Temp", &[(20.0, 30), (55.0, 30), (70.0, 40), (80.0, 55), (88.0, 75), (95.0, 100)]),
            ],
            channels: vec![
                channel(0, "CPU fan", Some("CPU"), 30),
                channel(1, "Pump", Some("Pump"), 60),
                channel(2, "Rear", Some("Case"), 30),
                Channel { tach: false, ..channel(3, "Front", Some("Case"), 30) },
                channel(4, "Top", Some("Case"), 30),
                channel(5, "SYS_FAN4", None, 0),
                channel(6, "SYS_FAN5", None, 0),
                channel(7, "SYS_FAN6", None, 0),
            ],
            fan_layout: Vec::new(),
        }
    }

    /// The reference board's default, also used by the standalone config example.
    pub fn generic() -> Self {
        Self::generic_for(MSI_MPG_Z790_CARBON_WIFI)
    }

    /// The built-in default for a supported board. CPU and pump headers follow the CPU average.
    /// System headers stay on BIOS control until assigned a profile.
    pub fn generic_for(board: &BoardDescription) -> Self {
        let profile = |name: &str, points: &[(f64, u8)]| Profile {
            curve: Default::default(),
            name: name.to_string(),
            sensor: "CPU Avg".into(),
            speed_profile: points.iter().map(|&(t, d)| (t as f32, d)).collect(),
            function: standard(4, 2, 4.0, 8),
        };
        Config {
            poll_interval_ms: 1000,
            nvidia_profile: None,
            sensors: vec![CustomSensor {
                name: "CPU Avg".into(),
                kind: SensorKind::TimeAverage { source: SOURCE_CPU_PACKAGE.into(), time_window_seconds: 20 },
            }],
            tray_sensors: vec![],
            profiles: vec![
                profile("CPU", &[(20.0, 30), (50.0, 30), (65.0, 40), (75.0, 55), (85.0, 80), (92.0, 100)]),
                profile("Pump", &[(20.0, 70), (60.0, 70), (80.0, 85), (90.0, 100)]),
                profile("Case", &[(20.0, 30), (55.0, 30), (70.0, 40), (80.0, 55), (88.0, 75), (95.0, 100)]),
            ],
            channels: board.headers.iter().take(CHANNEL_COUNT).enumerate().map(|(index, header)| {
                let (profile, min_duty) = match header.role {
                    HeaderRole::Cpu => (Some("CPU"), 30),
                    HeaderRole::Pump | HeaderRole::FanOrPump => (Some("Pump"), 60),
                    HeaderRole::System => (None, 0),
                };
                Channel {
                    index: index as u8,
                    name: header.name.into(),
                    profile: profile.map(str::to_owned),
                    min_duty,
                    start_duty: 0, start_duration_ms: 0, stop_duty: 0, case_fan: false,
                    tach: true,
                }
            }).collect(),
            fan_layout: Vec::new(),
        }
    }

    /// Whether anything in this config ends up reading the built-in `source`: a profile reading
    /// it directly, or a custom sensor naming it (possibly through a mix that takes that
    /// sensor). The daemon uses this to skip a wait for a reading nothing uses.
    pub fn reads_source(&self, source: &str) -> bool {
        // A custom sensor's sources reach a built-in only through some sensor that names the
        // built-in directly (sensors read built-ins or earlier sensors), so one flat pass is
        // enough.
        self.profiles.iter().any(|profile| profile.sensor == source)
            || self.sensors.iter().any(|sensor| sensor.kind.sources().contains(&source))
    }
}

/// At most this many validation messages are kept; the rest are counted.
pub const MAX_DIAGNOSTICS: usize = 32;
/// And at most this many bytes of messages in total.
pub const MAX_DIAGNOSTIC_BYTES: usize = 4096;

/// Validation messages with bounded count and size: a configuration within the file size
/// limit cannot turn into an unbounded error text inside the engine process.
#[derive(Default)]
struct Diagnostics {
    list: Vec<String>,
    bytes: usize,
    dropped: usize,
}

impl Diagnostics {
    fn push(&mut self, message: String) {
        if self.list.len() < MAX_DIAGNOSTICS && self.bytes + message.len() <= MAX_DIAGNOSTIC_BYTES {
            self.bytes += message.len();
            self.list.push(message);
        } else {
            self.dropped += 1;
        }
    }

    fn finish(mut self) -> Result<(), Vec<String>> {
        if self.dropped > 0 {
            self.list.push(format!("... and {} more problems", self.dropped));
        }
        if self.list.is_empty() { Ok(()) } else { Err(self.list) }
    }
}

/// A user-supplied name as quoted in a message: cut to a little over the name limit.
fn shown(name: &str) -> std::borrow::Cow<'_, str> {
    if name.len() <= MAX_NAME_LEN {
        return name.into();
    }
    format!("{}...", &name[..name.floor_char_boundary(MAX_NAME_LEN)]).into()
}

/// Whether the name is usable; a problem is recorded otherwise.
fn check_name(errors: &mut Diagnostics, what: &str, name: &str) -> bool {
    let valid = !name.trim().is_empty() && name.len() <= MAX_NAME_LEN;
    if !valid {
        errors.push(format!("{what} name \"{}\" must be 1..={MAX_NAME_LEN} bytes", shown(name)));
    }
    valid
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_duration_defaults_to_one_tick_and_is_bounded() {
        let mut cfg = Config::example();
        let text = cfg.to_toml();
        assert!(!text.contains("start_duration_ms"));
        assert_eq!(Config::from_toml(&text).unwrap().channels[0].start_duration_ms, 0);
        cfg.channels[0].start_duration_ms = 10_000;
        assert_eq!(Config::from_toml(&cfg.to_toml()).unwrap(), cfg);
        cfg.channels[0].start_duration_ms += 1;
        assert!(Config::from_toml(&cfg.to_toml()).unwrap_err().contains("start_duration_ms"));
    }

    #[test]
    fn the_published_revision_tells_names_with_identical_settings_apart() {
        let revision = Config::example().revision();
        let default = named_revision(revision, "Default");
        assert_ne!(default, named_revision(revision, "Night"));
        assert_ne!(default, revision);
        assert_eq!(default, named_revision(revision, "default"), "names compare without case");
        assert_ne!(default, named_revision(Config::generic().revision(), "Default"));
        assert_eq!(named_revision(0, "Default"), 0);
    }

    #[test]
    fn oversized_names_and_collections_give_bounded_diagnostics() {
        let long = "x".repeat(200_000);
        let mut config = Config::example();
        let mix = |sources: Vec<String>| SensorKind::Mix { mix_function: MixFunction::Max, sources };
        // A long name with many invalid inputs, and a valid name with too many long inputs.
        config.sensors.push(CustomSensor { name: long.clone(), kind: mix(vec![long.clone(); 100]) });
        config.sensors.push(CustomSensor { name: "Wide".into(), kind: mix(vec![long.clone(); 129]) });
        let mut profile = config.profiles[0].clone();
        profile.name = long.clone();
        profile.speed_profile = (0..600).map(|i| (f32::from(i as u16) + 1000.0, 200)).collect();
        config.profiles.push(profile);
        let mut profile = config.profiles[0].clone();
        profile.name = "Dense".into();
        profile.speed_profile = (0..513).map(|i| (f32::from(i as u16) + 1000.0, 200)).collect();
        config.profiles.push(profile);
        config.channels[0].profile = Some(long.clone());
        let errors = config.validate().unwrap_err();
        assert!(errors.len() <= MAX_DIAGNOSTICS + 1);
        assert!(errors.iter().map(String::len).sum::<usize>() <= MAX_DIAGNOSTIC_BYTES + 64);
        assert!(errors.iter().all(|error| error.len() < 200), "{errors:?}");
        assert!(errors.iter().any(|e| e.starts_with("sensor name \"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx...\" must be")));
        assert!(errors.iter().any(|e| e == "sensor \"Wide\": at most 128 inputs are supported"));
        assert!(errors.iter().any(|e| e == "profile \"Dense\": at most 512 curve points are supported"));
        // No per-input or per-point diagnostics for an entry already refused by its size.
        assert!(!errors.iter().any(|e| e.starts_with("sensor \"Wide\" reads")));
        assert!(!errors.iter().any(|e| e.starts_with("profile \"Dense\": temperature")));

        let many = Config { channels: vec![], ..Config::example() };
        let mut many = many;
        for i in 0..100 {
            let mut profile = many.profiles[0].clone();
            profile.name = format!("P{i}");
            profile.sensor = "missing".into();
            many.profiles.push(profile);
        }
        let errors = many.validate().unwrap_err();
        assert_eq!(errors.len(), MAX_DIAGNOSTICS + 1);
        assert_eq!(errors.last().unwrap(), "... and 68 more problems");
    }

    #[test]
    fn names_and_collections_at_their_limits_still_validate() {
        let mut config = Config::example();
        let name = "n".repeat(MAX_NAME_LEN);
        config.sensors.push(CustomSensor {
            name: name.clone(),
            kind: SensorKind::Mix { mix_function: MixFunction::Max, sources: vec![BUILTIN_SOURCES[0].to_string(); 128] },
        });
        config.profiles[0].speed_profile = (0..512).map(|i| (f32::from(i as u16) * 0.25, 50)).collect();
        config.profiles[0].name = name.clone();
        for channel in &mut config.channels {
            if channel.profile.as_deref() == Some(Config::example().profiles[0].name.as_str()) {
                channel.profile = Some(name.clone());
            }
        }
        config.validate().unwrap();
    }

    #[test]
    fn rejects_each_missing_standard_setting_with_its_profile_name() {
        let valid = Config::generic().to_toml();
        for field in ["deviance", "response_delay", "only_downward"] {
            let line = valid.lines().find(|line| line.starts_with(&format!("{field} = "))).unwrap();
            let invalid = valid.replacen(line, "", 1);
            let error = Config::from_toml(&invalid).unwrap_err();
            assert!(error.contains("CPU") && error.contains(field), "{error}");
        }
    }

    #[test]
    fn fan_group_colors_follow_members_and_respect_custom_choices() {
        let mut cfg = Config::from_toml(&format!("fan_layout = [[2,3],[5,6]]\n{}", Config::example().to_toml())).unwrap();
        assert_eq!(cfg.group_color(3), [34, 184, 176]);
        assert_eq!(cfg.group_color(5), GROUP_COLORS[1]);
        cfg.fan_layout.swap(0, 1);
        cfg.fan_layout[0].color = None;
        cfg.fan_layout[1].color = Some("#f97568".into());
        cfg.assign_group_colors();
        assert_eq!(cfg.group_color(5), GROUP_COLORS[0]);
        assert_eq!(cfg.group_color(2), GROUP_COLORS[1]);
        assert_eq!(Config::from_toml(&cfg.to_toml()).unwrap(), cfg);
        for name in [" ", " Independent", "new GROUP", "group 1 "] {
            cfg.fan_layout[0].name = Some(name.into());
            assert!(cfg.validate().is_err());
        }
        cfg.fan_layout[0].name = Some("Fans".into());
        for invalid in ["#ff", "#+12345", "123456", "#FFXX00", "#🎯ab"] {
            cfg.fan_layout[0].color = Some(invalid.into());
            assert!(Config::from_toml(&cfg.to_toml()).is_err());
        }
    }

    #[test]
    fn fan_group_migrates_legacy_layout_without_changing_control() {
        let example = Config::example();
        let mut cfg = Config::from_toml(&format!("fan_layout = [[2,3,4],[0]]\n{}", example.to_toml())).unwrap();
        for ch in &cfg.channels {
            assert_eq!(cfg.profile_for(ch), example.channels[ch.index as usize].profile.as_ref());
        }
        assert!(cfg.channels[2..5].iter().all(|ch| ch.profile.is_none()));
        assert_eq!(cfg.fan_layout[0].profile.as_deref(), Some("Case"));
        cfg.fan_layout[0].profile = Some("CPU".into());
        cfg.ungroup(3);
        assert_eq!(cfg.channels[3].profile.as_deref(), Some("CPU"));
        assert_eq!(cfg.fan_layout[0].members, [2, 4]);
        cfg.fan_layout[0].profile = None;
        assert_eq!(cfg.profile_for(&cfg.channels[4]), None);
        assert_eq!(Config::from_toml(&cfg.to_toml()).unwrap(), cfg);
        cfg.channels[2].profile = Some("CPU".into());
        assert!(cfg.validate().is_err());
        assert!(Config::from_toml(&format!("fan_layout = [[0,2]]\n{}", example.to_toml())).is_err());
    }

    #[test]
    fn rejects_unavailable_physical_headers_and_inverted_step_limits() {
        let mut c = Config::generic();
        c.channels[0].index = MSI_MPG_Z790_CARBON_WIFI.headers.len() as u8;
        c.validate().unwrap();
        assert!(c.validate_for_board(Some(MSI_MPG_Z790_CARBON_WIFI)).unwrap_err().join(" ").contains("no header"));
        let f = &mut c.profiles[0].function;
        f.step_size_min = 10;
        f.step_size_max = 2;
        f.step_size_min_decreasing = 5;
        f.step_size_max_decreasing = 1;
        let errors = c.validate().unwrap_err().join(" ");
        assert!(errors.contains("up minimum") && errors.contains("down minimum"));
    }

    #[test]
    fn nvml_control_requires_a_direct_gpu_source_and_fast_poll() {
        let mut cfg = Config::generic();
        assert!(!cfg.to_toml().contains("nvidia_profile"));
        cfg.nvidia_profile = Some("Missing".into());
        assert!(cfg.validate().is_err());
        cfg.nvidia_profile = Some(cfg.profiles[0].name.clone());
        assert!(cfg.validate().is_err());
        cfg.profiles[0].sensor = SOURCE_GPU_CORE.into();
        assert_eq!(Config::from_toml(&cfg.to_toml()).unwrap(), cfg);
        cfg.poll_interval_ms = 1001;
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn example_is_valid_and_round_trips_through_toml() {
        let config = Config::example();
        config.validate().unwrap();
        let text = config.to_toml();
        let back = Config::from_toml(&text).unwrap();
        assert_eq!(config, back);
    }

    #[test]
    fn generic_is_valid_and_round_trips_through_toml() {
        let config = Config::generic();
        config.validate().unwrap();
        let back = Config::from_toml(&config.to_toml()).unwrap();
        assert_eq!(config, back);
        // The whole point of the generic default: nothing reads the GPU, so a machine without
        // an NVIDIA card never sees the 100 °C failsafe.
        assert!(!config.reads_source(SOURCE_GPU_CORE));
        assert!(config.reads_source(SOURCE_CPU_PACKAGE));
    }

    #[test]
    fn serialized_text_matches_the_committed_example() {
        // Pins the exact text the toml crate writes (float, array and table layout), so a
        // dependency bump that would rewrite saved configurations differently fails here.
        let committed = include_str!("../../../docs/config.example.toml").replace("\r\n", "\n");
        let body: Vec<&str> = committed.lines().skip_while(|line| line.starts_with('#') || line.is_empty()).collect();
        assert_eq!(Config::generic().to_toml().trim_end(), body.join("\n").trim_end());
    }

    #[test]
    fn the_example_config_is_the_generic_default() {
        let text = include_str!("../../../docs/config.example.toml");
        let expected = Config::from_toml(text).unwrap();
        assert_eq!(Config::generic_for(MSI_MPG_Z790_CARBON_WIFI), expected);
        assert_eq!(Config::generic(), expected);
    }

    #[test]
    fn generic_uses_the_boards_pump_index() {
        use crate::board::Header;

        const HEADERS: &[Header] = &[MSI_MPG_Z790_CARBON_WIFI.headers[0],
            MSI_MPG_Z790_CARBON_WIFI.headers[2], MSI_MPG_Z790_CARBON_WIFI.headers[1]];
        let board = BoardDescription { headers: HEADERS, ..*MSI_MPG_Z790_CARBON_WIFI };
        let config = Config::generic_for(&board);
        assert_eq!(config.channels[1].profile, None);
        assert_eq!(config.channels[2].index, 2);
        assert_eq!(config.channels[2].profile.as_deref(), Some("Pump"));
        assert_eq!(config.channels[2].min_duty, 60);
        config.validate_for_board(Some(&board)).unwrap();
    }

    #[test]
    fn generic_without_a_pump_assigns_only_the_cpu() {
        use crate::board::Header;

        const HEADERS: &[Header] = &[MSI_MPG_Z790_CARBON_WIFI.headers[2],
            MSI_MPG_Z790_CARBON_WIFI.headers[0]];
        let board = BoardDescription { headers: HEADERS, ..*MSI_MPG_Z790_CARBON_WIFI };
        let config = Config::generic_for(&board);
        let driven: Vec<_> = config.channels.iter().filter(|c| c.profile.is_some()).collect();
        assert_eq!(driven.len(), 1);
        assert_eq!(driven[0].index, 1);
        assert_eq!(driven[0].profile.as_deref(), Some("CPU"));
        assert_eq!(driven[0].min_duty, 30);
    }

    #[test]
    fn channel_tach_defaults_to_true_and_false_round_trips() {
        let legacy = "[[channel]]\nindex = 2\nname = \"System fan\"\n";
        let config = Config::from_toml(legacy).unwrap();
        assert!(config.channels[0].tach);
        assert!(!config.to_toml().contains("tach ="));

        let config = Config::from_toml(&format!("{legacy}tach = false\n")).unwrap();
        assert!(!config.channels[0].tach);
        let saved = config.to_toml();
        assert!(saved.contains("tach = false"));
        assert_eq!(Config::from_toml(&saved).unwrap(), config);
    }

    #[test]
    fn reads_source_follows_profiles_and_sensors() {
        let mut config = Config::generic();
        assert!(!config.reads_source(SOURCE_GPU_CORE));
        // A profile reading it directly.
        config.profiles[0].sensor = SOURCE_GPU_CORE.into();
        assert!(config.reads_source(SOURCE_GPU_CORE));
        // A time-average sensor naming it.
        let mut config = Config::generic();
        config.sensors.push(CustomSensor {
            name: "GPU Avg".into(),
            kind: SensorKind::TimeAverage { source: SOURCE_GPU_CORE.into(), time_window_seconds: 10 },
        });
        assert!(config.reads_source(SOURCE_GPU_CORE));
        // A mix taking that sensor, without naming the built-in itself.
        let mut config = Config::generic();
        config.sensors.extend([
            CustomSensor {
                name: "GPU Avg".into(),
                kind: SensorKind::TimeAverage { source: SOURCE_GPU_CORE.into(), time_window_seconds: 10 },
            },
            CustomSensor {
                name: "Max".into(),
                kind: SensorKind::Mix { mix_function: MixFunction::Max, sources: vec!["GPU Avg".into()] },
            },
        ]);
        assert!(config.reads_source(SOURCE_GPU_CORE));
        // A sensor nothing reads still counts: it is in the config, so the engine evaluates it.
        let mut config = Config::generic();
        config.sensors[0].kind =
            SensorKind::TimeAverage { source: SOURCE_GPU_CORE.into(), time_window_seconds: 20 };
        assert!(config.reads_source(SOURCE_GPU_CORE));
        assert!(!Config { sensors: vec![], ..Config::generic() }.reads_source(SOURCE_CPU_PACKAGE));
    }

    #[test]
    fn a_config_without_the_decreasing_values_still_loads() {
        // Older configs, and CoolerControl-style ones, have no `*_decreasing` fields.
        let text = include_str!("../../../docs/config.example.toml")
            .lines()
            .filter(|line| !line.starts_with("deviance_decreasing") && !line.starts_with("response_delay_decreasing"))
            .collect::<Vec<_>>()
            .join("\n");
        let config = Config::from_toml(&text).unwrap();
        assert!(config.profiles.iter().all(|p| matches!(
            p.function.kind,
            FunctionKind::Standard { deviance_decreasing: None, response_delay_decreasing: None, .. }
        )));
    }

    #[test]
    fn rejects_a_decreasing_deviance_out_of_range() {
        let mut config = Config::example();
        if let FunctionKind::Standard { deviance_decreasing, .. } = &mut config.profiles[0].function.kind {
            *deviance_decreasing = Some(25.0);
        }
        let errors = config.validate().unwrap_err();
        assert!(errors.iter().any(|e| e.contains("deviance_decreasing")), "{errors:?}");
    }

    #[test]
    fn rejects_unknown_and_forward_references() {
        let mut config = Config::example();
        config.sensors.swap(0, 2); // the mix sensor now reads sensors listed after it
        assert!(config.validate().is_err());

        let mut config = Config::example();
        config.channels[0].profile = Some("Nope".into());
        assert!(config.validate().is_err());
    }

    #[test]
    fn enforces_pump_floor_and_point_order() {
        let mut config = Config::example();
        config.channels[1].min_duty = 40;
        assert!(config.validate_for_board(Some(crate::board::MSI_MPG_Z790_CARBON_WIFI)).is_err());

        let mut config = Config::example();
        config.profiles[0].speed_profile = vec![(50.0, 30), (40.0, 40)];
        assert!(config.validate().is_err());
    }

    #[test]
    fn validates_board_temperature_file_and_offset_sensors_together() {
        let gigabyte = crate::board::lookup("Gigabyte Technology Co., Ltd.", "B650 GAMING X AX V2").unwrap();
        let mut cfg = Config::generic_for(gigabyte);
        cfg.sensors.extend([
            CustomSensor { name: "Board T1".into(), kind: SensorKind::BoardTemperature { input: 1 } },
            CustomSensor { name: "Board Adj".into(), kind: SensorKind::Offset { source: "Board T1".into(), degrees: -2.5, proportional: false } },
            CustomSensor { name: "External".into(), kind: SensorKind::File { slot: 3 } },
        ]);
        cfg.validate_for_board(Some(gigabyte)).unwrap();
        assert_eq!(Config::from_toml_for_board(&cfg.to_toml(), Some(gigabyte)).unwrap(), cfg);
        assert!(cfg.validate_for_board(Some(MSI_MPG_Z790_CARBON_WIFI)).is_err());

        let mut bad_file = cfg.clone();
        bad_file.sensors[3].kind = SensorKind::File { slot: 0 };
        assert!(bad_file.validate_for_board(Some(gigabyte)).is_err());

        let mut bad_offset = cfg.clone();
        bad_offset.sensors[2].kind = SensorKind::Offset { source: "Board T1".into(), degrees: 101.0, proportional: false };
        assert!(bad_offset.validate_for_board(Some(gigabyte)).is_err());

        let mut empty_mix = cfg;
        empty_mix.sensors.push(CustomSensor {
            name: "Empty".into(),
            kind: SensorKind::Mix { mix_function: MixFunction::Max, sources: vec![] },
        });
        assert!(empty_mix.validate_for_board(Some(gigabyte)).unwrap_err().iter().any(|e| e.contains("no sources")));
    }

    #[test]
    fn minimal_toml_uses_defaults() {
        let text = r#"
            [[profile]]
            name = "P"
            sensor = "cpu_package"
            speed_profile = [[30.0, 30], [80.0, 100]]

            [[channel]]
            index = 2
            name = "Rear"
            profile = "P"
        "#;
        let config = Config::from_toml(text).unwrap();
        assert_eq!(config.poll_interval_ms, 1000);
        assert_eq!(config.profiles[0].function, Function::default());
    }
}
