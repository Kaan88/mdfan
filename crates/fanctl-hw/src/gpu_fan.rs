//! Optional NVIDIA control via NVML device 0. Driver policy, never a forced
//! zero, implements Fan Stop. See NVIDIA NVML Device Commands, SetFanSpeed_v2
//! and SetDefaultFanSpeed_v2. No fan writes for a temperature-only profile.
use crate::gpu_temp::GpuTemp;
use nvml_wrapper::{Device, enums::device::FanControlPolicy};

mod journal;

trait DeviceFans {
    fn record(&mut self, mask: u32) -> Result<(), String>;
    fn limits(&self) -> Result<(u32, u32, u32), String>;
    fn manual(&self, i: u32) -> Result<bool, String>;
    fn speed(&mut self, i: u32, value: u32) -> Result<(), String>;
    fn automatic(&mut self, i: u32) -> Result<(), String>;
}

impl DeviceFans for Device<'_> {
    fn record(&mut self, mask: u32) -> Result<(), String> {
        journal::store(&self.uuid().map_err(|e| e.to_string())?, mask)
    }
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
    /// Inspect the same-boot obligation without loading NVML in the engine.
    pub fn pending() -> Result<bool, String> {
        journal::load().map(|entry| entry.is_some())
    }

    /// Recover only the recorded physical card, even if the profile is now disabled.
    pub fn recover(
        gpu: &GpuTemp,
        clear_to_restore: impl FnOnce() -> bool,
    ) -> Result<Option<u32>, String> {
        let Some((id, mask)) = journal::load()? else {
            return Ok(None);
        };
        if !clear_to_restore() {
            return Err("NVIDIA recovery deferred: cannot exclude Fan Control".into());
        }
        let lib = gpu
            .nvml
            .as_ref()
            .ok_or("NVIDIA recovery waiting for NVML")?;
        let mut dev = lib.device_by_uuid(id.as_str()).map_err(|e| e.to_string())?;
        let actual = dev.uuid().map_err(|e| e.to_string())?;
        let count = dev.num_fans().map_err(|e| e.to_string())?;
        Self::recover_device(&mut dev, &id, &actual, count, mask)?;
        Ok(Some(mask))
    }

    fn recover_device(
        dev: &mut impl DeviceFans,
        id: &str,
        actual: &str,
        count: u32,
        mask: u32,
    ) -> Result<(), String> {
        if id != actual || !(1..=16).contains(&count) || mask == 0 || mask >> count != 0 {
            return Err("NVIDIA recovery device or fan set mismatch".into());
        }
        let mut previous = Self {
            owned: mask,
            ..Self::default()
        };
        previous.restore(dev)
    }

    pub fn owned_mask(&self) -> u32 {
        self.owned
    }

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
                let next = self.owned | (1 << i);
                if next != self.owned {
                    dev.record(next)?;
                    self.owned = next;
                }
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
                Ok(false) => {
                    let next = self.owned & !(1 << i);
                    match dev.record(next) {
                        Ok(()) => self.owned = next,
                        Err(e) => failed = Some(e),
                    }
                }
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
        pending: u32,
        fail_record: bool,
    }
    impl DeviceFans for Fake {
        fn record(&mut self, mask: u32) -> Result<(), String> {
            if self.fail_record {
                return Err("record unavailable".into());
            }
            self.pending = mask;
            Ok(())
        }
        fn limits(&self) -> Result<(u32, u32, u32), String> {
            Ok((2, 30, 95))
        }
        fn manual(&self, i: u32) -> Result<bool, String> {
            Ok(self.speeds[i as usize].is_some())
        }
        fn speed(&mut self, i: u32, v: u32) -> Result<(), String> {
            assert_ne!(
                self.pending & (1 << i),
                0,
                "record before every manual write"
            );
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
    fn restart_restores_only_recorded_fans_on_the_right_card() {
        let mut d = Fake {
            speeds: [Some(60), Some(70)],
            pending: 1,
            ..Fake::default()
        };
        assert!(Fans::recover_device(&mut d, "a", "b", 2, 1).is_err());
        assert!(Fans::recover_device(&mut d, "a", "a", 1, 2).is_err());
        assert_eq!(d.speeds, [Some(60), Some(70)]);
        d.stuck = true;
        assert!(Fans::recover_device(&mut d, "a", "a", 2, 1).is_err());
        assert_eq!(d.pending, 1);
        d.stuck = false;
        Fans::recover_device(&mut d, "a", "a", 2, 1).unwrap();
        assert_eq!(d.speeds, [None, Some(70)]);
        assert_eq!(d.pending, 0);
    }

    #[test]
    fn record_failure_prevents_takeover_and_keeps_restore_pending() {
        let mut d = Fake {
            fail_record: true,
            ..Fake::default()
        };
        let mut f = Fans::default();
        assert!(f.update(&mut d, Some(50)).is_err());
        assert_eq!(d.writes, 0);
        d.fail_record = false;
        f.update(&mut d, Some(50)).unwrap();
        assert_eq!(d.pending, 3);
        d.fail_record = true;
        assert!(f.update(&mut d, None).is_err());
        assert_eq!((d.pending, f.owned), (3, 3));
        d.fail_record = false;
        f.update(&mut d, None).unwrap();
        assert_eq!((d.pending, f.owned), (0, 0));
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
