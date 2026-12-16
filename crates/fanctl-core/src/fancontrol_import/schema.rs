//! The fields used from a Fan Control JSON export. Curve and custom sensor objects are
//! distinguished by their fields: the export has no type tag.

use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct Export {
    #[serde(alias = "Main")]
    pub fan_control: Setup,
    #[serde(default)]
    pub main_window: Option<WindowSettings>,
    #[serde(default)]
    pub sensors: Inventory,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct WindowSettings {
    pub tray_icons: Option<Vec<TraySetting>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct TraySetting {
    pub sensor_id: Option<Source>,
    pub color: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct Setup {
    pub fan_curves: Vec<Curve>,
    pub controls: Vec<Control>,
    pub custom_sensors: Option<Vec<Sensor>>,
    pub temperature_sensors: Option<Vec<Source>>,
    #[serde(default)]
    pub sensors: Inventory,
}

// Some exports also have a top-level Sensors object containing hardware/plugin settings.
#[derive(Default, Deserialize)]
#[serde(untagged)]
pub(super) enum Inventory {
    Readings(Vec<Source>),
    Settings {},
    #[default]
    Empty,
}

impl Inventory {
    pub fn readings(&self) -> &[Source] {
        match self {
            Self::Readings(sources) => sources,
            _ => &[],
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct Source {
    // Older exports can contain an empty selection ({}). Never resolve it.
    #[serde(default)]
    pub identifier: String,
    pub name: Option<String>,
    pub nick_name: Option<String>,
}

impl Source {
    pub fn name(&self) -> &str {
        label(self.nick_name.as_deref(), label(self.name.as_deref(), &self.identifier))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct Sensor {
    pub name: Option<String>,
    pub identifier: String,
    pub nick_name: Option<String>,
    pub selected_temp_source: Option<Source>,
    pub selected_time: Option<u16>,
    pub selected_mix_function: Option<u8>,
    pub selected_sensors: Option<Vec<Source>>,
    pub allow_missing_sensor: Option<bool>,
    pub file_full_name: Option<String>,
    pub offset: Option<f64>,
    pub proportional: Option<bool>,
}

impl Sensor {
    pub fn name(&self) -> &str {
        label(self.nick_name.as_deref(), label(self.name.as_deref(), &self.identifier))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct Curve {
    pub name: String,
    pub command_mode: Option<u8>,
    pub selected_temp_source: Option<Source>,
    pub points: Option<Vec<String>>,
    pub minimum_temperature: Option<f32>,
    pub maximum_temperature: Option<f32>,
    #[serde(alias = "MinFanSpeed")]
    pub minimum_fan_speed: Option<f64>,
    #[serde(alias = "MaxFanSpeed")]
    pub maximum_fan_speed: Option<f64>,
    pub percent: Option<f64>,
    pub selected_control: Option<Source>,
    pub selected_fan_curves: Option<Vec<CurveRef>>,
    pub selected_mix_function: Option<u8>,
    pub idle_temperature: Option<f32>,
    pub load_temperature: Option<f32>,
    pub idle_fan_speed: Option<f64>,
    pub load_fan_speed: Option<f64>,
    #[serde(alias = "SelectedStep")]
    pub step: Option<f64>,
    #[serde(alias = "DeadBand", alias = "SelectedDeadband", alias = "SelectedDeadBand")]
    pub deadband: Option<f64>,
    pub response_time: Option<f64>,
    pub response_time_config: Option<Hysteresis>,
    pub selected_offset: Option<f64>,
    pub proportional: Option<bool>,
    pub hysteresis_config: Option<Hysteresis>,
    #[serde(flatten)]
    pub legacy_hysteresis: Hysteresis,
    pub selected_hysteresis: Option<f32>,
    pub selected_response_time: Option<u8>,
    pub one_way_hysteresis: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct CurveRef {
    pub name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct Hysteresis {
    pub hysteresis_value_up: Option<f32>,
    pub hysteresis_value_down: Option<f32>,
    pub response_time_up: Option<u8>,
    pub response_time_down: Option<u8>,
    pub ignore_hysteresis_at_limits: Option<bool>,
    pub only_downward: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct Control {
    pub identifier: String,
    pub nick_name: Option<String>,
    pub enable: Option<bool>,
    pub selected_fan_curve: Option<CurveRef>,
    pub manual_control: Option<bool>,
    pub minimum_percent: Option<f64>,
    pub maximum_percent: Option<f64>,
    pub selected_command_step_up: Option<f64>,
    pub selected_command_step_down: Option<f64>,
    pub selected_command_step: Option<f64>,
    pub selected_start: Option<f64>,
    pub selected_stop: Option<f64>,
    pub selected_offset: Option<f64>,
}

impl Control {
    pub fn name(&self) -> &str {
        label(self.nick_name.as_deref(), &self.identifier)
    }
}

fn label<'a>(nickname: Option<&'a str>, identifier: &'a str) -> &'a str {
    nickname.filter(|name| !name.trim().is_empty()).unwrap_or(identifier)
}
