//! Convert the data in a Fan Control JSON export into a validated mdfan config.

mod schema;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};

use crate::board::{BoardDescription, Header};
use crate::config::{
    BUILTIN_SOURCES, CHANNEL_COUNT, Channel, Config, Curve as Kind, Operation, CustomSensor, Function, FunctionKind, MAX_NAME_LEN,
    MAX_TIME_WINDOW_SECONDS, MixFunction, Profile, SOURCE_CPU_PACKAGE, SOURCE_GPU_CORE, SensorKind,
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
/// name. Headers without a usable enabled control are left on BIOS control. With no board
/// description, only profiles and sensors can be imported.
pub fn from_json(bytes: &[u8], board: Option<&BoardDescription>) -> Result<Import, String> {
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
    let (profiles, channels) =
        import_controls(&setup.fan_curves, &setup.controls, board, &mut sources, &mut notes);
    let mut tray_sensors: Vec<crate::config::TraySensor> = Vec::new();
    for icon in export.main_window.and_then(|w| w.tray_icons).unwrap_or_default() {
        let Some(sensor) = icon.sensor_id else { continue };
        let id = &sensor.identifier;
        let source = sources.known.get(id).cloned().or_else(|| {
            // Fan Control can list tray-only sources absent from the sensor inventory.
            if id == "/amdcpu/0/temperature/2" {
                Some(SOURCE_CPU_PACKAGE.to_owned())
            } else if id.strip_prefix("NVApiWrapper/0-").and_then(|s| s.strip_suffix("/sensor/0"))
                .is_some_and(|s| !s.is_empty() && !s.contains('/')) {
                Some(SOURCE_GPU_CORE.to_owned())
            } else {
                builtin_source(id, sensor.name()).map(str::to_owned)
            }
        });
        let Some(source) = source else {
            notes.omitted(sensor.name(), "Unknown tray temperature source.");
            continue;
        };
        let Some(color) = icon.color else { continue };
        let color = if color.len() == 9 && color.starts_with('#')
            && color[1..].bytes().all(|c| c.is_ascii_hexdigit()) {
            format!("#{}", &color[3..])
        } else { color };
        let pin = crate::config::TraySensor { source, color };
        if pin.rgb().is_none() || tray_sensors.iter().any(|s| s.source == pin.source) {
            notes.omitted(sensor.name(), "Invalid tray color or duplicate sensor.");
            continue;
        }
        notes.carried(sensor.name(), format!("Tray temperature in {}.", pin.color));
        tray_sensors.push(pin);
    }
    let config = Config {
        tray_sensors,
        poll_interval_ms: 1000,
        nvidia_profile: None,
        sensors,
        fan_layout: Vec::new(),
        profiles,
        channels,
    };
    config
        .validate_for_board(board)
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
        if let Some(builtin) = builtin_source(id, source.name.as_deref().unwrap_or(label)) {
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
        // Amd17Cpu's combined Tctl/Tdie (not a CCD) and NVAPI's first GPU core.
        "/amdcpu/0/temperature/2" => Some(SOURCE_CPU_PACKAGE),
        _ if id.strip_prefix("NVApiWrapper/0-")
            .and_then(|s| s.strip_suffix("/sensor/0"))
            .is_some_and(|gpu| !gpu.is_empty() && !gpu.contains('/')) => Some(SOURCE_GPU_CORE),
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
            4 => MixFunction::Subtract,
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
    if let Some(degrees) = sensor.offset && sensor.file_full_name.is_none() {
        if !(-100.0..=100.0).contains(&degrees) || inputs.len() != 1 {
            return Err("Offset needs one source and a correction in −100..100.".into());
        }
        return Ok(SensorKind::Offset { source: inputs.remove(0)?, degrees, proportional: sensor.proportional.unwrap_or(false) });
    }
    let kind = if sensor.file_full_name.is_some() {
        "File"
    } else {
        "Unknown"
    };
    Err(format!("{kind} custom sensor is unsupported."))
}

// Exported LHM control IDs use the zero-based channel order. The selected board describes
// which physical header each index denotes.
fn control_header(identifier: &str, board: Option<&BoardDescription>) -> Result<(u8, Header), String> {
    let board = board.ok_or("No supported board description is available.")?;
    let Some((chip, suffix)) = identifier
        .strip_prefix("/lpc/")
        .and_then(|id| id.split_once("/control/"))
    else {
        return Err("Control identifier does not refer to a motherboard header.".into());
    };
    if !chip.eq_ignore_ascii_case(board.chip) {
        return Err(format!(
            "Control belongs to a different board. Its chip is {chip}, and {} uses {}.",
            board.name, board.chip,
        ));
    }
    let index = suffix
        .parse::<usize>()
        .map_err(|_| format!("Invalid header index ‘{suffix}’."))?;
    let count = board.headers.len().min(CHANNEL_COUNT);
    if index >= count {
        return Err(format!(
            "Header index {index} is outside the {count} available headers for {}.",
            board.name
        ));
    }
    Ok((index as u8, board.headers[index]))
}

fn minimum_percent(value: f64) -> Option<u8> {
    (0.0..=100.0).contains(&value).then(|| value.ceil() as u8)
}

fn control_minimum(control: &Control, header: Header) -> Result<u8, String> {
    let original = control.minimum_percent.unwrap_or(0.0);
    let minimum = minimum_percent(original).ok_or("Minimum duty is outside 0–100%.")?;
    let floor = header.min_duty();
    if minimum < floor {
        return Err(format!("Minimum duty {original}% is below the pump floor of {floor}%."));
    }
    Ok(minimum)
}

fn import_controls(
    curves: &[Curve],
    controls: &[Control],
    board: Option<&BoardDescription>,
    sources: &mut Sources,
    notes: &mut Notes,
) -> (Vec<Profile>, Vec<Channel>) {
    let curve_ids = unique_indices(curves.iter().map(|curve| curve.name.as_str()));
    let control_ids = unique_indices(controls.iter().map(|control| control.identifier.as_str()));
    let mapped: Vec<_> = controls
        .iter()
        .map(|control| control_header(&control.identifier, board))
        .collect();
    let mut controls_per_header = [0usize; CHANNEL_COUNT];
    for &(index, _) in mapped.iter().flatten() {
        controls_per_header[usize::from(index)] += 1;
    }
    let follow_target = |target: &Source| {
        let at = lookup(&control_ids, &target.identifier)
            .ok_or_else(|| format!("Follow target ‘{}’ is missing or ambiguous.", target.name()))?;
        let control = &controls[at];
        let reason = |error: &str| format!("Follow target ‘{}’ cannot be mapped. {error}", control.name());
        let (index, header) = *mapped[at].as_ref().map_err(|error| reason(error))?;
        if controls_per_header[usize::from(index)] > 1 {
            return Err(reason("The header has duplicate controls."));
        }
        control_minimum(control, header).map_err(|error| reason(&error))?;
        Ok(control)
    };
    let mut profiles = Profiles::new(curves, &curve_ids, sources, notes);
    let mut followed = HashSet::new();
    let mut channels = Vec::new();
    for (control, mapping) in controls.iter().zip(&mapped) {
        let name = control.name();
        report_control_settings(control, notes);
        let (index, header) = match mapping {
            Ok(mapping) => *mapping,
            Err(reason) => {
                notes.omitted(name, reason);
                continue;
            }
        };
        let header_name = header.name;
        if controls_per_header[usize::from(index)] > 1 {
            notes.omitted(
                name,
                format!("{header_name} has duplicate controls and stays on BIOS control."),
            );
            continue;
        }
        let mut channel = Channel {
            index,
            name: header_name.into(),
            min_duty: minimum_percent(control.minimum_percent.unwrap_or(0.0)).unwrap_or(0),
            profile: None,
            start_duty: 0, start_duration_ms: 0,
            stop_duty: 0, case_fan: false,
            tach: true,
        };
        let assignment = (|| {
            let (curve, leader, follows, inherited) = resolve_curve(control, curves, &curve_ids, follow_target)?;
            let threshold = |value: Option<f64>| {
                minimum_percent(value.unwrap_or_default()).ok_or("Start or Stop is outside 0-100%.")
            };
            let start_duty = threshold(control.selected_start)?;
            let stop_duty = threshold(control.selected_stop)?;
            let minimum = control_minimum(control, header)?.max(inherited);
            let rates = rates(leader, notes)?;
            let mut profile = profiles.assign(curve, rates, curves, notes)?;
            if !follows.is_empty() {
                for follow in follows.into_iter().rev() {
                    let offset = curves[follow].selected_offset.unwrap_or(0.) as i16;
                    if offset != 0 {
                        let proportional = curves[follow].proportional.unwrap_or(false);
                        let name = profiles.names.take(&curves[follow].name, "Sync");
                        profiles.variants.push(Profile {
                            curve: Kind::Sync { source: profile, offset, proportional },
                            name: name.clone(), sensor: String::new(), speed_profile: vec![], function: Function::default(),
                        });
                        profile = name;
                        followed.insert(follow);
                        notes.carried(&curves[follow].name, format!("Sync → {profile}; offset before header floors, inherited minimum retained."));
                    } else if followed.insert(follow) {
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
            if control
                .minimum_percent
                .is_some_and(|original| original != f64::from(minimum))
            {
                notes.omitted(name, format!("Minimum duty rounded to {minimum}%."));
            }
            Ok::<_, String>((profile, minimum, start_duty, stop_duty))
        })();
        match assignment {
            Ok((profile, minimum, start_duty, stop_duty)) => {
                notes.carried(
                    name,
                    format!("{header_name} uses ‘{profile}’ with a {minimum}% minimum."),
                );
                if start_duty != 0 || stop_duty != 0 {
                    notes.carried(name, format!("Start {start_duty}%, Stop {stop_duty}%."));
                }
                channel.profile = Some(profile);
                channel.min_duty = minimum;
                channel.start_duty = start_duty;
                channel.stop_duty = stop_duty;
            }
            Err(reason) => notes.omitted(name, format!("{header_name} stays on BIOS control. {reason}")),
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
            .order
            .into_iter()
            .filter_map(|i| profiles.entries[i].take())
            .chain(profiles.variants)
            .collect(),
        channels,
    )
}

fn report_control_settings(control: &Control, notes: &mut Notes) {
    let name = control.name();
    if let Some(value) = control.selected_offset.filter(|&value| value != 0.0) {
        notes.omitted(name, format!("Offset {value}% has no mdfan equivalent."));
    }
    if let Some(maximum) = control.maximum_percent.filter(|&value| value != 100.0) {
        notes.omitted(name, format!("Maximum {maximum}% has no per-channel equivalent."));
    }
}

fn resolve_curve<'a>(
    mut control: &'a Control,
    curves: &[Curve],
    curve_ids: &HashMap<&str, Option<usize>>,
    follow_target: impl Fn(&Source) -> Result<&'a Control, String>,
) -> Result<(usize, &'a Control, Vec<usize>, u8), String> {
    let mut visited = HashSet::new();
    let mut follows = Vec::new();
    let mut floor = 0;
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
        floor = floor.max(minimum_percent(control.minimum_percent.unwrap_or(0.0)).ok_or("Invalid minimum duty.")?);
        if control.selected_offset.unwrap_or(0.0) != 0.0 {
            return Err(format!("Offset on ‘{}’ is unsupported.", control.name()));
        }
        let selected = control
            .selected_fan_curve
            .as_ref()
            .ok_or_else(|| format!("‘{}’ has no selected curve.", control.name()))?;
        let curve = lookup(curve_ids, &selected.name)
            .ok_or_else(|| format!("Curve ‘{}’ is missing or ambiguous.", selected.name))?;
        let Some(target) = &curves[curve].selected_control else {
            return Ok((curve, control, follows, floor));
        };
        if curves[curve].command_mode.unwrap_or(0) != 0 {
            return Err(format!("‘{}’ uses RPM instead of percent duty.", selected.name));
        }
        let offset = curves[curve].selected_offset.unwrap_or(0.0);
        if !(-100.0..=100.0).contains(&offset) || offset.fract() != 0. || (curves[curve].proportional == Some(true) && curves[curve].selected_offset.is_none()) {
            return Err(format!("Unsupported offset or proportional Follow on ‘{}’.", selected.name));
        }
        follows.push(curve);
        control = follow_target(target)?;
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

// Resolve by export index, but emit in dependency order. Never drop an unavailable
// input from a mix: that could silently lower a Max demand.
fn resolve_mixes(
    curves: &[Curve],
    ids: &HashMap<&str, Option<usize>>,
    entries: &mut [Option<Profile>],
    names: &mut Names,
    notes: &mut Notes,
) -> Vec<usize> {
    let mut order: Vec<_> = (0..entries.len()).filter(|&i| entries[i].is_some()).collect();
    let mut pending: Vec<_> = curves.iter().enumerate().filter_map(|(i, c)| {
        (c.selected_fan_curves.is_some() && lookup(ids, &c.name) == Some(i)).then_some(i)
    }).collect();
    while !pending.is_empty() {
        let before = pending.len();
        pending.retain(|&i| {
            let curve = &curves[i];
            let children = curve.selected_fan_curves.as_ref().unwrap();
            // V288 numbers curve functions differently from temperature mixes.
            // See docs/FANCONTROL-FINDINGS.md and the 27-output virtual-control trace.
            let (operation, description) = match curve.selected_mix_function {
                Some(0) => (Operation::Max, "Maximum"),
                Some(1) => (Operation::Sum, "Sum"),
                Some(2) => (Operation::Average, "Average"),
                Some(3) => (Operation::Min, "Minimum"),
                Some(4) => (Operation::Subtract, "Subtract in listed order"),
                _ => {
                    notes.omitted(&curve.name, "Unverified percentage mix function.");
                    return false;
                }
            };
            if curve.command_mode.unwrap_or(0) != 0 || curve.selected_control.is_some() {
                notes.omitted(&curve.name, "Mix must use percentage curves, not RPM or Follow.");
                return false;
            }
            let mut seen = HashSet::new();
            if !(2..=128).contains(&children.len()) || !children.iter().all(|c| seen.insert(&c.name)) {
                notes.omitted(&curve.name, "Mix needs distinct curve inputs.");
                return false;
            }
            let Some(inputs) = children.iter().map(|child| {
                let id = lookup(ids, &child.name)?;
                Some(entries[id].as_ref()?.name.clone())
            }).collect::<Option<Vec<_>>>() else { return true };
            let mut inputs = inputs.into_iter();
            let name = names.take(&curve.name, "Mix");
            notes.carried(&curve.name, format!("{description} → {name}"));
            entries[i] = Some(Profile {
                curve: Kind::Mix { first: inputs.next().unwrap(), second: inputs.next().unwrap(),
                    extra: inputs.collect(), operation },
                name, sensor: String::new(), speed_profile: vec![], function: Function::default(),
            });
            order.push(i);
            false
        });
        if pending.len() == before {
            for i in pending { notes.omitted(&curves[i].name, "Mix has a cyclic, missing or unsupported input."); }
            break;
        }
    }
    order
}

fn timed_profile(curve: &Curve, sensor: Option<String>, notes: &mut Notes) -> Result<Profile, String> {
    let (Some(low), Some(high)) = (curve.idle_temperature, curve.load_temperature) else {
        return Err("Idle and load temperatures are both required.".into());
    };
    if !(0.0..100.0).contains(&low) || !(low..100.0).contains(&high) || low == high {
        return Err("Idle and load must increase below 100 °C.".into());
    }
    let integer = |value: f64, max: u8| {
        if !(0.0..=f64::from(max)).contains(&value) || value.fract() != 0.0 {
            Err(format!("Expected a whole number in 0–{max}."))
        } else { Ok(value as u8) }
    };
    let response = integer(curve.response_time.or(curve.selected_response_time.map(f64::from)).unwrap_or(1.), 60)?;
    let timing = curve.response_time_config.as_ref();
    let up = timing.and_then(|h| h.response_time_up).unwrap_or(response);
    let down = timing.and_then(|h| h.response_time_down).unwrap_or(response);
    if up > 60 || down > 60 { return Err("Trigger response exceeds 60 seconds.".into()); }
    let (kind, min, max) = match (curve.idle_fan_speed, curve.load_fan_speed) {
        (Some(min), Some(max)) => (Kind::Trigger { response: up, response_down: (up != down).then_some(down) }, min, max),
        (None, None) => {
            let step = integer(curve.step.ok_or("Missing Auto step.")?, 100)?;
            let deadband = integer(curve.deadband.ok_or("Missing Auto deadband.")?, 50)?;
            if step == 0 || f32::from(deadband) >= high - low { return Err("Invalid Auto settings.".into()); }
            notes.omitted(&curve.name, "Auto uses mdfan's feedback algorithm; review load behavior.");
            (Kind::Load { response, step, deadband },
                curve.minimum_fan_speed.ok_or("Missing Auto minimum.")?,
                curve.maximum_fan_speed.ok_or("Missing Auto maximum.")?)
        }
        _ => return Err("Incomplete trigger duties.".into()),
    };
    if min > max { return Err("Load duty must not be below idle duty.".into()); }
    let duty = percentages(&curve.name, &[min,max], notes)?;
    Ok(Profile { name: String::new(), sensor: sensor.ok_or("Missing temperature source.")?,
        speed_profile: vec![(low,duty[0]), (high,duty[1])], curve: kind, function: Function::default() })
}

struct Profiles {
    order: Vec<usize>,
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
        let mut entries: Vec<_> = curves
            .iter()
            .map(|curve| {
                if ids.get(curve.name.as_str()) == Some(&None) {
                    notes.omitted(&curve.name, "Curve name is ambiguous.");
                    return None;
                }
                if curve.selected_fan_curves.is_some() { return None; }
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
        let order = resolve_mixes(curves, ids, &mut entries, &mut names, notes);
        Self {
            order,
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
        return Ok(None);
    }
    if curve.idle_temperature.is_some() || curve.load_temperature.is_some()
        || curve.idle_fan_speed.is_some() || curve.load_fan_speed.is_some() {
        return timed_profile(curve, sensor, notes).map(Some);
    }
    let response = hysteresis(curve, notes)?;
    let mut kind = Kind::Graph;
    let (sensor, speed_profile) = if let Some(percent) = curve.percent {
        let duty = percentages(&curve.name, &[percent], notes)?[0];
        notes.omitted(
            &curve.name,
            "Fixed duty becomes temperature-sensitive at the 100 °C failsafe.",
        );
        if matches!(response, FunctionKind::Identity) {
            return Ok(Some(Profile { name: String::new(), sensor: SOURCE_CPU_PACKAGE.into(),
                curve: Kind::Flat, speed_profile: vec![(0.,duty)], function: Function::default() }));
        }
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
            if high >= 100. || duties[0] > duties[1] { return Err("Linear needs increasing limits below 100 °C and nondecreasing duty.".into()); }
            kind = Kind::Linear;
            vec![(low, duties[0]), (high, duties[1])]
        } else {
            return Err("Unsupported curve type.".into());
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
        kind: response,
        ..Function::default()
    };
    set_rates(&mut function, Rates(8, 8));
    Ok(Some(Profile {
        curve: kind,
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
    if let Some(value) = ignore_at_limits {
        notes.carried(&curve.name, format!("Ignore hysteresis at limits = {value}."));
    }
    Ok(FunctionKind::Standard {
        deviance: Some(deviance.unwrap_or(0.0)),
        response_delay: Some(response_delay.unwrap_or(0)),
        only_downward: Some(only_downward.unwrap_or(false)),
        deviance_decreasing,
        response_delay_decreasing,
        ignore_hysteresis_at_limits: ignore_at_limits,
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
