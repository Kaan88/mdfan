//! The generator: Silent, Balanced and Cool configurations built from what was measured,
//! the fans' calibration ([`calibration`](crate::calibration)) and the cooling map
//! ([`cooling_map`](crate::cooling_map)), without an AI.
//!
//! Pure. Every configuration it returns is valid for the board.

use crate::board::BoardDescription;
use crate::calibration::Calibrations;
use crate::config::Config;
use crate::cooling_map::Maps;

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

/// The three configurations, in the order of [`Style::ALL`]. `config` is the configuration
/// the map was measured with. Refused, with the reason, when there is no map to build from.
pub fn generate(
    board: &BoardDescription,
    config: &Config,
    calibrations: &Calibrations,
    maps: &Maps,
) -> Result<Vec<Preset>, String> {
    let _ = (board, config, calibrations, maps);
    Err("not implemented".into())
}
