//! Reading the engine's status block from its named shared memory, read-only.
//!
//! The engine creates the section; while it is missing (the engine not started yet) the open
//! is retried at most every [`OPEN_RETRY`] so an idle UI costs no system calls per tick. The
//! mapping is never written: `FILE_MAP_READ` only, and the block itself is read through
//! [`read_consistent`], the sequence lock in `fanctl-core`.

use std::time::{Duration, Instant};

use fanctl_core::board::BoardIdentity;
use fanctl_core::history::{self, History, HistoryBlock};
use fanctl_core::status::{read_consistent, StatusBlock, MAGIC, PREVIOUS_SHM_NAME, SHM_NAME, VERSION};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Memory::{
    MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_READ,
};

use crate::engine::{self, Command};

/// How often the UI retries opening the section while the engine has not made it.
pub const OPEN_RETRY: Duration = Duration::from_secs(2);

/// Where a status comes from: the shared memory, or a fake block in `--demo`.
pub trait StatusSource {
    /// Let the in-memory demo follow Apply without opening a configuration store.
    fn preview(&mut self, _config: &fanctl_core::config::Config) {}

    fn board_identity(&self) -> BoardIdentity;

    fn error(&self) -> Option<&str> { None }

    /// One read per tick: a consistent copy of the block, or `None` when there is none to read
    /// (the section missing, or a block that kept torn for every attempt).
    fn poll(&mut self) -> Option<StatusBlock>;

    /// Refreshes the chart's snapshot while its page is visible and the engine is reading.
    /// With no PID, releases the mapping and clears any previous snapshot.
    fn poll_history(&mut self, pid: Option<u32>, history: &mut History) -> bool;

    /// Asks the engine to do something. By default the message is posted to the engine's
    /// window ([`engine::post`]); the demo's fake engine simulates it instead. `Err` says why
    /// nothing was sent.
    fn command(&mut self, command: Command) -> Result<(), String> {
        engine::post(command)
    }

    /// The turn to hold fans, for as long as a measurement of this window runs. `Err` says who
    /// has it. The demo's engine is its own, so there is nobody to wait for.
    fn turn(&self) -> Result<Option<fanctl_core::hold::Exclusive>, String> {
        fanctl_core::hold::Exclusive::take().map(Some)
    }

    /// The engine's durable hand-back record (`HKLM\SOFTWARE\mdfan` `PendingHeaders`): the mask
    /// of headers that may still be under manual control, 0 when none. Read only; any user may
    /// read it. The demo has its own.
    fn hand_back(&mut self) -> Result<u32, String> {
        fanctl_core::ownership::pending().map_err(|error| error.to_string())
    }
}

/// The engine's shared memory, opened lazily.
pub struct ShmStatus {
    board: BoardIdentity,
    map: HANDLE,
    view: windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS,
    /// The last consistent block, kept across a torn read so the UI does not flash
    /// "engine not running" for the instant the writer held the lock over all tries.
    last_good: Option<StatusBlock>,
    /// The last attempt to open the section; `None` before the first.
    last_open: Option<Instant>,
    name: &'static str,
    error: Option<String>,
    history: Option<HistoryView>,
    history_open: Option<Instant>,
}

impl ShmStatus {
    pub fn new(board: BoardIdentity) -> Self {
        Self::named(board, SHM_NAME)
    }

    fn named(board: BoardIdentity, name: &'static str) -> Self {
        ShmStatus {
            board,
            map: std::ptr::null_mut(),
            view: windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS::default(),
            last_good: None,
            last_open: None,
            error: None,
            name,
            history: None,
            history_open: None,
        }
    }

    /// `OpenFileMappingW` + `MapViewOfFile`; false when the section is not there (or the open
    /// failed another way, which is retried on the same clock).
    fn open(&mut self) -> bool {
        self.last_open = Some(Instant::now());
        self.error = None;
        let map = open_mapping(self.name);
        if map.is_null() {
            let previous = if self.name == SHM_NAME { open_mapping(PREVIOUS_SHM_NAME) } else { std::ptr::null_mut() };
            if !previous.is_null() {
                let version = mapping_header(previous).map_or(2, |(_, version)| version);
                self.error = Some(version_error(version));
                // SAFETY: previous is our open handle.
                unsafe { CloseHandle(previous) };
            }
            return false;
        }
        let Some((magic, version)) = mapping_header(map) else {
            self.error = Some("The engine status header could not be read.".into());
            unsafe { CloseHandle(map) };
            return false;
        };
        if (magic, version) != (MAGIC, VERSION) {
            if magic == MAGIC {
                self.error = Some(version_error(version));
            } else if magic != 0 {
                self.error = Some("The engine status header is invalid.".into());
            }
            unsafe { CloseHandle(map) };
            return false;
        }
        // SAFETY: map is our valid handle. Request the full size to reject truncated mappings.
        let view = unsafe { MapViewOfFile(map, FILE_MAP_READ, 0, 0, size_of::<StatusBlock>()) };
        if view.Value.is_null() {
            self.error = Some("The engine status block could not be mapped at its expected size.".into());
            unsafe { CloseHandle(map) };
            return false;
        }
        self.map = map;
        self.view = view;
        true
    }
}

fn version_error(version: u32) -> String {
    format!("Engine status version {version} is incompatible with window version {VERSION}. Update the engine and window together.")
}

fn open_mapping(name: &str) -> HANDLE {
    let name: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: name is terminated and the returned handle is closed by the caller.
    let map = unsafe { OpenFileMappingW(FILE_MAP_READ | fanctl_core::section_security::READ_CONTROL_ACCESS, 0, name.as_ptr()) };
    if !map.is_null() && !unsafe { fanctl_core::section_security::trusted(map) } {
        unsafe { CloseHandle(map) };
        return std::ptr::null_mut();
    }
    map
}

fn mapping_header(map: HANDLE) -> Option<(u32, u32)> {
    // SAFETY: map is a live handle. The first two words are shared across versions.
    unsafe {
        let view = MapViewOfFile(map, FILE_MAP_READ, 0, 0, 2 * size_of::<u32>());
        if view.Value.is_null() {
            return None;
        }
        let words = view.Value.cast::<std::sync::atomic::AtomicU32>();
        let order = std::sync::atomic::Ordering::Relaxed;
        let header = ((*words).load(order), (*words.add(1)).load(order));
        UnmapViewOfFile(view);
        Some(header)
    }
}

impl StatusSource for ShmStatus {
    fn board_identity(&self) -> BoardIdentity { self.board.clone() }
    fn error(&self) -> Option<&str> { self.error.as_deref() }

    fn command(&mut self, command: Command) -> Result<(), String> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        engine::post(command)
    }

    fn poll(&mut self) -> Option<StatusBlock> {
        if self.map.is_null() || self.view.Value.is_null() {
            // Retry the open at most every OPEN_RETRY while the engine is missing.
            if self.last_open.is_some_and(|t| t.elapsed() < OPEN_RETRY) {
                return None;
            }
            if !self.open() {
                return None;
            }
        }
        // SAFETY: open checked the header and mapped the full v3 block.
        if let Some(block) = unsafe { read_consistent(self.view.Value as *const StatusBlock) } {
            self.last_good = Some(block);
        }
        // Torn this tick (the writer held the lock over all tries): the last good block
        // stands, and the mapping stays.
        self.last_good
    }

    fn poll_history(&mut self, pid: Option<u32>, history: &mut History) -> bool {
        let changed = if self.history.as_ref().map(|view| view.pid) != pid {
            self.history = None;
            let changed = history.names().is_some();
            history.clear();
            changed
        } else {
            false
        };
        let Some(pid) = pid else {
            self.history_open = None;
            return changed;
        };
        if self.history.is_none() && self.history_open.is_none_or(|at| at.elapsed() >= OPEN_RETRY) {
            self.history_open = Some(Instant::now());
            self.history = HistoryView::open(pid);
        }
        self.history.as_ref().is_some_and(|view| view.read(history)) || changed
    }
}

struct HistoryView {
    view: windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS,
    pid: u32,
}

impl HistoryView {
    fn open(pid: u32) -> Option<Self> {
        // SAFETY: name is NUL-terminated. The mapped view remains valid after closing its handle.
        let view = unsafe {
            let map = open_mapping(history::SHM_NAME);
            if map.is_null() {
                return None;
            }
            let view = MapViewOfFile(map, FILE_MAP_READ, 0, 0, size_of::<HistoryBlock>());
            CloseHandle(map);
            view
        };
        (!view.Value.is_null()).then_some(Self { view, pid })
    }

    fn read(&self, history: &mut History) -> bool {
        // SAFETY: the view is page-aligned, covers the whole block and only reads atomic words.
        let block = unsafe { &*self.view.Value.cast::<HistoryBlock>() };
        block.read(self.pid, history)
    }
}

impl Drop for HistoryView {
    fn drop(&mut self) {
        // SAFETY: this is the live mapping owned by HistoryView.
        unsafe { UnmapViewOfFile(self.view) };
    }
}

impl ShmStatus {
    fn close(&mut self) {
        if !self.view.Value.is_null() {
            // SAFETY: the view came from `MapViewOfFile` and is unmapped exactly once here.
            unsafe { UnmapViewOfFile(self.view) };
            self.view = windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS::default();
        }
        if !self.map.is_null() {
            // SAFETY: the handle came from `OpenFileMappingW` and is closed exactly once here.
            unsafe { CloseHandle(self.map) };
            self.map = std::ptr::null_mut();
        }
    }
}

impl Drop for ShmStatus {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A missing engine: the open is refused, the retry clock holds it off for OPEN_RETRY, and
    /// polling stays `None` without crashing. The test opens a name nothing creates, so an
    /// engine running on the machine does not change the outcome.
    #[test]
    fn a_missing_engine_polls_none_and_paces_its_retries() {
        let mut shm = ShmStatus::named(
            BoardIdentity::from_strings("Test vendor", "Test board"),
            "Local\\mdfan-status-test-never-created",
        );
        assert!(shm.poll().is_none());
        assert!(shm.last_open.is_some());
        // Inside the retry window: no second attempt.
        assert!(shm.poll().is_none());
        // The mapping is still closed and dropping is clean.
        shm.close();
        assert!(shm.map.is_null() && shm.view.Value.is_null());
    }
}
