//! The engine's one-second history, shared through a separate read-only view in the window.
//! All shared words are atomic, including the payload. A single writer brackets changes with a
//! sequence counter; a reader stages changed rows and commits them only under a stable counter.

use std::sync::atomic::{AtomicU32, Ordering, fence};

use crate::config::Config;
use crate::status::{str_from_padded, write_padded};

pub const SHM_NAME: &str = "Local\\mdfan-history-v1";
pub const MAGIC: u32 = 0x4846_444d; // "MDFH" in little endian.
pub const VERSION: u32 = 1;
pub const SECONDS: usize = 3600;
pub const SENSORS: usize = 32;
pub const FANS: usize = 16;
pub const RAW_SENSORS: usize = 2;
pub const SERIES: usize = SENSORS + FANS;
const WORDS: usize = SENSORS + FANS * 2;
const NAME_BYTES: usize = 32;
const NAME_WORDS: usize = NAME_BYTES / 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Names {
    slots: [[u8; NAME_BYTES]; SERIES],
}

impl Names {
    pub fn from_config(
        config: &Config,
        headers: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> Self {
        let sensors = ["CPU package", "GPU core"]
            .into_iter()
            .chain(config.sensors.iter().map(|sensor| sensor.name.as_str()));
        let fans = headers.into_iter().enumerate().map(|(index, header)| {
            config
                .channels
                .iter()
                .find(|channel| usize::from(channel.index) == index)
                .map_or_else(
                    || header.as_ref().to_owned(),
                    |channel| channel.name.clone(),
                )
        });
        Self::new(sensors, fans)
    }

    pub fn new(
        sensors: impl IntoIterator<Item = impl AsRef<str>>,
        fans: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> Self {
        let mut names = Self {
            slots: [[0; NAME_BYTES]; SERIES],
        };
        for (slot, name) in names.slots[..SENSORS].iter_mut().zip(sensors) {
            write_padded(slot, name.as_ref());
        }
        for (slot, name) in names.slots[SENSORS..].iter_mut().zip(fans) {
            write_padded(slot, name.as_ref());
        }
        names
    }

    pub fn get(&self, series: usize) -> &str {
        self.slots
            .get(series)
            .map_or("", |name| str_from_padded(name))
    }
}

#[derive(Clone, Copy)]
pub struct Sample([f32; WORDS]);

impl Sample {
    pub const MISSING: Self = Self([f32::NAN; WORDS]);

    pub fn set_sensor(&mut self, index: usize, temperature: Option<f32>) {
        self.0[index] = finite(temperature);
    }

    pub fn set_fan(&mut self, index: usize, duty: Option<f32>, rpm: Option<f32>) {
        self.0[SENSORS + index] = finite(duty);
        self.0[SERIES + index] = finite(rpm);
    }
}

fn finite(value: Option<f32>) -> f32 {
    value.filter(|value| value.is_finite()).unwrap_or(f32::NAN)
}

/// No padding, heap pointers or process-local state. The OS initially zeroes the mapping.
/// Indices 0..32 are sensors. Fan duty and tachometer each have another 16 indices.
#[repr(C)]
pub struct HistoryBlock {
    seq: AtomicU32,
    magic: AtomicU32,
    version: AtomicU32,
    pid: AtomicU32,
    generation: AtomicU32,
    next: AtomicU32,
    count: AtomicU32,
    second: AtomicU32,
    custom_valid: AtomicU32,
    names: [[AtomicU32; NAME_WORDS]; SERIES],
    samples: [[AtomicU32; WORDS]; SECONDS],
}

#[derive(Clone, Copy, Default)]
struct Cursor {
    generation: u32,
    next: usize,
    count: usize,
    second: u32,
    custom_valid: usize,
}

impl HistoryBlock {
    /// Starts a fresh ring, including when a window still holds the previous instance's mapping.
    /// A single publisher must own calls to reset and push for the lifetime of the section.
    pub fn reset(&self, pid: u32, names: &Names) {
        let seq = self.begin();
        self.magic.store(MAGIC, Ordering::Relaxed);
        self.version.store(VERSION, Ordering::Relaxed);
        self.pid.store(pid, Ordering::Relaxed);
        self.generation.fetch_add(1, Ordering::Relaxed);
        self.next.store(0, Ordering::Relaxed);
        self.count.store(0, Ordering::Relaxed);
        self.custom_valid.store(0, Ordering::Relaxed);
        self.store_names(names);
        self.end(seq);
    }

    /// Publishes a sample at a monotonic second since startup. A skipped second gets a gap.
    /// A changed custom sensor definition invalidates previous derived samples at those indices,
    /// while raw temperatures and physical fan readings retain their history.
    /// If this second already has a sample, a configuration change can still publish its
    /// names and invalidate derived values until the next sample.
    pub fn push(&self, second: u32, sample: Sample, names: Option<&Names>, custom_changed: bool) {
        let old = self.cursor();
        let elapsed = second.wrapping_sub(old.second) as usize;
        if old.count != 0 && elapsed == 0 {
            if let Some(names) = names {
                let seq = self.begin();
                self.store_names(names);
                if custom_changed {
                    self.custom_valid.store(0, Ordering::Relaxed);
                }
                self.end(seq);
            }
            return;
        }
        let seq = self.begin();
        if let Some(names) = names {
            self.store_names(names);
        }
        let (next, count) = if old.count == 0 || elapsed >= SECONDS {
            (0, 1)
        } else {
            for offset in 0..elapsed - 1 {
                self.store_sample((old.next + offset) % SECONDS, Sample::MISSING);
            }
            (
                (old.next + elapsed - 1) % SECONDS,
                (old.count + elapsed).min(SECONDS),
            )
        };
        self.store_sample(next, sample);
        self.next
            .store(((next + 1) % SECONDS) as u32, Ordering::Relaxed);
        self.count.store(count as u32, Ordering::Relaxed);
        let valid = if custom_changed {
            1
        } else {
            (old.custom_valid + elapsed).clamp(1, count)
        };
        self.custom_valid.store(valid as u32, Ordering::Relaxed);
        self.second.store(second, Ordering::Relaxed);
        self.end(seq);
    }

    /// Copies the ring on first use and only copies new rows on subsequent calls. If the writer
    /// stays busy, the previous snapshot is kept. The return value reports a changed snapshot.
    pub fn read(&self, pid: u32, history: &mut History) -> bool {
        for _ in 0..3 {
            // Relaxed plus a fence: the window reads a read-only view (see status::read_consistent).
            let before = self.seq.load(Ordering::Relaxed);
            fence(Ordering::Acquire);
            if before & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }
            if history.seq == Some(before) {
                break;
            }
            let cursor = self.cursor();
            if self.magic.load(Ordering::Relaxed) != MAGIC
                || self.version.load(Ordering::Relaxed) != VERSION
                || self.pid.load(Ordering::Relaxed) != pid
                || cursor.next >= SECONDS
                || cursor.count > SECONDS
            {
                break;
            }

            let elapsed = cursor.second.wrapping_sub(history.cursor.second) as usize;
            let copy = if history.seq.is_some()
                && cursor.generation == history.cursor.generation
                && history.cursor.count > 0
            {
                elapsed.min(cursor.count)
            } else {
                cursor.count
            };
            let start = (cursor.next + SECONDS - copy) % SECONDS;
            let names = self.load_names();
            history.staging.clear();
            for i in 0..copy {
                let row = &self.samples[(start + i) % SECONDS];
                history.staging.push(Sample(
                    row.each_ref()
                        .map(|word| f32::from_bits(word.load(Ordering::Relaxed))),
                ));
            }
            fence(Ordering::Acquire);
            if self.seq.load(Ordering::Relaxed) == before {
                history.samples.resize(SECONDS, Sample::MISSING);
                let first = copy.min(SECONDS - start);
                history.samples[start..start + first].copy_from_slice(&history.staging[..first]);
                history.samples[..copy - first].copy_from_slice(&history.staging[first..]);
                if history.staging.capacity() > 16 {
                    history.staging = Vec::new();
                }
                history.cursor = cursor;
                history.names = Some(names);
                history.seq = Some(before);
                return true;
            }
        }
        false
    }

    fn cursor(&self) -> Cursor {
        Cursor {
            generation: self.generation.load(Ordering::Relaxed),
            next: self.next.load(Ordering::Relaxed) as usize,
            count: self.count.load(Ordering::Relaxed) as usize,
            second: self.second.load(Ordering::Relaxed),
            custom_valid: self.custom_valid.load(Ordering::Relaxed) as usize,
        }
    }

    fn begin(&self) -> u32 {
        // Starting even and ending even also works after wrapping the u32 counter.
        let seq = self.seq.load(Ordering::Relaxed).wrapping_add(1) | 1;
        self.seq.store(seq, Ordering::Relaxed);
        fence(Ordering::Release);
        seq
    }

    fn end(&self, seq: u32) {
        self.seq.store(seq.wrapping_add(1), Ordering::Release);
    }

    fn store_sample(&self, index: usize, sample: Sample) {
        for (word, value) in self.samples[index].iter().zip(sample.0) {
            word.store(value.to_bits(), Ordering::Relaxed);
        }
    }

    fn store_names(&self, names: &Names) {
        for (slot, name) in self.names.iter().zip(&names.slots) {
            for (word, bytes) in slot.iter().zip(name.as_chunks::<4>().0) {
                word.store(u32::from_le_bytes(*bytes), Ordering::Relaxed);
            }
        }
    }

    fn load_names(&self) -> Names {
        let mut names = Names {
            slots: [[0; NAME_BYTES]; SERIES],
        };
        for (name, slot) in names.slots.iter_mut().zip(&self.names) {
            for (bytes, word) in name.as_chunks_mut::<4>().0.iter_mut().zip(slot) {
                *bytes = word.load(Ordering::Relaxed).to_le_bytes();
            }
        }
        names
    }

    /// Heap-backed section for the demo and tests.
    pub fn boxed() -> Box<Self> {
        // SAFETY: the layout is entirely AtomicU32 words, for which zero is valid.
        unsafe { Box::<Self>::new_zeroed().assume_init() }
    }
}

/// The window's consistent, incrementally updated copy. Ages are seconds before the latest row.
#[derive(Default)]
pub struct History {
    seq: Option<u32>,
    cursor: Cursor,
    names: Option<Names>,
    samples: Vec<Sample>,
    staging: Vec<Sample>,
}

impl History {
    /// Session and latest second for distinguishing a single advance from a reset or backfill.
    pub fn position(&self) -> Option<(u32, u32)> {
        (!self.is_empty()).then_some((self.cursor.generation, self.cursor.second))
    }

    pub fn names(&self) -> Option<&Names> {
        self.names.as_ref()
    }

    pub fn len(&self) -> usize {
        self.cursor.count
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn value(&self, series: usize, age: usize, rpm: bool) -> f32 {
        if age >= self.len() || series >= SERIES {
            return f32::NAN;
        }
        if (RAW_SENSORS..SENSORS).contains(&series) && age >= self.cursor.custom_valid {
            return f32::NAN;
        }
        let index = (self.cursor.next + SECONDS - 1 - age) % SECONDS;
        let word = if rpm && series >= SENSORS {
            series + FANS
        } else {
            series
        };
        self.samples[index].0[word]
    }

    pub fn clear(&mut self) {
        self.seq = None;
        self.cursor = Cursor::default();
        self.names = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_is_stable_and_names_keep_their_indices() {
        assert_eq!(size_of::<HistoryBlock>(), 36 + 48 * 32 + 3600 * 64 * 4);
        assert_eq!(align_of::<HistoryBlock>(), 4);
        let block = HistoryBlock::boxed();
        let names = Names::new(
            (0..SENSORS).map(|i| format!("Sensor {i}")),
            (0..FANS).map(|i| format!("Fan {i}")),
        );
        block.reset(42, &names);
        let mut copy = History::default();
        assert!(!block.read(41, &mut copy));
        assert!(block.read(42, &mut copy));
        assert_eq!(copy.names().unwrap(), &names);
        assert!(copy.is_empty());
        assert!(!block.read(42, &mut copy));
    }

    #[test]
    fn wrap_and_missed_seconds_keep_a_full_chronological_hour() {
        let block = HistoryBlock::boxed();
        block.reset(1, &Names::new(["Sensor"], ["Fan"]));
        let mut copy = History::default();
        for second in 0..=3603 {
            if second == 3601 {
                continue;
            }
            let mut sample = Sample::MISSING;
            sample.set_sensor(0, Some(second as f32));
            sample.set_fan(0, Some(40.0), Some(1200.0));
            block.push(second, sample, None, false);
            if second == 3600 {
                assert!(block.read(1, &mut copy));
            }
        }
        assert!(block.read(1, &mut copy));
        assert_eq!(copy.len(), 3600);
        assert_eq!(copy.value(0, 3599, false), 4.0);
        assert_eq!(copy.value(0, 0, false), 3603.0);
        assert!(copy.value(0, 2, false).is_nan());
        assert_eq!(copy.value(SENSORS, 1, false), 40.0);
        assert_eq!(copy.value(SENSORS, 1, true), 1200.0);
        assert!(copy.value(SENSORS, 2, true).is_nan());

        block.push(7203, Sample::MISSING, None, false);
        assert!(block.read(1, &mut copy));
        assert_eq!(copy.len(), 1);
        assert!(copy.value(0, 0, false).is_nan());
    }

    #[test]
    fn an_odd_counter_is_rejected_and_a_reset_or_sensor_edit_cannot_relabel_old_samples() {
        let block = HistoryBlock::boxed();
        let mut copy = History::default();
        let names = Names::new(["CPU", "GPU", "Average"], ["Fan"]);
        block.reset(1, &names);
        let mut sample = Sample::MISSING;
        sample.set_sensor(0, Some(30.0));
        sample.set_sensor(2, Some(50.0));
        block.push(9, sample, None, false);
        assert!(block.read(1, &mut copy));
        let seq = block.begin();
        assert!(!block.read(1, &mut copy));
        assert_eq!(copy.value(2, 0, false), 50.0);
        block.end(seq);

        block.push(
            10,
            Sample::MISSING,
            Some(&Names::new(["CPU", "GPU", "Mix"], ["Fan"])),
            true,
        );
        assert!(block.read(1, &mut copy));
        assert_eq!(copy.names().unwrap().get(2), "Mix");
        assert!(copy.value(2, 1, false).is_nan());
        assert_eq!(copy.value(0, 1, false), 30.0);

        block.reset(2, &names);
        block.push(0, sample, None, false);
        assert!(block.read(2, &mut copy));
        assert_eq!(copy.len(), 1);
        assert_eq!(copy.value(2, 0, false), 50.0);
    }
}
