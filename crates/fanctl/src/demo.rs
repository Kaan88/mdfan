//! `mdfan --demo`: an in-process fake engine, changing once a second, so the window can be seen
//! without the engine. Temperatures drift on slow sines; the derived sensors are worked out the
//! way the engine does (a time average over its window, a mix of its sources, and a lost reading
//! counted as 100 °C); duties follow the config's curves a step a tick; and fans with a
//! speed signal report RPM. The window's commands are simulated: an Identify counts down, a pause
//! hands the fans to the BIOS. Nothing here touches hardware or the real shared memory.

use std::collections::VecDeque;
use std::time::{SystemTime, UNIX_EPOCH};

use fanctl_core::board::{BoardIdentity, MSI_MPG_Z790_CARBON_WIFI as DEMO_BOARD};
use fanctl_core::config::{CHANNEL_COUNT, Config, MixFunction, SensorKind};
use fanctl_core::control::{HOLD_SECONDS, IDENTIFY_SECONDS};
use fanctl_core::history::{History, HistoryBlock, Names, Sample, SECONDS, SENSORS, RAW_SENSORS};
use fanctl_core::status::{
    ChannelStatus, EngineState, HELD, SensorValue, StatusBlock, MAGIC, MAX_SENSORS, NAME_LEN, TEXT_LEN,
    VERSION, write_padded,
};

use crate::engine::Command;
use crate::logic::{self, BuiltIn, duty_at};
use crate::shm::StatusSource;

/// What a lost reading counts as, as in the engine.
const FAILSAFE: f32 = 100.0;
/// The daemon's own words when it is paused from the window.
const PAUSED: &str = "Paused: mdfan controls no fan until you resume; every header reads BIOS control.";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Controlling,
    Paused,
}

/// The readings a sensor that averages over time keeps, oldest first.
struct Window {
    samples: VecDeque<Option<f32>>,
    len: usize,
}

/// The fake engine. Each `poll` is one tick later.
pub struct DemoStatus {
    tick: u64,
    /// The config the fake engine "loaded" (the one the UI started with).
    config: Config,
    preview: Option<fanctl_engine::Engine>,
    /// Each channel's applied duty, moved toward its curve's duty a step a tick.
    applied: [f32; CHANNEL_COUNT],
    windows: Vec<Window>,
    mode: Mode,
    /// Seconds left of each header's Identify run.
    identify: [u8; CHANNEL_COUNT],
    /// Each header's hold: its duty and the ticks left of its lease.
    holds: [Option<(u8, u8)>; CHANNEL_COUNT],
    /// A held fan that stopped: it rests until a duty starts it.
    resting: [bool; CHANNEL_COUNT],
    /// A hardware reading that is missing from tick `at` on, to show a sensor that is lost.
    lost: Option<(BuiltIn, u64)>,
    /// The stable demo recording, including the hour before the window opened.
    history: Option<Box<HistoryBlock>>,
    phase: u64,
    /// The hand-back record the window reads while the engine is off.
    hand_back: Result<u32, String>,
}

impl DemoStatus {
    pub fn new(config: Config) -> Self {
        Self::losing(config, None, 0)
    }

    /// The same engine, with `record` as the hand-back record the window reads while it is off.
    #[cfg(test)]
    pub fn with_hand_back(mut self, record: Result<u32, String>) -> Self {
        self.hand_back = record;
        self
    }

    /// The same engine, with the hardware reading `reading` missing from tick `at` on.
    pub fn losing(config: Config, reading: Option<BuiltIn>, at: u64) -> Self {
        let windows = config
            .sensors
            .iter()
            .map(|sensor| match &sensor.kind {
                SensorKind::TimeAverage { time_window_seconds, .. }
                | SensorKind::ExponentialMovingAvg { time_window_seconds, .. } => Window {
                    samples: VecDeque::with_capacity(usize::from(*time_window_seconds).max(1)),
                    len: usize::from(*time_window_seconds).max(1),
                },
                SensorKind::BoardTemperature { .. } | SensorKind::Offset { .. } | SensorKind::File { .. } | SensorKind::Mix { .. } => Window { samples: VecDeque::new(), len: 0 },
            })
            .collect();
        DemoStatus {
            tick: 0,
            preview: (config.profiles.iter().any(|p| !p.curve.is_graph())
                || config.sensors.iter().any(|s| matches!(s.kind, SensorKind::Offset { .. } | SensorKind::File { .. })))
                .then(|| fanctl_engine::Engine::with_headers(&config, Some(DEMO_BOARD.headers))),
            config,
            applied: [f32::NAN; CHANNEL_COUNT],
            windows,
            mode: Mode::Controlling,
            identify: [0; CHANNEL_COUNT],
            holds: [None; CHANNEL_COUNT],
            resting: [false; CHANNEL_COUNT],
            lost: reading.map(|reading| (reading, at)),
            hand_back: Ok(0),
            history: None,
            phase: 0,
        }
    }

    pub fn with_history(mut self) -> Self {
        let history = HistoryBlock::boxed();
        let names = Names::from_config(&self.config, DEMO_BOARD.headers.iter().map(|header| header.name));
        history.reset(4242, &names);
        let lost = self.lost.take();
        for second in 1..=SECONDS as u32 {
            let (block, sensors) = self.block();
            let mut sample = self.history_sample(&block, &sensors);
            if ((SECONDS as u32 - 156)..(SECONDS as u32 - 137)).contains(&second) {
                sample.set_sensor(1, None);
            }
            history.push(second, sample, None, false);
        }
        self.lost = lost;
        self.phase = self.tick;
        self.tick = 0;
        self.history = Some(history);
        self
    }

    fn history_sample(&self, block: &StatusBlock, sensors: &[(String, f32)]) -> Sample {
        let mut sample = Sample::MISSING;
        sample.set_sensor(0, Some(block.cpu_package));
        sample.set_sensor(1, Some(block.gpu_core));
        for (index, (_, value)) in (RAW_SENSORS..SENSORS).zip(sensors) {
            sample.set_sensor(index, Some(*value));
        }
        for (index, (header, fan)) in DEMO_BOARD.headers.iter().zip(&block.channels).enumerate() {
            let duty = f32::from(fan.pwm_raw) * (100.0 / 255.0);
            let rpm = (header.has_speed_signal(logic::channel_of(&self.config, index)) && fan.controlled != 0)
                .then_some(f32::from(fan.rpm));
            sample.set_fan(index, Some(duty), rpm);
        }
        sample
    }

    /// The wall clock of this tick.
    fn unix_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64)
    }

    /// A different small noise per channel, so the rows do not move in lockstep.
    fn wobble(&self, salt: u64) -> f32 {
        (((self.tick + self.phase).wrapping_mul(2_654_435_761).wrapping_add(salt) % 17) as f32 / 17.0) - 0.5
    }

    /// This tick's hardware readings: `None` for one that is lost.
    fn reading(&self, reading: BuiltIn) -> Option<f32> {
        let t = (self.tick + self.phase) as f32;
        let lost = self.lost.is_some_and(|(which, at)| which == reading && self.tick >= at);
        if lost {
            return None;
        }
        Some(match reading {
            BuiltIn::Cpu => 51.0 + 13.0 * (t / 25.0).sin() + self.wobble(0),
            BuiltIn::Gpu => 56.0 + 16.0 * (t / 34.0 + 1.7).sin() + self.wobble(1),
        })
    }

    /// The config's custom sensors, evaluated in order as the engine does: a time average skips
    /// the readings that are missing and counts as 100 °C once its window holds nothing else;
    /// a mix of a missing hardware reading counts as 100 °C at once, and a mix of derived
    /// sensors combines what they report.
    fn sensors(&mut self, cpu: Option<f32>, gpu: Option<f32>) -> Vec<(String, f32)> {
        let mut values: Vec<(String, f32)> = Vec::with_capacity(self.config.sensors.len());
        let derived = |values: &[(String, f32)], name: &str| {
            values.iter().find(|(n, _)| n == name).map(|(_, v)| *v)
        };
        let mut scratch: Vec<f32> = Vec::new();
        for (index, sensor) in self.config.sensors.iter().enumerate() {
            let value = match &sensor.kind {
                SensorKind::File { .. } | SensorKind::Offset { .. } => unreachable!("handled by preview engine"),
                SensorKind::TimeAverage { source, .. } | SensorKind::ExponentialMovingAvg { source, .. } => {
                    let sample = match source.as_str() {
                        "cpu_package" => cpu,
                        "gpu_core" => gpu,
                        name => derived(&values, name),
                    };
                    let window = &mut self.windows[index];
                    window.samples.push_back(sample);
                    while window.samples.len() > window.len {
                        window.samples.pop_front();
                    }
                    let readings = window.samples.iter().flatten().copied().collect::<Vec<f32>>();
                    let ema = matches!(sensor.kind, SensorKind::ExponentialMovingAvg { .. });
                    let computed = if readings.is_empty() {
                        None
                    } else if ema {
                        let alpha = 2.0 / (window.len as f32 + 1.0);
                        readings.into_iter().fold(None, |ema, value| {
                            Some(match ema {
                                Some(previous) => previous + (value - previous) * alpha,
                                None => value,
                            })
                        })
                    } else {
                        Some(readings.iter().sum::<f32>() / readings.len() as f32)
                    };
                    computed.unwrap_or(FAILSAFE)
                }
                SensorKind::BoardTemperature { .. } => f32::NAN,
                SensorKind::Mix { mix_function, sources } => {
                    scratch.clear();
                    let mut lost = false;
                    for name in sources {
                        // A hardware reading that is missing this tick is not a value at all.
                        let value = match name.as_str() {
                            "cpu_package" => cpu,
                            "gpu_core" => gpu,
                            name => derived(&values, name),
                        };
                        match value {
                            Some(value) => scratch.push(value),
                            None => lost = true,
                        }
                    }
                    if lost || scratch.is_empty() {
                        FAILSAFE
                    } else {
                        match mix_function {
                            MixFunction::Min => scratch.iter().copied().fold(f32::INFINITY, f32::min),
                            MixFunction::Max => scratch.iter().copied().fold(f32::NEG_INFINITY, f32::max),
                            MixFunction::Delta => {
                                scratch.iter().copied().fold(f32::NEG_INFINITY, f32::max)
                                    - scratch.iter().copied().fold(f32::INFINITY, f32::min)
                            }
                            MixFunction::Avg => scratch.iter().sum::<f32>() / scratch.len() as f32,
                            MixFunction::Subtract => (scratch[0] - scratch[1..].iter().sum::<f32>()).clamp(0.0, 150.0),
                            MixFunction::Sum => scratch.iter().sum::<f32>().clamp(0.0, 150.0),
                        }
                    }
                }
            };
            values.push((sensor.name.clone(), value));
        }
        values
    }

    fn block(&mut self) -> (StatusBlock, Vec<(String, f32)>) {
        self.tick += 1;
        let cpu = self.reading(BuiltIn::Cpu);
        let gpu = self.reading(BuiltIn::Gpu);
        let (sensors, preview) = if let Some(engine) = &mut self.preview {
            let inputs = fanctl_engine::Inputs { cpu_package: cpu, gpu_core: gpu };
            let out = engine.tick((self.phase + self.tick) as f64, &inputs);
            let values = out.sensors.iter().zip(&out.sensor_valid).map(|((name, value), valid)| {
                (name.clone(), if *valid { value.unwrap_or(FAILSAFE) } else { f32::NAN })
            }).collect();
            (values, Some(out.channels))
        } else {
            (self.sensors(cpu, gpu), None)
        };
        let controlling = self.mode == Mode::Controlling;
        let mut block = StatusBlock {
            magic: MAGIC,
            version: VERSION,
            seq: (self.tick * 2) as u32,
            state: if controlling { EngineState::Running } else { EngineState::Paused } as u32,
            pid: 4242,
            sensor_count: sensors.len().min(MAX_SENSORS) as u32,
            tick: self.tick,
            unix_ms: Self::unix_ms(),
            config_mtime: 0,
            cpu_package: cpu.unwrap_or(f32::NAN),
            gpu_core: gpu.unwrap_or(f32::NAN),
            sensors: [SensorValue { name: [0; NAME_LEN], value: f32::NAN }; MAX_SENSORS],
            channels: [ChannelStatus {
                rpm: 0,
                pwm_raw: 0,
                manual: 0,
                controlled: 0,
                identify: 0,
                stalled: 0,
                rpm_valid: 0,
                target_duty: f32::NAN,
                applied_duty: f32::NAN,
            }; CHANNEL_COUNT],
            message: [0; TEXT_LEN],
            ..StatusBlock::default()
        };
        block.set_board(DEMO_BOARD.name, DEMO_BOARD.headers.len());
        if !controlling {
            block.set_message(PAUSED);
        }
        for (slot, (name, value)) in sensors.iter().enumerate().take(MAX_SENSORS) {
            let mut padded = [0u8; NAME_LEN];
            write_padded(&mut padded, name);
            block.sensors[slot] = SensorValue { name: padded, value: *value };
        }
        for (index, header) in DEMO_BOARD.headers.iter().enumerate() {
            let reading = &mut block.channels[index];
            reading.rpm_valid = u8::from(header.has_tach);
            reading.identify = self.identify[index];
            reading.manual = u8::from(reading.identify > 0);
            let example_fan = index == 5;
            reading.rpm = if example_fan { if reading.manual == 1 { 1680 } else { 700 } } else { 0 };
            if reading.manual == 1 {
                reading.pwm_raw = 255;
            }
            self.identify[index] = self.identify[index].saturating_sub(1);
        }
        for channel in &self.config.channels {
            let index = usize::from(channel.index);
            let Some(header) = DEMO_BOARD.headers.get(index) else { continue };
            // BIOS: the engine reports the registers it last saw; keep them quiet.
            let Some(profile_name) = self.config.profile_for(channel) else {
                continue;
            };
            let Some(profile) = self.config.profiles.iter().find(|p| &p.name == profile_name) else {
                continue;
            };
            let temp = match profile.sensor.as_str() {
                "cpu_package" => cpu,
                "gpu_core" => gpu,
                name => sensors.iter().find(|(n, _)| n == name).map(|(_, v)| *v),
            }
            .unwrap_or(FAILSAFE);
            let floor = f32::from(channel.min_duty.max(header.configured(Some(channel)).min_duty()));
            let command = preview.as_ref().map(|channels| channels[index]);
            let target = command.and_then(|c| c.target_duty)
                .unwrap_or_else(|| duty_at(&profile.speed_profile, temp).max(floor).clamp(0.0, 100.0));
            if self.applied[index].is_nan() {
                self.applied[index] = target;
            }
            let identify = block.channels[index].identify;
            let step = f32::from(profile.function.step_size_max).max(1.0);
            let duty = if identify > 0 {
                100.0
            } else if let Some(duty) = command.and_then(|c| c.applied_duty) {
                f32::from(duty)
            } else {
                let from = self.applied[index];
                from + (target - from).clamp(-step, step)
            };
            // A hold takes the curve's place, above the pump's floor, for a lease of ticks.
            let held = self.holds[index].filter(|_| controlling);
            let duty = match held {
                Some((asked, _)) if identify == 0 => f32::from(asked.max(header.configured(Some(channel)).min_duty())),
                _ => duty,
            };
            self.holds[index] = held.and_then(|(asked, left)| (left > 1).then_some((asked, left - 1)));
            // A held fan stops below a duty of its own and starts again ten points higher.
            let stops_below = 18.0 + 2.0 * (index % 3) as f32;
            self.resting[index] = held.is_some() && identify == 0
                && if self.resting[index] { duty < stops_below + 10.0 } else { duty < stops_below };
            self.applied[index] = duty;
            let tach = header.has_speed_signal(Some(channel));
            // Paused, the BIOS drives the header at some speed of its own.
            let noise = if held.is_some() { 8.0 } else { 40.0 };
            let rpm = |duty: f32| (650.0 + duty * 11.0 + self.wobble(index as u64 + 2) * noise).max(0.0) as u16;
            let (duty, manual, rpm) = if controlling {
                (Some(duty), 1, if tach && !self.resting[index] { rpm(duty) } else { 0 })
            } else {
                (None, 0, if tach { rpm(35.0) } else { 0 })
            };
            let identify = identify | if held.is_some() { HELD } else { 0 };
            block.channels[index] = ChannelStatus {
                rpm,
                pwm_raw: duty.map(|duty| (duty * 2.55).round().clamp(0.0, 255.0) as u8).unwrap_or(89),
                manual,
                controlled: 1,
                identify,
                stalled: 0,
                rpm_valid: u8::from(header.has_tach),
                target_duty: target,
                applied_duty: duty.unwrap_or(f32::NAN),
            };
        }
        (block, sensors)
    }
}

impl StatusSource for DemoStatus {
    fn preview(&mut self, config: &Config) {
        self.config.clone_from(config);
        self.preview = Some(fanctl_engine::Engine::with_headers(config, Some(DEMO_BOARD.headers)));
        if let Some(history) = &self.history {
            history.reset(4242, &Names::from_config(config, DEMO_BOARD.headers.iter().map(|h| h.name)));
        }
    }

    fn board_identity(&self) -> BoardIdentity {
        BoardIdentity::from_strings(DEMO_BOARD.manufacturer, DEMO_BOARD.product)
    }

    fn poll(&mut self) -> Option<StatusBlock> {
        let (block, sensors) = self.block();
        if let Some(history) = &self.history {
            history.push((self.tick + self.phase) as u32, self.history_sample(&block, &sensors), None, false);
        }
        Some(block)
    }

    fn turn(&self) -> Result<Option<fanctl_core::hold::Exclusive>, String> {
        Ok(None)
    }

    fn hand_back(&mut self) -> Result<u32, String> {
        self.hand_back.clone()
    }

    fn poll_history(&mut self, pid: Option<u32>, copy: &mut History) -> bool {
        match (pid, &self.history) {
            (Some(pid), Some(history)) => history.read(pid, copy),
            _ => {
                let changed = copy.names().is_some();
                copy.clear();
                changed
            }
        }
    }

    /// Identify needs a valid header and an engine that is controlling.
    fn command(&mut self, command: Command) -> Result<(), String> {
        match command {
            Command::Identify(channel) => {
                let index = usize::from(channel);
                if self.mode == Mode::Controlling && index < DEMO_BOARD.headers.len()
                    && self.identify.iter().all(|&seconds| seconds == 0)
                {
                    self.identify[index] = IDENTIFY_SECONDS;
                    Ok(())
                } else {
                    Err("Identify is unavailable right now".to_string())
                }
            }
            Command::Pause => {
                self.mode = Mode::Paused;
                self.identify = [0; CHANNEL_COUNT];
                self.holds = [None; CHANNEL_COUNT];
                Ok(())
            }
            Command::Resume => {
                self.mode = Mode::Controlling;
                Ok(())
            }
            // As the engine: taken only for a header with a profile while it controls the
            // fans, and never answered. The status shows whether it holds.
            Command::Hold(channel, duty) => {
                let index = usize::from(channel);
                let driven = self.config.channels.iter()
                    .any(|c| usize::from(c.index) == index && self.config.profile_for(c).is_some());
                if index < DEMO_BOARD.headers.len() && (duty.is_none() || (self.mode == Mode::Controlling && driven)) {
                    self.holds[index] = duty.map(|duty| (duty.min(100), HOLD_SECONDS));
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fanctl_core::config::SOURCE_GPU_CORE;
    use crate::logic::channel_of;
    use fanctl_core::status::read_consistent;

    /// A hold replaces the curve for its lease, keeps the pump's floor, stops a fan below
    /// its stopping duty and starts it again ten points higher.
    #[test]
    fn a_hold_runs_a_header_at_its_duty_until_the_lease_ends() {
        let mut demo = DemoStatus::new(Config::example());
        let curve = advance(&mut demo, 3).channels[2];
        assert!(!curve.held() && curve.rpm > 0);
        demo.command(Command::Hold(2, Some(40))).unwrap();
        let block = advance(&mut demo, 2);
        assert!(block.channels[2].held());
        assert_eq!(block.channels[2].applied_duty, 40.0);
        assert!(fanctl_core::hold::applied(&block, 2, 40));
        assert!(!block.channels[3].held());
        // SYS_FAN1 stops below 22% and starts from rest at 32%.
        demo.command(Command::Hold(2, Some(20))).unwrap();
        assert_eq!(advance(&mut demo, 1).channels[2].rpm, 0);
        demo.command(Command::Hold(2, Some(30))).unwrap();
        assert_eq!(advance(&mut demo, 1).channels[2].rpm, 0, "at rest, 30% does not start it");
        demo.command(Command::Hold(2, Some(35))).unwrap();
        assert!(advance(&mut demo, 1).channels[2].rpm > 900);
        // Not renewed, the hold ends with its lease and the curve is back.
        let block = advance(&mut demo, u64::from(HOLD_SECONDS));
        assert!(!block.channels[2].held());
        assert!(block.channels[2].rpm > 0);
        // The pump keeps its floor; a header on BIOS control and a paused engine take none.
        demo.command(Command::Hold(1, Some(10))).unwrap();
        let block = advance(&mut demo, 1);
        assert!(block.channels[1].held());
        assert_eq!(block.channels[1].applied_duty, 50.0);
        demo.command(Command::Hold(1, None)).unwrap();
        assert!(!advance(&mut demo, 1).channels[1].held());
        let bios = Config::example().channels.iter().find(|c| c.profile.is_none()).map(|c| c.index).unwrap();
        demo.command(Command::Hold(bios, Some(40))).unwrap();
        assert!(!advance(&mut demo, 1).channels[usize::from(bios)].held());
        demo.command(Command::Hold(2, Some(40))).unwrap();
        demo.command(Command::Pause).unwrap();
        assert!(!advance(&mut demo, 1).channels[2].held());
        demo.command(Command::Hold(2, Some(40))).unwrap();
        assert!(!advance(&mut demo, 1).channels[2].held());
    }

    fn advance(demo: &mut DemoStatus, ticks: u64) -> StatusBlock {
        let mut block = demo.poll().unwrap();
        for _ in 1..ticks {
            block = demo.poll().unwrap();
        }
        block
    }

    #[test]
    fn demo_history_has_a_full_hour_and_advances_with_live_values() {
        let mut demo = DemoStatus::new(Config::example()).with_history();
        let mut copy = History::default();
        assert!(demo.poll_history(Some(4242), &mut copy));
        assert_eq!(copy.len(), SECONDS);
        assert!(copy.value(1, 145, false).is_nan());
        assert_eq!(copy.names().unwrap().get(RAW_SENSORS + 2), "Case Temp");
        assert_eq!(copy.names().unwrap().get(SENSORS), "CPU fan");
        assert!(copy.value(SENSORS + 3, 0, true).is_nan()); // Front has no tach.
        let status = demo.poll().unwrap();
        assert!(demo.poll_history(Some(status.pid), &mut copy));
        assert_eq!(copy.value(0, 0, false), status.cpu_package);
        assert_eq!(copy.value(SENSORS, 0, true), f32::from(status.channels[0].rpm));
    }

    /// Every tick changes the block (the demo animates), the block stays valid for the reader,
    /// controlled channels carry duties and fans with a speed signal report RPM.
    #[test]
    fn demo_blocks_change_each_tick_and_stay_valid() {
        let config = Config::example();
        let mut demo = DemoStatus::new(config.clone());
        let first = demo.poll().unwrap();
        assert_eq!(first.state(), EngineState::Running);
        assert_eq!(first.pid, 4242);
        assert_eq!(first.sensor_count, 3); // the example config's three custom sensors
        assert!(!first.cpu_package.is_nan() && !first.gpu_core.is_nan());
        std::thread::sleep(std::time::Duration::from_millis(2));
        let second = demo.poll().unwrap();
        assert_eq!(second.tick, first.tick + 1);
        assert!(second.unix_ms >= first.unix_ms);
        for (i, status) in second.channels.iter().enumerate() {
            let channel = channel_of(&config, i);
            let driven = channel.is_some_and(|channel| channel.profile.is_some());
            assert_eq!(status.controlled, u8::from(driven));
            if driven {
                assert!((0.0..=100.0).contains(&status.applied_duty));
                assert_eq!(status.rpm > 0, channel.unwrap().tach, "channel {i}");
            } else {
                assert!(status.applied_duty.is_nan());
            }
        }
        // The sequence-lock reader still accepts the demo block.
        assert!(unsafe { read_consistent(&second) }.is_some());
    }

    /// A sensor that averages over time counts a lost reading as 100 °C once its window has
    /// run out, and the fans that read it follow: the shape of the lost-sensor screen.
    #[test]
    fn a_lost_reading_reaches_the_sensors_that_read_it_and_their_fans() {
        let mut demo = DemoStatus::losing(Config::example(), Some(BuiltIn::Gpu), 4);
        let block = advance(&mut demo, 3);
        assert!(!block.gpu_core.is_nan());
        let block = advance(&mut demo, 1);
        assert!(block.gpu_core.is_nan());
        assert!(!block.cpu_package.is_nan());
        let value = |block: &StatusBlock, name: &str| block.sensors().find(|(n, _)| *n == name).unwrap().1;
        // GPU Avg has a 10 s window: it keeps its real readings for a while, then counts as
        // 100 °C, and the mix that follows it does too.
        assert!(value(&block, "GPU Avg") < 100.0);
        let mut waited = 0;
        let mut block = block;
        while value(&block, "GPU Avg") < FAILSAFE && waited < 20 {
            block = advance(&mut demo, 1);
            waited += 1;
        }
        assert!(waited > 1 && waited <= 10, "waited {waited} ticks");
        assert_eq!(value(&block, "Case Temp"), FAILSAFE);
        assert!(value(&block, "CPU Avg") < 70.0, "CPU Avg reads only the CPU");
        // The three Case fans are on the failsafe: their target is full speed at once, and
        // they ramp there at the profile's step.
        for index in [2usize, 3, 4] {
            assert_eq!(block.channels[index].target_duty, 100.0);
        }
        let block = advance(&mut demo, 14);
        for index in [2usize, 3, 4] {
            assert_eq!(block.channels[index].applied_duty, 100.0);
        }
        assert!(block.channels[0].target_duty < 100.0, "the CPU fan reads the CPU only");
    }

    /// Identify runs one header at full speed for five seconds, and only while the engine
    /// controls the fans.
    #[test]
    fn identify_counts_down_from_five_at_full_speed() {
        let mut demo = DemoStatus::new(Config::example());
        advance(&mut demo, 3);
        assert!(demo.command(Command::Identify(99)).is_err(), "the board has no such header");
        demo.command(Command::Identify(2)).unwrap();
        let block = advance(&mut demo, 1);
        assert_eq!(block.channels[2].identify, IDENTIFY_SECONDS);
        assert_eq!(block.channels[2].applied_duty, 100.0);
        assert!(block.channels[2].rpm > 1500);
        assert_eq!(block.channels[3].identify, 0);
        let block = advance(&mut demo, 2);
        assert_eq!(block.channels[2].identify, IDENTIFY_SECONDS - 2);
        let block = advance(&mut demo, IDENTIFY_SECONDS as u64);
        assert_eq!(block.channels[2].identify, 0);
        assert!(block.channels[2].applied_duty < 100.0);
        demo.command(Command::Identify(5)).unwrap();
        assert_eq!(advance(&mut demo, 1).channels[5].manual, 1);
        assert_eq!(advance(&mut demo, IDENTIFY_SECONDS.into()).channels[5].manual, 0);
        demo.command(Command::Pause).unwrap();
        assert!(demo.command(Command::Identify(2)).is_err(), "paused: the BIOS has the fans");
    }

    /// A pause hands the fans to the BIOS (no applied duty, the daemon's message) and a resume
    /// takes them again.
    #[test]
    fn pause_and_resume_follow_the_engine() {
        let mut demo = DemoStatus::new(Config::example());
        advance(&mut demo, 2);
        demo.command(Command::Pause).unwrap();
        let block = advance(&mut demo, 1);
        assert_eq!(block.state(), EngineState::Paused);
        assert_eq!(block.message(), PAUSED);
        assert!(block.channels[0].applied_duty.is_nan());
        assert_eq!(block.channels[0].manual, 0);
        assert_eq!(block.channels[0].controlled, 1);
        assert!(!block.channels[0].target_duty.is_nan(), "the engine still computes");
        assert!(!block.cpu_package.is_nan(), "and still reads the sensors");
        demo.command(Command::Resume).unwrap();
        let block = advance(&mut demo, 1);
        assert_eq!(block.state(), EngineState::Running);
        assert!(!block.channels[0].applied_duty.is_nan());
    }

    /// A mix that reads a hardware reading directly is on the failsafe the tick it is lost.
    #[test]
    fn a_mix_of_a_lost_hardware_reading_is_the_failsafe_at_once() {
        let mut config = Config::example();
        config.sensors.push(fanctl_core::config::CustomSensor {
            name: "Coldest".into(),
            kind: SensorKind::Mix {
                mix_function: MixFunction::Min,
                sources: vec!["cpu_package".into(), SOURCE_GPU_CORE.into()],
            },
        });
        let mut demo = DemoStatus::losing(config, Some(BuiltIn::Gpu), 2);
        let block = advance(&mut demo, 2);
        let coldest = block.sensors().find(|(name, _)| *name == "Coldest").unwrap().1;
        assert_eq!(coldest, FAILSAFE);
    }
}
