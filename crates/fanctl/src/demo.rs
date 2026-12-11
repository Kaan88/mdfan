//! `fanctl --demo`: an in-process fake status block, changing once a second, so the UI can be
//! seen without the engine. Temperatures drift on slow sines, duties follow the config's
//! curves roughly (a step toward the curve's duty each tick), and the three fans with tachs
//! report speeds. Nothing here touches hardware or the real shared memory.

use std::time::{SystemTime, UNIX_EPOCH};

use fanctl_core::config::{Config, MixFunction, SensorKind, SOURCE_CPU_PACKAGE, SOURCE_GPU_CORE};
use fanctl_core::status::{ChannelStatus, SensorValue, StatusBlock, NAME_LEN, write_padded};
use fanctl_core::config::CHANNEL_COUNT;

use crate::logic::duty_at;
use crate::shm::StatusSource;

/// The fake engine. Each `poll` is one tick later.
pub struct DemoStatus {
    tick: u64,
    /// The config the fake engine "loaded" (the one the UI started with).
    config: Config,
    /// Each channel's applied duty, moved toward its curve's target a step per tick.
    applied: [f32; CHANNEL_COUNT],
}

impl DemoStatus {
    pub fn new(config: Config) -> Self {
        DemoStatus { tick: 0, config, applied: [f32::NAN; CHANNEL_COUNT] }
    }

    /// The wall clock of this tick.
    fn unix_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64)
    }

    /// A package temperature drifting 38..64 °C with a little noise on top.
    fn cpu(&self) -> f32 {
        51.0 + 13.0 * (self.tick as f32 / 25.0).sin() + self.wobble(0)
    }

    /// A core temperature drifting 40..72 °C, on its own slower sine.
    fn gpu(&self) -> f32 {
        56.0 + 16.0 * (self.tick as f32 / 34.0 + 1.7).sin() + self.wobble(1)
    }

    /// A different small noise per channel, so the rows do not move in lockstep.
    fn wobble(&self, salt: u64) -> f32 {
        ((self.tick.wrapping_mul(2654435761).wrapping_add(salt) % 17) as f32 / 17.0) - 0.5
    }

    /// The custom sensors of the config, computed the way the engine would (roughly: a time
    /// average trails its source a little, an EMA trails less, a mix combines its sources).
    fn sensors(&self, cpu: f32, gpu: f32) -> Vec<(String, f32)> {
        let mut values: Vec<(String, f32)> = vec![];
        let source_value = |name: &str, values: &[(String, f32)], cpu, gpu| -> f32 {
            match name {
                SOURCE_CPU_PACKAGE => cpu,
                SOURCE_GPU_CORE => gpu,
                _ => values
                    .iter()
                    .find(|(n, _)| n == name)
                    .map_or(f32::NAN, |(_, v)| *v),
            }
        };
        for sensor in &self.config.sensors {
            let lag = |v: f32, amount: f32| v - amount + 0.6 * (self.tick as f32 / 9.0 + lag_salt(&sensor.name)).sin();
            let value = match &sensor.kind {
                SensorKind::TimeAverage { source, .. } => {
                    lag(source_value(source, &values, cpu, gpu), 1.6)
                }
                SensorKind::ExponentialMovingAvg { source, .. } => {
                    lag(source_value(source, &values, cpu, gpu), 0.7)
                }
                SensorKind::Mix { mix_function, sources } => {
                    let picked: Vec<f32> = sources
                        .iter()
                        .map(|s| source_value(s, &values, cpu, gpu))
                        .collect();
                    if picked.iter().any(|v| v.is_nan()) {
                        f32::NAN
                    } else {
                        match mix_function {
                            MixFunction::Min => picked.iter().copied().fold(f32::INFINITY, f32::min),
                            MixFunction::Max => picked.iter().copied().fold(f32::NEG_INFINITY, f32::max),
                            MixFunction::Delta => {
                                picked.iter().copied().fold(f32::NEG_INFINITY, f32::max)
                                    - picked.iter().copied().fold(f32::INFINITY, f32::min)
                            }
                            MixFunction::Avg => picked.iter().sum::<f32>() / picked.len() as f32,
                            MixFunction::Sum => picked.iter().sum(),
                        }
                    }
                }
            };
            values.push((sensor.name.clone(), value));
        }
        values
    }

    fn block(&mut self) -> StatusBlock {
        self.tick += 1;
        let cpu = self.cpu();
        let gpu = self.gpu();
        let sensors = self.sensors(cpu, gpu);
        let now = Self::unix_ms();
        let mut block = StatusBlock {
            magic: fanctl_core::status::MAGIC,
            version: fanctl_core::status::VERSION,
            seq: (self.tick * 2) as u32,
            state: fanctl_core::status::EngineState::Running as u32,
            pid: 4242,
            sensor_count: sensors.len().min(fanctl_core::status::MAX_SENSORS) as u32,
            tick: self.tick,
            unix_ms: now,
            config_mtime: 0,
            cpu_package: cpu,
            gpu_core: gpu,
            sensors: [SensorValue { name: [0; NAME_LEN], value: f32::NAN }; fanctl_core::status::MAX_SENSORS],
            channels: [ChannelStatus {
                rpm: 0,
                pwm_raw: 0,
                manual: 0,
                controlled: 0,
                identify: 0, _pad: [0; 2],
                target_duty: f32::NAN,
                applied_duty: f32::NAN,
            }; CHANNEL_COUNT],
            message: [0; fanctl_core::status::TEXT_LEN],
        };
        for (i, (name, value)) in sensors.iter().enumerate().take(fanctl_core::status::MAX_SENSORS) {
            let mut padded = [0u8; NAME_LEN];
            write_padded(&mut padded, name);
            block.sensors[i] = SensorValue { name: padded, value: *value };
        }
        for channel in &self.config.channels {
            let index = channel.index as usize;
            if index >= CHANNEL_COUNT {
                continue;
            }
            let Some(profile_name) = &channel.profile else {
                // BIOS: the engine reports the register it last saw; keep 0.
                continue;
            };
            let Some(profile) = self.config.profiles.iter().find(|p| &p.name == profile_name) else {
                continue;
            };
            let sensor_temp = match profile.sensor.as_str() {
                SOURCE_CPU_PACKAGE => cpu,
                SOURCE_GPU_CORE => gpu,
                name => sensors
                    .iter()
                    .find(|(n, _)| n == name)
                    .map_or(f32::NAN, |(_, v)| *v),
            };
            let target = duty_at(&profile.speed_profile, sensor_temp);
            let floor = f32::from(channel.min_duty);
            let target = target.max(floor).clamp(0.0, 100.0);
            let step = f32::from(profile.function.step_size_max).max(1.0);
            let applied = match self.applied[index] {
                v if v.is_nan() => target,
                v => {
                    let towards = target - v;
                    let limited = towards.clamp(-step, step);
                    // "roughly": a fixed fraction of what is left, at most the step size
                    if towards.abs() <= step { target } else { v + limited * 0.6 }
                }
            };
            self.applied[index] = applied;
            let floor_applied = applied.max(floor).clamp(0.0, 100.0);
            block.channels[index] = ChannelStatus {
                rpm: if index < 3 {
                    (650.0 + floor_applied * 11.0 + self.wobble(index as u64 + 2) * 40.0).max(0.0) as u16
                } else {
                    0
                },
                pwm_raw: (floor_applied * 2.55).round().clamp(0.0, 255.0) as u8,
                manual: 1,
                controlled: 1,
                identify: 0, _pad: [0; 2],
                target_duty: target,
                applied_duty: floor_applied,
            };
        }
        block
    }
}

fn lag_salt(name: &str) -> f32 {
    name.len() as f32 * 0.7
}

impl StatusSource for DemoStatus {
    fn poll(&mut self) -> Option<StatusBlock> {
        Some(self.block())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every tick changes the block (the demo animates), the block stays valid for the reader,
    /// controlled channels carry duties and the three tach'd fans report speeds.
    #[test]
    fn demo_blocks_change_each_tick_and_stay_valid() {
        let mut demo = DemoStatus::new(Config::balanced());
        let first = demo.poll().unwrap();
        assert_eq!(first.state(), fanctl_core::status::EngineState::Running);
        assert_eq!(first.pid, 4242);
        assert_eq!(first.sensor_count, 4); // the balanced config's four custom sensors
        std::thread::sleep(std::time::Duration::from_millis(2));
        let second = demo.poll().unwrap();
        assert_eq!(second.tick, first.tick + 1);
        assert!(second.unix_ms >= first.unix_ms);
        // Channels 0, 1, 2 are controlled fans with tachs; 4 and 7 are BIOS.
        for (i, c) in second.channels.iter().enumerate() {
            let profiled = Config::balanced().channels.iter().any(|ch| ch.index as usize == i && ch.profile.is_some());
            assert_eq!(c.controlled, u8::from(profiled));
            if profiled {
                assert!(!c.applied_duty.is_nan());
                assert!(c.applied_duty >= 0.0 && c.applied_duty <= 100.0);
                if i < 3 {
                    assert!(c.rpm > 0);
                } else {
                    assert_eq!(c.rpm, 0);
                }
            }
        }
        // A read through the core's sequence lock sees a consistent block.
        let read = unsafe { fanctl_core::status::read_consistent(&second) };
        assert!(read.is_some());
    }
}
