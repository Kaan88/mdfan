//! Check all process names in one system query. Keep the buffer, never the answer.

use windows_sys::Wdk::System::SystemInformation::{
    NtQuerySystemInformation, SystemProcessInformation,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_NO_MORE_FILES, GetLastError, HANDLE, INVALID_HANDLE_VALUE, STATUS_INFO_LENGTH_MISMATCH,
    STATUS_INVALID_INFO_CLASS, UNICODE_STRING,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::WindowsProgramming::SYSTEM_PROCESS_INFORMATION;

// Windows SDK winternl.h. Older Windows versions only have SystemProcessInformation,
// which also collects thread and accounting data.
const SYSTEM_BASIC_PROCESS_INFORMATION: i32 = 252;
#[repr(C)]
#[derive(Clone, Copy)]
struct BasicProcessInformation {
    next: u32,
    pid: HANDLE,
    parent: HANDLE,
    sequence: u64,
    image: UNICODE_STRING,
}

#[derive(Default)]
pub struct ProcessList {
    buffer: Vec<usize>,
    legacy: bool,
    #[cfg(test)]
    queries: u64,
    #[cfg(test)]
    snapshots: u64,
}

impl ProcessList {
    pub fn is_running(&mut self, exe: &str) -> Option<bool> {
        self.query(exe).or_else(|| {
            #[cfg(test)]
            {
                self.snapshots += 1;
            }
            toolhelp(exe)
        })
    }

    fn query(&mut self, exe: &str) -> Option<bool> {
        if self.buffer.is_empty() {
            self.buffer.resize(64 * 1024 / size_of::<usize>(), 0);
        }
        loop {
            let capacity = u32::try_from(size_of_val(self.buffer.as_slice())).ok()?;
            let class = if self.legacy {
                SystemProcessInformation
            } else {
                SYSTEM_BASIC_PROCESS_INFORMATION
            };
            let mut used = 0;
            #[cfg(test)]
            {
                self.queries += 1;
            }
            // SAFETY: word-aligned writable storage and a separate output length.
            let status = unsafe {
                NtQuerySystemInformation(
                    class,
                    self.buffer.as_mut_ptr().cast(),
                    capacity,
                    &mut used,
                )
            };
            if status == STATUS_INVALID_INFO_CLASS && !self.legacy {
                self.legacy = true;
            } else if status == STATUS_INFO_LENGTH_MISMATCH {
                let bytes = used.max(capacity).checked_add(64 * 1024)?;
                self.buffer
                    .resize((bytes as usize).div_ceil(size_of::<usize>()), 0);
            } else if status >= 0 && used <= capacity {
                return self.contains(used as usize, exe);
            } else {
                return None;
            }
        }
    }

    #[cfg(test)]
    pub fn report_calls(&self, n: u32) {
        println!(
            "per check: {:.4} system queries, {:.4} ToolHelp snapshots (legacy class: {})",
            self.queries as f64 / f64::from(n),
            self.snapshots as f64 / f64::from(n),
            self.legacy
        );
    }

    fn contains(&self, used: usize, exe: &str) -> Option<bool> {
        let base = self.buffer.as_ptr().cast::<u8>();
        let mut offset = 0;
        let header = if self.legacy { size_of::<SYSTEM_PROCESS_INFORMATION>() } else { size_of::<BasicProcessInformation>() };
        loop {
            // SAFETY: each header fits inside the initialized system reply. Its image name is
            // length-delimited and points inside the same allocation for the life of this query.
            let (next, image) = unsafe {
                if self.legacy {
                    if used.checked_sub(offset)? < size_of::<SYSTEM_PROCESS_INFORMATION>() {
                        return None;
                    }
                    let row = base
                        .add(offset)
                        .cast::<SYSTEM_PROCESS_INFORMATION>()
                        .read_unaligned();
                    (row.NextEntryOffset, row.ImageName)
                } else {
                    if used.checked_sub(offset)? < size_of::<BasicProcessInformation>() {
                        return None;
                    }
                    let row = base
                        .add(offset)
                        .cast::<BasicProcessInformation>()
                        .read_unaligned();
                    (row.next, row.image)
                }
            };
            if image.Length != 0 && usize::from(image.Length) == exe.len() * 2 {
                let start = (image.Buffer as usize).checked_sub(base as usize)?;
                if used.checked_sub(start)? < usize::from(image.Length)
                    || !image.Buffer.is_aligned()
                {
                    return None;
                }
                // SAFETY: length, alignment and bounds were checked above.
                let name = unsafe { std::slice::from_raw_parts(image.Buffer, exe.len()) };
                if name.iter().zip(exe.bytes()).all(|(&wide, byte)| {
                    u8::try_from(wide).is_ok_and(|ch| ch.eq_ignore_ascii_case(&byte))
                }) {
                    return Some(true);
                }
            }
            if next == 0 {
                return Some(false);
            }
            // A row always follows the whole previous header; a smaller step would read a
            // header overlapping this one, possibly a false terminator. Treat it as unknown.
            if (next as usize) < header {
                return None;
            }
            offset = offset.checked_add(next as usize)?;
        }
    }
}

/// Fall back to the previous scan if Windows refuses the system query.
fn toolhelp(exe: &str) -> Option<bool> {
    // SAFETY: the snapshot handle is closed below; the entry is a plain struct with its size set.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut found = None;
        if Process32FirstW(snapshot, &mut entry) != 0 {
            loop {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                if String::from_utf16_lossy(&entry.szExeFile[..len]).eq_ignore_ascii_case(exe) {
                    found = Some(true);
                    break;
                }
                if Process32NextW(snapshot, &mut entry) == 0 {
                    found = completed_scan(GetLastError());
                    break;
                }
            }
        }
        CloseHandle(snapshot);
        found
    }
}

fn completed_scan(error: u32) -> Option<bool> {
    (error == ERROR_NO_MORE_FILES).then_some(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_offset_inside_the_current_header_makes_the_scan_unknown() {
        let size = size_of::<BasicProcessInformation>();
        let mut processes = ProcessList { buffer: vec![0; 3 * size / size_of::<usize>()], ..Default::default() };
        let row = |next: u32| BasicProcessInformation {
            next,
            pid: std::ptr::null_mut(),
            parent: std::ptr::null_mut(),
            sequence: 0,
            image: UNICODE_STRING { Length: 0, MaximumLength: 0, Buffer: std::ptr::null_mut() },
        };
        let base = processes.buffer.as_mut_ptr().cast::<u8>();
        // SAFETY: both rows fit in the three-row buffer.
        unsafe {
            base.cast::<BasicProcessInformation>().write_unaligned(row(8));
            base.add(size).cast::<BasicProcessInformation>().write_unaligned(row(0));
        }
        assert_eq!(processes.contains(3 * size, "FanControl.exe"), None);
        // SAFETY: as above.
        unsafe { base.cast::<BasicProcessInformation>().write_unaligned(row(size as u32)) };
        assert_eq!(processes.contains(3 * size, "FanControl.exe"), Some(false));
    }

    #[test]
    fn interrupted_enumeration_is_unknown() {
        assert_eq!(completed_scan(ERROR_NO_MORE_FILES), Some(false));
        assert_eq!(completed_scan(5), None);
        assert_eq!(completed_scan(0), None);
    }

    #[test]
    fn both_process_lists_find_this_test_executable_by_name() {
        let path = std::env::current_exe().unwrap();
        let name = path
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_ascii_uppercase();
        for legacy in [false, true] {
            let mut processes = ProcessList {
                legacy,
                ..Default::default()
            };
            assert_eq!(processes.query(&name), Some(true));
            assert_eq!(processes.query("mdfan-absent-test.exe"), Some(false));
        }
    }

    #[test]
    #[ignore = "times the older Windows process information class on this machine"]
    fn perf_legacy_process_scan() {
        let mut processes = ProcessList {
            legacy: true,
            ..Default::default()
        };
        let n = crate::perf::measure("older Windows query, absent executable", 1000, || {
            std::hint::black_box(processes.is_running("AbsentTest.exe"));
        });
        processes.report_calls(n);
    }
}
