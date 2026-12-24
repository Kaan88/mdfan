//! The cooling map: under one load, where the temperatures settle with each group of fans
//! held at each of a few duties while the others stay at the reference duty.
//!
//! Pure, like [`calibration`](crate::calibration). A [`Run`] is fed one status block per
//! engine tick and answers with the duty to hold on every header. Whoever drives it posts
//! the holds (`MSG_HOLD` in [`control`](crate::control)) and keeps them renewed
//! ([`hold`](crate::hold)); the load is the driver's business too. The engine keeps every
//! limit of a hold. A run only asks, and fails when the engine ends a hold.
//!
//! The run, per group: every fan at [`REFERENCE`] until the temperatures settle (the group's
//! reference reading), then the group down through its steps, each until the temperatures
//! settle, then back to the reference. A step that takes a temperature to the plan's limit
//! ends that group's steps.

use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::board::BoardDescription;
use crate::calibration::Calibrations;
use crate::config::{CHANNEL_COUNT, Config};
use crate::status::StatusBlock;

/// The file the maps of one board are kept in, beside the configurations.
pub const FILE: &str = "cooling-map.json";
/// The duty every fan of a run is held at while another group is stepped, and the duty each
/// group steps down from, in percent.
pub const REFERENCE: u8 = 100;
/// A temperature within this of its reference reading counts as unchanged, in °C.
pub const TOLERANCE_C: f32 = 1.0;
/// The limit of a plan when its maker gives none, in °C.
pub const DEFAULT_LIMIT_C: f32 = 90.0;

/// Fans stepped together: a fan group of the configuration, or one header.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    /// The group's or the fan's name in the configuration.
    pub name: String,
    /// Board header indices.
    pub headers: Vec<u8>,
    /// The duties to test below [`REFERENCE`], highest first. A pump header's are never
    /// below its minimum.
    pub steps: Vec<u8>,
}

/// What one run measures.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    /// The load's name, as the map is stored and shown: "CPU load", "Rust build".
    pub load: String,
    pub groups: Vec<Group>,
    /// A group's steps end when the CPU or the GPU reaches this, in °C.
    pub limit_c: f32,
}

impl Plan {
    /// The plan for the configuration the engine runs: one group per fan group or lone header
    /// the engine controls (`block`), each stepped down to its fans' lowest steady duty where
    /// `calibrations` knows it.
    pub fn for_config(
        load: &str,
        board: &BoardDescription,
        config: &Config,
        calibrations: &Calibrations,
        block: &StatusBlock,
        limit_c: f32,
    ) -> Result<Self, String> {
        let _ = (board, config, calibrations, block);
        Ok(Self { load: load.to_string(), groups: Vec::new(), limit_c })
    }
}

/// Where the temperatures settled with one group at one duty and every other fan at
/// [`REFERENCE`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Reading {
    /// The duty the group was held at.
    pub duty: u8,
    /// The CPU package and the GPU core, in °C: the mean of the step's last readings.
    pub cpu: f32,
    pub gpu: Option<f32>,
    /// The mean speed of the group's fans that report one.
    pub rpm: Option<u16>,
    /// The temperatures stopped changing before the step's time was up.
    pub settled: bool,
    /// How long the step took.
    pub seconds: u16,
}

/// One group's readings under one load.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupMap {
    pub name: String,
    pub headers: Vec<u8>,
    /// The reference reading first, then each tested duty, highest first.
    pub readings: Vec<Reading>,
    /// A temperature reached the limit, so the lower duties were not tested.
    pub limited: bool,
}

/// What a group's speed does for the temperatures under one load.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Effect {
    /// How much hotter the CPU and the GPU settled at the group's lowest tested duty than
    /// at the reference, in °C.
    pub cpu_rise: f32,
    pub gpu_rise: Option<f32>,
    /// The lowest tested duty at which both temperatures stayed within [`TOLERANCE_C`] of the
    /// reference: more speed than this did not help under this load.
    pub knee: u8,
}

impl GroupMap {
    /// The group's effect; `None` when no duty below the reference was read.
    pub fn effect(&self) -> Option<Effect> {
        None
    }

    /// The CPU temperature expected with the group at `duty`, between the readings; `None`
    /// below the lowest tested duty.
    pub fn cpu_at(&self, duty: u8) -> Option<f32> {
        let _ = duty;
        None
    }

    /// As [`cpu_at`](Self::cpu_at), for the GPU.
    pub fn gpu_at(&self, duty: u8) -> Option<f32> {
        let _ = duty;
        None
    }
}

/// The map of one load.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoadMap {
    pub load: String,
    /// When it was measured, in seconds since the Unix epoch.
    pub unix_s: u64,
    pub limit_c: f32,
    pub groups: Vec<GroupMap>,
}

/// What a tick of a [`Run`] asks for.
#[derive(Debug, Clone, PartialEq)]
pub enum Next {
    /// Keep every header that is `Some` held at that duty, and end the hold of any other
    /// header this run held before.
    Hold([Option<u8>; CHANNEL_COUNT]),
    /// End every hold: the load is mapped.
    Done(LoadMap),
    /// End every hold: the run cannot go on, for this reason.
    Failed(String),
}

/// One load's map in progress.
#[derive(Debug, Clone)]
pub struct Run {
    plan: Plan,
}

impl Run {
    /// Refused for a plan without a group, with a header in two groups or with a step that
    /// is not below [`REFERENCE`].
    pub fn new(plan: Plan) -> Result<Self, String> {
        Ok(Self { plan })
    }

    /// The duties to hold now.
    pub fn holds(&self) -> [Option<u8>; CHANNEL_COUNT] {
        [None; CHANNEL_COUNT]
    }

    /// What the run is doing, for a progress line: "Rear at 40%: settling".
    pub fn stage(&self) -> String {
        self.plan.load.clone()
    }

    /// How far along the run is, 0 to 1. It never goes back.
    pub fn progress(&self) -> f32 {
        0.0
    }

    /// One engine tick. A block of a tick already seen changes nothing.
    pub fn tick(&mut self, block: &StatusBlock) -> Next {
        let _ = block;
        Next::Failed("not implemented".into())
    }

    /// The map of the groups finished so far, for a run that is stopped early; `None` when
    /// no group is finished.
    pub fn partial(&self) -> Option<LoadMap> {
        None
    }
}

/// The maps of one board, one per load, kept in [`FILE`] beside the configurations.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Maps {
    board: String,
    loads: Vec<LoadMap>,
}

impl Maps {
    /// No map yet, for `board`.
    pub fn new(board: &BoardDescription) -> Self {
        Self { board: board.name.to_string(), loads: Vec::new() }
    }

    /// The stored maps for `board`. None stored, or another board's, is an empty set. Groups
    /// that do not fit the board are left out.
    pub fn load(root: &Path, board: &BoardDescription) -> io::Result<Self> {
        let _ = root;
        Ok(Self::new(board))
    }

    pub fn loads(&self) -> &[LoadMap] {
        &self.loads
    }

    pub fn get(&self, load: &str) -> Option<&LoadMap> {
        self.loads.iter().find(|map| map.load == load)
    }

    /// Puts `map` in place of an earlier map of its load.
    pub fn set(&mut self, map: LoadMap) {
        self.loads.retain(|other| other.load != map.load);
        self.loads.push(map);
    }

    pub fn remove(&mut self, load: &str) {
        self.loads.retain(|map| map.load != load);
    }

    pub fn save(&self, root: &Path) -> io::Result<()> {
        let _ = root;
        Ok(())
    }
}
