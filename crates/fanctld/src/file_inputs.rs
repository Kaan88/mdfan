//! Read numbered temperature feeds away from the control and configuration threads.
//! Only the limited desktop account opens paths; stale snapshots fail closed.
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use fanctl_core::config::{Config, SensorKind};
use fanctl_core::configurations::Configurations;

type Samples = [Option<(Instant, f32)>; 16];
const TTL: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct FileInputs {
    requested: AtomicU16,
    samples: Mutex<Samples>,
}

impl FileInputs {
    pub fn start() -> Arc<Self> {
        let state = Arc::new(Self::default());
        let worker = Arc::downgrade(&state);
        std::thread::spawn(move || {
            let mut paths = None;
            while let Some(state) = worker.upgrade() {
                let mask = state.requested.load(Ordering::Acquire);
                if mask != 0 {
                    if paths.is_none()
                        && crate::user_io::restrict_thread().is_ok()
                        && let Ok(store) = Configurations::for_user()
                    {
                        let root = store.root().join("sensors");
                        paths = Some(std::array::from_fn::<_, 16, _>(|i| root.join(format!("{}.txt", i + 1))));
                    }
                    if let Some(paths) = &paths {
                        let mut samples = [None; 16];
                        for (i, path) in paths.iter().enumerate() {
                            if mask & (1 << i) != 0 {
                                samples[i] = read_sample(path);
                            }
                        }
                        if let Ok(mut slot) = state.samples.lock() {
                            *slot = samples;
                        }
                    }
                }
                drop(state);
                std::thread::sleep(Duration::from_millis(500));
            }
        });
        state
    }

    pub fn configure(&self, config: &Config) {
        let mut mask = 0;
        for sensor in &config.sensors {
            if let SensorKind::File { slot: slot @ 1..=16 } = sensor.kind {
                mask |= 1 << (slot - 1);
            }
        }
        self.requested.store(mask, Ordering::Release);
    }

    pub fn snapshot(&self, now: Instant) -> [Option<f32>; 16] {
        if self.requested.load(Ordering::Acquire) == 0 {
            return [None; 16];
        }
        let Ok(samples) = self.samples.try_lock() else {
            return [None; 16];
        };
        samples.map(|sample| {
            sample
                .filter(|(at, _)| now.saturating_duration_since(*at) <= TTL)
                .map(|(_, v)| v)
        })
    }
}

fn read_sample(path: &Path) -> Option<(Instant, f32)> {
    let mut file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || !(1..=64).contains(&meta.len()) {
        return None;
    }
    let mut buf = [0; 65];
    let mut bytes = 0;
    loop {
        let n = file.read(&mut buf[bytes..]).ok()?;
        if n == 0 {
            break;
        }
        bytes += n;
        if bytes > 64 {
            return None;
        }
    }
    if bytes as u64 != meta.len() {
        return None;
    }
    let value: f32 = std::str::from_utf8(&buf[..bytes]).ok()?.trim().parse().ok()?;
    let age = SystemTime::now().duration_since(meta.modified().ok()?).ok()?;
    if age > TTL || !(0.0..=150.0).contains(&value) {
        return None;
    }
    Some((Instant::now().checked_sub(age)?, value))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepts_one_fresh_number_and_expires_even_when_reader_stalls() {
        let path = std::env::temp_dir().join(format!(
            "mdfan-input-{}-{}.txt",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        File::create_new(&path).unwrap();
        for invalid in ["", "NaN", "32 33", "-1", "151", &"0".repeat(65)] {
            std::fs::write(&path, invalid).unwrap();
            assert!(read_sample(&path).is_none());
        }
        std::fs::write(&path, "42.5\r\n").unwrap();
        let inputs = FileInputs::default();
        inputs.requested.store(1, Ordering::Release);
        inputs.samples.lock().unwrap()[0] = read_sample(&path);
        let now = Instant::now();
        assert_eq!(inputs.snapshot(now)[0], Some(42.5));
        assert_eq!(inputs.snapshot(now + TTL + Duration::from_secs(1))[0], None);
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(SystemTime::now() - TTL - Duration::from_secs(3))
            .unwrap();
        assert!(read_sample(&path).is_none());
        std::fs::remove_file(path).unwrap();
    }
}
