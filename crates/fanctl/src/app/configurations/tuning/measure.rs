//! The window samples published ticks only. A worker must complete real work during measurement.
use super::workload::{Task, Worker};
use crate::logic;
use fanctl_core::board::BoardDescription;
use fanctl_core::config::{Config, SOURCE_GPU_CORE};
use fanctl_core::status::StatusBlock;
use serde::Serialize;
use std::collections::BTreeMap;

// The v3 status block can show 100 °C for an invalid derived sensor. Follow
// each active dependency to the raw reading and reject ambiguous failsafe values.
pub(super) fn inputs_valid(cfg: &Config, s: &StatusBlock) -> bool {
    let active = super::proposal::active(cfg);
    let mut needed: Vec<bool> = cfg
        .sensors
        .iter()
        .map(|sensor| {
            cfg.profiles
                .iter()
                .zip(&active)
                .any(|(p, used)| *used && p.sensor == sensor.name)
        })
        .collect();
    for (i, sensor) in cfg.sensors.iter().enumerate().rev() {
        if needed[i] {
            let value = logic::sensor_value(s, &sensor.name);
            if !value.is_finite() || value == 100. {
                return false;
            }
            for name in sensor.kind.sources() {
                if !logic::sensor_value(s, name).is_finite() {
                    return false;
                }
                if let Some(j) = cfg.sensors[..i].iter().position(|v| v.name == name) {
                    needed[j] = true;
                }
            }
        }
    }
    cfg.profiles.iter().zip(active).all(|(p, used)| {
        !used || p.curve.composed() || logic::sensor_value(s, &p.sensor).is_finite()
    })
}
pub(super) fn check_temperatures(s: &StatusBlock, require_gpu: bool) -> Result<(), &'static str> {
    if !s.cpu_package.is_finite() || (require_gpu && !s.gpu_core.is_finite()) {
        return Err("Missing CPU or GPU reading. Suite stopped.");
    }
    if s.cpu_package >= 95. || s.gpu_core >= 85. {
        return Err("Suite stopped at the CPU (95 °C) or GPU (85 °C) temperature limit.");
    }
    Ok(())
}

pub(super) const LOADS: [&str; 5] = ["Idle", "Rust build", "CPU render", "GPU render", "Combined"];
pub(super) const NOISE: [&str; 4] = ["Unrated", "Quiet", "Audible", "Loud"];
pub(super) const WARMUP: u64 = 60;
pub(super) const END: u64 = WARMUP + 180;

#[derive(Clone, Debug, Serialize)]
pub(super) struct Stats {
    pub mean: f32,
    pub p95: f32,
    peak: f32,
    swing_per_min: f32,
    samples: usize,
}

fn stats(mut values: Vec<f32>, seconds: f32) -> Option<Stats> {
    let samples = values.len();
    if samples == 0 {
        return None;
    }
    let tenth = |value: f32| (value * 10.).round() / 10.;
    let swing = values.windows(2).map(|v| (v[1] - v[0]).abs()).sum::<f32>();
    values.sort_unstable_by(f32::total_cmp);
    Some(Stats {
        mean: tenth(values.iter().sum::<f32>() / samples as f32),
        p95: tenth(values[(samples * 95).div_ceil(100) - 1]),
        peak: tenth(values[samples - 1]),
        swing_per_min: tenth(swing * 60. / seconds),
        samples,
    })
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct Fan {
    duty: Stats,
    rpm: Option<Stats>,
    input_c: Option<Stats>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct Report {
    load: &'static str,
    pub seconds: u64,
    pub workload: &'static str,
    pub completed_units: Option<u64>,
    pub cpu: Stats,
    pub gpu: Option<Stats>,
    pub noise: &'static str,
    headers: BTreeMap<&'static str, Fan>,
}

impl Report {
    pub fn mean_duty(&self) -> f32 {
        self.headers.values().map(|f| f.duty.mean).sum::<f32>() / self.headers.len() as f32
    }
}

pub(super) trait Runner: Sized {
    fn start(task: Task) -> Option<Self>;
    fn progress(&mut self) -> Option<u64>;
}

impl Runner for Worker {
    fn start(task: Task) -> Option<Self> {
        Worker::start(task).ok()
    }
    fn progress(&mut self) -> Option<u64> {
        self.poll()
    }
}

pub(super) struct Recording<W = Worker> {
    pub load: usize,
    start_ms: u64,
    last_ms: u64,
    pid: u32,
    tick: u64,
    require_gpu: bool,
    samples: Vec<StatusBlock>,
    tasks: [Option<Task>; 5],
    worker: Option<W>,
    initial_units: Option<u64>,
    pub skipped: [Option<&'static str>; 5],
    pub cooling: bool,
}

impl<W: Runner> Recording<W> {
    pub fn new(first: &StatusBlock, cfg: &Config, tasks: [Option<Task>; 5]) -> Self {
        let derived = logic::sensors_reading(cfg, SOURCE_GPU_CORE);
        let mut gpu_profiles = Vec::new();
        for p in &cfg.profiles {
            if p.sensor == SOURCE_GPU_CORE
                || derived.iter().any(|&i| p.sensor == cfg.sensors[i].name)
                || p.curve.inputs().any(|name| gpu_profiles.contains(&name))
            {
                gpu_profiles.push(p.name.as_str());
            }
        }
        let needs_gpu = cfg
            .channels
            .iter()
            .filter_map(|c| cfg.profile_for(c))
            .any(|name| gpu_profiles.contains(&name.as_str()))
            || cfg.nvidia_profile.is_some();
        Self {
            load: 0,
            start_ms: first.unix_ms,
            last_ms: first.unix_ms,
            pid: first.pid,
            tick: first.tick,
            require_gpu: needs_gpu || first.gpu_core.is_finite(),
            samples: Vec::new(),
            skipped: std::array::from_fn(|i| {
                tasks[i].is_none().then_some(if i == 1 {
                    "Stable rustc not found"
                } else {
                    "Needs Blender + GPU readings"
                })
            }),
            tasks,
            worker: None,
            initial_units: None,
            cooling: false,
        }
    }

    pub fn elapsed(&self) -> u64 {
        (self.last_ms - self.start_ms) / 1000
    }

    pub fn push(
        &mut self,
        s: &StatusBlock,
        cfg: &Config,
        board: &BoardDescription,
        results: &mut super::Results,
    ) -> Result<bool, &'static str> {
        if self.pid != s.pid
            || s.tick < self.tick
            || s.unix_ms < self.last_ms
            || s.unix_ms - self.last_ms > 3000.max(u64::from(cfg.poll_interval_ms) * 2)
        {
            return Err("Engine restart or gap in readings. Suite stopped.");
        }
        self.require_gpu |= s.gpu_core.is_finite();
        check_temperatures(s, self.require_gpu)?;
        let units = match &mut self.worker {
            Some(w) => match w.progress() {
                Some(count) => count,
                None => {
                    self.skipped[self.load] = Some("Worker failed or timed out");
                    return Ok(self.advance());
                }
            },
            None => 0,
        };
        if s.tick == self.tick {
            return Ok(false);
        }
        self.tick = s.tick;
        self.last_ms = s.unix_ms;
        if self.cooling {
            if self.elapsed() >= 30 {
                self.start_ms = self.last_ms;
                self.cooling = false;
                self.worker = W::start(self.tasks[self.load].clone().unwrap());
                if self.worker.is_none() {
                    self.skipped[self.load] = Some("Could not start workload");
                    return Ok(self.advance());
                }
            }
            return Ok(false);
        }
        if self.elapsed() < WARMUP {
            return Ok(false);
        }
        let initial = *self.initial_units.get_or_insert(units);
        if self.samples.len() >= 512 {
            return Err("Unexpected sampling rate. Suite stopped.");
        }
        self.samples.push(*s);
        if self.elapsed() < END {
            return Ok(false);
        }
        if self.worker.is_some() && units <= initial {
            self.skipped[self.load] = Some("No completed work");
        } else {
            results[self.load] = Some(self.finish(cfg, board, units - initial)?);
        }
        Ok(self.advance())
    }

    fn advance(&mut self) -> bool {
        self.worker = None;
        self.samples.clear();
        self.initial_units = None;
        self.start_ms = self.last_ms;
        self.cooling = true;
        self.load += 1;
        while self.load < LOADS.len() && self.tasks[self.load].is_none() {
            self.load += 1;
        }
        self.load == LOADS.len()
    }

    fn finish(
        &self,
        cfg: &Config,
        board: &BoardDescription,
        units: u64,
    ) -> Result<Report, &'static str> {
        let first = self.samples.first().ok_or("No readings yet.")?;
        let seconds = (self.last_ms - first.unix_ms) / 1000;
        if seconds < 170
            || self.samples.len()
                < (seconds * 750) as usize / cfg.poll_interval_ms.max(1000) as usize
        {
            return Err("Too few distinct samples. Suite stopped.");
        }
        let summarize = |read: &dyn Fn(&StatusBlock) -> f32| {
            stats(
                self.samples
                    .iter()
                    .map(read)
                    .filter(|v| v.is_finite())
                    .collect(),
                seconds as f32,
            )
        };
        let mut headers = BTreeMap::new();
        for channel in &cfg.channels {
            let Some(name) = cfg.profile_for(channel) else {
                continue;
            };
            let i = usize::from(channel.index);
            let header = board.headers[i];
            let rpm = summarize(&|s| {
                let c = s.channels[i];
                if header.has_speed_signal(Some(channel)) && c.rpm_valid == 1 {
                    f32::from(c.rpm)
                } else {
                    f32::NAN
                }
            });
            let input_c = cfg
                .profiles
                .iter()
                .find(|p| &p.name == name)
                .and_then(|p| summarize(&|s| logic::sensor_value(s, &p.sensor)));
            let duty = summarize(&|s| s.channels[i].applied_duty).ok_or("No duty readings.")?;
            headers.insert(header.name, Fan { duty, rpm, input_c });
        }
        Ok(Report {
            load: LOADS[self.load],
            workload: self.tasks[self.load].as_ref().unwrap().label(),
            completed_units: self.worker.as_ref().map(|_| units),
            seconds,
            cpu: summarize(&|s| s.cpu_package).ok_or("No CPU readings.")?,
            gpu: summarize(&|s| s.gpu_core),
            noise: NOISE[0],
            headers,
        })
    }
}
