//! Convert the data in a Fan Control JSON export into a validated mdfan config.

mod schema;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};

use crate::config::{
    BUILTIN_SOURCES, CHANNEL_COUNT, Channel, Config, CustomSensor, Function, FunctionKind, MAX_NAME_LEN,
    MAX_TIME_WINDOW_SECONDS, MixFunction, PUMP_CHANNEL, PUMP_MIN_DUTY, Profile, SOURCE_CPU_PACKAGE,
    SOURCE_GPU_CORE, SensorKind,
};
use schema::{Control, Curve, Export, Sensor, Source};

#[derive(Debug)]
pub struct Import {
    pub config: Config,
    pub notes: Notes,
}

#[derive(Debug, Default)]
pub struct Notes {
    pub carried_over: Vec<Note>,
    pub not_carried: Vec<Note>,
}

#[derive(Debug)]
pub struct Note {
    pub name: String,
    pub detail: String,
}

impl Notes {
    fn carried(&mut self, name: &str, detail: impl Into<String>) {
        self.carried_over.push(Note {
            name: name.into(),
            detail: detail.into(),
        });
    }

    fn omitted(&mut self, name: &str, detail: impl Into<String>) {
        self.not_carried.push(Note {
            name: name.into(),
            detail: detail.into(),
        });
    }
}

/// Convert UTF-8 JSON, optionally prefixed with a BOM. Unsupported entries are reported by
/// name. Headers without a usable enabled control are left on BIOS control.
pub fn from_json(bytes: &[u8]) -> Result<Import, String> {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let text = std::str::from_utf8(bytes).map_err(|e| format!("Fan Control JSON must be UTF-8. {e}"))?;
    let export: Export = serde_json::from_str(text).map_err(|e| format!("Invalid Fan Control JSON. {e}"))?;
    let mut notes = Notes::default();
    let mut sources = Sources::default();
    let setup = export.fan_control;
    let inventory = export
        .sensors
        .readings()
        .iter()
        .chain(setup.sensors.readings())
        .chain(setup.temperature_sensors.as_deref().unwrap_or_default());
    for source in inventory {
        sources.record(source, &mut notes);
    }
    let sensors = import_sensors(
        setup.custom_sensors.as_deref().unwrap_or_default(),
        &mut sources,
        &mut notes,
    );
    let (profiles, channels) = import_controls(&setup.fan_curves, &setup.controls, &mut sources, &mut notes);
    let config = Config {
        poll_interval_ms: 1000,
        sensors,
        profiles,
        channels,
    };
    config
        .validate()
        .map_err(|errors| format!("Imported config is invalid. {}", errors.join("\n")))?;
    Ok(Import { config, notes })
}

#[derive(Default)]
struct Sources {
    known: HashMap<String, String>,
    labels: HashMap<String, String>,
}

impl Sources {
    fn record(&mut self, source: &Source, notes: &mut Notes) {
        if self
            .labels
            .insert(source.identifier.clone(), source.name().into())
            .is_some()
        {
            return;
        }
        let id = source.identifier.as_str();
        let label = source.name();
        if let Some(builtin) = builtin_source(id, label) {
            self.known.insert(id.into(), builtin.into());
            notes.carried(label, format!("Temperature source → {builtin}"));
        } else {
            notes.omitted(label, "Unsupported temperature source.");
        }
    }

    fn get(&mut self, source: &Source, notes: &mut Notes) -> Option<String> {
        if !self.labels.contains_key(&source.identifier) {
            self.record(source, notes);
        }
        self.known.get(&source.identifier).cloned()
    }

    fn unavailable(&self, source: &Source) -> String {
        let name = self
            .labels
            .get(&source.identifier)
            .map_or(source.name(), String::as_str);
        format!("Temperature source ‘{name}’ is unavailable.")
    }
}

fn builtin_source(id: &str, label: &str) -> Option<&'static str> {
    match id {
        "/intelcpu/0/temperature/22" => Some(SOURCE_CPU_PACKAGE),
        "/gpu-nvidia/0/temperature/0" => Some(SOURCE_GPU_CORE),
        _ if id.starts_with("/intelcpu/0/temperature/") && label.eq_ignore_ascii_case("CPU Package") => {
            Some(SOURCE_CPU_PACKAGE)
        }
        _ => None,
    }
}

/// Resolve custom sensors in dependency order, even if the export lists them in reverse.
fn import_sensors(sensors: &[Sensor], sources: &mut Sources, notes: &mut Notes) -> Vec<CustomSensor> {
    let ids = unique_indices(sensors.iter().map(|s| s.identifier.as_str()));
    let mut pending = Vec::new();
    for sensor in sensors {
        let name = sensor.name();
        if sensor.allow_missing_sensor == Some(true) {
            notes.omitted(
                name,
                "Allow missing sensor. mdfan uses a 100 °C failsafe for missing temperatures.",
            );
        }
        if sensor.identifier.is_empty()
            || ids.get(sensor.identifier.as_str()) == Some(&None)
            || sources.labels.contains_key(&sensor.identifier)
        {
            notes.omitted(name, "Empty or ambiguous sensor identifier.");
            continue;
        }
        sources.labels.insert(sensor.identifier.clone(), name.into());
        pending.push(sensor);
    }
    let mut names = Names::default();
    names.used.extend(BUILTIN_SOURCES.map(str::to_owned));
    let mut imported = Vec::new();
    while !pending.is_empty() {
        let waiting: HashSet<&str> = pending.iter().map(|s| s.identifier.as_str()).collect();
        let mut next = Vec::new();
        for sensor in pending {
            let dependencies = sensor
                .selected_temp_source
                .iter()
                .chain(sensor.selected_sensors.iter().flatten());
            if dependencies
                .clone()
                .any(|s| waiting.contains(s.identifier.as_str()) && !sources.known.contains_key(&s.identifier))
            {
                next.push(sensor);
                continue;
            }
            match sensor_kind(sensor, sources, notes) {
                Ok(kind) => {
                    let name = names.take(sensor.name(), "Sensor");
                    sources.known.insert(sensor.identifier.clone(), name.clone());
                    notes.carried(sensor.name(), format!("Custom sensor → {name}"));
                    imported.push(CustomSensor { name, kind });
                }
                Err(reason) => notes.omitted(sensor.name(), reason),
            }
        }
        if next.len() == waiting.len() {
            for sensor in next {
                notes.omitted(sensor.name(), "Temperature source has a cyclic or blocked dependency.");
            }
            break;
        }
        pending = next;
    }
    imported
}

fn sensor_kind(sensor: &Sensor, sources: &mut Sources, notes: &mut Notes) -> Result<SensorKind, String> {
    let temps = sensor
        .selected_temp_source
        .iter()
        .chain(sensor.selected_sensors.iter().flatten());
    let resolve = temps.map(|s| sources.get(s, notes).ok_or_else(|| sources.unavailable(s)));
    // Resolve every source so the report includes every unsupported input, including for a skipped mix.
    let (mut inputs, unavailable): (Vec<_>, Vec<_>) = resolve.partition(Result::is_ok);
    if !unavailable.is_empty() {
        return Err(unavailable
            .into_iter()
            .map(Result::unwrap_err)
            .collect::<Vec<_>>()
            .join(" "));
    }
    if let Some(seconds) = sensor.selected_time {
        if !(1..=MAX_TIME_WINDOW_SECONDS).contains(&seconds) {
            return Err(format!(
                "Time average window {seconds} s is outside 1–{MAX_TIME_WINDOW_SECONDS} s."
            ));
        }
        if sensor.selected_temp_source.is_none() {
            return Err("Time average has no temperature source.".into());
        }
        return Ok(SensorKind::TimeAverage {
            source: inputs.remove(0)?,
            time_window_seconds: seconds,
        });
    }
    if sensor.selected_sensors.is_some() {
        let mix_function = match sensor.selected_mix_function.unwrap_or(0) {
            0 => MixFunction::Avg,
            1 => MixFunction::Max,
            2 => MixFunction::Min,
            3 => MixFunction::Sum,
            _ => return Err("Unsupported temperature mix function.".into()),
        };
        if inputs.is_empty() {
            return Err("Mix has no temperature sources.".into());
        }
        return Ok(SensorKind::Mix {
            mix_function,
            sources: inputs.into_iter().collect::<Result<_, _>>()?,
        });
    }
    let kind = if sensor.file_full_name.is_some() {
        "File"
    } else if sensor.offset.is_some() {
        "Offset"
    } else {
        "Unknown"
    };
    Err(format!("{kind} custom sensor is unsupported."))
}

// Exported LHM control IDs and their tachometer IDs share the zero-based suffix. Compare
// docs/boards/msi-mpg-z790-carbon-wifi.md for mdfan's index-to-header table.
fn header_index(identifier: &str) -> Option<u8> {
    let suffix = identifier.strip_prefix("/lpc/nct6687d/control/")?;
    let [digit @ b'0'..=b'9'] = suffix.as_bytes() else {
        return None;
    };
    let index = digit - b'0';
    (usize::from(index) < CHANNEL_COUNT).then_some(index)
}

const HEADERS: [&str; CHANNEL_COUNT] = [
    "CPU_FAN", "PUMP_FAN", "SYS_FAN1", "SYS_FAN2", "SYS_FAN3", "SYS_FAN4", "SYS_FAN5", "SYS_FAN6",
];

fn import_controls(
    curves: &[Curve],
    controls: &[Control],
    sources: &mut Sources,
    notes: &mut Notes,
) -> (Vec<Profile>, Vec<Channel>) {
    let curve_ids = unique_indices(curves.iter().map(|curve| curve.name.as_str()));
    let control_ids = unique_indices(controls.iter().map(|control| control.identifier.as_str()));
    let mut profiles = Profiles::new(curves, &curve_ids, sources, notes);
    let mut followed = HashSet::new();
    let mut channels = Vec::new();
    for control in controls {
        let name = control.name();
        report_control_settings(control, notes);
        let Some(index) = header_index(&control.identifier) else {
            notes.omitted(name, "Control has no supported NCT6687D header.");
            continue;
        };
        let header = HEADERS[usize::from(index)];
        if control_ids.get(control.identifier.as_str()) == Some(&None) {
            notes.omitted(
                name,
                format!("{header} has duplicate controls and stays on BIOS control."),
            );
            continue;
        }
        let minimum = whole_percent(control.minimum_percent.unwrap_or(0.0));
        let mut channel = Channel {
            index,
            name: short_name(name, header).into(),
            min_duty: minimum.unwrap_or(0),
            profile: None,
        };
        let assignment = (|| {
            let minimum = minimum.ok_or("Minimum duty is outside 0–100%.")?;
            let (curve, leader, follows) = resolve_curve(control, curves, &curve_ids, controls, &control_ids)?;
            let rates = rates(leader, notes)?;
            let profile = profiles.assign(curve, rates, curves, notes)?;
            if !follows.is_empty() {
                for follow in follows {
                    if followed.insert(follow) {
                        notes.carried(&curves[follow].name, format!("Follow curve shares ‘{profile}’."));
                    }
                }
                if (step_up(control), step_down(control)) != (step_up(leader), step_down(leader)) {
                    notes.omitted(
                        name,
                        format!(
                            "Different step limits on this follower. It uses the rates from ‘{}’.",
                            leader.name()
                        ),
                    );
                }
            }
            let floor = if index == PUMP_CHANNEL {
                minimum.max(PUMP_MIN_DUTY)
            } else {
                minimum
            };
            if floor != minimum {
                notes.omitted(
                    name,
                    format!("Minimum {minimum}% raised to the pump floor of {floor}%."),
                );
            }
            if control
                .minimum_percent
                .is_some_and(|original| original != f64::from(minimum))
            {
                notes.omitted(name, format!("Minimum duty rounded to {minimum}%."));
            }
            Ok::<_, String>((profile, floor))
        })();
        match assignment {
            Ok((profile, floor)) => {
                notes.carried(name, format!("{header} uses ‘{profile}’ with a {floor}% minimum."));
                channel.profile = Some(profile);
                channel.min_duty = floor;
            }
            Err(reason) => notes.omitted(name, format!("{header} stays on BIOS control. {reason}")),
        }
        if channel.name != name {
            notes.carried(name, format!("Channel name shortened to ‘{}’.", channel.name));
        }
        channels.push(channel);
    }
    for (index, curve) in curves.iter().enumerate() {
        if curve.selected_control.is_some() && !followed.contains(&index) {
            notes.omitted(&curve.name, "Follow curve had no usable enabled assignment.");
        }
    }
    channels.sort_by_key(|channel| channel.index);
    (
        profiles
            .entries
            .into_iter()
            .flatten()
            .chain(profiles.variants)
            .collect(),
        channels,
    )
}

fn report_control_settings(control: &Control, notes: &mut Notes) {
    let name = control.name();
    for (field, value) in [
        ("Start", control.selected_start),
        ("Stop", control.selected_stop),
        ("Offset", control.selected_offset),
    ] {
        if let Some(value) = value.filter(|&value| value != 0.0) {
            notes.omitted(name, format!("{field} {value}% has no mdfan equivalent."));
        }
    }
    if let Some(maximum) = control.maximum_percent.filter(|&value| value != 100.0) {
        notes.omitted(name, format!("Maximum {maximum}% has no per-channel equivalent."));
    }
}

fn resolve_curve<'a>(
    mut control: &'a Control,
    curves: &[Curve],
    curve_ids: &HashMap<&str, Option<usize>>,
    controls: &'a [Control],
    control_ids: &HashMap<&str, Option<usize>>,
) -> Result<(usize, &'a Control, Vec<usize>), String> {
    let mut visited = HashSet::new();
    let mut follows = Vec::new();
    loop {
        if !visited.insert(control.identifier.as_str()) {
            return Err(format!("Follow cycle through ‘{}’.", control.name()));
        }
        if control.enable != Some(true) {
            return Err(format!("‘{}’ is disabled.", control.name()));
        }
        if control.manual_control == Some(true) {
            return Err(format!("Manual duty on ‘{}’ is unsupported.", control.name()));
        }
        let selected = control
            .selected_fan_curve
            .as_ref()
            .ok_or_else(|| format!("‘{}’ has no selected curve.", control.name()))?;
        let curve = lookup(curve_ids, &selected.name)
            .ok_or_else(|| format!("Curve ‘{}’ is missing or ambiguous.", selected.name))?;
        let Some(target) = &curves[curve].selected_control else {
            return Ok((curve, control, follows));
        };
        if curves[curve].command_mode.unwrap_or(0) != 0 {
            return Err(format!("‘{}’ uses RPM instead of percent duty.", selected.name));
        }
        follows.push(curve);
        control = lookup(control_ids, &target.identifier)
            .map(|index| &controls[index])
            .ok_or_else(|| format!("Follow target ‘{}’ is missing or ambiguous.", target.name()))?;
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct Rates(u8, u8);

fn step_up(control: &Control) -> f64 {
    control
        .selected_command_step
        .or(control.selected_command_step_up)
        .unwrap_or(8.0)
}

fn step_down(control: &Control) -> f64 {
    control
        .selected_command_step
        .or(control.selected_command_step_down)
        .unwrap_or(8.0)
}

fn rates(control: &Control, notes: &mut Notes) -> Result<Rates, String> {
    let up = step_up(control);
    let down = step_down(control);
    let convert = |value: f64| whole_percent(value).filter(|_| value > 0.0).map(|step| step.max(1));
    let (Some(up_step), Some(down_step)) = (convert(up), convert(down)) else {
        return Err(format!("‘{}’ has a step limit outside (0, 100]%/s.", control.name()));
    };
    if (f64::from(up_step), f64::from(down_step)) != (up, down) {
        notes.omitted(
            control.name(),
            format!("Step limits rounded to {up_step}%/s up and {down_step}%/s down."),
        );
    }
    Ok(Rates(up_step, down_step))
}

fn set_rates(function: &mut Function, Rates(up, down): Rates) {
    function.step_size_min = 1;
    function.step_size_min_decreasing = 1;
    function.step_size_max = up;
    function.step_size_max_decreasing = down;
}

struct Profiles {
    entries: Vec<Option<Profile>>,
    used: HashMap<(usize, Rates), String>,
    assigned: HashSet<usize>,
    variants: Vec<Profile>,
    names: Names,
}

impl Profiles {
    fn new(
        curves: &[Curve],
        ids: &HashMap<&str, Option<usize>>,
        sources: &mut Sources,
        notes: &mut Notes,
    ) -> Self {
        let mut names = Names::default();
        let entries = curves
            .iter()
            .map(|curve| {
                if ids.get(curve.name.as_str()) == Some(&None) {
                    notes.omitted(&curve.name, "Curve name is ambiguous.");
                    return None;
                }
                match profile(curve, sources, notes) {
                    Ok(Some(mut profile)) => {
                        profile.name = names.take(&curve.name, "Profile");
                        notes.carried(&curve.name, format!("Curve → {}", profile.name));
                        Some(profile)
                    }
                    Ok(None) => None,
                    Err(reason) => {
                        notes.omitted(&curve.name, reason);
                        None
                    }
                }
            })
            .collect();
        Self {
            entries,
            used: HashMap::new(),
            assigned: HashSet::new(),
            variants: Vec::new(),
            names,
        }
    }

    fn assign(
        &mut self,
        index: usize,
        rates: Rates,
        curves: &[Curve],
        notes: &mut Notes,
    ) -> Result<String, String> {
        if let Some(name) = self.used.get(&(index, rates)) {
            return Ok(name.clone());
        }
        let curve = &curves[index].name;
        let base = self.entries[index]
            .as_mut()
            .ok_or_else(|| format!("Curve ‘{curve}’ could not be imported."))?;
        let name = if self.assigned.insert(index) {
            set_rates(&mut base.function, rates);
            base.name.clone()
        } else {
            let mut variant = base.clone();
            let Rates(up, down) = rates;
            variant.name = self.names.take_with_suffix(&base.name, &format!(" ({up}↑ {down}↓)"));
            set_rates(&mut variant.function, rates);
            let name = variant.name.clone();
            notes.carried(curve, format!("Variant ‘{name}’ preserves different step limits."));
            self.variants.push(variant);
            name
        };
        self.used.insert((index, rates), name.clone());
        Ok(name)
    }
}

fn profile(curve: &Curve, sources: &mut Sources, notes: &mut Notes) -> Result<Option<Profile>, String> {
    let sensor = curve
        .selected_temp_source
        .as_ref()
        .map(|s| sources.get(s, notes).ok_or_else(|| sources.unavailable(s)))
        .transpose()?;
    if curve.command_mode.unwrap_or(0) != 0 {
        return Err("RPM curves are unsupported. mdfan uses percent duty.".into());
    }
    if curve.selected_control.is_some() {
        if curve.selected_offset.is_some_and(|value| value != 0.0) || curve.proportional == Some(true) {
            notes.omitted(
                &curve.name,
                "Follow offset and proportional mode have no shared-profile equivalent.",
            );
        }
        return Ok(None);
    }
    if let Some(children) = &curve.selected_fan_curves {
        let names = children
            .iter()
            .map(|child| child.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!("Mix curve is unsupported. Its inputs are {names}."));
    }
    let (sensor, speed_profile) = if let Some(percent) = curve.percent {
        let duty = percentages(&curve.name, &[percent], notes)?[0];
        notes.omitted(
            &curve.name,
            "Fixed duty becomes temperature-sensitive at the 100 °C failsafe.",
        );
        (SOURCE_CPU_PACKAGE.into(), vec![(0.0, duty), (99.99, duty)])
    } else {
        let mut points = if let Some(points) = &curve.points {
            graph_points(points, &curve.name, notes)?
        } else if let (Some(low), Some(high)) = (curve.minimum_fan_speed, curve.maximum_fan_speed) {
            let duties = percentages(&curve.name, &[low, high], notes)?;
            let (Some(low), Some(high)) = (curve.minimum_temperature, curve.maximum_temperature) else {
                return Err("Linear curve has no temperature limits.".into());
            };
            if low >= high {
                return Err("Linear curve limits must increase.".into());
            }
            let mut points = vec![(low, duties[0]), (high, duties[1])];
            if high < 99.99 && duties[1] < 100 {
                points.push((99.99, duties[1]));
            }
            points
        } else {
            return Err("Unsupported curve type (for example Trigger or Auto).".into());
        };
        if points.iter().any(|(temp, _)| !(0.0..=150.0).contains(temp)) {
            return Err("Curve temperatures must be within 0–150 °C.".into());
        }
        points.sort_by(|a, b| a.0.total_cmp(&b.0));
        if points.is_empty() || points.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return Err("Curve needs points at distinct temperatures.".into());
        }
        if points.windows(2).any(|pair| pair[0].1 > pair[1].1) {
            notes.omitted(
                &curve.name,
                "Falling duty with rising temperature. The engine enforces a nondecreasing curve.",
            );
        }
        if points.iter().any(|&(temp, duty)| temp >= 100.0 && duty < 100) {
            notes.omitted(
                &curve.name,
                "Duty below 100% at or above 100 °C is overridden by the failsafe.",
            );
        }
        (sensor.ok_or("Curve has no selected temperature source.")?, points)
    };
    let mut function = Function {
        kind: hysteresis(curve, notes)?,
        ..Function::default()
    };
    set_rates(&mut function, Rates(8, 8));
    Ok(Some(Profile {
        name: String::new(),
        sensor,
        speed_profile,
        function,
    }))
}

fn graph_points(points: &[String], name: &str, notes: &mut Notes) -> Result<Vec<(f32, u8)>, String> {
    let coordinates = points
        .iter()
        .map(|point| {
            let error = || format!("Invalid graph point ‘{point}’. Expected temperature,duty.");
            let (temp, duty) = point.split_once(',').ok_or_else(error)?;
            Ok((
                temp.trim().parse().map_err(|_| error())?,
                duty.trim().parse().map_err(|_| error())?,
            ))
        })
        .collect::<Result<Vec<(f32, f64)>, String>>()?;
    let duties: Vec<f64> = coordinates.iter().map(|p| p.1).collect();
    let duties = percentages(name, &duties, notes)?;
    Ok(coordinates.into_iter().map(|(temp, _)| temp).zip(duties).collect())
}

fn whole_percent(value: f64) -> Option<u8> {
    (0.0..=100.0).contains(&value).then(|| value.round() as u8)
}

fn percentages(name: &str, values: &[f64], notes: &mut Notes) -> Result<Vec<u8>, String> {
    if values.iter().any(|value| value.fract() != 0.0) {
        notes.omitted(name, "Fractional curve duties rounded to whole percentages.");
    }
    values
        .iter()
        .map(|&value| whole_percent(value).ok_or_else(|| format!("Duty {value}% is outside 0–100%.")))
        .collect()
}

fn hysteresis(curve: &Curve, notes: &mut Notes) -> Result<FunctionKind, String> {
    let legacy = &curve.legacy_hysteresis;
    let h = curve.hysteresis_config.as_ref().unwrap_or(legacy);
    let ignore_at_limits = h.ignore_hysteresis_at_limits.or(legacy.ignore_hysteresis_at_limits);
    // MERGE: set FunctionKind::Standard::ignore_hysteresis_at_limits to ignore_at_limits.
    if let Some(value) = ignore_at_limits {
        notes.omitted(
            &curve.name,
            format!("Ignore hysteresis at limits = {value}. This setting is pending engine support."),
        );
    }
    let one_way = curve.one_way_hysteresis == Some(true);
    let deviance = h
        .hysteresis_value_up
        .or(if one_way { Some(1.0) } else { curve.selected_hysteresis });
    let response_delay = h
        .response_time_up
        .or(if one_way { Some(1) } else { curve.selected_response_time });
    let deviance_decreasing = h.hysteresis_value_down.or(curve.selected_hysteresis);
    let response_delay_decreasing = h.response_time_down.or(curve.selected_response_time);
    let only_downward = h.only_downward.or(legacy.only_downward);
    if [deviance, deviance_decreasing]
        .into_iter()
        .flatten()
        .any(|d| !(0.0..=20.0).contains(&d))
    {
        return Err("Hysteresis is outside 0–20 °C.".into());
    }
    if deviance.is_none()
        && response_delay.is_none()
        && deviance_decreasing.is_none()
        && response_delay_decreasing.is_none()
        && only_downward.is_none()
        && ignore_at_limits.is_none()
    {
        return Ok(FunctionKind::Identity);
    }
    Ok(FunctionKind::Standard {
        deviance: Some(deviance.unwrap_or(0.0)),
        response_delay: Some(response_delay.unwrap_or(0)),
        only_downward: Some(only_downward.unwrap_or(false)),
        deviance_decreasing,
        response_delay_decreasing,
    })
}

fn unique_indices<'a>(keys: impl Iterator<Item = &'a str>) -> HashMap<&'a str, Option<usize>> {
    let mut indices = HashMap::new();
    for (index, key) in keys.enumerate() {
        indices
            .entry(key)
            .and_modify(|entry| *entry = None)
            .or_insert(Some(index));
    }
    indices
}

fn lookup(indices: &HashMap<&str, Option<usize>>, name: &str) -> Option<usize> {
    indices.get(name).copied().flatten()
}

#[derive(Default)]
struct Names {
    used: HashSet<String>,
}

impl Names {
    fn take(&mut self, original: &str, fallback: &str) -> String {
        self.take_with_suffix(short_name(original, fallback), "")
    }

    fn take_with_suffix(&mut self, base: &str, suffix: &str) -> String {
        for n in 1.. {
            let suffix = if n == 1 {
                suffix.to_owned()
            } else {
                format!("{suffix} ({n})")
            };
            let end = base.floor_char_boundary(MAX_NAME_LEN.saturating_sub(suffix.len()));
            let name = format!("{}{}", base[..end].trim_end(), suffix);
            if self.used.insert(name.clone()) {
                return name;
            }
        }
        unreachable!()
    }
}

fn short_name<'a>(original: &'a str, fallback: &'a str) -> &'a str {
    let name = original.trim();
    if name.is_empty() {
        fallback
    } else {
        &name[..name.floor_char_boundary(MAX_NAME_LEN)]
    }
}
