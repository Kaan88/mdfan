//! A small log file, `%LOCALAPPDATA%\mdfan\engine.log`: start, stop, config changes, pauses and
//! errors, never one line per tick. Over 1 MB at start it moves to `engine.old.log`.

use std::io::Write;
use std::path::PathBuf;

use windows_sys::Win32::Foundation::SYSTEMTIME;
use windows_sys::Win32::System::SystemInformation::GetLocalTime;

const ROTATE_AT: u64 = 1024 * 1024;

fn path() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|dir| PathBuf::from(dir).join("mdfan").join("engine.log"))
}

/// Makes the folder and rotates an overgrown log.
pub fn init() {
    let Some(path) = path() else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if std::fs::metadata(&path).is_ok_and(|meta| meta.len() > ROTATE_AT) {
        let _ = std::fs::rename(&path, path.with_file_name("engine.old.log"));
    }
}

/// One line, with the local time. Errors writing the log are ignored: the log is not worth
/// stopping fan control for.
pub fn write(text: &str) {
    let Some(path) = path() else { return };
    let mut time = SYSTEMTIME { wYear: 0, wMonth: 0, wDayOfWeek: 0, wDay: 0, wHour: 0, wMinute: 0, wSecond: 0, wMilliseconds: 0 };
    // SAFETY: GetLocalTime only fills the struct.
    unsafe { GetLocalTime(&mut time) };
    let line = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {text}\n",
        time.wYear, time.wMonth, time.wDay, time.wHour, time.wMinute, time.wSecond
    );
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(line.as_bytes());
    }
}
