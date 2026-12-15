//! Optional NVIDIA control via NVML device 0. Driver policy, never a forced
//! zero, implements Fan Stop. See NVIDIA NVML Device Commands, SetFanSpeed_v2
//! and SetDefaultFanSpeed_v2. No fan writes for a temperature-only profile.
use crate::gpu_temp::GpuTemp;
use nvml_wrapper::{Device, enums::device::FanControlPolicy};

trait DeviceFans {
    fn limits(&self) -> Result<(u32, u32, u32), String>;
    fn manual(&self, i: u32) -> Result<bool, String>;
    fn speed(&mut self, i: u32, value: u32) -> Result<(), String>;
    fn automatic(&mut self, i: u32) -> Result<(), String>;
}

impl DeviceFans for Device<'_> {
    fn limits(&self) -> Result<(u32, u32, u32), String> {
        let count = self.num_fans().map_err(|e| e.to_string())?;
        let (min, max) = self.min_max_fan_speed().map_err(|e| e.to_string())?;
        Ok((count, min, max))
    }
    fn manual(&self, i: u32) -> Result<bool, String> {
        self.fan_control_policy(i)
            .map(|p| p == FanControlPolicy::Manual)
            .map_err(|e| e.to_string())
    }
    fn speed(&mut self, i: u32, value: u32) -> Result<(), String> {
        self.set_fan_speed(i, value).map_err(|e| e.to_string())
    }
    fn automatic(&mut self, i: u32) -> Result<(), String> {
        self.set_default_fan_speed(i).map_err(|e| e.to_string())
    }
}

#[derive(Default)]
pub struct Fans {
    owned: u32,
    last: Option<u32>,
    uuid: Option<String>,
}

impl Fans {
    pub fn apply(&mut self, gpu: &GpuTemp, duty: Option<u8>) -> Result<(), String> {
        if self.owned == 0 && duty.is_none() {
            return Ok(());
        }
        let lib = gpu.nvml.as_ref().ok_or("NVML unavailable")?;
        let mut dev = match &self.uuid {
            Some(id) => lib.device_by_uuid(id.as_str()),
            None => lib.device_by_index(0),
        }
        .map_err(|e| e.to_string())?;
        if self.uuid.is_none() {
            self.uuid = Some(dev.uuid().map_err(|e| e.to_string())?);
        }
        // The temperature source follows index zero. Never feed a different
        // card's temperature to a previously acquired UUID after a driver reset.
        if duty.is_some() && dev.index().ok() != Some(0) {
            self.restore(&mut dev)?;
            self.uuid = None;
            return Err("NVML device order changed".into());
        }
        let result = self.update(&mut dev, duty);
        if self.owned == 0 {
            self.uuid = None;
        }
        result
    }

    fn update(&mut self, dev: &mut impl DeviceFans, duty: Option<u8>) -> Result<(), String> {
        let Some(duty) = duty.filter(|d| *d > 0) else {
            return self.restore(dev);
        };
        let result = (|| {
            let (count, min, max) = dev.limits()?;
            if !(1..=16).contains(&count) || min > max || max == 0 || max > 100 {
                return Err("invalid NVML fan count or duty range".into());
            }
            let all = (1 << count) - 1;
            if self.owned != 0 && self.owned != all {
                return Err("fan set changed or restoration pending".into());
            }
            // Check every policy before taking any fan. Refuse an existing override.
            for i in 0..count {
                if dev.manual(i)? != (self.owned & (1 << i) != 0) {
                    return Err("unexpected NVIDIA fan control policy".into());
                }
            }
            // Check that this driver exposes a working hand-back operation
            // before the first manual request. Every policy was automatic above.
            if self.owned == 0 {
                for i in 0..count {
                    dev.automatic(i)?;
                }
            }
            let value = u32::from(duty).clamp(min, max);
            if self.last == Some(value) {
                return Ok(());
            }
            for i in 0..count {
                self.owned |= 1 << i;
                dev.speed(i, value)?;
                if !dev.manual(i)? {
                    return Err("manual NVIDIA policy unconfirmed".into());
                }
            }
            self.last = Some(value);
            Ok(())
        })();
        if let Err(error) = result {
            if let Err(restore) = self.restore(dev) {
                return Err(format!("{error}; reverting NVIDIA fans failed: {restore}"));
            }
            return Err(error);
        }
        Ok(())
    }

    fn restore(&mut self, dev: &mut impl DeviceFans) -> Result<(), String> {
        self.last = None;
        let mut pending = self.owned;
        let mut failed = None;
        while pending != 0 {
            let i = pending.trailing_zeros();
            pending &= !(1 << i);
            match dev.automatic(i).and_then(|()| dev.manual(i)) {
                Ok(false) => self.owned &= !(1 << i),
                Ok(true) => failed = Some(format!("fan {i} still manual")),
                Err(e) => failed = Some(e),
            }
        }
        failed.map_or(Ok(()), Err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[derive(Default)]
    struct Fake {
        speeds: [Option<u32>; 2],
        fail: bool,
        stuck: bool,
        writes: usize,
    }
    impl DeviceFans for Fake {
        fn limits(&self) -> Result<(u32, u32, u32), String> {
            Ok((2, 30, 95))
        }
        fn manual(&self, i: u32) -> Result<bool, String> {
            Ok(self.speeds[i as usize].is_some())
        }
        fn speed(&mut self, i: u32, v: u32) -> Result<(), String> {
            self.writes += 1;
            self.speeds[i as usize] = Some(v);
            if i == 1 && self.fail {
                return Err("lost".into());
            }
            Ok(())
        }
        fn automatic(&mut self, i: u32) -> Result<(), String> {
            if i != 0 || !self.stuck {
                self.speeds[i as usize] = None;
            }
            Ok(())
        }
    }
    #[test]
    fn respects_range_and_existing_policy() {
        let mut f = Fans::default();
        let mut d = Fake::default();
        d.speeds[1] = Some(60);
        assert!(f.update(&mut d, Some(10)).is_err());
        assert_eq!(d.writes, 0);
        assert_eq!(d.speeds[1], Some(60));
        d.speeds[1] = None;
        for _ in 0..2 {
            f.update(&mut d, Some(10)).unwrap();
        }
        assert_eq!(d.speeds, [Some(30); 2]);
        assert_eq!(d.writes, 2);
        f.update(&mut d, Some(100)).unwrap();
        assert_eq!(d.speeds, [Some(95); 2]);
        f.update(&mut d, Some(0)).unwrap();
        assert_eq!(d.speeds, [None; 2]);
    }
    #[test]
    fn partial_failure_retries_unconfirmed_fans() {
        let mut f = Fans::default();
        let mut d = Fake {
            fail: true,
            stuck: true,
            ..Fake::default()
        };
        assert!(f.update(&mut d, Some(70)).is_err());
        assert_eq!(f.owned, 1);
        assert_eq!(d.speeds, [Some(70), None]);
        d.stuck = false;
        f.update(&mut d, None).unwrap();
        assert_eq!(f.owned, 0);
        assert_eq!(d.speeds, [None; 2]);
    }
}
