//! Reading the engine's status block from its named shared memory, read-only.
//!
//! The engine creates the section; while it is missing (the engine not started yet) the open
//! is retried at most every [`OPEN_RETRY`] so an idle UI costs no system calls per tick. The
//! mapping is never written: `FILE_MAP_READ` only, and the block itself is read through
//! [`read_consistent`], the sequence lock in `fanctl-core`.

use std::time::{Duration, Instant};

use fanctl_core::history::{self, History, HistoryBlock};
use fanctl_core::status::{read_consistent, StatusBlock, MAGIC, SHM_NAME, VERSION};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Memory::{
    MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_READ,
};

use crate::engine::{self, Command};

/// How often the UI retries opening the section while the engine has not made it.
pub const OPEN_RETRY: Duration = Duration::from_secs(2);

/// Where a status comes from: the shared memory, or a fake block in `--demo`.
pub trait StatusSource {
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
}

/// The engine's shared memory, opened lazily.
pub struct ShmStatus {
    status_name: &'static str,
    map: HANDLE,
    view: windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS,
    /// The last consistent block, kept across a torn read so the UI does not flash
    /// "engine not running" for the instant the writer held the lock over all tries.
    last_good: Option<StatusBlock>,
    /// The last attempt to open the section; `None` before the first.
    last_open: Option<Instant>,
    history: Option<HistoryView>,
    history_open: Option<Instant>,
}

impl ShmStatus {
    pub fn new() -> Self {
        ShmStatus {
            status_name: SHM_NAME,
            map: std::ptr::null_mut(),
            view: windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS::default(),
            last_good: None,
            last_open: None,
            history: None,
            history_open: None,
        }
    }

    /// `OpenFileMappingW` + `MapViewOfFile`; false when the section is not there (or the open
    /// failed another way, which is retried on the same clock).
    fn open(&mut self) -> bool {
        self.last_open = Some(Instant::now());
        let mut name: Vec<u16> = self.status_name.encode_utf16().collect();
        name.push(0);
        // SAFETY: `name` is a NUL-terminated UTF-16 string; a read-only file mapping needs no
        // security descriptor. The handle and view are kept in `self` and released in `Drop`.
        let map = unsafe { OpenFileMappingW(FILE_MAP_READ, 0, name.as_ptr()) };
        if map.is_null() {
            return false;
        }
        // SAFETY: `map` is the file mapping just opened; the view is unmapped in `Drop`.
        let view = unsafe { MapViewOfFile(map, FILE_MAP_READ, 0, 0, 0) };
        if view.Value.is_null() {
            unsafe { CloseHandle(map) };
            return false;
        }
        self.map = map;
        self.view = view;
        true
    }
}

impl StatusSource for ShmStatus {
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
        // SAFETY: `view` maps at least one `StatusBlock`. `magic` and `version` are fixed for
        // the life of the section (the engine writes them before its first publish), and each
        // is a naturally aligned u32, so a plain read of the two cannot tear. This probe is
        // what tells a section that is not a v1 status block (close it and look for a new
        // one) apart from a torn read (keep the last good block).
        let header_ok = unsafe {
            let block = &*(self.view.Value as *const StatusBlock);
            block.magic == MAGIC && block.version == VERSION
        };
        if !header_ok {
            self.close();
            self.last_good = None;
            return None;
        }
        // SAFETY: as above, the mapping is at least `size_of::<StatusBlock>()` long, and
        // `read_consistent` only takes a copy the writer's sequence lock makes consistent.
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
        let name: Vec<u16> = history::SHM_NAME.encode_utf16().chain([0]).collect();
        // SAFETY: name is NUL-terminated. The mapped view remains valid after closing its handle.
        let view = unsafe {
            let map = OpenFileMappingW(FILE_MAP_READ, 0, name.as_ptr());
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
    /// polling stays `None` without crashing. (Nothing creates the section in the test.)
    #[test]
    fn a_missing_engine_polls_none_and_paces_its_retries() {
        let mut shm = ShmStatus::new();
        shm.status_name = "Local\\mdfan-status-test-missing";
        assert!(shm.poll().is_none());
        assert!(shm.last_open.is_some());
        // Inside the retry window: no second attempt.
        assert!(shm.poll().is_none());
        // The mapping is still closed and dropping is clean.
        shm.close();
        assert!(shm.map.is_null() && shm.view.Value.is_null());
    }
}
