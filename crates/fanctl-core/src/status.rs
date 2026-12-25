//! The live status the engine publishes once per tick, in a named shared-memory block the UI maps
//! read-only. Fixed size, `#[repr(C)]`, no pointers, so both processes agree on the layout.
//!
//! Consistency uses a sequence lock: the writer makes `seq` odd, writes, then makes it even again;
//! a reader copies the block and retries while `seq` is odd or changed during the copy.

use std::sync::atomic::{AtomicU32, Ordering, fence};

use crate::config::CHANNEL_COUNT;

/// Shared-memory section name (per logon session).
pub const SHM_NAME: &str = "Local\\mdfan-status-v3";
pub const PREVIOUS_SHM_NAME: &str = "Local\\mdfan-status-v2";
pub const MAGIC: u32 = 0x4643_544C; // "FCTL"
pub const VERSION: u32 = 3;
/// Most custom sensors reported.
pub const MAX_SENSORS: usize = 16;
pub const NAME_LEN: usize = 32;
pub const TEXT_LEN: usize = 256;
pub const BOARD_NAME_LEN: usize = 128;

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
    /// Measured RPM. A zero or unavailable reading is encoded as 0.
    pub rpm: u16,
    /// PWM output register, 0..=255.
    pub pwm_raw: u8,
    /// Sampled mode: 1 = manual, 0 = BIOS auto, 2 = no current reading.
    pub manual: u8,
    /// 1 when the config assigns a profile to this channel.
    pub controlled: u8,
    /// Seconds left of an Identify run (the header at full speed) in the low bits, 0 when none,
    /// and [`HELD`] or [`AFTER_HOLD`]. Read it through [`ChannelStatus::identify_seconds`],
    /// [`ChannelStatus::held`] and [`ChannelStatus::after_hold`]. The flags use bits of v3 that
    /// were always zero: a window from before holds takes them for a long Identify run.
    pub identify: u8,
    /// 1 when the engine detected a stall. This uses a zeroed reserved byte of v3.
    pub stalled: u8,
    /// 1 when RPM was sampled this tick. This uses the other reserved byte of v3.
    pub rpm_valid: u8,
    /// The profile's duty before step limits and the floor, %; NaN when not controlled.
    pub target_duty: f32,
    /// The duty written this tick, %; NaN when not controlled.
    pub applied_duty: f32,
}

/// Bit of [`ChannelStatus::identify`] set while a hold has this header: it runs at the held
/// duty and not at its curve's (`MSG_HOLD` in [`control`](crate::control)).
pub const HELD: u8 = 0x80;
/// Bit of [`ChannelStatus::identify`] set when a hold is over and its header runs at full duty
/// before the curve has it again: the fan rested, or a temperature reached the limit of a hold.
pub const AFTER_HOLD: u8 = 0x40;
// The Identify countdown never reaches the flags' bits.
const _: () = assert!(crate::control::IDENTIFY_SECONDS < AFTER_HOLD);

impl ChannelStatus {
    /// Seconds left of an Identify run, 0 when none.
    pub fn identify_seconds(&self) -> u8 {
        self.identify & !(HELD | AFTER_HOLD)
    }

    /// Whether a hold has this header.
    pub fn held(&self) -> bool {
        self.identify & HELD != 0
    }

    /// Whether this header runs at full duty after a hold.
    pub fn after_hold(&self) -> bool {
        self.identify & AFTER_HOLD != 0
    }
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
    pub channel_count: u32,
    /// The accepted configuration's [`named_revision`](crate::config::named_revision) (its
    /// settings and selected name), or zero until a valid file is loaded. Engines before the
    /// name was included published the settings fingerprint alone, `Config::revision`.
    pub config_revision: u32,
    pub board_name: [u8; BOARD_NAME_LEN],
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
            channel_count: 0,
            config_revision: 0,
            board_name: [0; BOARD_NAME_LEN],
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
        }
    }
}

impl StatusBlock {
    pub fn state(&self) -> EngineState {
        EngineState::from_u32(self.state)
    }

    pub fn set_board(&mut self, name: &str, channel_count: usize) {
        write_padded(&mut self.board_name, name);
        self.channel_count = channel_count.min(CHANNEL_COUNT) as u32;
    }

    pub fn board_name(&self) -> &str {
        str_from_padded(&self.board_name)
    }

    pub fn channel_count(&self) -> usize {
        (self.channel_count as usize).min(CHANNEL_COUNT)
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

// v3 is made entirely of initialized 32-bit words. Assert the layout so that adding
// implicit padding cannot silently introduce an uninitialized byte into the word copy.
const _: () = assert!(size_of::<ChannelStatus>() == 16 && size_of::<SensorValue>() == NAME_LEN + 4);
const _: () = assert!(size_of::<StatusBlock>() == 64 + BOARD_NAME_LEN + MAX_SENSORS * (NAME_LEN + 4)
    + CHANNEL_COUNT * 16 + TEXT_LEN);
const WORDS: usize = size_of::<StatusBlock>() / 4;
const SEQUENCE: usize = std::mem::offset_of!(StatusBlock, seq) / 4;

/// Publish one snapshot using aligned atomic words, including the sequence counter.
///
/// # Safety
/// One writer owns a writable, aligned mapping of at least one v3 block. All concurrent
/// readers use atomic word loads. The local source is initialized and does not alias it.
pub unsafe fn publish(dst: *mut StatusBlock, value: &StatusBlock) {
    let dst = unsafe { &*dst.cast::<[AtomicU32; WORDS]>() };
    let local = unsafe { &*(value as *const StatusBlock).cast::<[u32; WORDS]>() };
    let start = dst[SEQUENCE].load(Ordering::Relaxed).wrapping_add(1) | 1;
    dst[SEQUENCE].store(start, Ordering::Relaxed);
    fence(Ordering::Release);
    for (index, word) in dst.iter().enumerate() {
        if index != SEQUENCE { word.store(local[index], Ordering::Relaxed); }
    }
    dst[SEQUENCE].store(start.wrapping_add(1), Ordering::Release);
}

/// # Safety
/// The v3 mapping is aligned and readable for a full block. On the supported Windows x64
/// target aligned 32-bit atomic loads use read-only instructions. No RMW or mutable reference
/// is used on the reader's view. All bit patterns are valid for the plain v3 fields.
pub unsafe fn read_consistent(src: *const StatusBlock) -> Option<StatusBlock> {
    let src = unsafe { &*src.cast::<[AtomicU32; WORDS]>() };
    for _ in 0..8 {
        // Relaxed plus a fence: only small Relaxed loads are documented as valid on read-only
        // memory (std::sync::atomic, "Atomic accesses to read-only memory").
        let before = src[SEQUENCE].load(Ordering::Relaxed);
        fence(Ordering::Acquire);
        if before & 1 != 0 { std::hint::spin_loop(); continue; }
        let words: [u32; WORDS] = std::array::from_fn(|i| {
            if i == SEQUENCE { before } else { src[i].load(Ordering::Relaxed) }
        });
        fence(Ordering::Acquire);
        if src[SEQUENCE].load(Ordering::Relaxed) == before {
            let copy: StatusBlock = unsafe { std::mem::transmute(words) };
            return (copy.magic == MAGIC && copy.version == VERSION).then_some(copy);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_snapshots_never_mix_publications() {
        let shared: [AtomicU32; WORDS] = std::array::from_fn(|_| AtomicU32::new(0));
        std::thread::scope(|scope| {
            let writer = scope.spawn(|| {
                for tick in 1..=4000 {
                    let value = StatusBlock { tick, unix_ms: !tick, ..StatusBlock::default() };
                    unsafe { publish(shared.as_ptr().cast_mut().cast(), &value) };
                }
            });
            while !writer.is_finished() {
                if let Some(block) = unsafe { read_consistent(shared.as_ptr().cast()) } {
                    assert_eq!(block.tick, !block.unix_ms);
                }
            }
        });
        assert_eq!(unsafe { read_consistent(shared.as_ptr().cast()) }.unwrap().tick, 4000);
    }

    #[test]
    fn publish_then_read_round_trips() {
        let mut shared = Box::new(StatusBlock::default());
        let mut value = StatusBlock { tick: 42, cpu_package: 55.5, ..StatusBlock::default() };
        value.set_board("Test board", 16);
        value.channels[15].rpm = 1800;
        value.channels[15].stalled = 1;
        value.set_message("ok");
        unsafe { publish(&mut *shared, &value) };
        let read = unsafe { read_consistent(&*shared) }.unwrap();
        assert_eq!(read.tick, 42);
        assert_eq!(read.board_name(), "Test board");
        assert_eq!(read.channel_count(), 16);
        assert_eq!(read.channels[15].rpm, 1800);
        assert_eq!(read.channels[15].stalled, 1);
        assert_eq!(read.message(), "ok");
        assert_eq!(read.seq % 2, 0);
    }

    #[test]
    fn the_hold_flag_shares_the_identify_byte_without_changing_its_seconds() {
        let mut channel = StatusBlock::default().channels[0];
        assert!(!channel.held());
        channel.identify = crate::control::IDENTIFY_SECONDS;
        assert_eq!((channel.identify_seconds(), channel.held()), (5, false));
        channel.identify |= HELD;
        assert_eq!((channel.identify_seconds(), channel.held()), (5, true));
        channel.identify = HELD;
        assert_eq!((channel.identify_seconds(), channel.held()), (0, true));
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
        use std::mem::{offset_of, size_of};
        assert_eq!(VERSION, 3);
        assert_eq!(CHANNEL_COUNT, 16);
        assert_eq!(offset_of!(StatusBlock, version), 4);
        assert_eq!(offset_of!(StatusBlock, channel_count), 56);
        assert_eq!(offset_of!(StatusBlock, board_name), 64);
        assert_eq!(offset_of!(StatusBlock, channels), 768);
        assert_eq!(offset_of!(StatusBlock, message), 1024);
        assert_eq!(size_of::<StatusBlock>(), 1280);
        assert_eq!(offset_of!(ChannelStatus, stalled), 6);
        assert_eq!(offset_of!(ChannelStatus, rpm_valid), 7);
        assert_eq!(offset_of!(ChannelStatus, target_duty), 8);
        assert_eq!(size_of::<ChannelStatus>(), 16);

        let old = StatusBlock { version: 2, ..StatusBlock::default() };
        assert!(unsafe { read_consistent(&old) }.is_none());
    }
}
