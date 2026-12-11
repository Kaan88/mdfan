//! The live status the engine publishes once per tick, in a named shared-memory block the UI maps
//! read-only. Fixed size, `#[repr(C)]`, no pointers, so both processes agree on the layout.
//!
//! Consistency uses a sequence lock: the writer makes `seq` odd, writes, then makes it even again;
//! a reader copies the block and retries while `seq` is odd or changed during the copy.

use std::sync::atomic::{AtomicU32, Ordering, fence};

use crate::config::CHANNEL_COUNT;

/// Shared-memory section name (per logon session).
pub const SHM_NAME: &str = "Local\\mdfan-status-v2";
pub const MAGIC: u32 = 0x4643_544C; // "FCTL"
pub const VERSION: u32 = 2;
/// Most custom sensors reported.
pub const MAX_SENSORS: usize = 16;
pub const NAME_LEN: usize = 32;
pub const TEXT_LEN: usize = 256;

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EngineState {
    #[default]
    Starting = 0,
    Running = 1,
    /// Running, but the config file is invalid; the last good config stays in use.
    ConfigError = 2,
    /// Hardware or startup failure; fans are with the BIOS.
    Failed = 3,
    /// Shut down cleanly; fans were handed back to the BIOS.
    Stopped = 4,
    /// Running, but not controlling: the fans are with the BIOS until it resumes. The message
    /// says why (Fan Control is running, or paused from the tray or the window).
    Paused = 5,
}

impl EngineState {
    pub fn from_u32(value: u32) -> Self {
        match value {
            1 => Self::Running,
            2 => Self::ConfigError,
            3 => Self::Failed,
            4 => Self::Stopped,
            5 => Self::Paused,
            _ => Self::Starting,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct SensorValue {
    pub name: [u8; NAME_LEN],
    /// °C; NaN when unavailable.
    pub value: f32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ChannelStatus {
    /// Measured RPM (0 for the fans without a readable tach).
    pub rpm: u16,
    /// PWM output register, 0..=255.
    pub pwm_raw: u8,
    /// 1 = software (manual) control, 0 = BIOS auto.
    pub manual: u8,
    /// 1 when the config assigns a profile to this channel.
    pub controlled: u8,
    /// Seconds left of an Identify run (the header at full speed), 0 when none.
    pub identify: u8,
    pub _pad: [u8; 2],
    /// The profile's duty before step limits and the floor, %; NaN when not controlled.
    pub target_duty: f32,
    /// The duty written this tick, %; NaN when not controlled.
    pub applied_duty: f32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct StatusBlock {
    pub magic: u32,
    pub version: u32,
    /// Sequence lock word; odd while the engine writes.
    pub seq: u32,
    /// `EngineState` as u32.
    pub state: u32,
    /// Engine process id.
    pub pid: u32,
    pub sensor_count: u32,
    /// Ticks since the engine started.
    pub tick: u64,
    /// Wall clock of the last tick, milliseconds since the Unix epoch.
    pub unix_ms: u64,
    /// The config file's modification time the engine has loaded, as written by the OS (100 ns
    /// units since 1601); 0 when using the built-in default.
    pub config_mtime: u64,
    /// CPU package °C; NaN when unavailable.
    pub cpu_package: f32,
    /// GPU core °C; NaN when unavailable.
    pub gpu_core: f32,
    pub sensors: [SensorValue; MAX_SENSORS],
    pub channels: [ChannelStatus; CHANNEL_COUNT],
    /// The last config or hardware error, UTF-8, NUL-padded.
    pub message: [u8; TEXT_LEN],
}

impl Default for StatusBlock {
    fn default() -> Self {
        Self {
            magic: MAGIC,
            version: VERSION,
            seq: 0,
            state: EngineState::Starting as u32,
            pid: 0,
            sensor_count: 0,
            tick: 0,
            unix_ms: 0,
            config_mtime: 0,
            cpu_package: f32::NAN,
            gpu_core: f32::NAN,
            sensors: [SensorValue { name: [0; NAME_LEN], value: f32::NAN }; MAX_SENSORS],
            channels: [ChannelStatus {
                rpm: 0,
                pwm_raw: 0,
                manual: 0,
                controlled: 0,
                identify: 0,
                _pad: [0; 2],
                target_duty: f32::NAN,
                applied_duty: f32::NAN,
            }; CHANNEL_COUNT],
            message: [0; TEXT_LEN],
        }
    }
}

impl StatusBlock {
    pub fn state(&self) -> EngineState {
        EngineState::from_u32(self.state)
    }

    pub fn message(&self) -> &str {
        str_from_padded(&self.message)
    }

    pub fn set_message(&mut self, text: &str) {
        write_padded(&mut self.message, text);
    }

    /// The reported custom sensors as (name, value).
    pub fn sensors(&self) -> impl Iterator<Item = (&str, f32)> {
        self.sensors[..(self.sensor_count as usize).min(MAX_SENSORS)]
            .iter()
            .map(|s| (str_from_padded(&s.name), s.value))
    }
}

/// Copy `text` into a NUL-padded buffer, cut at a char boundary.
pub fn write_padded(buf: &mut [u8], text: &str) {
    buf.fill(0);
    let mut end = text.len().min(buf.len().saturating_sub(1));
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    buf[..end].copy_from_slice(&text.as_bytes()[..end]);
}

pub fn str_from_padded(buf: &[u8]) -> &str {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    std::str::from_utf8(&buf[..end]).unwrap_or("")
}

/// Publish `value` into the shared block at `dst` under the sequence lock.
///
/// # Safety
/// `dst` must point to a writable, properly aligned `StatusBlock` that only this process writes.
pub unsafe fn publish(dst: *mut StatusBlock, value: &StatusBlock) {
    unsafe {
        let seq = AtomicU32::from_ptr(&raw mut (*dst).seq);
        let start = seq.load(Ordering::Relaxed).wrapping_add(1) | 1; // odd: writing
        seq.store(start, Ordering::Relaxed);
        fence(Ordering::Release);
        let mut copy = *value;
        copy.seq = start;
        std::ptr::write_volatile(dst, copy);
        fence(Ordering::Release);
        seq.store(start.wrapping_add(1), Ordering::Release); // even: done
    }
}

/// Read a consistent copy of the shared block at `src`, or `None` after a few torn attempts or
/// when the block is not (yet) a valid block of this `VERSION`.
///
/// # Safety
/// `src` must point to a readable, properly aligned mapping at least `size_of::<StatusBlock>()`
/// long.
pub unsafe fn read_consistent(src: *const StatusBlock) -> Option<StatusBlock> {
    unsafe {
        let seq = AtomicU32::from_ptr(&raw const (*src).seq as *mut u32);
        for _ in 0..8 {
            let before = seq.load(Ordering::Acquire);
            if before & 1 == 1 {
                std::hint::spin_loop();
                continue;
            }
            let copy = std::ptr::read_volatile(src);
            fence(Ordering::Acquire);
            if seq.load(Ordering::Relaxed) == before {
                return (copy.magic == MAGIC && copy.version == VERSION).then_some(copy);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publish_then_read_round_trips() {
        let mut shared = Box::new(StatusBlock::default());
        let mut value = StatusBlock { tick: 42, cpu_package: 55.5, ..StatusBlock::default() };
        value.set_message("ok");
        unsafe { publish(&mut *shared, &value) };
        let read = unsafe { read_consistent(&*shared) }.unwrap();
        assert_eq!(read.tick, 42);
        assert_eq!(read.message(), "ok");
        assert_eq!(read.seq % 2, 0);
    }

    #[test]
    fn padded_strings_cut_at_char_boundaries() {
        let mut buf = [0u8; 4];
        write_padded(&mut buf, "aéé"); // 'a' + two 2-byte chars; room for 3 bytes
        assert_eq!(str_from_padded(&buf), "aé");
    }

    #[test]
    fn layout_size_is_stable() {
        // Changing the layout means bumping VERSION and SHM_NAME.
        assert_eq!(std::mem::size_of::<StatusBlock>(), 48 + 8 + 16 * 36 + 8 * 16 + 256);
    }
}
